//! Regression tests for dynamic project MCP routing, managed-source bootstrap,
//! creator access defaults, execution.inspect digests, handoff after clean release,
//! and system-actor review.open identity continuity against real PostgreSQL.
#![cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;

use awr_server::service::{ProjectBinding, RouterOptions, ServiceConfig, router_with_options};
use fixture::*;
use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use std::path::PathBuf;

async fn mcp_call(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(tool.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert!(
        !result.is_error.unwrap_or(false),
        "{tool} op={:?} req={:?} failed: {result:?}",
        args.get("op"),
        args.get("request_id"),
    );
    result.structured_content.unwrap()
}

fn command_envelope(prepared: &Value, request_id: &str, op: &str, args: Value) -> Value {
    json!({
        "protocol_version": 1,
        "request_id": request_id,
        "op": op,
        "workstream_id": prepared["workstream_id"],
        "work_id": prepared["data"]["work_id"],
        "coordinator_epoch": prepared["coordinator_epoch"],
        "expected_project_revision": prepared["project_revision"],
        "expected_authority_version": prepared["authority_version"],
        "expected_ownership_version": prepared["data"]["ownership_version"],
        "expected_contract_hash": prepared["data"]["contract_hash"],
        "args": args,
    })
}

fn temp_managed_sources_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "awr-dyn-mcp-test-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn dynamic_project_gets_zero_restart_mcp_goals_and_planning_activation() {
    let (_guard, admin, _db, store) = setup().await;
    // Upgrade actor `agent` into a human project admin with display_name so dynamic creation seeds persons + deliverer + reconcile.
    admin
        .execute(
            "UPDATE awr_team.actors SET kind = 'human', display_name = 'Alice Founder'
             WHERE tenant_id = $1 AND id = 'agent'",
            &[&TENANT],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE awr_team.project_memberships
             SET role = 'admin', independent_review = TRUE,
                 business_roles = '[\"administrator\",\"supervisor\",\"developer\",\"reviewer\",\"deliverer\"]'::jsonb
             WHERE tenant_id = $1 AND project_id = $2 AND actor_id = 'agent'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    let managed_dir = temp_managed_sources_dir("zero-restart");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    };
    let router = router_with_options(
        config,
        address,
        store,
        RouterOptions {
            managed_sources_dir: Some(managed_dir.as_path()),
            ..Default::default()
        },
        |_| None,
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Dynamically create project `dyn-billing` via HTTP API while server is already running.
    let created: Value = http
        .post(format!("http://{address}/v1/projects"))
        .bearer_auth(A)
        .json(&json!({
            "protocol_version": 1,
            "key": "dyn-billing",
            "title": "Dynamic Billing",
            "time_zone": "UTC"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let dyn_project_id = created["project"]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Verify creator persons display_name, deliverer business role, and human reconcile grant.
    let person_name: String = admin
        .query_one(
            "SELECT display_name FROM awr_team.persons
             WHERE tenant_id = $1 AND project_id = $2 AND id = 'agent'",
            &[&TENANT, &dyn_project_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(person_name, "Alice Founder");

    let roles: Value = admin
        .query_one(
            "SELECT business_roles FROM awr_team.project_memberships
             WHERE tenant_id = $1 AND project_id = $2 AND actor_id = 'agent'",
            &[&TENANT, &dyn_project_id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(roles.as_array().unwrap().contains(&json!("deliverer")));

    let can_reconcile: bool = admin
        .query_one(
            "SELECT can_reconcile_execution FROM awr_team.workstream_grants
             WHERE tenant_id = $1 AND project_id = $2 AND actor_id = 'agent'",
            &[&TENANT, &dyn_project_id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(can_reconcile);

    // 2. Zero-restart dynamic MCP connection on `/v1/projects/dyn-billing/mcp?catalog=compact`.
    let transport = StreamableHttpClientTransport::with_client(
        http.clone(),
        StreamableHttpClientTransportConfig::with_uri(format!(
            "http://{address}/v1/projects/dyn-billing/mcp?catalog=compact"
        ))
        .auth_header(A),
    );
    let client = ().serve(transport).await.unwrap();

    // 3. `goals.list` must return 200 OK empty list on the fresh bootstrap snapshot (no 503 SourceDivergence).
    let goals = mcp_call(
        &client,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "goals.list"}),
    )
    .await;
    assert_eq!(goals["data"]["items"], json!([]));

    // 4. First planning draft -> preview -> approve -> publish(activate=true) from 0-contract bootstrap.
    let draft = mcp_call(
        &client,
        "awr_team_planning_draft",
        json!({
            "protocol_version": 1,
            "request_id": "dyn-draft-1",
            "mode": "create",
            "self_approve_policy": {
                "allow_self_approve_ordinary": true,
                "delivery_completion_policy": "independent_review"
            },
            "changes": [{
                "op": "create_task",
                "before": null,
                "after": {
                    "work_id": "B-1",
                    "external_key": "B-1",
                    "title": "Bootstrap dynamic task",
                    "goals": [],
                    "scope_paths": ["src/health.js"],
                    "acceptance": ["GET /health returns 200"],
                    "hard_rules": ["Never leak credentials"],
                    "verification_requirements": ["npm test"],
                    "required_dependencies": [],
                    "completion_policy": "independent_review",
                    "definition_state": "enabled",
                    "workstream": "main",
                    "split_from": null,
                    "split_children": []
                }
            }]
        }),
    )
    .await;
    let cid = draft["result"]["candidate_id"].as_str().unwrap().to_owned();
    let preview = mcp_call(
        &client,
        "awr_team_planning_preview",
        json!({"protocol_version": 1, "candidate_id": cid}),
    )
    .await;
    assert_eq!(preview["package_capacity"]["status"], "available");
    let digest = draft["result"]["candidate_digest"]
        .as_str()
        .unwrap()
        .to_owned();

    mcp_call(
        &client,
        "awr_team_planning_approve",
        json!({
            "protocol_version": 1,
            "request_id": "dyn-approve-1",
            "candidate_id": cid,
            "candidate_digest": digest
        }),
    )
    .await;
    mcp_call(
        &client,
        "awr_team_planning_publish",
        json!({
            "protocol_version": 1,
            "request_id": "dyn-publish-1",
            "candidate_id": cid,
            "candidate_digest": digest,
            "activate": true,
            "impact_proven": true
        }),
    )
    .await;

    let next = mcp_call(
        &client,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "work.next"}),
    )
    .await;
    let items = next["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["work_id"], "B-1");
    assert_eq!(items[0]["navigation"], "prepare");

    client.cancel().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(&managed_dir);
}

#[tokio::test]
async fn handoff_after_released_claim_and_system_review_open_preserve_claim_continuity() {
    let (_guard, admin, _db, store) = setup().await;
    // Set `agent` (token A) as human developer, `reviewer` (token B) as system CI runner with attest_execution.
    let stream1 = awr_core::Id::from(1).to_string();
    admin
        .batch_execute(&format!(
            "UPDATE awr_team.actors SET kind='human', display_name='Dev One' WHERE tenant_id='{TENANT}' AND id='agent';
             UPDATE awr_team.actors SET kind='system', display_name='CI Runner' WHERE tenant_id='{TENANT}' AND id='reviewer';
             UPDATE awr_team.credentials SET actor_id='reviewer' WHERE tenant_id='{TENANT}' AND id='reader-b';
             INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
               VALUES('{TENANT}', '{PROJECT}', 'agent', 'Dev One', 'active'),
                     ('{TENANT}', '{PROJECT}', 'reviewer', 'CI Runner', 'active')
               ON CONFLICT DO NOTHING;
             UPDATE awr_team.project_memberships
               SET role='worker', business_roles='[\"developer\",\"deliverer\"]'::jsonb
               WHERE tenant_id='{TENANT}' AND project_id='{PROJECT}' AND actor_id IN ('agent','reviewer');
             UPDATE awr_team.workstream_grants
               SET can_read=TRUE, can_write=TRUE, grant_version=grant_version+1
               WHERE tenant_id='{TENANT}' AND project_id='{PROJECT}' AND actor_id='agent' AND client_id='cli-a';
             INSERT INTO awr_team.workstream_grants(tenant_id, project_id, actor_id, client_id, workstream_id, authority_version, can_read, can_write, can_attest_execution)
               VALUES('{TENANT}', '{PROJECT}', 'reviewer', 'cli-b', '{stream1}', 1, TRUE, TRUE, TRUE)
               ON CONFLICT (tenant_id, project_id, actor_id, client_id, workstream_id)
               DO UPDATE SET can_read=TRUE, can_write=TRUE, can_attest_execution=TRUE, grant_version=awr_team.workstream_grants.grant_version+1;"
        ))
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    };
    let router = awr_server::service::router(config, address, store).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let connect = |token: &str| {
        let http = http.clone();
        let uri = format!("http://{address}/v1/projects/one/mcp?catalog=compact");
        let token = token.to_owned();
        async move {
            let transport = StreamableHttpClientTransport::with_client(
                http,
                StreamableHttpClientTransportConfig::with_uri(uri).auth_header(token),
            );
            ().serve(transport).await.unwrap()
        }
    };
    let dev = connect(A).await;
    let ci = connect(B).await;

    async fn prep(
        client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
        session_id: Option<&str>,
    ) -> Value {
        let mut q = json!({"protocol_version": 1, "op": "work.prepare", "work_id": "a"});
        if let Some(sid) = session_id {
            q["session_id"] = json!(sid);
        }
        mcp_call(client, "awr_team_query", q).await
    }

    async fn sess_ver(
        client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
        session_id: &str,
    ) -> String {
        let s = mcp_call(
            client,
            "awr_team_query",
            json!({"protocol_version": 1, "op": "session.inspect", "work_id": "a", "session_id": session_id}),
        )
        .await;
        s["data"]["items"][0]["session_version"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    // 1. Dev claims work `a`, checkpoints, cleanly releases claim, then proposes handoff to CI runner.
    let p = prep(&dev, None).await;
    let s1 = mcp_call(
        &dev,
        "awr_team_command",
        command_envelope(
            &p,
            "dev-s1",
            "session.start",
            json!({"conversation_id": "conv-dev-1"}),
        ),
    )
    .await;
    let dev_sid = s1["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let p = prep(&dev, Some(&dev_sid)).await;
    let c1 = mcp_call(
        &dev,
        "awr_team_command",
        command_envelope(
            &p,
            "dev-c1",
            "claim.acquire",
            json!({
                "session_id": dev_sid,
                "expected_session_version": sess_ver(&dev, &dev_sid).await,
                "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 300
            }),
        ),
    )
    .await;
    let dev_cid = c1["receipt"]["data"]["claim_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dev_fence = c1["receipt"]["data"]["fence"].as_str().unwrap().to_owned();
    let dev_lease = c1["receipt"]["data"]["lease_version"]
        .as_str()
        .unwrap()
        .to_owned();

    // Cleanly release claim BEFORE checkpointing and proposing handoff (repro of BUG #18).
    let p = prep(&dev, Some(&dev_sid)).await;
    mcp_call(
        &dev,
        "awr_team_command",
        command_envelope(
            &p,
            "dev-rel1",
            "claim.release",
            json!({
                "session_id": dev_sid,
                "expected_session_version": sess_ver(&dev, &dev_sid).await,
                "claim_id": dev_cid,
                "expected_fence": dev_fence,
                "expected_lease_version": dev_lease
            }),
        ),
    )
    .await;

    let p = prep(&dev, Some(&dev_sid)).await;
    mcp_call(
        &dev,
        "awr_team_command",
        command_envelope(
            &p,
            "dev-cp1",
            "session.checkpoint",
            json!({
                "session_id": dev_sid,
                "expected_session_version": sess_ver(&dev, &dev_sid).await,
                "context_hash": p["data"]["context_hash"],
                "next_action": "Hand off to CI runner",
                "open_loops": []
            }),
        ),
    )
    .await;

    let p = prep(&dev, Some(&dev_sid)).await;
    mcp_call(
        &dev,
        "awr_team_command",
        command_envelope(
            &p,
            "dev-ho1",
            "handoff.propose",
            json!({
                "session_id": dev_sid,
                "expected_session_version": sess_ver(&dev, &dev_sid).await,
                "handoff_id": "ho-dev-to-ci-1",
                "kind": "execution",
                "to_person_id": "reviewer",
                "proposed_successor": {"kind": "person", "person_id": "reviewer"}
            }),
        ),
    )
    .await;

    // 2. CI runner inspects + accepts handoff, then acquires claim (BUG #18 regression).
    let p = prep(&ci, None).await;
    let s2 = mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-s1",
            "session.start",
            json!({"conversation_id": "conv-ci-1"}),
        ),
    )
    .await;
    let ci_sid = s2["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let p = prep(&ci, Some(&ci_sid)).await;
    let insp = mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-ho-insp",
            "handoff.inspect",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "handoff_id": "ho-dev-to-ci-1",
                "expected_handoff_version": "1",
                "inspector_person_id": "reviewer"
            }),
        ),
    )
    .await;
    let ho_ver = insp["receipt"]["data"]["version"]
        .as_str()
        .unwrap()
        .to_owned();

    let p = prep(&ci, Some(&ci_sid)).await;
    mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-ho-acc",
            "handoff.accept",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "handoff_id": "ho-dev-to-ci-1",
                "expected_handoff_version": ho_ver,
                "acceptor_person_id": "reviewer",
                "successor_execution": {"kind": "person", "person_id": "reviewer"},
                "inspection_request_id": "ci-ho-insp",
                "expected_current_fence": p["data"]["runtime"]["last_fence"]
            }),
        ),
    )
    .await;

    // Claim MUST succeed after accepted handoff even though Dev's prior claim was already `released`.
    let p = prep(&ci, Some(&ci_sid)).await;
    let c2 = mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-c1",
            "claim.acquire",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "expected_work_version": p["data"]["runtime"]["work_version"],
                "ttl_seconds": 300
            }),
        ),
    )
    .await;
    let ci_cid = c2["receipt"]["data"]["claim_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ci_fence = c2["receipt"]["data"]["fence"].as_str().unwrap().to_owned();
    let ci_lease = c2["receipt"]["data"]["lease_version"]
        .as_str()
        .unwrap()
        .to_owned();

    // 3. CI prepares, starts, attests execution; verify execution.inspect exposes input_digest to owner
    //    and hides it from unauthorized peer (BUG #16A regression).
    let input_digest = "a".repeat(64);
    let output_digest = "b".repeat(64);
    let env_digest = "c".repeat(64);
    let p = prep(&ci, Some(&ci_sid)).await;
    let ep = mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-ep",
            "execution.prepare",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "claim_id": ci_cid,
                "expected_fence": ci_fence,
                "expected_lease_version": ci_lease,
                "expected_work_version": p["data"]["runtime"]["work_version"],
                "input_digest": input_digest,
                "declared_scope": ["src/a"]
            }),
        ),
    )
    .await;
    let exec_id = ep["receipt"]["data"]["execution_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let exec_ver = ep["receipt"]["data"]["execution_version"]
        .as_str()
        .unwrap()
        .to_owned();

    let ci_inspect = mcp_call(
        &ci,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "execution.inspect", "work_id": "a", "execution_id": exec_id}),
    )
    .await;
    assert_eq!(ci_inspect["data"]["receipt_details_available"], true);
    assert_eq!(ci_inspect["data"]["input_digest"], input_digest);

    let dev_inspect = mcp_call(
        &dev,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "execution.inspect", "work_id": "a", "execution_id": exec_id}),
    )
    .await;
    assert_eq!(dev_inspect["data"]["receipt_details_available"], false);
    assert!(dev_inspect["data"]["input_digest"].is_null());

    let p = prep(&ci, Some(&ci_sid)).await;
    let es = mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-es",
            "execution.start",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "execution_id": exec_id,
                "expected_execution_version": exec_ver,
                "expected_work_version": p["data"]["runtime"]["work_version"],
                "claim_id": ci_cid,
                "expected_fence": ci_fence,
                "expected_lease_version": ci_lease,
                "expected_input_digest": input_digest,
                "execution_mode": "reference_write_v1"
            }),
        ),
    )
    .await;
    let exec_ver = es["receipt"]["data"]["execution_version"]
        .as_str()
        .unwrap()
        .to_owned();

    let p = prep(&ci, Some(&ci_sid)).await;
    mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-ea",
            "execution.attest",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "execution_id": exec_id,
                "expected_execution_version": exec_ver,
                "reviewed_receipt_id": null,
                "facts": {
                    "outcome": "succeeded",
                    "input_digest": input_digest,
                    "output_digest": output_digest,
                    "environment_digest": env_digest,
                    "observed_paths": ["src/a"],
                    "note": "CI verified",
                    "executor_stopped": true
                }
            }),
        ),
    )
    .await;

    let p = prep(&ci, Some(&ci_sid)).await;
    let ev = mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-ev",
            "evidence.submit",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "execution_id": exec_id,
                "input_digest": input_digest,
                "artifact_text": "tests ok\n",
                "dirty_tree": false,
                "payload": {"passed": true, "output_digest": output_digest}
            }),
        ),
    )
    .await;
    let ev_id = ev["receipt"]["data"]["evidence_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 4. System actor calls review.open -> MUST NOT insert person_agent_bindings self-binding
    //    and MUST allow immediate claim.release right after (BUG #19 regression).
    let p = prep(&ci, Some(&ci_sid)).await;
    mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-rev",
            "review.open",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "evidence_id": ev_id
            }),
        ),
    )
    .await;

    let bogus_bindings: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.person_agent_bindings
             WHERE tenant_id = $1 AND project_id = $2 AND agent_id = 'reviewer'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        bogus_bindings, 0,
        "review.open must never self-bind a system actor into person_agent_bindings"
    );

    let p = prep(&ci, Some(&ci_sid)).await;
    mcp_call(
        &ci,
        "awr_team_command",
        command_envelope(
            &p,
            "ci-rel",
            "claim.release",
            json!({
                "session_id": ci_sid,
                "expected_session_version": sess_ver(&ci, &ci_sid).await,
                "claim_id": ci_cid,
                "expected_fence": ci_fence,
                "expected_lease_version": ci_lease
            }),
        ),
    )
    .await;

    dev.cancel().await.unwrap();
    ci.cancel().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn dynamic_project_strategy_a_bootstrap_end_to_end() {
    let (_guard, admin, _db, store) = setup().await;
    admin
        .execute(
            "UPDATE awr_team.actors SET kind = 'human', display_name = 'Alice Founder'
             WHERE tenant_id = $1 AND id = 'agent'",
            &[&TENANT],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE awr_team.project_memberships
             SET role = 'admin', independent_review = TRUE,
                 business_roles = '[\"administrator\",\"supervisor\",\"developer\",\"reviewer\",\"deliverer\"]'::jsonb
             WHERE tenant_id = $1 AND project_id = $2 AND actor_id = 'agent'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    let managed_dir = temp_managed_sources_dir("strategy-a-bootstrap");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    };
    let router = router_with_options(
        config,
        address,
        store,
        RouterOptions {
            managed_sources_dir: Some(managed_dir.as_path()),
            ..Default::default()
        },
        |_| None,
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Create fresh empty dynamic project `dyn-push`.
    let created: Value = http
        .post(format!("http://{address}/v1/projects"))
        .bearer_auth(A)
        .json(&json!({
            "protocol_version": 1,
            "key": "dyn-push",
            "title": "Dynamic Push Demo",
            "workstream_key": "main",
            "time_zone": "UTC"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let dyn_project_id = created["project"]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Run atomic Strategy A bootstrap from Personal AWR goals + works.
    let payload = json!({
        "protocol_version": 1,
        "request_id": "boot-req-1",
        "workstream_key": "main",
        "source_project_key": "local-demo",
        "goals": [{
            "key": "G-1",
            "title": "Ship Billing",
            "status": "unknown",
            "success_criteria": ["Checkout settles cleanly"]
        }],
        "works": [
            {
                "key": "W-HIST",
                "title": "Done in personal",
                "personal_status": "completed",
                "acceptance": ["Local unit tests passed"],
                "dependencies": [],
                "goal_keys": ["G-1"]
            },
            {
                "key": "W-CANCEL",
                "title": "Dropped prototype",
                "personal_status": "cancelled",
                "acceptance": ["Cancelled before team push"],
                "dependencies": [],
                "goal_keys": ["G-1"]
            },
            {
                "key": "W-ACTIVE",
                "title": "Implement checkout endpoint",
                "personal_status": "in_progress",
                "acceptance": ["Checkout returns receipt"],
                "dependencies": ["W-HIST"],
                "goal_keys": ["G-1"]
            },
            {
                "key": "W-NEXT",
                "title": "Add billing dashboard",
                "personal_status": "planned",
                "acceptance": ["Dashboard renders totals"],
                "dependencies": ["W-ACTIVE", "W-HIST"],
                "goal_keys": ["G-1"]
            }
        ]
    });

    let receipt: Value = http
        .post(format!("http://{address}/v1/projects/dyn-push/bootstrap"))
        .bearer_auth(A)
        .json(&payload)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(receipt["replayed"], false);
    assert_eq!(receipt["goals_count"], 1);
    assert_eq!(receipt["active_works_count"], 2);
    assert_eq!(receipt["historical_baseline_count"], 1);
    assert_eq!(receipt["cancelled_works_count"], 1);
    assert_eq!(receipt["resolved_historical_dependencies"], 2);
    assert_eq!(receipt["default_owner_person_id"], "agent");
    let first_snapshot_id = receipt["snapshot_id"].as_str().unwrap().to_owned();

    // 3. Verify work.list exposes definition_state + default owner, work.next unblocks W-ACTIVE,
    //    and goals.list has zero orphan_work records.
    let transport = StreamableHttpClientTransport::with_client(
        http.clone(),
        StreamableHttpClientTransportConfig::with_uri(format!(
            "http://{address}/v1/projects/dyn-push/mcp?catalog=compact"
        ))
        .auth_header(A),
    );
    let client = ().serve(transport).await.unwrap();

    let listed = mcp_call(
        &client,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "work.list", "limit": 20}),
    )
    .await;
    let items = listed["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    let by_id = |id: &str| {
        items
            .iter()
            .find(|item| item["work_id"].as_str() == Some(id))
            .unwrap()
    };
    assert_eq!(by_id("W-HIST")["definition_state"], "archived");
    assert_eq!(by_id("W-CANCEL")["definition_state"], "cancelled");
    assert_eq!(by_id("W-ACTIVE")["definition_state"], "enabled");
    assert_eq!(by_id("W-NEXT")["definition_state"], "enabled");
    assert_eq!(
        by_id("W-ACTIVE")["summary"]["runtime"]["value"],
        "in_progress"
    );
    assert_eq!(by_id("W-HIST")["summary"]["runtime"]["value"], Value::Null);
    assert_eq!(
        by_id("W-ACTIVE")["summary"]["owner"]["value"]["person_id"],
        "agent"
    );
    assert_eq!(
        by_id("W-NEXT")["summary"]["owner"]["value"]["person_id"],
        "agent"
    );

    let next = mcp_call(
        &client,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "work.next", "limit": 10}),
    )
    .await;
    let next_items = next["data"]["items"].as_array().unwrap();
    let next_ids: Vec<&str> = next_items
        .iter()
        .filter_map(|item| item["work_id"].as_str())
        .collect();
    assert_eq!(
        next_ids,
        vec!["W-ACTIVE", "W-NEXT"],
        "archived and cancelled baseline items must be excluded from work.next"
    );
    let next_by_id = |id: &str| {
        next_items
            .iter()
            .find(|item| item["work_id"].as_str() == Some(id))
            .unwrap()
    };
    assert_eq!(
        next_by_id("W-ACTIVE")["navigation"],
        "prepare",
        "W-ACTIVE must be immediately claimable once W-HIST is resolved out of live gates"
    );
    assert_eq!(
        next_by_id("W-NEXT")["navigation"],
        "waiting_dependency",
        "W-NEXT must still wait on active dependency W-ACTIVE"
    );

    assert_eq!(next_by_id("W-ACTIVE")["suggested_action"], "resume");
    let prepared = mcp_call(
        &client,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "work.prepare", "work_id": "W-ACTIVE"}),
    )
    .await;
    assert_eq!(prepared["data"]["context_complete"], true);
    assert!(
        !prepared["data"]["published_contract"]["hard_rules"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let graph = mcp_call(
        &client,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "work.graph", "workstream_id": prepared["workstream_id"]}),
    )
    .await;
    let node = |id: &str| {
        graph["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["work_id"] == id)
            .unwrap()
    };
    assert_eq!(node("W-HIST")["state"], "archived");
    assert_eq!(
        node("W-HIST")["historical_origin"],
        "personal_completed_baseline_v2"
    );
    assert_eq!(node("W-CANCEL")["state"], "cancelled");
    assert_eq!(
        node("W-CANCEL")["historical_origin"],
        "personal_cancelled_baseline"
    );
    assert_eq!(
        node("W-ACTIVE")["historical_dependencies"],
        json!(["W-HIST"])
    );
    assert_eq!(node("W-ACTIVE")["required_dependencies"], json!([]));

    let goals = mcp_call(
        &client,
        "awr_team_query",
        json!({"protocol_version": 1, "op": "goals.list"}),
    )
    .await;
    let goal_items = goals["data"]["items"].as_array().unwrap();
    assert_eq!(goal_items.len(), 1);
    assert_eq!(goal_items[0]["kind"], "goal");
    assert_eq!(goal_items[0]["key"], "G-1");
    assert_eq!(goal_items[0]["status"], "active");

    // 4. Exact idempotent replay returns replayed=true with identical snapshot_id.
    let replayed: Value = http
        .post(format!("http://{address}/v1/projects/dyn-push/bootstrap"))
        .bearer_auth(A)
        .json(&payload)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["snapshot_id"], first_snapshot_id);

    // 5. Same request_id with changed payload returns 409 IdempotencyConflict.
    let mut conflicting = payload.clone();
    conflicting["works"][2]["title"] = json!("Tampered title");
    let conflict_resp = http
        .post(format!("http://{address}/v1/projects/dyn-push/bootstrap"))
        .bearer_auth(A)
        .json(&conflicting)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), reqwest::StatusCode::CONFLICT);

    // 6. Different request_id on the now non-empty project fails closed.
    let mut second_push = payload.clone();
    second_push["request_id"] = json!("boot-req-2");
    let non_empty_resp = http
        .post(format!("http://{address}/v1/projects/dyn-push/bootstrap"))
        .bearer_auth(A)
        .json(&second_push)
        .send()
        .await
        .unwrap();
    assert_eq!(
        non_empty_resp.status(),
        reqwest::StatusCode::CONFLICT,
        "bootstrap on non-empty project must fail closed with 409 Conflict"
    );

    // 7. Managed ledger file on disk reflects the Strategy A snapshot.
    let ledger_text = std::fs::read_to_string(
        managed_dir
            .join(TENANT)
            .join(&dyn_project_id)
            .join("ledger.yaml"),
    )
    .unwrap();
    assert!(ledger_text.contains("W-ACTIVE"));
    assert!(ledger_text.contains("personal_completed_baseline_v2"));

    // Acquire actual responsibility using the imported contract before any later sync.
    let session = mcp_call(
        &client,
        "awr_team_command",
        command_envelope(
            &prepared,
            "import-start",
            "session.start",
            json!({"conversation_id":"checkout"}),
        ),
    )
    .await;
    let session = &session["receipt"]["data"];
    let prepared = mcp_call(
        &client, "awr_team_query",
        json!({"protocol_version": 1, "op": "work.prepare", "work_id": "W-ACTIVE", "session_id": session["session_id"]}),
    ).await;
    let claim = mcp_call(
        &client,
        "awr_team_command",
        command_envelope(
            &prepared,
            "import-claim",
            "claim.acquire",
            json!({
                "session_id": session["session_id"],
                "expected_session_version": session["session_version"],
                "expected_work_version": prepared["data"]["runtime"]["work_version"],
                "ttl_seconds": 300
            }),
        ),
    )
    .await;
    assert!(claim["receipt"]["data"]["claim_id"].is_string());

    client.cancel().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(&managed_dir);
}

#[tokio::test]
async fn web_import_preview_and_apply_bootstraps_team_project_via_cookie_session() {
    let (_guard, admin, _db, store) = setup().await;
    admin
        .execute(
            "UPDATE awr_team.actors SET kind = 'human', display_name = 'Alice Founder'
             WHERE tenant_id = $1 AND id = 'agent'",
            &[&TENANT],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE awr_team.project_memberships
             SET role = 'admin', independent_review = TRUE,
                 business_roles = '[\"administrator\",\"supervisor\",\"developer\",\"reviewer\",\"deliverer\"]'::jsonb
             WHERE tenant_id = $1 AND project_id = $2 AND actor_id = 'agent'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    let managed_dir = temp_managed_sources_dir("web-import-cookie");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = "https://observer.example".to_string();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![origin.clone()],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    };
    let router = router_with_options(
        config,
        address,
        store,
        RouterOptions {
            managed_sources_dir: Some(managed_dir.as_path()),
            ..Default::default()
        },
        |_| None,
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Exchange bearer for HttpOnly web session cookie.
    let login_resp = http
        .post(format!("http://{address}/v1/web/login"))
        .header("origin", &origin)
        .header("x-awr-web", "1")
        .json(&json!({"bearer": A}))
        .send()
        .await
        .unwrap();
    assert_eq!(login_resp.status(), reqwest::StatusCode::OK);
    let cookie = login_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // 2. Preview uploaded Personal AWR files in memory.
    let preview_resp: Value = http
        .post(format!("http://{address}/v1/web/projects/import/preview"))
        .header("origin", &origin)
        .header("x-awr-web", "1")
        .header("cookie", &cookie)
        .json(&json!({
            "protocol_version": 1,
            "folder_hint": "web-demo-local",
            "files": [
                {
                    "path": "GOALS.md",
                    "text": "# G-1: Ship Web Import\n"
                },
                {
                    "path": "work-ledger.yaml",
                    "text": "work_items:\n  - id: W-DONE\n    title: Historical work\n    status: completed\n    goal: G-1\n  - id: W-ACTIVE\n    title: Live team work\n    status: in_progress\n    goal: G-1\n    depends_on: [W-DONE]\n"
                }
            ]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let preview = &preview_resp["preview"];
    assert_eq!(preview["strategy_a"]["active_works_count"], 1);
    assert_eq!(preview["strategy_a"]["historical_baseline_count"], 1);
    assert_eq!(preview["strategy_a"]["resolved_historical_dependencies"], 1);

    // 3. Apply atomically via cookie session (create + Strategy A bootstrap).
    let applied: Value = http
        .post(format!("http://{address}/v1/web/projects/import/apply"))
        .header("origin", &origin)
        .header("x-awr-web", "1")
        .header("cookie", &cookie)
        .json(&json!({
            "protocol_version": 1,
            "key": "web-demo-imported",
            "title": "Web Demo Imported",
            "workstream_title": "Core Delivery",
            "request_id": preview["request_id"],
            "source_project_key": preview["source_project_key"],
            "provenance_sha256": preview["provenance_sha256"],
            "goals": preview["goals"],
            "works": preview["works"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(applied["ok"], true);
    assert_eq!(applied["project"]["key"], "web-demo-imported");
    assert_eq!(applied["bootstrap"]["active_works_count"], 1);
    assert_eq!(applied["bootstrap"]["historical_baseline_count"], 1);
    assert_eq!(applied["bootstrap"]["default_owner_person_id"], "agent");

    // 4. Query newly created & bootstrapped project immediately through Web session.
    let listed: Value = http
        .post(format!(
            "http://{address}/v1/web/projects/web-demo-imported/query"
        ))
        .header("origin", &origin)
        .header("x-awr-web", "1")
        .header("cookie", &cookie)
        .json(&json!({"protocol_version": 1, "op": "work.list", "limit": 20}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = listed["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let active = items.iter().find(|i| i["work_id"] == "W-ACTIVE").unwrap();
    let done = items.iter().find(|i| i["work_id"] == "W-DONE").unwrap();
    assert_eq!(active["definition_state"], "enabled");
    assert_eq!(done["definition_state"], "archived");
    assert_eq!(active["summary"]["owner"]["value"]["person_id"], "agent");

    server.abort();
    let _ = std::fs::remove_dir_all(&managed_dir);
}
