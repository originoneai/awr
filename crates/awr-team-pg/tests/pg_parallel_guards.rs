//! PostgreSQL integration tests for Batch 2A parallel guards:
//! claim-time write-scope overlap, undeclared serial fallback, logical resources,
//! fencing enforcement on checkpoints/executions, parallel_intent opt-in,
//! task.assign version locking, and handoff hardening.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;

use awr_core::{AcceptHandoffRequest, ExecutionInstance, PersonId};
use awr_team::{
    DeclaredResource, ExecutionSettlementMode, ExecutionSettlementPolicy, WorkContract,
};
use awr_team_pg::{HandoffStore, PgError, WorkstreamCommand, WorkstreamReadStore};
use fixture::*;
use serde_json::{Value, json};
use tokio_postgres::Client;

async fn update_contract(
    admin: &Client,
    work_id: &str,
    scope_paths: Vec<&str>,
    logical_resources: Vec<DeclaredResource>,
    workspace_id: Option<&str>,
) {
    let row = admin
        .query_one(
            "SELECT snapshot_id, contract_json FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&TENANT, &PROJECT, &work_id],
        )
        .await
        .unwrap();
    let snapshot_id: String = row.get(0);
    let mut contract: WorkContract = serde_json::from_value(row.get(1)).unwrap();
    contract.codec = if workspace_id.is_some() {
        WorkContract::CODEC_V3.into()
    } else {
        WorkContract::CODEC.into()
    };
    contract.completion_policy = if workspace_id.is_some() {
        ExecutionSettlementPolicy::COMPLETION_POLICY.into()
    } else {
        "review".into()
    };
    contract.scope_paths = scope_paths.into_iter().map(str::to_owned).collect();
    contract.logical_resources = logical_resources;
    contract.execution_settlement = workspace_id.map(|ws| ExecutionSettlementPolicy {
        mode: ExecutionSettlementMode::IndependentWorkspaceV1,
        workspace_id: ws.into(),
    });
    let hash = contract.hash().unwrap();
    let json_val = serde_json::to_value(&contract).unwrap();
    admin
        .execute(
            "UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2
             WHERE tenant_id=$3 AND project_id=$4 AND snapshot_id=$5 AND scope_id='main' AND work_id=$6",
            &[&json_val, &hash, &TENANT, &PROJECT, &snapshot_id, &work_id],
        )
        .await
        .unwrap();
}

async fn claim_cmd(
    store: &WorkstreamReadStore,
    token: &str,
    work: &str,
    session: &str,
    request: &str,
    parallel_intent: Option<Value>,
) -> WorkstreamCommand {
    let p = prepare(store, token, work).await;
    let mut args = json!({
        "session_id": session,
        "expected_session_version": "1",
        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
        "ttl_seconds": 600
    });
    if let Some(pi) = parallel_intent {
        args["parallel_intent"] = pi;
    }
    command(&p, request, "claim.acquire", args)
}

async fn release_claim(
    store: &WorkstreamReadStore,
    token: &str,
    work: &str,
    lease: &Value,
    request: &str,
) {
    let p = prepare(store, token, work).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(
                &p,
                request,
                "claim.release",
                json!({
                    "session_id": lease["session_id"],
                    "expected_session_version": "1",
                    "claim_id": lease["claim_id"],
                    "expected_fence": lease["fence"],
                    "expected_lease_version": lease["lease_version"]
                }),
            ),
        )
        .await
        .unwrap();
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn write_scope_overlap_containment_case_folding_logical_resources_and_undeclared_serial() {
    let (_guard, admin, _, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='system' WHERE id='agent';
             UPDATE awr_team.workstream_grants SET can_write=true,can_attest_execution=true,grant_version=grant_version+1",
        )
        .await
        .unwrap();
    let writer = store.commands();

    // 1. Directory containment: src/a vs src/a/b MUST conflict at claim time.
    update_contract(&admin, "a", vec!["src/a"], vec![], None).await;
    update_contract(&admin, "b-private", vec!["src/a/b"], vec![], None).await;
    let claim_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "a", "session-a", "claim-a-1", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                B,
                claim_cmd(&store, B, "b-private", "session-b", "claim-b-contain", None).await,
            )
            .await,
        Err(PgError::ResourceConflict)
    ));

    // 2. Segment boundary: src/a vs src/ab MUST NOT conflict.
    update_contract(&admin, "b-private", vec!["src/ab"], vec![], None).await;
    let claim_b = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            claim_cmd(
                &store,
                B,
                "b-private",
                "session-b",
                "claim-b-disjoint",
                None,
            )
            .await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    release_claim(&store, A, "a", &claim_a, "rel-a-1").await;
    release_claim(&store, B, "b-private", &claim_b, "rel-b-1").await;

    // 3. Case folding: src/Foo.rs vs src/foo.rs MUST conflict at claim time.
    update_contract(&admin, "a", vec!["src/Foo.rs"], vec![], None).await;
    update_contract(&admin, "b-private", vec!["src/foo.rs"], vec![], None).await;
    let claim_a2 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "a", "session-a", "claim-a-case", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                B,
                claim_cmd(&store, B, "b-private", "session-b", "claim-b-case", None).await,
            )
            .await,
        Err(PgError::ResourceConflict)
    ));
    release_claim(&store, A, "a", &claim_a2, "rel-a-case").await;

    // 4. Shared logical resource (`external` db:migrations) across DISTINCT worktrees MUST conflict.
    let shared_logical = vec![DeclaredResource {
        kind: "external".into(),
        key: "db:migrations".into(),
    }];
    update_contract(
        &admin,
        "a",
        vec!["src/alpha"],
        shared_logical.clone(),
        Some("wt-1"),
    )
    .await;
    update_contract(
        &admin,
        "b-private",
        vec!["src/beta"],
        shared_logical,
        Some("wt-2"),
    )
    .await;
    let claim_a3 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "a", "session-a", "claim-a-log", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                B,
                claim_cmd(&store, B, "b-private", "session-b", "claim-b-log", None).await,
            )
            .await,
        Err(PgError::ResourceConflict)
    ));

    // Also verify execution.start reserves logical_resources with their real resource_kind ('external').
    let p_a = prepare(&store, A, "a").await;
    let prep = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "prep-log",
                "execution.prepare",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a3["claim_id"],
                    "expected_fence": claim_a3["fence"],
                    "expected_lease_version": claim_a3["lease_version"],
                    "expected_work_version": p_a["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/alpha"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p_a = prepare(&store, A, "a").await;
    let started = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "start-log",
                "execution.start",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": prep["execution_id"],
                    "expected_execution_version": prep["execution_version"],
                    "claim_id": claim_a3["claim_id"],
                    "expected_fence": claim_a3["fence"],
                    "expected_lease_version": claim_a3["lease_version"],
                    "expected_work_version": p_a["data"]["runtime"]["work_version"],
                    "execution_mode": "reference_write_v1",
                    "expected_input_digest": "a".repeat(64)
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let res_kinds: Vec<(String, String)> = admin
        .query(
            "SELECT resource_kind, canonical_key FROM awr_team.resource_reservations
             WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3
             ORDER BY resource_kind, canonical_key",
            &[
                &TENANT,
                &PROJECT,
                &started["execution_id"].as_str().unwrap(),
            ],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert!(
        res_kinds.contains(&("external".into(), "db:migrations".into())),
        "expected external logical resource reservation, got {res_kinds:?}"
    );
    assert!(
        res_kinds.contains(&("dir".into(), "src/alpha".into())),
        "expected dir path reservation, got {res_kinds:?}"
    );
    // Settle execution cleanly via execution.attest and release claim before next subtest.
    let p_a = prepare(&store, A, "a").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "attest-log",
                "execution.attest",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": started["execution_id"],
                    "expected_execution_version": started["execution_version"],
                    "facts": {
                        "outcome": "succeeded",
                        "input_digest": "a".repeat(64),
                        "output_digest": "b".repeat(64),
                        "environment_digest": "c".repeat(64),
                        "observed_paths": ["src/alpha/mod.rs"],
                        "note": "Settled logical resource run cleanly"
                    }
                }),
            ),
        )
        .await
        .unwrap();
    release_claim(&store, A, "a", &claim_a3, "rel-a-log").await;

    // 5. Conservative serial fallback: empty scope_paths + empty logical_resources MUST serialize.
    update_contract(&admin, "a", vec![], vec![], None).await;
    update_contract(&admin, "b-private", vec![], vec![], None).await;
    let claim_a4 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "a", "session-a", "claim-a-undecl", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                B,
                claim_cmd(&store, B, "b-private", "session-b", "claim-b-undecl", None).await,
            )
            .await,
        Err(PgError::ResourceConflict)
    ));
    release_claim(&store, A, "a", &claim_a4, "rel-a-undecl").await;

    // 6. Claim-time overlap against an active/unknown resource_reservation on another work item.
    update_contract(
        &admin,
        "a",
        vec!["src/alpha"],
        vec![DeclaredResource {
            kind: "named".into(),
            key: "shared-lock".into(),
        }],
        None,
    )
    .await;
    admin
        .execute(
            "INSERT INTO awr_team.resource_reservations(tenant_id,project_id,id,work_id,resource_kind,canonical_key,state)
             VALUES($1,$2,'res-unknown-b','b-private','named','shared-lock','unknown')",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                claim_cmd(&store, A, "a", "session-a", "claim-a-res-conflict", None).await,
            )
            .await,
        Err(PgError::ResourceConflict)
    ));
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn task_assign_locks_work_runtime_and_validates_expected_work_version() {
    let (_guard, admin, _, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET role='maintainer',business_roles='[\"supervisor\"]'::jsonb,assignment_grant=true WHERE actor_id='agent';
             UPDATE awr_team.workstream_grants SET can_write=true,grant_version=grant_version+1 WHERE client_id='cli-a';
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
               VALUES('reader-tenant','assignee','human','Assignee','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
               VALUES('reader-tenant','reader-project','assignee','worker');
             INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
               VALUES('reader-tenant','reader-project','assignee','cli-assignee','00000000000000000000000001',1,true,true);
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status)
               VALUES('reader-tenant','reader-project','agent','Agent','active'),
                     ('reader-tenant','reader-project','assignee','Assignee','active');",
        )
        .await
        .unwrap();
    let writer = store.commands();
    let p = prepare(&store, A, "a").await;
    // Wrong expected_work_version must fail with PreconditionsChanged.
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "assign-stale-wv",
                    "task.assign",
                    json!({
                        "assignee_person_id": "assignee",
                        "expected_responsibility_version": p["data"]["responsibility"]["version"],
                        "expected_work_version": "99"
                    }),
                ),
            )
            .await,
        Err(PgError::PreconditionsChanged)
    ));

    // Exact expected_work_version ("0") succeeds cleanly.
    let p = prepare(&store, A, "a").await;
    let res = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "assign-ok",
                "task.assign",
                json!({
                    "assignee_person_id": "assignee",
                    "expected_responsibility_version": p["data"]["responsibility"]["version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0")
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        res["receipt"]["data"]["responsibility"]["pending"]["person_id"],
        "assignee"
    );
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn stale_fence_rejected_on_checkpoint_and_execution_report_and_attest_marks_recovery() {
    let (_guard, admin, _, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='system' WHERE id='agent';
             UPDATE awr_team.workstream_grants SET can_write=true,can_attest_execution=true,grant_version=grant_version+1 WHERE client_id='cli-a';
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
               VALUES('reader-tenant','successor','human','Successor','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
               VALUES('reader-tenant','reader-project','successor','worker');
             UPDATE awr_team.credentials SET actor_id='successor' WHERE id='reader-b';
             INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
               VALUES('reader-tenant','reader-project','successor','cli-b','00000000000000000000000001',1,true,true);",
        )
        .await
        .unwrap();
    let writer = store.commands();

    // 1. session-a claims "a" at fence 1 and saves a valid fenced checkpoint.
    let claim1 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "a", "session-a", "claim-f1", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(claim1["fence"], "1");

    let p = prepare(&store, A, "a").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "cp-live-f1",
                "session.checkpoint",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "context_hash": p["data"]["context_hash"],
                    "next_action": "continue under fence 1",
                    "open_loops": [],
                    "claim_id": claim1["claim_id"],
                    "expected_fence": claim1["fence"],
                    "expected_lease_version": claim1["lease_version"]
                }),
            ),
        )
        .await
        .unwrap();

    // Expire claim 1 and let a fresh session on cli-a reclaim "a" -> fence advances to 2 while session-a stays open.
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '5 seconds'",
        )
        .await
        .unwrap();
    let p_a2 = prepare(&store, A, "a").await;
    let succ_session = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a2,
                "start-succ",
                "session.start",
                json!({"conversation_id": "conv-succ"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let claim2 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "a", &succ_session, "claim-f2", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(claim2["fence"], "2");

    // Evicted session-a trying session.checkpoint (even WITHOUT explicit expected_fence!) -> StaleFence!
    let p = prepare(&store, A, "a").await;
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "cp-evicted-implicit",
                    "session.checkpoint",
                    json!({
                        "session_id": "session-a",
                        "expected_session_version": "2",
                        "context_hash": p["data"]["context_hash"],
                        "next_action": "stale write",
                        "open_loops": []
                    }),
                ),
            )
            .await,
        Err(PgError::StaleFence)
    ));
    // And explicit stale expected_fence -> StaleFence!
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "cp-evicted-explicit",
                    "session.checkpoint",
                    json!({
                        "session_id": "session-a",
                        "expected_session_version": "2",
                        "context_hash": p["data"]["context_hash"],
                        "next_action": "stale write",
                        "open_loops": [],
                        "claim_id": claim1["claim_id"],
                        "expected_fence": "1",
                        "expected_lease_version": "1"
                    }),
                ),
            )
            .await,
        Err(PgError::StaleFence)
    ));

    // 2. Execution stale-fence check: release claim 2, let session-a claim at fence 3, start execution,
    //    then advance work_runtime.last_fence to 4 -> execution.report MUST reject with StaleFence,
    //    while execution.attest MUST succeed and tag stale_fence_recovery = true!
    release_claim(&store, A, "a", &claim2, "rel-f2").await;
    let p = prepare(&store, A, "a").await;
    let claim3 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "claim-f3",
                "claim.acquire",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "2",
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "ttl_seconds": 600
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(claim3["fence"], "3");

    let p = prepare(&store, A, "a").await;
    let exec_prep = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "prep-f3",
                "execution.prepare",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "2",
                    "claim_id": claim3["claim_id"],
                    "expected_fence": claim3["fence"],
                    "expected_lease_version": claim3["lease_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/api"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p = prepare(&store, A, "a").await;
    let exec_started = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "start-f3",
                "execution.start",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "2",
                    "execution_id": exec_prep["execution_id"],
                    "expected_execution_version": exec_prep["execution_version"],
                    "claim_id": claim3["claim_id"],
                    "expected_fence": claim3["fence"],
                    "expected_lease_version": claim3["lease_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "execution_mode": "caller_managed"
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    // Advance work_runtime.last_fence beyond execution.fence (3 -> 4).
    admin
        .execute(
            "UPDATE awr_team.work_runtime SET last_fence=last_fence+1
             WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    // Non-settled execution.report under stale fence MUST fail with StaleFence.
    let p = prepare(&store, A, "a").await;
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "report-stale",
                    "execution.report",
                    json!({
                        "session_id": "session-a",
                        "expected_session_version": "2",
                        "execution_id": exec_started["execution_id"],
                        "expected_execution_version": exec_started["execution_version"],
                        "outcome": "succeeded",
                        "output_digest": "b".repeat(64),
                        "observed_paths": ["src/api/mod.rs"],
                        "note": "Stale live report should be rejected"
                    }),
                ),
            )
            .await,
        Err(PgError::StaleFence)
    ));

    // execution.attest under stale fence succeeds as recovery attestation with stale_fence_recovery: true.
    let p = prepare(&store, A, "a").await;
    let attested = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "attest-stale",
                "execution.attest",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "2",
                    "execution_id": exec_started["execution_id"],
                    "expected_execution_version": exec_started["execution_version"],
                    "facts": {
                        "outcome": "succeeded",
                        "input_digest": "a".repeat(64),
                        "output_digest": "b".repeat(64),
                        "environment_digest": "c".repeat(64),
                        "observed_paths": ["src/api/mod.rs"],
                        "note": "Recovery attestation for evicted fence 3 run"
                    }
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(attested["stale_fence_recovery"], true);
    let receipt_payload: Value = admin
        .query_one(
            "SELECT payload_json FROM awr_team.execution_receipts WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &attested["receipt_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(receipt_payload["stale_fence_recovery"], true);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn parallel_intent_opt_in_allows_disjoint_blocks_overlap_and_unsettled_exec_and_warns_uncheckpointed_release()
 {
    let (_guard, admin, _, store) = setup().await;
    // Grant cli-a read+write access on BOTH stream 1 ("a") and stream 2 ("b-private").
    admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='system' WHERE id='agent';
             UPDATE awr_team.workstream_grants SET can_write=true,can_attest_execution=true,grant_version=grant_version+1 WHERE client_id='cli-a';
             INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_attest_execution)
               VALUES('reader-tenant','reader-project','agent','cli-a','00000000000000000000000002',1,true,true,true);",
        )
        .await
        .unwrap();
    update_contract(&admin, "a", vec!["src/alpha"], vec![], None).await;
    update_contract(&admin, "b-private", vec!["src/beta"], vec![], None).await;
    let writer = store.commands();

    // Start a session for cli-a on b-private.
    let p_b = prepare(&store, A, "b-private").await;
    let sess_b = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_b,
                "open-b-cli-a",
                "session.start",
                json!({"conversation_id": "conv-b-cli-a"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // cli-a claims "a".
    let claim_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "a", "session-a", "claim-a-pi", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    // Without parallel_intent, switching to b-private fails with PriorWorkPending.
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                claim_cmd(&store, A, "b-private", &sess_b, "claim-b-no-pi", None).await,
            )
            .await,
        Err(PgError::PriorWorkPending)
    ));

    // With parallel_intent overlapping "a" (when b-private has src/alpha), fails with ResourceConflict.
    update_contract(&admin, "b-private", vec!["src/alpha/sub"], vec![], None).await;
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                claim_cmd(
                    &store,
                    A,
                    "b-private",
                    &sess_b,
                    "claim-b-overlap-pi",
                    Some(json!({
                        "channel_id": "chan-overlap",
                        "declared_scope": ["src/alpha/sub"],
                        "budget_note": "should conflict"
                    })),
                )
                .await,
            )
            .await,
        Err(PgError::ResourceConflict)
    ));

    // Restore disjoint scope on b-private -> parallel_intent SUCCEEDS on claim + execution prepare/start!
    update_contract(&admin, "b-private", vec!["src/beta"], vec![], None).await;
    let claim_b = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(
                &store,
                A,
                "b-private",
                &sess_b,
                "claim-b-ok-pi",
                Some(json!({
                    "channel_id": "chan-beta",
                    "declared_scope": ["src/beta"],
                    "budget_note": "independent beta channel"
                })),
            )
            .await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(claim_b["parallel_intent"]["channel_id"], "chan-beta");

    let p_b = prepare(&store, A, "b-private").await;
    let prep_b = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_b,
                "prep-b-pi",
                "execution.prepare",
                json!({
                    "session_id": sess_b,
                    "expected_session_version": "1",
                    "claim_id": claim_b["claim_id"],
                    "expected_fence": claim_b["fence"],
                    "expected_lease_version": claim_b["lease_version"],
                    "expected_work_version": p_b["data"]["runtime"]["work_version"],
                    "input_digest": "d".repeat(64),
                    "declared_scope": ["src/beta"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p_b = prepare(&store, A, "b-private").await;
    let start_b = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_b,
                "start-b-pi",
                "execution.start",
                json!({
                    "session_id": sess_b,
                    "expected_session_version": "1",
                    "execution_id": prep_b["execution_id"],
                    "expected_execution_version": prep_b["execution_version"],
                    "claim_id": claim_b["claim_id"],
                    "expected_fence": claim_b["fence"],
                    "expected_lease_version": claim_b["lease_version"],
                    "expected_work_version": p_b["data"]["runtime"]["work_version"],
                    "execution_mode": "caller_managed"
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    // Settle b-private execution cleanly via execution.attest & release b-private claim.
    let p_b = prepare(&store, A, "b-private").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_b,
                "attest-b-pi",
                "execution.attest",
                json!({
                    "session_id": sess_b,
                    "expected_session_version": "1",
                    "execution_id": start_b["execution_id"],
                    "expected_execution_version": start_b["execution_version"],
                    "facts": {
                        "outcome": "succeeded",
                        "input_digest": "d".repeat(64),
                        "output_digest": "f".repeat(64),
                        "environment_digest": "c".repeat(64),
                        "observed_paths": ["src/beta/mod.rs"],
                        "note": "Settled parallel channel execution cleanly"
                    }
                }),
            ),
        )
        .await
        .unwrap();
    release_claim(&store, A, "b-private", &claim_b, "rel-b-pi").await;

    // Now start an unsettled execution on "a": parallel_intent on b-private MUST reject with PriorWorkPending!
    let p_a = prepare(&store, A, "a").await;
    let prep_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "prep-a-unsettled",
                "execution.prepare",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p_a["data"]["runtime"]["work_version"],
                    "input_digest": "e".repeat(64),
                    "declared_scope": ["src/alpha"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                claim_cmd(
                    &store,
                    A,
                    "b-private",
                    &sess_b,
                    "claim-b-unsettled-a",
                    Some(json!({
                        "channel_id": "chan-beta-2",
                        "declared_scope": ["src/beta"]
                    })),
                )
                .await,
            )
            .await,
        Err(PgError::PriorWorkPending)
    ));

    // Cancel unsettled execution on "a" and release "a" WITHOUT saving a post-claim checkpoint.
    let p_a = prepare(&store, A, "a").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "cancel-a-unsettled",
                "execution.cancel",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": prep_a["execution_id"],
                    "expected_execution_version": prep_a["execution_version"]
                }),
            ),
        )
        .await
        .unwrap();
    release_claim(&store, A, "a", &claim_a, "rel-a-no-cp").await;

    // Claiming b-private now succeeds and surfaces continuity_warnings for the uncheckpointed release!
    let claim_b_warn = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(&store, A, "b-private", &sess_b, "claim-b-warn", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(
        claim_b_warn["continuity_warnings"][0]["code"],
        "prior_released_without_checkpoint"
    );
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn handoff_hardening_viewer_rejection_default_ttl_auto_expiry_atomic_accept_and_store_inspect_gate()
 {
    let (_guard, admin, db, store) = setup().await;
    admin.batch_execute(r#"
        UPDATE awr_team.project_memberships SET role='worker' WHERE actor_id='agent';
        UPDATE awr_team.workstream_grants SET can_write=true,grant_version=grant_version+1 WHERE client_id='cli-a';
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
          ('reader-tenant','receiver','human','Successor','active'),
          ('reader-tenant','ro-viewer','human','Read Only Viewer','active');
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
          ('reader-tenant','reader-project','receiver','worker'),
          ('reader-tenant','reader-project','ro-viewer','reader');
        INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES
          ('reader-tenant','reader-project','agent','Predecessor','active'),
          ('reader-tenant','reader-project','receiver','Successor','active'),
          ('reader-tenant','reader-project','ro-viewer','Read Only Viewer','active');
        UPDATE awr_team.credentials SET actor_id='receiver' WHERE id='reader-b';
        INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write) VALUES
          ('reader-tenant','reader-project','receiver','cli-b','00000000000000000000000001',1,true,true),
          ('reader-tenant','reader-project','receiver','cli-b','00000000000000000000000002',1,true,true),
          ('reader-tenant','reader-project','ro-viewer','cli-ro','00000000000000000000000001',1,true,false);
    "#).await.unwrap();
    // Keep "a" and "b-private" on disjoint scopes so receiver can hold b-private cleanly.
    update_contract(&admin, "a", vec!["src/alpha"], vec![], None).await;
    update_contract(&admin, "b-private", vec!["src/beta"], vec![], None).await;
    let writer = store.commands();

    let p = prepare(&store, A, "a").await;
    let sender = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "open-sender",
                "session.start",
                json!({"conversation_id": "ho-sender"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p = prepare(&store, B, "a").await;
    let receiver_sess = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p,
                "open-receiver",
                "session.start",
                json!({"conversation_id": "ho-receiver"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Sender claims "a" and saves checkpoint.
    let p = prepare(&store, A, "a").await;
    let claim_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "claim-a-ho",
                "task.claim_available",
                json!({
                    "session_id": sender,
                    "expected_session_version": "1",
                    "expected_responsibility_version": p["data"]["responsibility"]["version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                    "ttl_seconds": 600
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p = prepare(&store, A, "a").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "cp-sender-ho",
                "session.checkpoint",
                json!({
                    "session_id": sender,
                    "expected_session_version": "1",
                    "context_hash": p["data"]["context_hash"],
                    "next_action": "Receiver to finish",
                    "open_loops": ["Run tests"]
                }),
            ),
        )
        .await
        .unwrap();
    let now_ms: i64 = admin
        .query_one(
            "SELECT (extract(epoch FROM clock_timestamp())*1000)::bigint",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    // 1. Proposing to read-only viewer MUST be rejected upfront with Forbidden.
    let p = prepare(&store, A, "a").await;
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "propose-viewer",
                    "handoff.propose",
                    json!({
                        "session_id": sender,
                        "expected_session_version": "2",
                        "handoff_id": "ho-viewer",
                        "kind": "execution",
                        "to_person_id": "ro-viewer",
                        "proposed_successor": {"kind": "person", "person_id": "ro-viewer"},
                        "proposer_fence": claim_a["fence"],
                        "now_ms": now_ms
                    }),
                ),
            )
            .await,
        Err(PgError::Forbidden)
    ));

    // 2. Proposing to eligible receiver WITHOUT expires_at_ms applies default 24h TTL.
    let p = prepare(&store, A, "a").await;
    let ho1 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "propose-default-ttl",
                "handoff.propose",
                json!({
                    "session_id": sender,
                    "expected_session_version": "2",
                    "handoff_id": "ho-ttl",
                    "kind": "execution",
                    "to_person_id": "receiver",
                    "proposed_successor": {"kind": "person", "person_id": "receiver"},
                    "proposer_fence": claim_a["fence"],
                    "now_ms": now_ms
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let ho1_exp: Option<i64> = admin
        .query_one(
            "SELECT expires_at_ms FROM awr_team.team_handoffs WHERE tenant_id=$1 AND project_id=$2 AND id='ho-ttl'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    let exp_ms = ho1_exp.expect("default 24h TTL must be populated");
    assert!(
        exp_ms >= now_ms + 86_000_000,
        "unexpected default TTL: {exp_ms}"
    );

    // 3. HandoffStore::accept directly on Proposed handoff (before inspect) -> PreconditionsChanged.
    let ho_store = HandoffStore::from_config(common::with_app_role(&common::test_config(), &db));
    assert!(matches!(
        ho_store
            .accept(
                TENANT,
                PROJECT,
                &AcceptHandoffRequest {
                    request_key: "direct-accept-uninspected".into(),
                    handoff_id: "ho-ttl".into(),
                    expected_version: ho1["version"].as_str().unwrap().parse().unwrap(),
                    acceptor_person_id: PersonId::new("receiver").unwrap(),
                    successor_execution: ExecutionInstance::Person {
                        person_id: PersonId::new("receiver").unwrap(),
                    },
                    expected_current_fence: Some(1),
                    live_fence: Some(1),
                    prior_execution_stopped: true,
                    prior_reconciled: true,
                    unknown_executions_open: false,
                    context_reprepared: true,
                    now_ms,
                },
            )
            .await,
        Err(PgError::PreconditionsChanged)
    ));

    // 4. Auto-expire clock-expired open handoff when re-proposing.
    admin
        .execute(
            "UPDATE awr_team.team_handoffs SET expires_at_ms=$3, body_json=jsonb_set(body_json, '{expires_at_ms}', to_jsonb($3::bigint))
             WHERE tenant_id=$1 AND project_id=$2 AND id='ho-ttl'",
            &[&TENANT, &PROJECT, &(now_ms - 5_000)],
        )
        .await
        .unwrap();
    let p = prepare(&store, A, "a").await;
    let ho2 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "propose-after-expiry",
                "handoff.propose",
                json!({
                    "session_id": sender,
                    "expected_session_version": "2",
                    "handoff_id": "ho-fresh",
                    "kind": "execution",
                    "to_person_id": "receiver",
                    "proposed_successor": {"kind": "person", "person_id": "receiver"},
                    "proposer_fence": claim_a["fence"],
                    "now_ms": now_ms
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let old_status: String = admin
        .query_one(
            "SELECT status FROM awr_team.team_handoffs WHERE tenant_id=$1 AND project_id=$2 AND id='ho-ttl'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(old_status, "timed_out");

    // 5. Receiver acquires a live claim on b-private, inspects ho-fresh, and tries handoff.accept ->
    //    MUST fail with PriorWorkPending WITHOUT invalidating sender's claim or mutating responsibility!
    let p_b = prepare(&store, B, "b-private").await;
    let recv_b_sess = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p_b,
                "open-recv-b",
                "session.start",
                json!({"conversation_id": "ho-recv-b"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    writer
        .execute(
            TENANT,
            PROJECT,
            B,
            claim_cmd(&store, B, "b-private", &recv_b_sess, "claim-recv-b", None).await,
        )
        .await
        .unwrap();

    let p = prepare(&store, B, "a").await;
    let ho2_inspected = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p,
                "inspect-ho-fresh",
                "handoff.inspect",
                json!({
                    "session_id": receiver_sess,
                    "expected_session_version": "1",
                    "handoff_id": "ho-fresh",
                    "expected_handoff_version": ho2["version"],
                    "inspector_person_id": "receiver",
                    "now_ms": now_ms
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    let p = prepare(&store, B, "a").await;
    assert!(matches!(
        writer
            .execute(
                TENANT,
                PROJECT,
                B,
                command(
                    &p,
                    "accept-ho-blocked",
                    "handoff.accept",
                    json!({
                        "session_id": receiver_sess,
                        "expected_session_version": "1",
                        "handoff_id": "ho-fresh",
                        "expected_handoff_version": ho2_inspected["version"],
                        "acceptor_person_id": "receiver",
                        "successor_execution": {"kind": "person", "person_id": "receiver"},
                        "expected_current_fence": claim_a["fence"],
                        "inspection_request_id": "inspect-ho-fresh",
                        "now_ms": now_ms
                    }),
                ),
            )
            .await,
        Err(PgError::PriorWorkPending)
    ));

    // Predecessor's claim on "a" MUST still be active, responsibility untouched, handoff still inspected.
    let sender_claim_state: String = admin
        .query_one(
            "SELECT state FROM awr_team.claims WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &claim_a["claim_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(sender_claim_state, "active");
    let ho2_status: String = admin
        .query_one(
            "SELECT status FROM awr_team.team_handoffs WHERE tenant_id=$1 AND project_id=$2 AND id='ho-fresh'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(ho2_status, "inspected");
}

#[tokio::test]
async fn audit19_claimed_subtree_limits_execution() {
    let (_guard, admin, _, store) = setup().await;
    admin.batch_execute(
            "UPDATE awr_team.actors SET kind='system' WHERE id='agent';
             UPDATE awr_team.workstream_grants SET can_write=true,can_attest_execution=true,grant_version=grant_version+1",
    ).await.unwrap();
    let writer = store.commands();
    for work in ["a", "b-private"] {
        update_contract(&admin, work, vec!["src"], vec![], None).await;
    }
    let mut claims = vec![];
    for (token, work, session, channel, path) in [
        (A, "a", "session-a", "channel-a", "src/a"),
        (B, "b-private", "session-b", "channel-b", "src/b"),
    ] {
        let pi = json!({"channel_id": channel, "declared_scope": [path], "budget_note":"independent subtrees"});
        let claim = writer
            .execute(
                TENANT,
                PROJECT,
                token,
                claim_cmd(&store, token, work, session, channel, Some(pi)).await,
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        assert_eq!(claim["parallel_intent"]["declared_scope"], json!([path]));
        claims.push(claim);
    }
    let claim = &claims[0];
    let p = prepare(&store, A, "a").await;
    let prep = writer.execute(TENANT, PROJECT, A, command(&p, "prep-cross", "execution.prepare", json!({
        "session_id":"session-a", "expected_session_version":"1", "claim_id":claim["claim_id"],
        "expected_fence":claim["fence"], "expected_lease_version":claim["lease_version"],
        "expected_work_version":p["data"]["runtime"]["work_version"], "input_digest":"a".repeat(64),
        "declared_scope":["src/b"]
    }))).await;
    if matches!(
        prep,
        Err(PgError::ScopeExceeded | PgError::ResourceConflict)
    ) {
        return;
    }
    let prep = prep.unwrap()["receipt"]["data"].clone();
    let p = prepare(&store, A, "a").await;
    let start = writer.execute(TENANT,PROJECT,A, command(&p, "start-cross","execution.start",json!({
        "session_id":"session-a", "expected_session_version":"1", "claim_id":claim["claim_id"],
        "expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
        "expected_work_version":p["data"]["runtime"]["work_version"], "execution_id":prep["execution_id"],
        "expected_execution_version":prep["execution_version"], "execution_mode":"reference_write_v1",
        "expected_input_digest":"a".repeat(64)
    }))).await;
    let rows=admin.query("SELECT work_id,canonical_key FROM awr_team.resource_reservations WHERE state='reserved'", &[]).await.unwrap();
    for row in rows {
        eprintln!(
            "work={} reserved={} while claims are a=src/a, b-private=src/b",
            row.get::<_, String>(0),
            row.get::<_, String>(1)
        );
    }
    eprintln!(
        "authorized={:?}",
        start.as_ref().map(|v| &v["execution_authorized"])
    );
    assert!(matches!(
        start,
        Err(PgError::ScopeExceeded | PgError::ResourceConflict)
    ));
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn r2_claimed_subtree_blocks_escape_and_allows_concurrent_sibling_execution() {
    let (_guard, admin, _, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='system' WHERE id='agent';
             UPDATE awr_team.workstream_grants
                SET can_write=true, can_attest_execution=true, grant_version=grant_version+1",
        )
        .await
        .unwrap();
    let writer = store.commands();
    for work in ["a", "b-private"] {
        update_contract(&admin, work, vec!["src"], vec![], None).await;
    }

    let claim_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(
                &store,
                A,
                "a",
                "session-a",
                "r2-claim-a",
                Some(json!({
                    "channel_id": "chan-a",
                    "declared_scope": ["src/a"],
                    "budget_note": "subtree a"
                })),
            )
            .await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let claim_b = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            claim_cmd(
                &store,
                B,
                "b-private",
                "session-b",
                "r2-claim-b",
                Some(json!({
                    "channel_id": "chan-b",
                    "declared_scope": ["src/b"],
                    "budget_note": "subtree b"
                })),
            )
            .await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    // 1. Client A cannot prepare sibling subtree, parent directory, or sibling-prefix path.
    for (req_id, bad_path) in [
        ("r2-prep-sibling", "src/b"),
        ("r2-prep-parent", "src"),
        ("r2-prep-prefix-trick", "src/a_other/foo.rs"),
    ] {
        let p = prepare(&store, A, "a").await;
        let err = writer
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    req_id,
                    "execution.prepare",
                    json!({
                        "session_id": "session-a",
                        "expected_session_version": "1",
                        "claim_id": claim_a["claim_id"],
                        "expected_fence": claim_a["fence"],
                        "expected_lease_version": claim_a["lease_version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"],
                        "input_digest": "a".repeat(64),
                        "declared_scope": [bad_path]
                    }),
                ),
            )
            .await;
        assert!(
            matches!(err, Err(PgError::ScopeExceeded)),
            "expected ScopeExceeded for {bad_path}, got {err:?}"
        );
    }

    // Defense-in-depth at `execution.start`: even if a prepared execution row's
    // `declared_scope_json` escaped the live claim's narrowed subtree, `execution.start`
    // MUST reject with ScopeExceeded BEFORE inserting any `resource_reservations` row.
    let p_dod = prepare(&store, A, "a").await;
    let prep_dod = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_dod,
                "r2-prep-dod",
                "execution.prepare",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p_dod["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/a/tmp.rs"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    admin
        .execute(
            "UPDATE awr_team.executions SET declared_scope_json='[\"src/b/sneak.rs\"]'::jsonb
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[
                &TENANT,
                &PROJECT,
                &prep_dod["execution_id"].as_str().unwrap(),
            ],
        )
        .await
        .unwrap();
    let p_dod = prepare(&store, A, "a").await;
    let start_dod_err = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_dod,
                "r2-start-dod-blocked",
                "execution.start",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p_dod["data"]["runtime"]["work_version"],
                    "execution_id": prep_dod["execution_id"],
                    "expected_execution_version": prep_dod["execution_version"],
                    "execution_mode": "reference_write_v1",
                    "expected_input_digest": "a".repeat(64)
                }),
            ),
        )
        .await;
    assert!(
        matches!(start_dod_err, Err(PgError::ScopeExceeded)),
        "execution.start must reject out-of-subtree prepared execution, got {start_dod_err:?}"
    );
    // Cancel the unstarted defense-in-depth execution cleanly.
    let p_dod = prepare(&store, A, "a").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_dod,
                "r2-cancel-dod",
                "execution.cancel",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": prep_dod["execution_id"],
                    "expected_execution_version": prep_dod["execution_version"]
                }),
            ),
        )
        .await
        .unwrap();

    // Confirm zero stray reservations were created by rejected attempts.
    let stray_res: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.resource_reservations WHERE state='reserved'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stray_res, 0);

    // 2. Sibling Client B can still prepare AND start cleanly on `src/b/export.rs`.
    let p_b = prepare(&store, B, "b-private").await;
    let prep_b = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p_b,
                "r2-prep-b-ok",
                "execution.prepare",
                json!({
                    "session_id": "session-b",
                    "expected_session_version": "1",
                    "claim_id": claim_b["claim_id"],
                    "expected_fence": claim_b["fence"],
                    "expected_lease_version": claim_b["lease_version"],
                    "expected_work_version": p_b["data"]["runtime"]["work_version"],
                    "input_digest": "b".repeat(64),
                    "declared_scope": ["src/b/export.rs"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p_b = prepare(&store, B, "b-private").await;
    let start_b = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p_b,
                "r2-start-b-ok",
                "execution.start",
                json!({
                    "session_id": "session-b",
                    "expected_session_version": "1",
                    "claim_id": claim_b["claim_id"],
                    "expected_fence": claim_b["fence"],
                    "expected_lease_version": claim_b["lease_version"],
                    "expected_work_version": p_b["data"]["runtime"]["work_version"],
                    "execution_id": prep_b["execution_id"],
                    "expected_execution_version": prep_b["execution_version"],
                    "execution_mode": "reference_write_v1",
                    "expected_input_digest": "b".repeat(64)
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(start_b["execution_authorized"], true);

    // 3. Client A can simultaneously prepare & start within its own claimed subtree `src/a/retry.rs`.
    let p_a = prepare(&store, A, "a").await;
    let prep_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "r2-prep-a-ok",
                "execution.prepare",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p_a["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/a/retry.rs"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p_a = prepare(&store, A, "a").await;
    let start_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "r2-start-a-ok",
                "execution.start",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p_a["data"]["runtime"]["work_version"],
                    "execution_id": prep_a["execution_id"],
                    "expected_execution_version": prep_a["execution_version"],
                    "execution_mode": "reference_write_v1",
                    "expected_input_digest": "a".repeat(64)
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(start_a["execution_authorized"], true);

    // Both independent subtree reservations coexist cleanly.
    let active_keys: Vec<(String, String)> = admin
        .query(
            "SELECT work_id, canonical_key FROM awr_team.resource_reservations
             WHERE state='reserved' ORDER BY work_id",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        active_keys,
        vec![
            ("a".to_owned(), "src/a/retry.rs".to_owned()),
            ("b-private".to_owned(), "src/b/export.rs".to_owned()),
        ]
    );
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn r2_handoff_preserves_narrowed_subtree_preventing_successor_escape() {
    let (_guard, admin, _, store) = setup().await;
    const PEER_TOKEN: &str =
        "awr1.peer-b.5555555555555555555555555555555555555555555555555555555555555555";
    let peer_hash = awr_team_pg::workstream_credential_hash(PEER_TOKEN).unwrap();
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET role='worker' WHERE actor_id='agent';
             UPDATE awr_team.workstream_grants
                SET can_write=true, can_attest_execution=true, grant_version=grant_version+1
              WHERE client_id='cli-a';
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
               ('reader-tenant','receiver','human','Successor','active'),
               ('reader-tenant','peer-b','system','Sibling Peer','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
               ('reader-tenant','reader-project','receiver','worker'),
               ('reader-tenant','reader-project','peer-b','worker');
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES
               ('reader-tenant','reader-project','agent','Predecessor','active'),
               ('reader-tenant','reader-project','receiver','Successor','active'),
               ('reader-tenant','reader-project','peer-b','Sibling Peer','active');
             UPDATE awr_team.credentials SET actor_id='receiver' WHERE id='reader-b';
             INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_attest_execution) VALUES
               ('reader-tenant','reader-project','receiver','cli-b','00000000000000000000000001',1,true,true,true),
               ('reader-tenant','reader-project','peer-b','cli-peer','00000000000000000000000002',1,true,true,true);",
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
             VALUES('reader-tenant','peer-b','peer-b','cli-peer',$1)",
            &[&peer_hash],
        )
        .await
        .unwrap();

    // Both sibling works share broad contract scope `["src"]`.
    for work in ["a", "b-private"] {
        update_contract(&admin, work, vec!["src"], vec![], None).await;
    }
    let writer = store.commands();

    // Start sessions for Predecessor on `a`, Successor on `a`, and Sibling on `b-private`.
    let p_a = prepare(&store, A, "a").await;
    let sender_sess = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_a,
                "r2-ho-open-sender",
                "session.start",
                json!({"conversation_id": "r2-ho-sender"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p_a_recv = prepare(&store, B, "a").await;
    let receiver_sess = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p_a_recv,
                "r2-ho-open-recv",
                "session.start",
                json!({"conversation_id": "r2-ho-recv"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p_b_peer = prepare(&store, PEER_TOKEN, "b-private").await;
    let peer_sess = writer
        .execute(
            TENANT,
            PROJECT,
            PEER_TOKEN,
            command(
                &p_b_peer,
                "r2-ho-open-peer",
                "session.start",
                json!({"conversation_id": "r2-ho-peer"}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Predecessor claims `a` narrowed to `src/a`, and Sibling claims `b-private` narrowed to `src/b`.
    let p = prepare(&store, A, "a").await;
    let claim_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-ho-claim-a",
                "task.claim_available",
                json!({
                    "session_id": sender_sess,
                    "expected_session_version": "1",
                    "expected_responsibility_version": p["data"]["responsibility"]["version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                    "ttl_seconds": 600,
                    "parallel_intent": {
                        "channel_id": "chan-a",
                        "declared_scope": ["src/a"],
                        "budget_note": "narrowed subtree a"
                    }
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let peer_claim = writer
        .execute(
            TENANT,
            PROJECT,
            PEER_TOKEN,
            claim_cmd(
                &store,
                PEER_TOKEN,
                "b-private",
                &peer_sess,
                "r2-ho-claim-peer",
                Some(json!({
                    "channel_id": "chan-b",
                    "declared_scope": ["src/b"],
                    "budget_note": "narrowed subtree b"
                })),
            )
            .await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    // Predecessor checkpoints and proposes handoff to `receiver`.
    let p = prepare(&store, A, "a").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-ho-cp",
                "session.checkpoint",
                json!({
                    "session_id": sender_sess,
                    "expected_session_version": "1",
                    "context_hash": p["data"]["context_hash"],
                    "next_action": "Continue work inside src/a",
                    "open_loops": ["Finish src/a tests"]
                }),
            ),
        )
        .await
        .unwrap();
    let now_ms: i64 = admin
        .query_one(
            "SELECT (extract(epoch FROM clock_timestamp())*1000)::bigint",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let p = prepare(&store, A, "a").await;
    let proposed = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-ho-propose",
                "handoff.propose",
                json!({
                    "session_id": sender_sess,
                    "expected_session_version": "2",
                    "handoff_id": "ho-narrow-subtree",
                    "kind": "execution",
                    "to_person_id": "receiver",
                    "proposed_successor": {"kind": "person", "person_id": "receiver"},
                    "proposer_fence": claim_a["fence"],
                    "now_ms": now_ms
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p = prepare(&store, B, "a").await;
    let inspected = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p,
                "r2-ho-inspect",
                "handoff.inspect",
                json!({
                    "session_id": receiver_sess,
                    "expected_session_version": "1",
                    "handoff_id": "ho-narrow-subtree",
                    "expected_handoff_version": proposed["version"],
                    "inspector_person_id": "receiver",
                    "now_ms": now_ms
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    // Accepting handoff succeeds even while Sibling holds `src/b`, and carries `["src/a"]`.
    let p = prepare(&store, B, "a").await;
    let accepted = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p,
                "r2-ho-accept",
                "handoff.accept",
                json!({
                    "session_id": receiver_sess,
                    "expected_session_version": "1",
                    "handoff_id": "ho-narrow-subtree",
                    "expected_handoff_version": inspected["version"],
                    "acceptor_person_id": "receiver",
                    "successor_execution": {"kind": "person", "person_id": "receiver"},
                    "expected_current_fence": claim_a["fence"],
                    "inspection_request_id": "r2-ho-inspect",
                    "now_ms": now_ms
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(accepted["status"], "accepted");
    assert_eq!(
        accepted["carried_parallel_intent"]["declared_scope"],
        json!(["src/a"])
    );

    // Successor attempting to widen claim scope to `src/b` or `src` after handoff -> ScopeExceeded!
    for (req_id, widen_path) in [("r2-ho-widen-b", "src/b"), ("r2-ho-widen-root", "src")] {
        let err = writer
            .execute(
                TENANT,
                PROJECT,
                B,
                claim_cmd(
                    &store,
                    B,
                    "a",
                    &receiver_sess,
                    req_id,
                    Some(json!({
                        "channel_id": "chan-recv",
                        "declared_scope": [widen_path],
                        "budget_note": "attempting illegal widening"
                    })),
                )
                .await,
            )
            .await;
        assert!(
            matches!(err, Err(PgError::ScopeExceeded)),
            "successor widening to {widen_path} must fail with ScopeExceeded, got {err:?}"
        );
    }

    // Successor claiming WITHOUT specifying `parallel_intent` automatically inherits `["src/a"]`!
    let recv_claim = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            claim_cmd(&store, B, "a", &receiver_sess, "r2-ho-claim-inherit", None).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(
        recv_claim["parallel_intent"]["declared_scope"],
        json!(["src/a"])
    );

    // Successor CANNOT prepare execution outside the inherited `src/a` subtree.
    let p_recv = prepare(&store, B, "a").await;
    let escape_err = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p_recv,
                "r2-ho-prep-escape",
                "execution.prepare",
                json!({
                    "session_id": receiver_sess,
                    "expected_session_version": "1",
                    "claim_id": recv_claim["claim_id"],
                    "expected_fence": recv_claim["fence"],
                    "expected_lease_version": recv_claim["lease_version"],
                    "expected_work_version": p_recv["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/b/steal.rs"]
                }),
            ),
        )
        .await;
    assert!(
        matches!(escape_err, Err(PgError::ScopeExceeded)),
        "successor escaping handed-off subtree must fail with ScopeExceeded, got {escape_err:?}"
    );

    // Successor CAN prepare & start within `src/a`, while Sibling runs concurrently on `src/b`.
    let p_recv = prepare(&store, B, "a").await;
    let prep_recv = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p_recv,
                "r2-ho-prep-ok",
                "execution.prepare",
                json!({
                    "session_id": receiver_sess,
                    "expected_session_version": "1",
                    "claim_id": recv_claim["claim_id"],
                    "expected_fence": recv_claim["fence"],
                    "expected_lease_version": recv_claim["lease_version"],
                    "expected_work_version": p_recv["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/a/handoff_work.rs"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p_recv = prepare(&store, B, "a").await;
    let start_recv = writer
        .execute(
            TENANT,
            PROJECT,
            B,
            command(
                &p_recv,
                "r2-ho-start-ok",
                "execution.start",
                json!({
                    "session_id": receiver_sess,
                    "expected_session_version": "1",
                    "claim_id": recv_claim["claim_id"],
                    "expected_fence": recv_claim["fence"],
                    "expected_lease_version": recv_claim["lease_version"],
                    "expected_work_version": p_recv["data"]["runtime"]["work_version"],
                    "execution_id": prep_recv["execution_id"],
                    "expected_execution_version": prep_recv["execution_version"],
                    "execution_mode": "caller_managed",
                    "expected_input_digest": "a".repeat(64)
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(start_recv["execution_authorized"], true);

    let p_peer = prepare(&store, PEER_TOKEN, "b-private").await;
    let prep_peer = writer
        .execute(
            TENANT,
            PROJECT,
            PEER_TOKEN,
            command(
                &p_peer,
                "r2-ho-peer-prep-ok",
                "execution.prepare",
                json!({
                    "session_id": peer_sess,
                    "expected_session_version": "1",
                    "claim_id": peer_claim["claim_id"],
                    "expected_fence": peer_claim["fence"],
                    "expected_lease_version": peer_claim["lease_version"],
                    "expected_work_version": p_peer["data"]["runtime"]["work_version"],
                    "input_digest": "b".repeat(64),
                    "declared_scope": ["src/b/peer_work.rs"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p_peer = prepare(&store, PEER_TOKEN, "b-private").await;
    let start_peer = writer
        .execute(
            TENANT,
            PROJECT,
            PEER_TOKEN,
            command(
                &p_peer,
                "r2-ho-peer-start-ok",
                "execution.start",
                json!({
                    "session_id": peer_sess,
                    "expected_session_version": "1",
                    "claim_id": peer_claim["claim_id"],
                    "expected_fence": peer_claim["fence"],
                    "expected_lease_version": peer_claim["lease_version"],
                    "expected_work_version": p_peer["data"]["runtime"]["work_version"],
                    "execution_id": prep_peer["execution_id"],
                    "expected_execution_version": prep_peer["execution_version"],
                    "execution_mode": "reference_write_v1",
                    "expected_input_digest": "b".repeat(64)
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(start_peer["execution_authorized"], true);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn r2_reporting_and_attestation_flag_observed_paths_outside_claimed_subtree() {
    let (_guard, admin, _, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='system' WHERE id='agent';
             UPDATE awr_team.workstream_grants
                SET can_write=true, can_manage=true, can_attest_execution=true,
                    can_reconcile_execution=true, grant_version=grant_version+1
              WHERE client_id='cli-a';",
        )
        .await
        .unwrap();
    update_contract(&admin, "a", vec!["src"], vec![], None).await;
    let writer = store.commands();

    let claim_a = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            claim_cmd(
                &store,
                A,
                "a",
                "session-a",
                "r2-obs-claim-a",
                Some(json!({
                    "channel_id": "chan-a",
                    "declared_scope": ["src/a"],
                    "budget_note": "narrowed subtree a"
                })),
            )
            .await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    // 1. Trusted `execution.attest` observing a path outside claimed subtree `src/a`
    // (even though `src/b/leak.rs` is inside contract `src`) flags `scope_violation`,
    // refuses settlement, and blocks `execution.reconcile(succeeded)` with ScopeExceeded!
    let p = prepare(&store, A, "a").await;
    let prep1 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-prep-1",
                "execution.prepare",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/a"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p = prepare(&store, A, "a").await;
    let start1 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-start-1",
                "execution.start",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "execution_id": prep1["execution_id"],
                    "expected_execution_version": prep1["execution_version"],
                    "execution_mode": "reference_write_v1",
                    "expected_input_digest": "a".repeat(64)
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    let p = prepare(&store, A, "a").await;
    let attested = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-attest-leak",
                "execution.attest",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": start1["execution_id"],
                    "expected_execution_version": start1["execution_version"],
                    "facts": {
                        "outcome": "succeeded",
                        "input_digest": "a".repeat(64),
                        "output_digest": "b".repeat(64),
                        "environment_digest": "c".repeat(64),
                        "observed_paths": ["src/b/leak.rs"],
                        "executor_stopped": true,
                        "note": "Observed write leaked into sibling subtree"
                    }
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(attested["scope_violation"], true);
    assert_eq!(attested["effects_settled"], false);
    assert_eq!(attested["state"], "unknown");
    assert_eq!(attested["recovery_blocked"], true);
    assert_eq!(attested["resources_released"], 0);

    // Reconcile cannot certify an out-of-subtree write as `succeeded`.
    let p = prepare(&store, A, "a").await;
    let reconcile_ok_err = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-reconcile-succ-denied",
                "execution.reconcile",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": start1["execution_id"],
                    "expected_execution_version": attested["execution_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "reviewed_receipt_id": attested["receipt_id"],
                    "clear_recovery_block": true,
                    "facts": {
                        "outcome": "succeeded",
                        "input_digest": "a".repeat(64),
                        "output_digest": "b".repeat(64),
                        "environment_digest": "c".repeat(64),
                        "observed_paths": ["src/b/leak.rs"],
                        "executor_stopped": true,
                        "note": "Must not certify out-of-subtree write as succeeded"
                    }
                }),
            ),
        )
        .await;
    assert!(
        matches!(reconcile_ok_err, Err(PgError::ScopeExceeded)),
        "reconcile(succeeded) on out-of-subtree observed path must fail with ScopeExceeded, got {reconcile_ok_err:?}"
    );

    // Settle failed attempt cleanly so we can test `execution.report` with a fresh execution.
    let p = prepare(&store, A, "a").await;
    writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-reconcile-fail",
                "execution.reconcile",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": start1["execution_id"],
                    "expected_execution_version": attested["execution_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "reviewed_receipt_id": attested["receipt_id"],
                    "clear_recovery_block": true,
                    "facts": {
                        "outcome": "failed",
                        "input_digest": "a".repeat(64),
                        "environment_digest": "c".repeat(64),
                        "observed_paths": ["src/b/leak.rs"],
                        "executor_stopped": true,
                        "note": "Reconciled out-of-subtree write as failed"
                    }
                }),
            ),
        )
        .await
        .unwrap();

    // 2. Caller `execution.report` with a prefix-trick path outside `src/a` flags `scope_violation`,
    // refuses settlement, and even if `declared_scope_json` were broadened out-of-band, the claim's
    // narrowed `parallel_intent.declared_scope` STILL catches the escape!
    let p = prepare(&store, A, "a").await;
    let prep2 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-prep-2",
                "execution.prepare",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "input_digest": "a".repeat(64),
                    "declared_scope": ["src/a"]
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p = prepare(&store, A, "a").await;
    let start2 = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-start-2",
                "execution.start",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "claim_id": claim_a["claim_id"],
                    "expected_fence": claim_a["fence"],
                    "expected_lease_version": claim_a["lease_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "execution_id": prep2["execution_id"],
                    "expected_execution_version": prep2["execution_version"],
                    "execution_mode": "caller_managed"
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();

    // Simulate a legacy/widened `declared_scope_json` on the row to verify defense-in-depth
    // against the live claim's narrowed `parallel_intent.declared_scope` (`["src/a"]`).
    admin
        .execute(
            "UPDATE awr_team.executions SET declared_scope_json='[\"src\"]'::jsonb
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &start2["execution_id"].as_str().unwrap()],
        )
        .await
        .unwrap();

    let p = prepare(&store, A, "a").await;
    let reported = writer
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "r2-obs-report-prefix-trick",
                "execution.report",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "execution_id": start2["execution_id"],
                    "expected_execution_version": start2["execution_version"],
                    "outcome": "succeeded",
                    "output_digest": "d".repeat(64),
                    "observed_paths": ["src/a_other/sneak.rs"],
                    "note": "Prefix trick path escaping claimed subtree"
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    assert_eq!(reported["scope_violation"], true);
    assert_eq!(reported["effects_settled"], false);
    assert_eq!(reported["state"], "unknown");
    assert_eq!(reported["recovery_blocked"], true);
    assert_eq!(reported["resources_released"], 0);
}
