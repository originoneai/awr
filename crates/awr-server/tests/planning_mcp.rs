#![cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;
use awr_server::service::{ProjectBinding, ServiceConfig};
use awr_team::{
    DraftChange, DraftDefinitionState, DraftOpKind, OrdinaryPlanningSelfApprovePolicy, TaskDraft,
};
use awr_team_pg::WorkstreamReadStore;
use fixture::*;
use rmcp::{
    RoleClient, ServiceExt,
    model::CallToolRequestParams,
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use std::time::Duration;

type Client = RunningService<RoleClient, ()>;

struct Server {
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn start(store: WorkstreamReadStore) -> Server {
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
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Server {
        url: format!("http://{address}/v1/projects"),
        task,
    }
}
fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}
async fn connect(server: &Server, token: &str) -> Client {
    connect_with_http(server, token, http()).await
}
async fn connect_with_http(server: &Server, token: &str, client: reqwest::Client) -> Client {
    let transport = StreamableHttpClientTransport::with_client(
        client,
        StreamableHttpClientTransportConfig::with_uri(format!("{}/one/mcp", server.url))
            .auth_header(token),
    );
    ().serve(transport).await.unwrap()
}
async fn call(client: &Client, name: &str, args: Value, error: bool) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(
        result.is_error.unwrap_or(false),
        error,
        "{name} request {:?}: {result:?}",
        args.get("request_id")
    );
    result.structured_content.unwrap()
}

fn draft(id: &str) -> TaskDraft {
    TaskDraft {
        work_id: id.into(),
        external_key: id.into(),
        title: format!("Task {id}"),
        goals: vec!["delivery".into()],
        scope_paths: vec!["specs/api.md".into()],
        acceptance: vec!["ok".into()],
        required_dependencies: vec![],
        completion_policy: "independent_review".into(),
        dependency_acceptance: None,
        hard_rules: None,
        verification_requirements: None,
        execution_settlement: None,
        examples: None,
        definition_state: DraftDefinitionState::Draft,
        workstream: None,
        split_from: None,
        split_children: vec![],
    }
}

#[tokio::test]
async fn planning_rejection_has_http_mcp_parity_and_retains_the_original_decision() {
    let (_guard, admin, _db, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET role='maintainer',
        membership_version=membership_version+1 WHERE actor_id='agent';
        UPDATE awr_team.workstream_grants SET can_write=true,grant_version=grant_version+1
        WHERE client_id='cli-a'",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let capabilities = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    assert!(
        capabilities["planning_mcp"]["tools"]
            .as_array()
            .unwrap()
            .contains(&json!("awr_team_planning_reject"))
    );
    let mut task = draft("rejection-parity-work");
    task.workstream = Some("00000000000000000000000001".into());
    let created=call(&client,"awr_team_planning_draft",json!({
        "protocol_version":1,"request_id":"rejection-parity-draft","mode":"create",
        "changes":[{"op":"create_task","after":task}],"allowed_spec_roots":["specs"],
        "project_goal_keys":["delivery"],"self_approve_policy":OrdinaryPlanningSelfApprovePolicy::ordinary_default()
    }),false).await;
    let input = json!({"protocol_version":1,"request_id":"rejection-parity-decision",
        "candidate_id":created["result"]["candidate_id"],
        "candidate_digest":created["result"]["candidate_digest"],
        "reason":"Describe the user-visible outcome before proposing this work"});
    let mut stale = input.clone();
    stale["request_id"] = json!("rejection-parity-stale");
    stale["candidate_digest"] = json!("0".repeat(64));
    let response = http()
        .post(format!("{}/one/planning/reject", server.url))
        .bearer_auth(A)
        .json(&stale)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let refused = response.json::<Value>().await.unwrap();
    assert_eq!(refused["result"]["outcome"], "known_rejection");
    assert_eq!(refused["result"]["code"], "PlanningCandidateChanged");
    assert_eq!(refused["result"]["decision_written"], false);
    let replay = call(&client, "awr_team_planning_reject", stale.clone(), false).await;
    assert_eq!(replay["result"], refused["result"]);
    let outcome = call(
        &client,
        "awr_team_planning_outcome",
        json!({
            "protocol_version":1,"request_id":stale["request_id"]
        }),
        false,
    )
    .await;
    assert_eq!(outcome["already_recorded"], true);
    assert_eq!(outcome["result"]["result"], refused["result"]);
    let response = http()
        .post(format!("{}/one/planning/reject", server.url))
        .bearer_auth(A)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let first = response.json::<Value>().await.unwrap();
    assert_eq!(first["result"]["state"], "rejected");
    let second = call(&client, "awr_team_planning_reject", input.clone(), false).await;
    assert_eq!(second["already_recorded"], true);
    assert_eq!(second["result"], first["result"]);
    let outcome = call(
        &client,
        "awr_team_planning_outcome",
        json!({"protocol_version":1,
        "request_id":"rejection-parity-decision"}),
        false,
    )
    .await;
    assert_eq!(outcome["result"]["result"], first["result"]);
    let preview = call(
        &client,
        "awr_team_planning_preview",
        json!({"protocol_version":1,
        "candidate_id":input["candidate_id"]}),
        false,
    )
    .await;
    assert_eq!(preview["state"], "rejected");
    let mut changed = input.clone();
    changed["reason"] = json!("A changed decision");
    let mcp = call(&client, "awr_team_planning_reject", changed.clone(), true).await;
    let response = http()
        .post(format!("{}/one/planning/reject", server.url))
        .bearer_auth(A)
        .json(&changed)
        .send()
        .await
        .unwrap();
    assert_eq!(response.json::<Value>().await.unwrap(), mcp);
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET role='developer',
        membership_version=membership_version+1 WHERE actor_id='agent'",
        )
        .await
        .unwrap();
    let denied = call(&client, "awr_team_planning_reject", input.clone(), true).await;
    assert_eq!(denied["code"], "Forbidden");
    client.cancel().await.unwrap();
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "The guard serializes the shared PostgreSQL fixture for this entire async test."
)]
async fn missing_activation_confirmation_refuses_before_publication_on_http_and_mcp() {
    let (_guard, admin, _db, store) = setup().await;
    admin.batch_execute(
        "UPDATE awr_team.project_memberships SET role='maintainer', membership_version=membership_version+1 WHERE actor_id='agent';
         UPDATE awr_team.workstream_grants SET can_write=true, grant_version=grant_version+1 WHERE client_id='cli-a';"
    ).await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let created = call(
        &client,
        "awr_team_planning_draft",
        json!({
            "protocol_version":1, "request_id":"confirmation-draft", "mode":"create",
            "changes":[{"op":"create_task", "after":draft("SHARED-1")}],
            "allowed_spec_roots":["specs"], "project_goal_keys":["delivery"],
            "self_approve_policy":OrdinaryPlanningSelfApprovePolicy::ordinary_default()
        }),
        false,
    )
    .await;
    let selection = &created["result"];
    call(&client, "awr_team_planning_approve", json!({
        "protocol_version":1, "request_id":"confirmation-approve",
        "candidate_id":selection["candidate_id"], "candidate_digest":selection["candidate_digest"]
    }), false).await;
    let mut input = json!({
        "protocol_version":1, "request_id":"confirmation-publish",
        "candidate_id":selection["candidate_id"], "candidate_digest":selection["candidate_digest"],
        "activate":true
    });
    // A client may copy fields from a previous tool result. Neither the
    // unexpected key nor its value is safe to include in a response.
    let mut extra = input.clone();
    extra["private-key-sentinel"] = json!("private-value-sentinel");
    let rejected = call(&client, "awr_team_planning_publish", extra.clone(), true).await;
    assert_eq!(rejected["code"], "InvalidInput");
    assert_eq!(rejected["invalid_field"], "/");
    assert_eq!(rejected["constraint"], "unexpected_field");
    assert!(
        rejected["expected_fields"]
            .as_array()
            .unwrap()
            .contains(&json!("impact_proven"))
    );
    assert!(!rejected.to_string().contains("sentinel"));
    assert_eq!(rejected["request_reserved"], false);
    assert_eq!(rejected["publication_performed"], false);
    assert_eq!(rejected["activation_performed"], false);
    assert!(
        rejected["next_step"]
            .as_str()
            .unwrap()
            .contains("planning.outcome")
    );
    let mut mistyped = input.clone();
    mistyped["impact_proven"] = json!("private-value-sentinel");
    let typed = call(&client, "awr_team_planning_publish", mistyped, true).await;
    assert_eq!(typed["invalid_field"], "/impact_proven");
    assert_eq!(typed["constraint"], "type");
    assert!(!typed.to_string().contains("sentinel"));

    let denied = call(&client, "awr_team_planning_publish", input.clone(), true).await;
    assert_eq!(denied["code"], "InvalidInput");
    assert_eq!(denied["invalid_field"], "/impact_proven");
    assert_eq!(denied["request_reserved"], false);
    assert_eq!(denied["publication_performed"], false);
    assert_eq!(denied["activation_performed"], false);
    let response = http()
        .post(format!("{}/one/planning/publish", server.url))
        .bearer_auth(A)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await.unwrap(), denied);

    let candidate = selection["candidate_id"].as_str().unwrap();
    let counts = admin.query_one(
        "SELECT
          (SELECT count(*) FROM awr_team.planning_command_receipts WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3),
          (SELECT count(*) FROM awr_team.planning_publish_receipts WHERE tenant_id=$1 AND project_id=$2 AND candidate_id=$4)",
        &[&TENANT, &PROJECT, &"confirmation-publish", &candidate]
    ).await.unwrap();
    assert_eq!(
        counts.get::<_, i64>(0),
        0,
        "invalid input must not consume its retry ID"
    );
    assert_eq!(
        counts.get::<_, i64>(1),
        0,
        "invalid activation must not publish first"
    );

    // The unused retry ID may be corrected. Publish-only omission keeps its
    // existing behavior; exact replay still returns the one durable receipt.
    input.as_object_mut().unwrap().remove("activate");
    let published = call(&client, "awr_team_planning_publish", input.clone(), false).await;
    assert!(published["result"]["publish"]["receipt_id"].is_string());
    // A refusal here only describes the malformed call, never the older ID.
    assert_eq!(
        call(&client, "awr_team_planning_publish", extra, true).await,
        rejected
    );
    let replay = call(&client, "awr_team_planning_publish", input, false).await;
    assert_eq!(replay["already_recorded"], true);
    assert_eq!(replay["request_hash"], published["request_hash"]);
    assert_eq!(replay["result"], published["result"]);
}

#[tokio::test]
async fn planning_scope_rejection_explains_bounds_and_allows_corrected_retry() {
    let (_g, admin, _db, store) = setup().await;
    admin.batch_execute(
        "UPDATE awr_team.project_memberships SET role='maintainer', membership_version=membership_version+1 WHERE actor_id='agent';
         UPDATE awr_team.workstream_grants SET can_write=true, grant_version=grant_version+1 WHERE client_id='cli-a';"
    ).await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let mut task = draft("QUEUE-CHANGE");
    task.scope_paths = vec!["src/queue.js".into(), "test/queue.test.js".into()];
    let mut input = json!({
        "protocol_version":1,"request_id":"scope-correction","mode":"create",
        "changes":[{"op":"create_task","after":task}],
        "allowed_spec_roots":["docs/requirements.md"],"project_goal_keys":["delivery"]
    });
    let denied = call(&client, "awr_team_planning_draft", input.clone(), true).await;
    assert_eq!(denied["code"], "InvalidInput");
    assert_eq!(denied["invalid_field"], "/changes");
    assert_eq!(denied["constraint"], "project_relative_scope_bounds");
    assert_eq!(denied["request_reserved"], false);
    let guidance = denied["next_step"].as_str().unwrap();
    assert!(guidance.contains("scope_paths") && guidance.contains("allowed_spec_roots"));
    assert!(!denied.to_string().contains("src/queue.js"));
    let response = http()
        .post(format!("{}/one/planning/draft", server.url))
        .bearer_auth(A)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await.unwrap(), denied);
    let count: i64 = admin.query_one("SELECT count(*) FROM awr_team.planning_command_receipts WHERE request_id='scope-correction'", &[]).await.unwrap().get(0);
    assert_eq!(count, 0, "invalid scope must not reserve a command");
    let count: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.planning_candidates", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0, "invalid scope must not create a candidate");

    input["allowed_spec_roots"] = json!(["src", "test"]);
    for path in ["", "../src/queue.js", "/outside/queue.js", "src//queue.js"] {
        input["changes"][0]["after"]["scope_paths"] = json!([path]);
        let denied = call(&client, "awr_team_planning_draft", input.clone(), true).await;
        assert_eq!(denied["constraint"], "project_relative_scope_bounds");
        assert_eq!(denied["request_reserved"], false);
    }
    input["changes"][0]["after"]["scope_paths"] = json!(["src/queue.js", "test/queue.test.js"]);
    let created = call(&client, "awr_team_planning_draft", input.clone(), false).await;
    assert!(created["result"]["candidate_id"].is_string());
    assert_eq!(
        call(&client, "awr_team_planning_draft", input, false).await["already_recorded"],
        true
    );
    client.cancel().await.unwrap();
}

async fn draft_input_refusal(client: &Client, server: &Server, input: &Value) -> Value {
    let denied = call(client, "awr_team_planning_draft", input.clone(), true).await;
    assert_eq!(denied["code"], "InvalidInput");
    assert_eq!(denied["request_reserved"], false);
    let response = http()
        .post(format!("{}/one/planning/draft", server.url))
        .bearer_auth(A)
        .json(input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(response.json::<Value>().await.unwrap() == denied);
    denied
}

fn import_plan(request_id: &str) -> Value {
    use awr_team::{ExecutionSettlementMode, ExecutionSettlementPolicy as Policy};

    let mut source = draft("IMPORT-SOURCE");
    source.workstream = Some("alpha".into());
    source.completion_policy = Policy::SIMULATED_MEMBER_COMPLETION_POLICY.into();
    source.execution_settlement = Some(Policy {
        mode: ExecutionSettlementMode::IndependentWorkspaceV2,
        workspace_id: "import-source".into(),
    });
    source.verification_requirements = Some(vec!["Check the import counts".into()]);
    let mut report = draft("IMPORT-REPORT");
    report.workstream = source.workstream.clone();
    report.completion_policy = source.completion_policy.clone();
    report.execution_settlement = Some(Policy {
        mode: ExecutionSettlementMode::IndependentWorkspaceV1,
        workspace_id: "report-run".into(),
    });
    report.required_dependencies = vec![source.work_id.clone()];
    report.dependency_acceptance = Some(std::collections::BTreeMap::from([(
        source.work_id.clone(),
        awr_team::DependencyAcceptanceMode::SimulatedMemberIndependent,
    )]));
    json!({
        "protocol_version":1,"request_id":request_id,"mode":"create",
        "changes":[{"op":"create_task","after":source},{"op":"create_task","after":report}]
    })
}

async fn assert_no_draft_or_reservation(admin: &tokio_postgres::Client, request_id: &str) {
    let counts = admin
        .query_one(
            "SELECT (SELECT count(*) FROM awr_team.planning_command_receipts WHERE request_id=$1),
                (SELECT count(*) FROM awr_team.planning_candidates)",
            &[&request_id],
        )
        .await
        .unwrap();
    assert_eq!(counts.get::<_, i64>(0), 0);
    assert_eq!(counts.get::<_, i64>(1), 0);
}

fn assert_import_report_preview(preview: &Value, input: &Value) {
    let diffs = preview["diff"]["field_diffs"].as_array().unwrap();
    for field in [
        "goals",
        "completion_policy",
        "required_dependencies",
        "dependency_acceptance",
        "verification_requirements",
    ] {
        assert!(
            diffs.iter().any(|diff| diff["work_key"] == "IMPORT-REPORT"
                && diff["field"] == field
                && diff["after"] == input["changes"][1]["after"][field]),
            "{field}"
        );
    }
}

#[tokio::test]
async fn planning_policy_retry_keeps_simulated_task_review_and_dependencies_on_http_and_mcp() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET role='maintainer',
             membership_version=membership_version+1 WHERE actor_id='agent'",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let mut input = import_plan("policy-retry");
    input["changes"][1]["after"]["verification_requirements"] = json!(["Compare report totals"]);
    input["self_approve_policy"] = json!({
        "allow_self_approve_ordinary":false,
        "delivery_completion_policy":input["changes"][1]["after"]["completion_policy"]
    });
    let denied = draft_input_refusal(&client, &server, &input).await;
    assert_eq!(denied["constraint"], "task_policy_outside_plan");
    assert_eq!(
        denied["invalid_field"],
        "/self_approve_policy/delivery_completion_policy"
    );
    assert!(
        denied["next_step"]
            .as_str()
            .unwrap()
            .contains("independent_review")
    );
    assert_no_draft_or_reservation(&admin, "policy-retry").await;

    input["self_approve_policy"]["delivery_completion_policy"] = json!("independent_review");
    let created = call(&client, "awr_team_planning_draft", input.clone(), false).await;
    let replay = http()
        .post(format!("{}/one/planning/draft", server.url))
        .bearer_auth(A)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), reqwest::StatusCode::OK);
    let replay = replay.json::<Value>().await.unwrap();
    assert_eq!(replay["already_recorded"], true);
    assert_eq!(replay["result"], created["result"]);
    let preview = call(
        &client,
        "awr_team_planning_preview",
        json!({"protocol_version":1,"candidate_id":created["result"]["candidate_id"]}),
        false,
    )
    .await;
    assert_eq!(
        preview["diff"]["candidate_digest"],
        created["result"]["candidate_digest"]
    );
    assert_eq!(preview["self_approve_policy"], input["self_approve_policy"]);
    assert_import_report_preview(&preview, &input);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn planning_workspace_verification_retry_preserves_dependencies_on_http_and_mcp() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    admin.batch_execute("UPDATE awr_team.project_memberships SET role='maintainer',membership_version=membership_version+1 WHERE actor_id='agent'").await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let mut input = import_plan("check-retry");
    for checks in [None, Some(json!([])), Some(json!(["private check", "  "]))] {
        let mut invalid = input.clone();
        if let Some(checks) = checks {
            invalid["changes"][1]["after"]["verification_requirements"] = checks;
        }
        let denied = draft_input_refusal(&client, &server, &invalid).await;
        assert_eq!(
            denied["invalid_field"],
            "/changes/1/after/verification_requirements"
        );
        assert_eq!(denied["constraint"], "nonempty_workspace_verification");
        let guidance = denied["next_step"].as_str().unwrap();
        assert!(
            guidance.contains("required_dependencies")
                && guidance.contains("dependency_acceptance")
        );
        for private in [
            "IMPORT-SOURCE",
            "IMPORT-REPORT",
            "report-run",
            "private check",
        ] {
            assert!(!denied.to_string().contains(private));
        }
    }
    input["changes"][1]["after"]["verification_requirements"] = json!(["Compare report totals"]);
    input["changes"][1]["after"]["goals"] = json!(["internal-reconciliation"]);
    let denied = draft_input_refusal(&client, &server, &input).await;
    assert_eq!(denied["invalid_field"], "/changes");
    assert_eq!(denied["constraint"], "declared_project_goal");
    assert!(
        denied["related_fields"]
            .as_array()
            .unwrap()
            .contains(&json!("/project_goal_keys"))
    );
    assert!(!denied.to_string().contains("internal-reconciliation"));
    assert_no_draft_or_reservation(&admin, "check-retry").await;

    input["project_goal_keys"] = json!(["delivery", "internal-reconciliation"]);
    let created = call(&client, "awr_team_planning_draft", input.clone(), false).await;
    let replay = call(&client, "awr_team_planning_draft", input.clone(), false).await;
    assert_eq!(replay["already_recorded"], true);
    assert_eq!(replay["result"], created["result"]);
    let selector = json!({"protocol_version":1,"candidate_id":created["result"]["candidate_id"]});
    let preview = call(
        &client,
        "awr_team_planning_preview",
        selector.clone(),
        false,
    )
    .await;
    assert_import_report_preview(&preview, &input);
    let other = connect(&server, B).await;
    let denied = call(&other, "awr_team_planning_preview", selector, true).await;
    assert_eq!(denied["code"], "Forbidden");
    assert!(!denied.to_string().contains("IMPORT-REPORT"));
    other.cancel().await.unwrap();
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn reserved_draft_with_unknown_goal_cannot_be_corrected_in_place() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    admin.batch_execute("UPDATE awr_team.project_memberships SET role='maintainer',membership_version=membership_version+1 WHERE actor_id='agent'").await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let mut task = draft("IMPORT");
    task.goals = vec!["private-goal".into()];
    let mut input = json!({
        "protocol_version":1,"request_id":"old-plan","mode":"create",
        "changes":[{"op":"create_task","after":task}]
    });
    // Earlier versions could reserve the receipt before checking task goals.
    let body: awr_team_pg::PlanningDraftRequest = serde_json::from_value(input.clone()).unwrap();
    let hash = awr_team::request_hash(&json!({
        "protocol":"awr-team-planning-command-v1","op":"planning.edit_draft","body":body
    }))
    .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.planning_command_receipts
           (tenant_id,project_id,request_id,op,request_hash,actor_id,client_id,status,result_json)
         VALUES ($1,$2,'old-plan','planning.edit_draft',$3,'agent','cli-a','reserved',$4)",
            &[
                &TENANT,
                &PROJECT,
                &hash,
                &json!({"domain_id":"import-plan"}),
            ],
        )
        .await
        .unwrap();
    let denied = call(&client, "awr_team_planning_draft", input.clone(), true).await;
    assert_eq!(denied["constraint"], "declared_project_goal");
    assert_ne!(denied["request_reserved"], false);
    assert!(
        denied["next_step"]
            .as_str()
            .unwrap()
            .contains("planning.outcome")
    );
    assert!(!denied.to_string().contains("private-goal"));
    input["project_goal_keys"] = json!(["private-goal"]);
    let conflict = call(&client, "awr_team_planning_draft", input, true).await;
    assert_eq!(conflict["code"], "IdempotencyConflict");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn planning_draft_edit_without_a_candidate_explains_how_to_start_a_draft() {
    let (_g, admin, _db, store) = setup().await;
    admin.batch_execute(
        "UPDATE awr_team.project_memberships SET role='maintainer', membership_version=membership_version+1 WHERE actor_id='agent';
         UPDATE awr_team.workstream_grants SET can_write=true, grant_version=grant_version+1 WHERE client_id='cli-a';"
    ).await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    // A supervisor changing existing work picked mode edit; mode is the candidate mode, so the
    // request has no candidate to edit. The refusal says what to do instead.
    let input = json!({
        "protocol_version":1,"request_id":"edit-without-candidate","mode":"edit",
        "changes":[{"op":"edit_fields","before":draft("QUEUE-CHANGE"),"after":draft("QUEUE-CHANGE")}],
        "allowed_spec_roots":["specs"],"project_goal_keys":["delivery"]
    });
    let denied = call(&client, "awr_team_planning_draft", input.clone(), true).await;
    assert_eq!(denied["code"], "InvalidInput");
    assert_eq!(denied["invalid_field"], "/candidate_id");
    assert_eq!(denied["constraint"], "required_when_editing_a_draft");
    assert_eq!(denied["request_reserved"], false);
    let guidance = denied["next_step"].as_str().unwrap();
    assert!(guidance.contains("mode create") && guidance.contains("before"));
    assert!(guidance.contains("candidate_id"));
    let response = http()
        .post(format!("{}/one/planning/draft", server.url))
        .bearer_auth(A)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await.unwrap(), denied);
    let mut blank = input.clone();
    blank["candidate_id"] = json!("   ");
    let blank = call(&client, "awr_team_planning_draft", blank, true).await;
    assert_eq!(blank["constraint"], "required_when_editing_a_draft");
    let mut null = input.clone();
    null["candidate_id"] = Value::Null;
    let null = call(&client, "awr_team_planning_draft", null, true).await;
    assert_eq!(null["constraint"], "required_when_editing_a_draft");
    let mut wrong = input.clone();
    wrong["mode"] = json!("update");
    let wrong = call(&client, "awr_team_planning_draft", wrong, true).await;
    assert_eq!(wrong["invalid_field"], "/mode");
    assert_eq!(wrong["constraint"], "create_or_edit");
    assert_eq!(wrong["request_reserved"], false);
    assert!(
        wrong["next_step"]
            .as_str()
            .unwrap()
            .contains("changes[].op")
    );
    assert!(
        !wrong.to_string().contains("update"),
        "the refused mode is not echoed"
    );
    let count: i64 = admin.query_one("SELECT count(*) FROM awr_team.planning_command_receipts WHERE request_id='edit-without-candidate'", &[]).await.unwrap().get(0);
    assert_eq!(
        count, 0,
        "an edit without a candidate must not reserve a command"
    );
    let count: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.planning_candidates", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0, "an edit without a candidate must not create one");

    // The unused request id starts the draft with mode create.
    let mut started = input;
    started["mode"] = json!("create");
    started["changes"] = json!([{"op":"create_task","after":draft("QUEUE-CHANGE")}]);
    let created = call(&client, "awr_team_planning_draft", started, false).await;
    assert!(created["result"]["candidate_id"].is_string());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn planning_draft_create_reusing_a_candidate_id_refuses_a_different_request() {
    let (_g, admin, _db, store) = setup().await;
    admin.batch_execute(
        "UPDATE awr_team.project_memberships SET role='maintainer', membership_version=membership_version+1 WHERE actor_id='agent';
         UPDATE awr_team.workstream_grants SET can_write=true, grant_version=grant_version+1 WHERE client_id='cli-a';"
    ).await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let create = |request_id: &str, work: &str| {
        json!({
            "protocol_version":1,"request_id":request_id,"mode":"create","candidate_id":"cand-mcp",
            "changes":[{"op":"create_task","after":draft(work)}],
            "allowed_spec_roots":["specs"],"project_goal_keys":["delivery"]
        })
    };
    let created = call(
        &client,
        "awr_team_planning_draft",
        create("reuse-1", "REUSE-A"),
        false,
    )
    .await;
    assert_eq!(created["result"]["candidate_id"], "cand-mcp");
    let digest = created["result"]["candidate_digest"].clone();

    // The same creation under a new request id is an idempotent retry.
    let retried = call(
        &client,
        "awr_team_planning_draft",
        create("reuse-2", "REUSE-A"),
        false,
    )
    .await;
    assert_eq!(
        retried["result"],
        json!({"candidate_id":"cand-mcp","draft_revision":1,"candidate_digest":digest,"state":"drafting","resumed":true,
            "self_approve_policy": OrdinaryPlanningSelfApprovePolicy::ordinary_default()})
    );

    // Different changes under the same candidate id are refused, not reported as applied.
    let denied = call(
        &client,
        "awr_team_planning_draft",
        create("reuse-3", "REUSE-B"),
        true,
    )
    .await;
    assert_eq!(denied["code"], "InvalidInput");
    assert_eq!(denied["reason"], "candidate_exists_with_different_request");
    assert_eq!(denied["invalid_field"], "/candidate_id");
    assert_eq!(denied["differs_in"], json!(["changes"]));
    assert_eq!(denied["candidate_id"], "cand-mcp");
    assert_eq!(denied["draft_revision"], 1);
    assert_eq!(denied["candidate_digest"], digest);
    assert_eq!(denied["state"], "drafting");
    assert_eq!(denied["candidate_changed"], false);
    assert_eq!(denied["request_reserved"], false);
    let next = denied["next_step"].as_str().unwrap();
    assert!(
        next.contains("mode edit with candidate_id cand-mcp"),
        "{next}"
    );
    assert!(
        next.contains("new candidate_id or leave candidate_id out"),
        "{next}"
    );
    let response = http()
        .post(format!("{}/one/planning/draft", server.url))
        .bearer_auth(A)
        .json(&create("reuse-4", "REUSE-B"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await.unwrap(), denied);
    let count: i64 = admin.query_one("SELECT count(*) FROM awr_team.planning_command_receipts WHERE request_id IN ('reuse-3','reuse-4')", &[]).await.unwrap().get(0);
    assert_eq!(count, 0, "a refused create must not reserve its request id");
    let stored: Value = admin
        .query_one(
            "SELECT changes_json FROM awr_team.planning_candidates WHERE id='cand-mcp'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored[0]["after"]["work_id"], "REUSE-A");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn planning_input_correction_and_reserved_outcome_have_transport_parity() {
    let (_g, admin, _db, store) = setup().await;
    admin.batch_execute(
        "UPDATE awr_team.project_memberships SET role='maintainer', membership_version=membership_version+1 WHERE actor_id='agent';
         UPDATE awr_team.workstream_grants SET can_write=true, grant_version=grant_version+1 WHERE client_id='cli-a';"
    ).await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let tools = client.list_tools(Default::default()).await.unwrap();
    for name in [
        "awr_team_planning_suggest",
        "awr_team_planning_draft",
        "awr_team_planning_approve",
    ] {
        let tool = tools.tools.iter().find(|tool| tool.name == name).unwrap();
        assert!(
            tool.input_schema["properties"]["author_person_id"]["description"]
                .as_str()
                .unwrap()
                .contains("normally omit")
        );
    }
    let mut input = json!({
        "protocol_version":1,"request_id":"correctable-input","mode":"create",
        "changes":[{"op":"create_task","after":draft("FILTER-PLAN")}],
        "allowed_spec_roots":["specs"],"project_goal_keys":["delivery"],
        "author_person_id":"member-assertion-must-not-be-echoed"
    });
    let denied = call(&client, "awr_team_planning_draft", input.clone(), true).await;
    assert_eq!(denied["code"], "Forbidden");
    assert_eq!(denied["invalid_field"], "/author_person_id");
    assert_eq!(denied["request_reserved"], false);
    assert!(
        !denied
            .to_string()
            .contains("member-assertion-must-not-be-echoed")
    );
    let response = http()
        .post(format!("{}/one/planning/draft", server.url))
        .bearer_auth(A)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(response.json::<Value>().await.unwrap(), denied);
    let count: i64 = admin.query_one("SELECT count(*) FROM awr_team.planning_command_receipts WHERE request_id='correctable-input'", &[]).await.unwrap().get(0);
    assert_eq!(count, 0);
    input.as_object_mut().unwrap().remove("author_person_id");
    let created = call(&client, "awr_team_planning_draft", input.clone(), false).await;
    let hash: String = admin.query_one("SELECT request_hash FROM awr_team.planning_command_receipts WHERE request_id='correctable-input'", &[]).await.unwrap().get(0);
    admin.execute(
        "UPDATE awr_team.planning_command_receipts SET status='reserved',result_json=$1 WHERE request_id='correctable-input'",
        &[&json!({"domain_id":created["result"]["candidate_id"],"private_payload":"not-for-the-outcome"})],
    ).await.unwrap();
    let args = json!({"protocol_version":1,"request_id":"correctable-input"});
    let pending = call(&client, "awr_team_planning_outcome", args.clone(), false).await;
    assert_eq!(pending["status"], "reserved");
    assert_eq!(pending["request_hash"], hash);
    assert_eq!(pending["already_recorded"], false);
    assert!(pending["result"].is_null());
    assert!(pending.get("domain_id").is_none());
    assert!(!pending.to_string().contains("not-for-the-outcome"));
    let via_http = http()
        .post(format!("{}/one/planning/outcome", server.url))
        .bearer_auth(A)
        .json(&args)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(via_http, pending);
    let generic = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"planning.outcome","request_id":"correctable-input"}),
        false,
    )
    .await;
    assert_eq!(generic["data"], pending);
    let mut changed = input.clone();
    changed["changes"][0]["after"]["title"] = json!("Different intent");
    let conflict = call(&client, "awr_team_planning_draft", changed, true).await;
    assert_eq!(conflict["code"], "IdempotencyConflict");
    let resumed = call(&client, "awr_team_planning_draft", input.clone(), false).await;
    assert_eq!(
        resumed["result"]["candidate_id"],
        created["result"]["candidate_id"]
    );
    let replay = call(&client, "awr_team_planning_draft", input, false).await;
    assert_eq!(replay["already_recorded"], true);
    let unknown = call(
        &client,
        "awr_team_planning_outcome",
        json!({"protocol_version":1,"request_id":"not-submitted"}),
        false,
    )
    .await;
    assert!(unknown["result"].is_null());
    assert!(unknown.get("status").is_none());
}

#[tokio::test]
async fn planning_tools_catalog_and_suggest_idempotent_http_mcp_parity() {
    let (_g, admin, db, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET role='maintainer', membership_version=membership_version+1
             WHERE actor_id='agent';
             UPDATE awr_team.workstream_grants SET can_write=true, grant_version=grant_version+1
             WHERE client_id='cli-a';",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;

    let tools = client.list_tools(Default::default()).await.unwrap();
    let names: Vec<_> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    for expected in [
        "awr_team_planning_suggest",
        "awr_team_planning_draft",
        "awr_team_planning_preview",
        "awr_team_planning_approve",
        "awr_team_planning_publish",
        "awr_team_planning_reject",
        "awr_team_planning_outcome",
    ] {
        assert!(names.iter().any(|n| n == expected), "{names:?}");
    }

    let caps = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    assert_eq!(caps["artifact_content"], true);
    assert_eq!(caps["source_content"], true);
    assert_eq!(caps["planning_mcp"]["sql_tools"], false);
    assert_eq!(caps["planning_mcp"]["arbitrary_file_edit"], false);
    assert_eq!(caps["planning_mcp"]["direct_done"], false);

    // Forged identity refused.
    let denied = call(
        &client,
        "awr_team_planning_suggest",
        json!({
            "protocol_version":1,
            "request_id":"sug-1",
            "rationale":"x".repeat(8),
            "affected_work_keys":["a"],
            "actor_id":"forged"
        }),
        true,
    )
    .await;
    assert_eq!(denied["code"], "Forbidden");

    let sug = call(
        &client,
        "awr_team_planning_suggest",
        json!({
            "protocol_version":1,
            "request_id":"sug-stable-1",
            "rationale":"Need a shared dependency for the SDK",
            "affected_work_keys":["CLIENT-1"],
            "proposed_notes":{"add":"SHARED-1"}
        }),
        false,
    )
    .await;
    assert_eq!(sug["already_recorded"], false);
    assert_eq!(sug["op"], "planning.propose");
    assert_eq!(sug["result"]["claimable"], false);

    let replay = call(
        &client,
        "awr_team_planning_suggest",
        json!({
            "protocol_version":1,
            "request_id":"sug-stable-1",
            "rationale":"Need a shared dependency for the SDK",
            "affected_work_keys":["CLIENT-1"],
            "proposed_notes":{"add":"SHARED-1"}
        }),
        false,
    )
    .await;
    assert_eq!(replay["already_recorded"], true);

    let outcome = call(
        &client,
        "awr_team_planning_outcome",
        json!({"protocol_version":1,"request_id":"sug-stable-1"}),
        false,
    )
    .await;
    assert_eq!(outcome["already_recorded"], true);
    assert!(outcome["next_step"].as_str().unwrap().contains("reuse"));

    // HTTP parity for outcome
    let http_out = http()
        .post(format!("{}/one/planning/outcome", server.url))
        .header("authorization", format!("Bearer {A}"))
        .json(&json!({"protocol_version":1,"request_id":"sug-stable-1"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(http_out["request_id"], "sug-stable-1");
    assert_eq!(http_out["already_recorded"], true);

    // Query planning.outcome
    let q = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"planning.outcome","request_id":"sug-stable-1"}),
        false,
    )
    .await;
    assert_eq!(q["data"]["already_recorded"], true);

    // Path bypass refused on source.content
    let bad = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"source.content","source_path":"../secret"}),
        true,
    )
    .await;
    assert!(
        bad["code"] == "InvalidInput" || bad["code"] == "Forbidden" || bad["code"] == "Unsupported",
        "{bad}"
    );

    let _ = (admin, db);
}

#[tokio::test]
async fn planning_draft_create_via_mcp_uses_business_entrypoint() {
    let (_g, admin, _db, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET role='maintainer', membership_version=membership_version+1
             WHERE actor_id='agent';
             UPDATE awr_team.workstream_grants SET can_write=true, grant_version=grant_version+1
             WHERE client_id='cli-a';
             INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES
               ('reader-tenant','reader-project','API-1','API-1')
             ON CONFLICT DO NOTHING;",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let after = draft("SHARED-1");
    let changes = vec![DraftChange {
        op: DraftOpKind::CreateTask,
        before: None,
        after,
    }];
    let body = json!({
        "protocol_version":1,
        "request_id":"draft-1",
        "mode":"create",
        "changes": changes,
        "allowed_spec_roots":["specs"],
        "project_goal_keys":["delivery"],
        "self_approve_policy": OrdinaryPlanningSelfApprovePolicy::ordinary_default(),
    });
    let created = call(&client, "awr_team_planning_draft", body, false).await;
    assert_eq!(created["op"], "planning.edit_draft");
    assert!(created["result"]["candidate_id"].as_str().unwrap().len() > 10);
    let preview = call(
        &client,
        "awr_team_planning_preview",
        json!({
            "protocol_version":1,
            "candidate_id": created["result"]["candidate_id"]
        }),
        false,
    )
    .await;
    assert!(
        preview.get("diff").is_some() || preview.get("candidate_id").is_some(),
        "{preview}"
    );
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "The guard serializes the shared PostgreSQL fixture for this entire async test."
)]
async fn reviewed_workspace_declarations_publish_through_authenticated_mcp_to_work_prepare() {
    use awr_team::{
        DependencyAcceptanceMode as Mode, ExecutionSettlementMode,
        ExecutionSettlementPolicy as Policy, PLANNING_CODEC_V4, PLANNING_CODEC_V5, WorkContract,
    };
    let (_g, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    admin.batch_execute("UPDATE awr_team.project_memberships SET role='maintainer',membership_version=membership_version+1 WHERE actor_id='agent'").await.unwrap();
    let root = std::env::temp_dir().join(format!("awr-planning-workspace-{}", common::nonce(0)));
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let definitions: Vec<_> = [
        ("00000000000000000000000001", "alpha"),
        ("00000000000000000000000002", "private-beta"),
    ]
    .into_iter()
    .map(|(id, key)| {
        json!({
            "id":id,"external_key":key,"title":key,"state":"active",
            "authority_version":1,"goal_keys":[key],"acceptance_contracts":[]
        })
    })
    .collect();
    let works: Vec<_> = [
        ("a", "alpha", vec![]),
        ("b-private", "private-beta", vec![]),
        ("c", "alpha", vec!["b-private"]),
    ]
    .into_iter()
    .map(|(id, stream, deps)| {
        json!({
            "id":id,"title":id,"status":"planned","workstream":stream,
            "goals":[stream],"acceptance":["verified"],"paths":["src"],"depends_on":deps
        })
    })
    .collect();
    let ledger = root.join("ledger.yaml");
    std::fs::write(&ledger, serde_json::to_vec(&json!({
        "workstreams":{"version":1,"definitions":definitions},
        "goals":[{"id":"alpha","title":"Alpha","status":"active"},{"id":"private-beta","title":"Private","status":"active"}],
        "work_items":works
    })).unwrap()).unwrap();
    let binding =
        json!({"kind":"server_directory","locator":root,"ledger_relative_path":"ledger.yaml"});
    admin.execute("UPDATE awr_team.source_snapshots s SET source_ref_json=jsonb_set(s.source_ref_json,'{sole_source}',$3)
        FROM awr_team.projects p WHERE p.tenant_id=$1 AND p.id=$2 AND s.tenant_id=p.tenant_id AND s.project_id=p.id AND s.id=p.active_snapshot_id",
        &[&TENANT,&PROJECT,&binding]).await.unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let caps = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    assert!(
        caps["planning"]["supported_candidate_codecs"]
            .as_array()
            .unwrap()
            .contains(&json!(PLANNING_CODEC_V4))
    );
    assert!(
        caps["planning"]["supported_candidate_codecs"]
            .as_array()
            .unwrap()
            .contains(&json!(PLANNING_CODEC_V5))
    );
    assert_eq!(
        caps["simulated_member_review"]["dependency_acceptance_mode"],
        "simulated_member_independent"
    );
    assert_eq!(
        caps["simulated_member_review"]["cross_workstream_adoption_supported"],
        true
    );
    assert_eq!(
        caps["planning"]["execution_settlement"]["declaration_only"],
        true
    );
    assert_eq!(
        caps["planning"]["execution_settlement"]["removal_supported"],
        false
    );
    let tools = client.list_tools(Default::default()).await.unwrap();
    let draft_tool = tools
        .tools
        .iter()
        .find(|t| t.name == "awr_team_planning_draft")
        .unwrap();
    let guidance = draft_tool.input_schema["properties"]["changes"]["description"]
        .as_str()
        .unwrap();
    assert!(guidance.contains("execution_settlement") && guidance.contains("exact prior"));

    for (key, policy) in [
        ("ORDINARY-1", Policy::COMPLETION_POLICY),
        ("SIMULATED-1", Policy::SIMULATED_MEMBER_COMPLETION_POLICY),
    ] {
        let mut task = draft(key);
        task.workstream = Some("alpha".into());
        task.definition_state = DraftDefinitionState::Enabled;
        task.completion_policy = policy.into();
        task.execution_settlement = Some(Policy {
            mode: ExecutionSettlementMode::IndependentWorkspaceV1,
            workspace_id: format!("workspace-{key}"),
        });
        task.hard_rules = Some(vec!["Preserve recorded history".into()]);
        task.verification_requirements = Some(vec!["Run persistence regressions".into()]);
        let mut omitted = task.clone();
        // An edit can retain source checks even when it repeats the workspace declaration.
        if policy == Policy::COMPLETION_POLICY {
            omitted.execution_settlement = None;
        }
        omitted.hard_rules = None;
        omitted.verification_requirements = None;
        let mut renamed = omitted.clone();
        renamed.title = "Retain the execution contract".into();
        let mut replacement = task.clone();
        replacement
            .execution_settlement
            .as_mut()
            .unwrap()
            .workspace_id = format!("replacement-{key}");
        replacement.verification_requirements = Some(vec!["Verify API and process reload".into()]);
        for (index, change, expected) in [
            (
                0,
                DraftChange {
                    op: DraftOpKind::CreateTask,
                    before: None,
                    after: task.clone(),
                },
                task.clone(),
            ),
            (
                1,
                DraftChange {
                    op: DraftOpKind::EditFields,
                    before: Some(omitted),
                    after: renamed,
                },
                task.clone(),
            ),
            (
                2,
                DraftChange {
                    op: DraftOpKind::EditFields,
                    before: Some(task),
                    after: replacement.clone(),
                },
                replacement,
            ),
        ] {
            let created = call(&client, "awr_team_planning_draft", json!({
                "protocol_version":1,"request_id":format!("{key}-{index}-draft"),"mode":"create",
                "changes":[change.clone()],"allowed_spec_roots":["specs"],"project_goal_keys":["delivery"],
                "self_approve_policy":OrdinaryPlanningSelfApprovePolicy::ordinary_default()
            }), false).await;
            let candidate = &created["result"]["candidate_id"];
            let mut digest = created["result"]["candidate_digest"].clone();
            let preview = call(
                &client,
                "awr_team_planning_preview",
                json!({"protocol_version":1,"candidate_id":candidate}),
                false,
            )
            .await;
            assert_eq!(preview["diff"]["candidate_digest"], digest);
            if index == 1 {
                assert!(
                    !preview["diff"]["field_diffs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|d| d["field"] == "verification_requirements")
                );
            }
            assert_eq!(
                preview["diff"]["field_diffs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["field"] == "execution_settlement"),
                index != 1
            );
            call(&client,"awr_team_planning_approve",json!({
                "protocol_version":1,"request_id":format!("{key}-{index}-approve"),"candidate_id":candidate,"candidate_digest":digest
            }),false).await;
            if index == 0 {
                // Editing a reviewed candidate invalidates its approval even over the same authenticated transport.
                let mut edited_change = change;
                edited_change.after.title = "Reviewed execution workspace".into();
                let edit = json!({
                    "protocol_version":1,"request_id":format!("{key}-redraft"),"mode":"edit",
                    "candidate_id":candidate,"changes":[edited_change]
                });
                // The draft already exists, but the task is still being created.
                let mut incomplete = edit.clone();
                incomplete["changes"][0]["after"]
                    .as_object_mut()
                    .unwrap()
                    .remove("verification_requirements");
                let refused = call(&client, "awr_team_planning_draft", incomplete, true).await;
                assert_eq!(
                    refused["invalid_field"],
                    "/changes/0/after/verification_requirements"
                );
                assert_eq!(refused["request_reserved"], false);
                let edited = call(&client, "awr_team_planning_draft", edit, false).await;
                let new_digest = edited["result"]["candidate_digest"].clone();
                assert_ne!(new_digest, digest);
                for (suffix, refused_digest) in
                    [("old", digest.clone()), ("unapproved", new_digest.clone())]
                {
                    call(&client,"awr_team_planning_publish",json!({
                        "protocol_version":1,"request_id":format!("{key}-{suffix}-publish"),"candidate_id":candidate,
                        "candidate_digest":refused_digest,"activate":true,"impact_proven":true
                    }),true).await;
                }
                digest = new_digest;
                call(&client,"awr_team_planning_approve",json!({
                    "protocol_version":1,"request_id":format!("{key}-reapprove"),"candidate_id":candidate,"candidate_digest":digest
                }),false).await;
            }
            let published = call(&client,"awr_team_planning_publish",json!({
                "protocol_version":1,"request_id":format!("{key}-{index}-publish"),"candidate_id":candidate,"candidate_digest":digest,
                "activate":true,"impact_proven":true
            }),false).await;
            assert!(published["result"]["activation"]["activated_snapshot_id"].is_string());
            let prepared = call(
                &client,
                "awr_team_query",
                json!({"protocol_version":1,"op":"work.prepare","work_id":key}),
                false,
            )
            .await;
            assert_eq!(prepared["data"]["context_complete"], true);
            assert_eq!(
                prepared["data"]["published_contract"]["completion_policy"],
                policy
            );
            assert_eq!(
                prepared["data"]["published_contract"]["execution_settlement"],
                json!(expected.execution_settlement)
            );
            assert_eq!(
                prepared["data"]["published_contract"]["verification_requirements"],
                json!(expected.verification_requirements)
            );
            assert_eq!(prepared["data"]["execution_admission"], "not_evaluated");
            assert!(prepared["data"]["runtime"].is_null());
            assert!(
                std::fs::read_to_string(&ledger)
                    .unwrap()
                    .contains(&expected.execution_settlement.as_ref().unwrap().workspace_id)
            );
        }
    }
    let mut dependent = draft("DEPENDENT-1");
    dependent.workstream = Some("alpha".into());
    dependent.definition_state = DraftDefinitionState::Enabled;
    dependent.hard_rules = Some(vec!["Preserve recorded history".into()]);
    dependent.verification_requirements = Some(vec!["Verify the integrated artifact".into()]);
    dependent.required_dependencies = vec!["SIMULATED-1".into()];
    dependent.dependency_acceptance = Some(std::collections::BTreeMap::from([(
        "SIMULATED-1".into(),
        Mode::SimulatedMemberIndependent,
    )]));
    let mut omitted = dependent.clone();
    omitted.dependency_acceptance = None;
    let mut renamed = omitted.clone();
    renamed.title = "Retain the reviewed input".into();
    let mut replacement = dependent.clone();
    replacement.dependency_acceptance.as_mut().unwrap().insert(
        "SIMULATED-1".into(),
        Mode::AgentReviewedCallerAssertedReconciled,
    );
    for (index, change, mode) in [
        (
            0,
            DraftChange {
                op: DraftOpKind::CreateTask,
                before: None,
                after: dependent.clone(),
            },
            Mode::SimulatedMemberIndependent,
        ),
        (
            1,
            DraftChange {
                op: DraftOpKind::EditFields,
                before: Some(omitted),
                after: renamed,
            },
            Mode::SimulatedMemberIndependent,
        ),
        (
            2,
            DraftChange {
                op: DraftOpKind::EditFields,
                before: Some(dependent),
                after: replacement,
            },
            Mode::AgentReviewedCallerAssertedReconciled,
        ),
    ] {
        let created = call(&client, "awr_team_planning_draft", json!({
            "protocol_version":1,"request_id":format!("dependency-{index}-draft"),"mode":"create",
            "changes":[change],"allowed_spec_roots":["specs"],"project_goal_keys":["delivery"],
            "self_approve_policy":OrdinaryPlanningSelfApprovePolicy::ordinary_default(),
        }), false).await;
        let candidate = &created["result"]["candidate_id"];
        let digest = &created["result"]["candidate_digest"];
        let preview = call(
            &client,
            "awr_team_planning_preview",
            json!({
                "protocol_version":1,"candidate_id":candidate,
            }),
            false,
        )
        .await;
        let policy_diff = preview["diff"]["field_diffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["field"] == "dependency_acceptance");
        assert_eq!(policy_diff, index != 1);
        if policy_diff {
            assert!(
                preview["diff"]["review_requirements"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("explicit_dependency_assurance_review"))
            );
        }
        call(
            &client,
            "awr_team_planning_approve",
            json!({
                "protocol_version":1,"request_id":format!("dependency-{index}-approve"),
                "candidate_id":candidate,"candidate_digest":digest,
            }),
            false,
        )
        .await;
        call(&client, "awr_team_planning_publish", json!({
            "protocol_version":1,"request_id":format!("dependency-{index}-publish"),
            "candidate_id":candidate,"candidate_digest":digest,"activate":true,"impact_proven":true,
        }), false).await;
        let prepared = call(
            &client,
            "awr_team_query",
            json!({
                "protocol_version":1,"op":"work.prepare","work_id":"DEPENDENT-1",
            }),
            false,
        )
        .await;
        assert_eq!(prepared["data"]["context_complete"], true);
        assert_eq!(
            prepared["data"]["published_contract"]["dependency_acceptance"]["SIMULATED-1"],
            json!(mode)
        );
        assert_eq!(
            prepared["data"]["published_contract"]["required_dependencies"],
            json!(["SIMULATED-1"])
        );
        assert_eq!(
            prepared["data"]["published_contract"]["completion_policy"],
            "independent_review"
        );
        assert_eq!(
            prepared["data"]["published_contract"]["codec"],
            if mode == Mode::SimulatedMemberIndependent {
                WorkContract::CODEC_V5
            } else {
                WorkContract::CODEC_V2
            }
        );
        let written = awr_source::prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap()
        .bundle()
        .unwrap();
        let contract = &written
            .contracts
            .iter()
            .find(|w| w.contract.external_key == "DEPENDENT-1")
            .unwrap()
            .contract;
        assert_eq!(contract.dependency_acceptance["SIMULATED-1"], mode);
    }
    client.cancel().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

async fn member_command(
    client: &Client,
    work: &str,
    request: &str,
    op: &str,
    args: Value,
    error: bool,
) -> Value {
    let prepared = call(
        client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.prepare","work_id":work}),
        false,
    )
    .await;
    call(
        client,
        "awr_team_command",
        serde_json::to_value(command(&prepared, request, op, args)).unwrap(),
        error,
    )
    .await
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "The guard serializes the shared PostgreSQL fixture for this entire async test."
)]
async fn simulated_dependency_supports_complete_ordinary_member_mcp_workflow() {
    Box::pin(ordinary_member_mcp_workflow(ConsumerWorkflow::SameStream)).await;
}

#[tokio::test]
async fn approved_artifact_exports_work_over_authenticated_mcp_without_upstream_access() {
    Box::pin(ordinary_member_mcp_workflow(ConsumerWorkflow::Disclosure)).await;
}

#[tokio::test]
async fn current_cross_stream_adoption_supports_complete_pool_member_mcp_workflow() {
    Box::pin(ordinary_member_mcp_workflow(
        ConsumerWorkflow::PoolAdoption(awr_core::DeliveryVersionPolicy::CurrentContract),
    ))
    .await;
}

#[tokio::test]
async fn current_cross_stream_adoption_supports_complete_assigned_member_mcp_workflow() {
    Box::pin(ordinary_member_mcp_workflow(
        ConsumerWorkflow::AssignedAdoption(awr_core::DeliveryVersionPolicy::CurrentContract),
    ))
    .await;
}

#[tokio::test]
async fn fixed_cross_stream_adoption_supports_complete_pool_member_mcp_workflow() {
    Box::pin(ordinary_member_mcp_workflow(
        ConsumerWorkflow::PoolAdoption(awr_core::DeliveryVersionPolicy::FixedDelivery),
    ))
    .await;
}

#[tokio::test]
async fn fixed_cross_stream_adoption_supports_complete_assigned_member_mcp_workflow() {
    Box::pin(ordinary_member_mcp_workflow(
        ConsumerWorkflow::AssignedAdoption(awr_core::DeliveryVersionPolicy::FixedDelivery),
    ))
    .await;
}

#[tokio::test]
async fn unrelated_source_update_preserves_live_assigned_member_mcp_delivery() {
    Box::pin(ordinary_member_mcp_workflow_with_update(
        ConsumerWorkflow::AssignedAdoption(awr_core::DeliveryVersionPolicy::CurrentContract),
        Some(LiveSourceUpdate::Unrelated),
    ))
    .await;
}

#[tokio::test]
async fn fixed_source_update_preserves_live_pool_member_mcp_delivery() {
    Box::pin(ordinary_member_mcp_workflow_with_update(
        ConsumerWorkflow::PoolAdoption(awr_core::DeliveryVersionPolicy::FixedDelivery),
        Some(LiveSourceUpdate::FixedProvider),
    ))
    .await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConsumerWorkflow {
    SameStream,
    Disclosure,
    PoolAdoption(awr_core::DeliveryVersionPolicy),
    AssignedAdoption(awr_core::DeliveryVersionPolicy),
}

#[derive(Clone, Copy)]
enum LiveSourceUpdate {
    Unrelated,
    FixedProvider,
}

async fn ordinary_member_mcp_workflow(mode: ConsumerWorkflow) {
    Box::pin(ordinary_member_mcp_workflow_with_update(mode, None)).await;
}

async fn activate_during_mcp_execution(
    admin: &tokio_postgres::Client,
    db: &str,
    update: LiveSourceUpdate,
) {
    use awr_team::{SourceActivationPlan, WorkstreamBundle, WorkstreamContract};
    use awr_team_pg::{IngestRequest, SourceFile, SourceStore};
    let snapshot: String = admin
        .query_one(
            "SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    let catalog = serde_json::from_value(admin.query_one("SELECT catalog_json FROM awr_team.workstream_catalogs WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3", &[&TENANT,&PROJECT,&snapshot]).await.unwrap().get(0)).unwrap();
    let mut contracts: Vec<WorkstreamContract> = admin.query(
        "SELECT c.contract_json,o.workstream_id FROM awr_team.work_contracts c JOIN awr_team.workstream_snapshot_ownership o
         ON o.tenant_id=c.tenant_id AND o.project_id=c.project_id AND o.snapshot_id=c.snapshot_id AND o.scope_id=c.scope_id AND o.work_id=c.work_id
         WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND c.scope_id='main' ORDER BY c.work_id",
        &[&TENANT,&PROJECT,&snapshot],
    ).await.unwrap().into_iter().map(|row| WorkstreamContract {
        contract: serde_json::from_value(row.get(0)).unwrap(),workstream_id: row.get::<_,String>(1).parse().unwrap(),
    }).collect();
    let work = match update {
        LiveSourceUpdate::Unrelated => "c",
        LiveSourceUpdate::FixedProvider => "a",
    };
    contracts
        .iter_mut()
        .find(|e| e.contract.work_id.as_str() == work)
        .unwrap()
        .contract
        .acceptance
        .push("Verify the updated interface condition".into());
    let bundle = WorkstreamBundle {
        codec: WorkstreamBundle::CODEC_V6.into(),
        catalog,
        contracts,
    };
    let source = SourceStore::from_config(common::with_app_role(&common::test_config(), db));
    let candidate = source
        .ingest(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "agent".into(),
            parser_version: "workstreams/6".into(),
            files: vec![SourceFile {
                path: "workstreams.json".into(),
                bytes: serde_json::to_vec(&bundle).unwrap(),
            }],
        })
        .await
        .unwrap();
    source
        .approve(
            TENANT,
            PROJECT,
            &candidate.proposal_id,
            "supervisor",
            &candidate.manifest_digest,
        )
        .await
        .unwrap();
    source
        .activate_workstreams(
            TENANT,
            PROJECT,
            "supervisor",
            &candidate.proposal_id,
            &SourceActivationPlan {
                candidate_digest: candidate.manifest_digest.clone(),
                approved_candidate_digest: candidate.manifest_digest.clone(),
                parser_version: candidate.parser_version,
                expected_authority_epoch: candidate.base_epoch,
            },
        )
        .await
        .expect("An unrelated or verified fixed-input update must preserve the running consumer");
}

#[expect(
    clippy::await_holding_lock,
    reason = "Serial isolated PostgreSQL fixture"
)]
async fn ordinary_member_mcp_workflow_with_update(
    mode: ConsumerWorkflow,
    update: Option<LiveSourceUpdate>,
) {
    let disclose = mode != ConsumerWorkflow::SameStream;
    let adopt = matches!(
        mode,
        ConsumerWorkflow::PoolAdoption(_) | ConsumerWorkflow::AssignedAdoption(_)
    );
    let version_policy = match mode {
        ConsumerWorkflow::PoolAdoption(policy) | ConsumerWorkflow::AssignedAdoption(policy) => {
            policy
        }
        _ => awr_core::DeliveryVersionPolicy::CurrentContract,
    };
    const CONSUMER_AGENT: &str =
        "awr1.consumer-agent.cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    use awr_core::{
        AgentAuthorization, AuthorizationScope, AuthorizationStatus, AuthorizedAction,
        ExecutionSubjectKind, IssueAuthorizationRequest, PersonId,
    };
    use awr_team::{
        DependencyAcceptanceMode, ExecutionSettlementMode, ExecutionSettlementPolicy, WorkContract,
    };
    use awr_team_pg::AuthorizationStore;
    use std::collections::BTreeSet;

    // Heap-bound nested fixture futures preserve the ordinary test stack.
    let (_g, admin, db, store) = Box::pin(setup()).await;
    // Provision distinct simulated members before starting the loopback service.
    // Member workflow mutations use authenticated MCP. Optional source-update
    // regression cases exercise the trusted coordinator API during a live run;
    // neither this fixture nor that API is native business acceptance.
    admin.batch_execute(r#"UPDATE awr_team.actors SET kind='agent' WHERE id IN ('agent','reviewer');
        UPDATE awr_team.project_memberships SET role='developer',agent_review=true,membership_version=membership_version+1;
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
          ('reader-tenant','member-author','agent','Author member','active'),
          ('reader-tenant','member-reviewer','agent','Reviewer member','active'),
          ('reader-tenant','supervisor','human','Supervisor','active');
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
          ('reader-tenant','reader-project','member-author','developer'),
          ('reader-tenant','reader-project','member-reviewer','developer'),
          ('reader-tenant','reader-project','supervisor','admin');
        INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status,member_identity) VALUES
          ('reader-tenant','reader-project','member-author','Author','active','{"kind":"simulated_member","controller_ref":"one-controller"}'),
          ('reader-tenant','reader-project','member-reviewer','Reviewer','active','{"kind":"simulated_member","controller_ref":"one-controller"}'),
          ('reader-tenant','reader-project','supervisor','Supervisor','active',NULL);
        INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
          ('reader-tenant','reader-project','author-binding','member-author','agent','active'),
          ('reader-tenant','reader-project','reviewer-binding','member-reviewer','reviewer','active');
        UPDATE awr_team.credentials SET actor_id='reviewer' WHERE client_id='cli-b';
        UPDATE awr_team.credentials SET actor_id='supervisor' WHERE client_id='unscoped';
        UPDATE awr_team.workstream_grants SET can_write=true WHERE client_id='cli-a';
        UPDATE awr_team.workstream_grants SET actor_id='reviewer' WHERE client_id='cli-b';"#).await.unwrap();
    let stream: String = admin
        .query_one(
            "SELECT workstream_id FROM awr_team.sessions WHERE id='session-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    for (actor, client) in [("reviewer", "cli-b"), ("supervisor", "unscoped")] {
        admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
            VALUES($1,$2,$3,$4,$5,1,true,true)", &[&TENANT,&PROJECT,&actor,&client,&stream]).await.unwrap();
    }
    let authorizations =
        AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db));
    let mut delegated_members = vec![
        ("member-author", "agent", "cli-a", "author-binding"),
        ("member-reviewer", "reviewer", "cli-b", "reviewer-binding"),
    ];
    if adopt {
        admin.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
            ('reader-tenant','member-consumer','agent','Consumer member','active'),
            ('reader-tenant','consumer-agent','agent','Consumer Agent','active');
            INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
            ('reader-tenant','reader-project','member-consumer','developer'),
            ('reader-tenant','reader-project','consumer-agent','developer');
            INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status,member_identity) VALUES
            ('reader-tenant','reader-project','member-consumer','Consumer','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"one-controller\"}');
            INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
            ('reader-tenant','reader-project','consumer-binding','member-consumer','consumer-agent','active');
            UPDATE awr_team.project_memberships SET assignment_grant=true,membership_version=membership_version+1 WHERE actor_id='supervisor'").await.unwrap();
        admin.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) VALUES($1,'consumer-agent','consumer-agent','consumer-cli',$2)",
            &[&TENANT,&awr_team_pg::workstream_credential_hash(CONSUMER_AGENT).unwrap()]).await.unwrap();
        for (actor, client) in [
            ("consumer-agent", "consumer-cli"),
            ("reviewer", "cli-b"),
            ("supervisor", "unscoped"),
        ] {
            admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
                VALUES($1,$2,$3,$4,$5,1,true,true)
                ON CONFLICT(tenant_id,project_id,actor_id,client_id,workstream_id)
                DO UPDATE SET can_read=true,can_write=true,grant_version=awr_team.workstream_grants.grant_version+1",
                &[&TENANT,&PROJECT,&actor,&client,&awr_core::Id::from(2).to_string()]).await.unwrap();
        }
        delegated_members.push((
            "member-consumer",
            "consumer-agent",
            "consumer-cli",
            "consumer-binding",
        ));
    }
    for (member, actor, client, binding) in delegated_members {
        authorizations
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: format!("issue-{member}"),
                    authorization: AgentAuthorization {
                        id: format!("grant-{member}"),
                        authorizer_person_id: PersonId::new("supervisor").unwrap(),
                        responsible_person_id: PersonId::new(member).unwrap(),
                        subject_kind: ExecutionSubjectKind::Agent,
                        subject_id: actor.into(),
                        client_id: client.into(),
                        session_id: None,
                        model_id: None,
                        scope: AuthorizationScope::Project {
                            project_id: PROJECT.into(),
                        },
                        actions: BTreeSet::from([
                            AuthorizedAction::Inspect,
                            AuthorizedAction::StartWork,
                            AuthorizedAction::ClaimCoordination,
                            AuthorizedAction::Review,
                        ]),
                        expires_at_ms: None,
                        status: AuthorizationStatus::Active,
                        revoked_at_ms: None,
                        revoked_by: None,
                        verifiable_capabilities: vec![],
                        self_reported_skill_hints: vec![],
                        parent_authorization_id: None,
                        maintainer_person_id: None,
                        created_at_ms: 1000,
                        binding_id: Some(binding.into()),
                    },
                },
            )
            .await
            .unwrap();
    }
    for (work, dependency, scope) in [("a", None, "src/api"), ("c", Some("a"), "src/integration")] {
        let mut contract: WorkContract = serde_json::from_value(
            admin
                .query_one(
                    "SELECT contract_json FROM awr_team.work_contracts WHERE work_id=$1",
                    &[&work],
                )
                .await
                .unwrap()
                .get(0),
        )
        .unwrap();
        contract.codec = if dependency.is_some() {
            WorkContract::CODEC_V5
        } else {
            WorkContract::CODEC_V4
        }
        .into();
        contract.completion_policy =
            ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY.into();
        contract.execution_settlement = Some(ExecutionSettlementPolicy {
            mode: ExecutionSettlementMode::IndependentWorkspaceV1,
            workspace_id: format!("workspace-{work}"),
        });
        contract.scope_paths = vec![scope.into()];
        contract.required_dependencies = dependency.into_iter().map(Into::into).collect();
        contract.dependency_acceptance = dependency
            .into_iter()
            .map(|id| {
                (
                    id.into(),
                    DependencyAcceptanceMode::SimulatedMemberIndependent,
                )
            })
            .collect();
        admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id=$3",
            &[&json!(contract), &contract.hash().unwrap(), &work]).await.unwrap();
    }
    const EXPORT_READER: &str =
        "awr1.export-reader.ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    if disclose {
        admin.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES('reader-tenant','export-reader','human','Consumer','active');
            INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES('reader-tenant','reader-project','export-reader','reader')").await.unwrap();
        let hash = awr_team_pg::workstream_credential_hash(EXPORT_READER).unwrap();
        admin.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) VALUES($1,'export-reader','export-reader','export-reader-cli',$2)", &[&TENANT,&hash]).await.unwrap();
        admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read) VALUES($1,$2,'export-reader','export-reader-cli',$3,1,true)", &[&TENANT,&PROJECT,&awr_core::Id::from(2).to_string()]).await.unwrap();
        let mut consumer: WorkContract = serde_json::from_value(
            admin
                .query_one(
                    "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='b-private'",
                    &[],
                )
                .await
                .unwrap()
                .get(0),
        )
        .unwrap();
        consumer.codec = WorkContract::CODEC_V6.into();
        consumer.required_dependencies = vec!["a".into()];
        consumer.dependency_acceptance.insert(
            "a".into(),
            DependencyAcceptanceMode::CrossWorkstream(awr_team::CrossWorkstreamDependencyPolicy {
                review_assurance:
                    awr_team::CrossWorkstreamReviewAssurance::SimulatedMemberIndependent,
                version_policy,
            }),
        );
        if adopt {
            consumer.completion_policy =
                ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY.into();
            consumer.scope_paths = vec!["src/integration".into()];
            consumer.verification_requirements = vec!["Verify the integrated artifact".into()];
            consumer.execution_settlement = Some(ExecutionSettlementPolicy {
                mode: ExecutionSettlementMode::IndependentWorkspaceV1,
                workspace_id: "workspace-b-private".into(),
            });
        }
        admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='b-private'",&[&json!(consumer),&consumer.hash().unwrap()]).await.unwrap();
    }
    let server = Box::pin(start(store)).await;
    let author = connect(&server, A).await;
    let reviewer = connect(&server, B).await;
    let supervisor = connect(&server, NONE).await;
    let adoption_client = if adopt {
        Some(connect(&server, CONSUMER_AGENT).await)
    } else {
        None
    };
    let cross_session = if let Some(client) = &adoption_client {
        member_command(
            client,
            "b-private",
            "cross-consumer-start",
            "session.start",
            json!({"conversation_id":"cross-consumer"}),
            false,
        )
        .await["receipt"]["data"]["session_id"]
            .clone()
    } else {
        Value::Null
    };
    let mut cross_claim = Value::Null;
    let consumer_session = if disclose {
        Value::Null
    } else {
        let consumer_session = member_command(
            &author,
            "c",
            "consumer-start",
            "session.start",
            json!({"conversation_id":"consumer"}),
            false,
        )
        .await["receipt"]["data"]["session_id"]
            .clone();
        let prepare = call(
            &author,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.prepare","work_id":"c"}),
            false,
        )
        .await;
        let claim_args = json!({"session_id":consumer_session,"expected_session_version":"1",
        "expected_responsibility_version":prepare["data"]["responsibility"]["version"],"expected_work_version":"0","ttl_seconds":600});
        let next = call(
            &author,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.next"}),
            false,
        )
        .await;
        assert_eq!(
            next["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["work_id"] == "c")
                .unwrap()["navigation"],
            "waiting_dependency"
        );
        assert_eq!(
            member_command(
                &author,
                "c",
                "blocked-consumer",
                "task.claim_available",
                claim_args,
                true
            )
            .await["code"],
            "Unavailable"
        );
        consumer_session
    };
    let mut upstream = Value::Null;
    let works = match mode {
        ConsumerWorkflow::Disclosure => vec![("a", "src/api")],
        ConsumerWorkflow::SameStream => vec![("a", "src/api"), ("c", "src/integration")],
        _ => vec![("a", "src/api"), ("b-private", "src/integration")],
    };
    for (work, scope) in works {
        let worker = if work == "b-private" {
            adoption_client.as_ref().unwrap()
        } else {
            &author
        };
        use sha2::Digest;
        let artifact = format!("Synthetic artifact {work}");
        let output: String = sha2::Sha256::digest(artifact.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let session = if work == "c" {
            consumer_session.clone()
        } else if work == "b-private" {
            cross_session.clone()
        } else {
            member_command(
                worker,
                work,
                "author-start",
                "session.start",
                json!({"conversation_id":work}),
                false,
            )
            .await["receipt"]["data"]["session_id"]
                .clone()
        };
        let mut sessions = Vec::new();
        for (client, suffix) in [(&reviewer, "reviewer"), (&supervisor, "supervisor")] {
            sessions.push(
                member_command(
                    client,
                    work,
                    &format!("{work}-{suffix}-start"),
                    "session.start",
                    json!({"conversation_id":format!("{work}-{suffix}")}),
                    false,
                )
                .await["receipt"]["data"]["session_id"]
                    .clone(),
            );
        }
        let p = call(
            worker,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.prepare","work_id":work}),
            false,
        )
        .await;
        assert_eq!(p["data"]["context_complete"], true);
        let claim = if work == "b-private" {
            cross_claim.clone()
        } else {
            member_command(worker,work,&format!("{work}-claim"),"task.claim_available",json!({
                "session_id":session,"expected_session_version":"1","expected_responsibility_version":p["data"]["responsibility"]["version"],
                "expected_work_version":"0","ttl_seconds":600,
            }),false).await["receipt"]["data"].clone()
        };
        assert_eq!(
            claim["responsibility"]["owner"],
            if work == "b-private" {
                "member-consumer"
            } else {
                "member-author"
            }
        );
        let p = call(
            worker,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.prepare","work_id":work}),
            false,
        )
        .await;
        let intent = member_command(worker,work,&format!("{work}-intent"),"execution.prepare",json!({
            "session_id":session,"expected_session_version":"1","claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],"expected_work_version":p["data"]["runtime"]["work_version"],
            "input_digest":"a".repeat(64),"declared_scope":[scope],
        }),false).await["receipt"]["data"].clone();
        let p = call(
            worker,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.prepare","work_id":work}),
            false,
        )
        .await;
        let started = member_command(worker,work,&format!("{work}-execute"),"execution.start",json!({
            "session_id":session,"expected_session_version":"1","claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],"expected_work_version":p["data"]["runtime"]["work_version"],
            "execution_id":intent["execution_id"],"expected_execution_version":intent["execution_version"],"execution_mode":"caller_managed",
        }),false).await["receipt"]["data"].clone();
        if work == "b-private"
            && let Some(update) = update
        {
            let before = call(
                worker,
                "awr_team_query",
                json!({"protocol_version":1,"op":"work.prepare","work_id":work}),
                false,
            )
            .await;
            let execution: Value = admin
                .query_one(
                    "SELECT to_jsonb(e) FROM awr_team.executions e WHERE id=$1",
                    &[&intent["execution_id"].as_str().unwrap()],
                )
                .await
                .unwrap()
                .get(0);
            activate_during_mcp_execution(&admin, &db, update).await;
            let after = call(
                worker,
                "awr_team_query",
                json!({"protocol_version":1,"op":"work.prepare","work_id":work}),
                false,
            )
            .await;
            assert_eq!(
                before["data"]["context_hash"],
                after["data"]["context_hash"]
            );
            assert_eq!(before["data"]["runtime"], after["data"]["runtime"]);
            assert_eq!(
                before["data"]["responsibility"],
                after["data"]["responsibility"]
            );
            assert_eq!(
                execution,
                admin
                    .query_one(
                        "SELECT to_jsonb(e) FROM awr_team.executions e WHERE id=$1",
                        &[&intent["execution_id"].as_str().unwrap()]
                    )
                    .await
                    .unwrap()
                    .get::<_, Value>(0)
            );
        }
        let reported = member_command(worker,work,&format!("{work}-report"),"execution.report",json!({
            "session_id":session,"expected_session_version":"1","execution_id":intent["execution_id"],
            "expected_execution_version":started["execution_version"],"outcome":"succeeded","output_digest":output,
            "observed_paths":[format!("{scope}/result.json")],"note":"Observed the synthetic artifact",
            "workspace_settlement":{"workspace_id":format!("workspace-{work}"),"input_digest":"a".repeat(64),"environment_digest":"c".repeat(64),
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
                "executor_stopped":true,"no_external_effects":true},
        }),false).await["receipt"]["data"].clone();
        assert_eq!(reported["state"], "succeeded");
        let evidence = member_command(worker,work,&format!("{work}-evidence"),"evidence.submit",json!({
            "session_id":session,"expected_session_version":"1","execution_id":intent["execution_id"],"input_digest":"a".repeat(64),
            "dirty_tree":false,"artifact_text":artifact,"payload":{"passed":true,"output_digest":output},
        }),false).await["receipt"]["data"].clone();
        let round = member_command(&supervisor,work,&format!("{work}-open"),"review.open",json!({
            "session_id":sessions[1],"expected_session_version":"1","evidence_id":evidence["evidence_id"],
        }),false).await["receipt"]["data"].clone();
        member_command(&reviewer,work,&format!("{work}-review"),"review.decide",json!({
            "session_id":sessions[0],"expected_session_version":"1","round_id":round["round_id"],
            "decision":"approve","reason":"Reviewed the exact synthetic artifact",
        }),false).await;
        let finalized = member_command(&supervisor,work,&format!("{work}-finalize"),"delivery.finalize",json!({
            "session_id":sessions[1],"expected_session_version":"1","evidence_id":evidence["evidence_id"],"context_complete":true,
        }),false).await["receipt"]["data"].clone();
        assert_eq!(
            finalized["independence_kind"],
            "simulated_member_independent"
        );
        assert_eq!(finalized["human_approval"], false);
        assert_eq!(finalized["team_independent_acceptance"], false);
        assert_eq!(
            finalized["execution_basis"],
            "caller_asserted_workspace_settled"
        );
        if disclose && work == "a" {
            let consumer = connect(&server, EXPORT_READER).await;
            let caps = call(
                &consumer,
                "awr_team_query",
                json!({"protocol_version":1,"op":"capabilities"}),
                false,
            )
            .await;
            assert_eq!(
                caps["approved_artifact_exports"]["adoption_available"],
                true
            );
            assert_eq!(
                caps["planning"]["cross_workstream_policy"]["adoption_version_policies"],
                json!(["current_contract", "fixed_delivery"])
            );
            assert_eq!(
                caps["approved_artifact_exports"]["historical_fixed_delivery_available"],
                true
            );
            let tools = consumer.list_all_tools().await.unwrap();
            assert_eq!(
                tools
                    .iter()
                    .find(|t| t.name == "awr_team_query")
                    .unwrap()
                    .input_schema["properties"]["export_id"]["type"],
                "string"
            );
            // AWR-OBS-001 (A21): within one snapshot the tools/list description
            // must not contradict the declared fixed_delivery capability.
            let command_description = tools
                .iter()
                .find(|t| t.name == "awr_team_command")
                .unwrap()
                .description
                .as_deref()
                .unwrap_or_default();
            assert!(!command_description.contains("remains unavailable"));
            assert!(command_description.contains("fixed_delivery"));
            assert!(command_description.contains("awr-approved-artifact-export-v2"));
            let cp = call(
                &consumer,
                "awr_team_query",
                json!({"protocol_version":1,"op":"work.prepare","work_id":"b-private"}),
                false,
            )
            .await;
            let publish_args = json!({"session_id":sessions[1],"expected_session_version":"1","consumer_work_id":"b-private",
                "expected_consumer_contract_hash":cp["data"]["contract_hash"],"expected_consumer_ownership_version":cp["data"]["ownership_version"],
                "receipt_id":finalized["receipt_id"],"expected_artifact_sha256":evidence["artifact_digest"]});
            let mut author_args = publish_args.clone();
            author_args["session_id"] = session.clone();
            assert_eq!(
                member_command(
                    worker,
                    "a",
                    "export-no-finalize-delegation",
                    "delivery.export.publish",
                    author_args,
                    true
                )
                .await["code"],
                "Forbidden"
            );
            let p = call(
                &supervisor,
                "awr_team_query",
                json!({"protocol_version":1,"op":"work.prepare","work_id":"a"}),
                false,
            )
            .await;
            let request = serde_json::to_value(command(
                &p,
                "publish-approved-artifact",
                "delivery.export.publish",
                publish_args,
            ))
            .unwrap();
            let exported = call(&supervisor, "awr_team_command", request.clone(), false).await;
            let found = call(
                &consumer,
                "awr_team_query",
                json!({"protocol_version":1,"op":"delivery.exports","work_id":"b-private"}),
                false,
            )
            .await;
            assert_eq!(found["data"]["items"][0]["available"], true);
            assert_eq!(found["data"]["items"][0]["review"]["human_approval"], false);
            let args = json!({"protocol_version":1,"op":"artifact.content","work_id":"b-private",
                "export_id":exported["receipt"]["data"]["export_id"],"expected_sha256":evidence["artifact_digest"]});
            let result = call(&consumer, "awr_team_query", args.clone(), false).await;
            assert_eq!(result["data"]["text"], artifact);
            assert_eq!(result["data"]["execution_authorized"], false);
            for key in ["member_origins_json", "open_loops", "session_id"] {
                assert!(!result["data"].to_string().contains(key));
            }
            assert_eq!(
                call(
                    &consumer,
                    "awr_team_query",
                    json!({"protocol_version":1,"op":"work.snapshot","work_id":"a"}),
                    true
                )
                .await["code"],
                "Forbidden"
            );
            assert_eq!(call(&consumer,"awr_team_query",json!({"protocol_version":1,"op":"artifact.content","work_id":"b-private","artifact_id":evidence["artifact_id"]}),true).await["code"],"Forbidden");
            let observed=call(&supervisor,"awr_team_query",json!({"protocol_version":1,"op":"command.inspect","work_id":"a","request_id":"publish-approved-artifact"}),false).await;
            assert_eq!(observed["data"]["state"], "committed");
            assert_eq!(observed["data"]["receipt"], exported["receipt"]);
            if let Some(client) = &adoption_client {
                let assigned = matches!(mode, ConsumerWorkflow::AssignedAdoption(_));
                let mut p = call(
                    client,
                    "awr_team_query",
                    json!({"protocol_version":1,"op":"work.prepare","work_id":"b-private"}),
                    false,
                )
                .await;
                if assigned {
                    member_command(&supervisor,"b-private","cross-dispatch","task.assign",json!({
                        "assignee_person_id":"member-consumer","expected_responsibility_version":p["data"]["responsibility"]["version"],
                    }),false).await;
                    p = call(
                        client,
                        "awr_team_query",
                        json!({"protocol_version":1,"op":"work.prepare","work_id":"b-private"}),
                        false,
                    )
                    .await;
                }
                let mut take = json!({"session_id":cross_session,"expected_session_version":"1",
                    "expected_responsibility_version":p["data"]["responsibility"]["version"],"expected_work_version":"0","ttl_seconds":600});
                let op = if assigned {
                    take["assignment_request_key"] =
                        p["data"]["responsibility"]["pending"]["transfer_request_key"].clone();
                    "task.accept_assignment"
                } else {
                    "task.claim_available"
                };
                assert_eq!(
                    member_command(
                        client,
                        "b-private",
                        "cross-blocked-take",
                        op,
                        take.clone(),
                        true
                    )
                    .await["code"],
                    "Unavailable"
                );
                let adopt_args = json!({"session_id":cross_session,"expected_session_version":"1",
                    "expected_responsibility_version":p["data"]["responsibility"]["version"],
                    "export_id":exported["receipt"]["data"]["export_id"],"expected_export_version":exported["receipt"]["data"]["export_version"],
                    "expected_disclosure_sha256":exported["receipt"]["data"]["disclosure_sha256"],
                    "expected_adoption_version":p["data"]["adopted_dependencies"][0]["adoption_version"]});
                assert_eq!(
                    member_command(
                        &consumer,
                        "b-private",
                        "reader-cannot-adopt",
                        "delivery.adopt",
                        adopt_args.clone(),
                        true
                    )
                    .await["code"],
                    "Forbidden"
                );
                let request = serde_json::to_value(command(
                    &p,
                    "adopt-approved-artifact",
                    "delivery.adopt",
                    adopt_args,
                ))
                .unwrap();
                let adopted = call(client, "awr_team_command", request.clone(), false).await;
                assert_eq!(adopted["receipt"]["data"]["adopted"], true);
                assert_eq!(adopted["execution_authorized"], false);
                let inspected = call(client,"awr_team_query",json!({"protocol_version":1,"op":"command.inspect","work_id":"b-private","request_id":"adopt-approved-artifact"}),false).await;
                assert_eq!(inspected["data"]["receipt"], adopted["receipt"]);
                let replay = call(client, "awr_team_command", request, false).await;
                assert_eq!(replay["receipt"], adopted["receipt"]);
                assert_eq!(replay["execution_authorized"], false);
                let ready = call(
                    client,
                    "awr_team_query",
                    json!({"protocol_version":1,"op":"work.prepare","work_id":"b-private"}),
                    false,
                )
                .await;
                assert_eq!(ready["data"]["context_complete"], true);
                assert_eq!(
                    ready["data"]["adopted_dependencies"][0]["receipt_id"],
                    finalized["receipt_id"]
                );
                assert_eq!(
                    call(client, "awr_team_query", args.clone(), false).await["data"]["adopted"],
                    true
                );
                assert_eq!(
                    call(
                        client,
                        "awr_team_query",
                        json!({"protocol_version":1,"op":"work.snapshot","work_id":"a"}),
                        true
                    )
                    .await["code"],
                    "Forbidden"
                );
                cross_claim = member_command(client, "b-private", "cross-take", op, take, false)
                    .await["receipt"]["data"]
                    .clone();
            }
            if !adopt {
                let revoke=member_command(&supervisor,"a","revoke-approved-artifact","delivery.export.revoke",json!({"session_id":sessions[1],"expected_session_version":"1",
                "export_id":exported["receipt"]["data"]["export_id"],"expected_export_version":"1"}),false).await;
                assert_eq!(revoke["receipt"]["data"]["status"], "revoked");
                let replay = call(&supervisor, "awr_team_command", request, false).await;
                assert_eq!(replay["receipt"], exported["receipt"]);
                assert_eq!(replay["execution_authorized"], false);
                assert_eq!(
                    call(&consumer, "awr_team_query", args, true).await["code"],
                    "Forbidden"
                );
            }
            consumer.cancel().await.unwrap();
        }
        if work == "a" {
            upstream = finalized["receipt_id"].clone();
        } else {
            let links = admin.query("SELECT predecessor_work_id,predecessor_completion_id FROM awr_team.completion_dependencies WHERE completion_id=$1",
                &[&finalized["receipt_id"].as_str().unwrap()]).await.unwrap();
            assert_eq!(links.len(), 1);
            assert_eq!(links[0].get::<_, String>(0), "a");
            assert_eq!(links[0].get::<_, String>(1), upstream.as_str().unwrap());
        }
    }
    if let Some(client) = adoption_client {
        client.cancel().await.unwrap();
    }
    author.cancel().await.unwrap();
    reviewer.cancel().await.unwrap();
    supervisor.cancel().await.unwrap();
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "The guard serializes the shared PostgreSQL fixture for this entire async test."
)]
async fn workspace_declaration_mcp_refuses_malformed_contracts_and_unprivileged_planners() {
    use awr_team::{ExecutionSettlementMode, ExecutionSettlementPolicy as Policy};
    let (_g, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    admin.batch_execute("UPDATE awr_team.project_memberships SET role='maintainer',membership_version=membership_version+1 WHERE actor_id='agent'").await.unwrap();
    let server = start(store).await;
    let planner = connect(&server, A).await;
    let employee = connect(&server, B).await;
    let mut task = draft("SIMULATED-1");
    task.workstream = Some("alpha".into());
    task.completion_policy = Policy::SIMULATED_MEMBER_COMPLETION_POLICY.into();
    task.execution_settlement = Some(Policy {
        mode: ExecutionSettlementMode::IndependentWorkspaceV1,
        workspace_id: "workspace-a".into(),
    });
    task.verification_requirements = Some(vec!["Run persistence regressions".into()]);
    let change = json!(DraftChange {
        op: DraftOpKind::CreateTask,
        before: None,
        after: task
    });
    let body = json!({"protocol_version":1,"request_id":"workspace-employee-draft","mode":"create","changes":[change],
        "allowed_spec_roots":["specs"],"project_goal_keys":["delivery"],"self_approve_policy":OrdinaryPlanningSelfApprovePolicy::ordinary_default()});
    call(&employee, "awr_team_planning_draft", body.clone(), true).await;
    for (index, invalid) in [
        json!(null), json!({"mode":"unknown","workspace_id":"workspace-a"}),
        json!({"mode":"independent_workspace_v1","workspace_id":"/tmp/source"}),
        json!({"mode":"independent_workspace_v1","workspace_id":"workspace-a","review_authorized":true}),
    ].into_iter().enumerate() {
        let mut malformed = body.clone();
        malformed["request_id"] = json!(format!("workspace-invalid-{index}"));
        malformed["changes"][0]["after"]["execution_settlement"] = invalid;
        call(&planner,"awr_team_planning_draft",malformed,true).await;
    }
    for (index, missing) in [
        "execution_settlement",
        "scope_paths",
        "verification_requirements",
    ]
    .into_iter()
    .enumerate()
    {
        let mut incomplete = body.clone();
        incomplete["request_id"] = json!(format!("workspace-incomplete-{index}"));
        if missing == "scope_paths" {
            incomplete["changes"][0]["after"][missing] = json!([]);
        } else {
            incomplete["changes"][0]["after"]
                .as_object_mut()
                .unwrap()
                .remove(missing);
        }
        call(&planner, "awr_team_planning_draft", incomplete, true).await;
    }
    let count: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.planning_candidates", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    planner.cancel().await.unwrap();
    employee.cancel().await.unwrap();
}

#[tokio::test]
async fn storage_failure_http_mcp_and_original_request_recovery() {
    let (_g, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    let root = std::env::temp_dir().join(format!("awr-planning-storage-{}", common::nonce(0)));
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let definitions: Vec<_> = [
        ("00000000000000000000000001", "alpha"),
        ("00000000000000000000000002", "private-beta"),
    ]
    .into_iter()
    .map(|(id, key)| {
        json!({
            "id": id, "external_key": key, "title": key, "state": "active",
            "authority_version": 1, "goal_keys": [key], "acceptance_contracts": []
        })
    })
    .collect();
    let works: Vec<_> = [
        ("a", "alpha", vec![]),
        ("b-private", "private-beta", vec![]),
        ("c", "alpha", vec!["b-private"]),
    ]
    .into_iter()
    .map(|(id, stream, deps)| {
        json!({
            "id": id, "title": id, "status": "planned", "workstream": stream,
            "goals": [stream], "acceptance": ["verified"], "paths": ["src"], "depends_on": deps
        })
    })
    .collect();
    let before = serde_json::to_vec(&json!({
        "workstreams": {"version": 1, "definitions": definitions},
        "goals": [{"id":"alpha","title":"Alpha","status":"active"},
                  {"id":"private-beta","title":"Private","status":"active"}],
        "work_items": works
    }))
    .unwrap();
    let ledger = root.join("ledger.yaml");
    std::fs::write(&ledger, &before).unwrap();
    // Register only this test's temporary source against its isolated fixture.
    let binding = json!({"kind":"server_directory","locator":root,
                         "ledger_relative_path":"ledger.yaml"});
    admin
        .execute(
            "UPDATE awr_team.source_snapshots s
         SET source_ref_json=jsonb_set(s.source_ref_json,'{sole_source}',$3)
         FROM awr_team.projects p
         WHERE p.tenant_id=$1 AND p.id=$2 AND s.tenant_id=p.tenant_id
           AND s.project_id=p.id AND s.id=p.active_snapshot_id",
            &[&TENANT, &PROJECT, &binding],
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let mut after = draft("NEW-1");
    after.workstream = Some("alpha".into());
    let created = call(
        &client,
        "awr_team_planning_draft",
        json!({
            "protocol_version":1, "request_id":"storage-draft", "mode":"create",
            "changes":[DraftChange {op:DraftOpKind::CreateTask,before:None,after}],
            "allowed_spec_roots":["specs"], "project_goal_keys":["delivery"],
            "self_approve_policy":OrdinaryPlanningSelfApprovePolicy::ordinary_default()
        }),
        false,
    )
    .await;
    let candidate = &created["result"]["candidate_id"];
    let digest = &created["result"]["candidate_digest"];
    call(
        &client,
        "awr_team_planning_approve",
        json!({
            "protocol_version":1,"request_id":"storage-approve",
            "candidate_id":candidate,"candidate_digest":digest
        }),
        false,
    )
    .await;
    let body = json!({
        "protocol_version":1,"request_id":"storage-activate",
        "candidate_id":candidate,"candidate_digest":digest,
        "activate":true,"impact_proven":true
    });
    // The guarded writer uses a unique temporary name. Make the actual source
    // read-only to exercise its recoverable replacement failure on every host.
    let permissions = std::fs::metadata(&ledger).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&ledger, readonly).unwrap();
    let failed = call(&client, "awr_team_planning_publish", body.clone(), true).await;
    assert_eq!(failed["code"], "SourceStorageUnavailable");
    assert!(!failed.to_string().contains(root.to_str().unwrap()));
    assert!(
        failed["next_step"]
            .as_str()
            .unwrap()
            .contains("planning.outcome")
    );
    // HTTP uses 503; MCP uses isError with the same bounded structured body.
    let http_result = http()
        .post(format!("{}/one/planning/publish", server.url))
        .bearer_auth(A)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        http_result.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(http_result.json::<Value>().await.unwrap(), failed);
    assert_eq!(std::fs::read(&ledger).unwrap(), before);
    let outcome_args = json!({"protocol_version":1,"request_id":"storage-activate"});
    let unknown = call(
        &client,
        "awr_team_planning_outcome",
        outcome_args.clone(),
        false,
    )
    .await;
    assert_eq!(unknown["already_recorded"], false);
    assert!(unknown["result"].is_null());
    assert_eq!(unknown["writeback"]["phase"], "validated");
    assert_eq!(unknown["writeback"]["pending"], true);
    assert_eq!(unknown["writeback"]["applied"], false);
    assert_eq!(unknown["writeback"]["original_intent_bound"], true);
    let reserved = admin
        .query_one(
            "SELECT c.request_hash,c.status,j.phase FROM awr_team.planning_command_receipts c
         JOIN awr_team.planning_writeback_journals j USING(tenant_id,project_id,request_id)
         WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.request_id='storage-activate'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let original_hash: String = reserved.get(0);
    assert_eq!(reserved.get::<_, String>(1), "reserved");
    assert_eq!(reserved.get::<_, String>(2), "validated");
    let mut changed = body.clone();
    changed["impact_proven"] = json!(false);
    let conflict = call(&client, "awr_team_planning_publish", changed, true).await;
    assert_eq!(conflict["code"], "IdempotencyConflict");
    std::fs::set_permissions(&ledger, permissions).unwrap();
    let resumed = call(&client, "awr_team_planning_publish", body.clone(), false).await;
    assert_eq!(resumed["already_recorded"], false);
    assert_eq!(resumed["request_hash"], original_hash);
    assert!(resumed["result"]["activation"]["activated_snapshot_id"].is_string());
    let replay = call(&client, "awr_team_planning_publish", body, false).await;
    assert_eq!(replay["already_recorded"], true);
    let completed = call(&client, "awr_team_planning_outcome", outcome_args, false).await;
    assert_eq!(completed["already_recorded"], true);
    assert_eq!(completed["request_hash"], original_hash);
    assert_eq!(completed["result"]["result"], resumed["result"]);
    let source = std::fs::read_to_string(&ledger).unwrap();
    assert_eq!(source.matches("id: NEW-1").count(), 1);
    let receipts: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.planning_publish_receipts
         WHERE tenant_id=$1 AND project_id=$2 AND candidate_id=$3",
            &[&TENANT, &PROJECT, &candidate.as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(receipts, 1);
    std::fs::remove_dir_all(root).unwrap();
}

fn grow_registered_ledger(root: &std::path::Path, total_tasks: usize, detail_bytes: usize) {
    let path = root.join("ledger.yaml");
    let mut ledger: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let works = ledger["work_items"].as_array_mut().unwrap();
    for index in works.len()..total_tasks {
        works.push(json!({
            "id":format!("SYNTHETIC-{index:04}"),
            "title":format!("Synthetic package limit task {index:04}"),
            "status":"planned",
            "workstream":"alpha",
            "goals":["alpha"],
            "acceptance":[format!("Synthetic acceptance {index:04}: {}", "x".repeat(detail_bytes))],
            "paths":[format!("src/synthetic/{index:04}")],
            "depends_on":[]
        }));
    }
    let bytes = serde_json::to_vec(&ledger).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let location = awr_source::SoleSourceLocation::server_directory(root, "ledger.yaml").unwrap();
    let package = awr_source::prepare_publish_from_ledger_bytes(
        &location,
        root,
        &bytes,
        PROJECT,
        &awr_source::PublishPrepOptions::default(),
    )
    .unwrap();
    let workstreams = package
        .files
        .iter()
        .find(|file| file.path == "workstreams.json")
        .unwrap();
    eprintln!(
        "synthetic activation package: tasks={total_tasks}, ledger={}, workstreams={}",
        bytes.len(),
        workstreams.bytes.len()
    );
    assert!(
        workstreams.bytes.len() > awr_team_pg::MAX_FILE_BYTES,
        "the reproduction must exceed the old upload-only per-file limit: actual={}",
        workstreams.bytes.len()
    );
}

// The registered server-directory fixture uses POSIX-only sole-source paths.
#[cfg(unix)]
#[tokio::test]
async fn generated_package_above_upload_file_limit_activates_through_http_and_mcp() {
    let (_g, admin, db, read) = setup().await;
    enable_writes(&admin).await;
    let source =
        awr_team_pg::SourceStore::from_config(common::with_app_role(&common::test_config(), &db));
    let bound = registered_planning_source(&source).await;
    grow_registered_ledger(&bound.root, 605, 1_200);
    let server = start(read).await;
    // This checks package capacity and exact replay, including a full rebuild
    // of 605 tasks in debug mode. Keep ordinary requests on the short timeout.
    let package_http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap();
    let client = connect_with_http(&server, A, package_http).await;
    let selection = reviewed_mcp_draft(&client, "SIZE-ACTIVATION").await;
    let body = json!({"protocol_version":1,"request_id":"generated-package-size-activation",
        "candidate_id":selection["candidate_id"],"candidate_digest":selection["candidate_digest"],
        "activate":true,"impact_proven":true});
    let mcp = client
        .call_tool(
            CallToolRequestParams::new("awr_team_planning_publish".to_owned())
                .with_arguments(body.as_object().unwrap().clone()),
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let response = http()
        .post(format!("{}/one/planning/publish", server.url))
        .bearer_auth(A)
        .json(&body)
        .send()
        .await
        .unwrap();
    let http_status = response.status();
    let http = response.json::<Value>().await.unwrap();
    assert_eq!(
        http_status,
        reqwest::StatusCode::OK,
        "mcp={mcp}, http={http}"
    );
    assert!(
        mcp["result"]["activation"]["activated_snapshot_id"].is_string(),
        "mcp={mcp}, http={http}"
    );
    assert_eq!(http["already_recorded"], true);
    assert_eq!(http["result"], mcp["result"]);
    let prepared = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.prepare","work_id":"SIZE-ACTIVATION"}),
        false,
    )
    .await;
    assert_eq!(prepared["data"]["work_id"], "SIZE-ACTIVATION");
    client.cancel().await.unwrap();
}

// This measurement uses the same POSIX-only registered source fixture.
#[cfg(unix)]
#[tokio::test]
#[ignore = "expensive synthetic package capacity measurement; run explicitly"]
async fn generated_package_activation_measurements() {
    Box::pin(measure_generated_package_activations()).await;
}

async fn measure_generated_package_activations() {
    for (label, target, tasks) in [
        ("1 MiB", 1024 * 1024, 605),
        ("4 MiB", 4 * 1024 * 1024, 2_400),
        ("16 MiB", 16 * 1024 * 1024, 9_544),
    ] {
        let (_g, admin, db, read) = setup().await;
        enable_writes(&admin).await;
        let source = awr_team_pg::SourceStore::from_config(common::with_app_role(
            &common::test_config(),
            &db,
        ));
        let bound = registered_planning_source(&source).await;
        grow_registered_ledger(&bound.root, tasks, 1_200);
        let server = start(read).await;
        let client = connect(&server, A).await;
        let selection = reviewed_mcp_draft(&client, &format!("MEASURE-{tasks}")).await;
        let request: awr_team_pg::PlanningPublishRequest = serde_json::from_value(json!({
            "protocol_version":1,"request_id":format!("measure-generated-{tasks}"),
            "candidate_id":selection["candidate_id"],"candidate_digest":selection["candidate_digest"],
            "activate":true,"impact_proven":true
        }))
        .unwrap();
        let started = std::time::Instant::now();
        let result = source
            .planning_publish(TENANT, PROJECT, A, &request)
            .await
            .unwrap();
        let elapsed_ms = started.elapsed().as_millis();
        let snapshot = result["result"]["activation"]["activated_snapshot_id"]
            .as_str()
            .unwrap();
        let row = admin
            .query_one(
                "SELECT pg_column_size(s), octet_length(s.source_ref_json::text),
                        pg_column_size(s.source_ref_json)
                 FROM awr_team.source_snapshots s
                 WHERE s.tenant_id=$1 AND s.project_id=$2 AND s.id=$3",
                &[&TENANT, &PROJECT, &snapshot],
            )
            .await
            .unwrap();
        let ledger = std::fs::read(bound.root.join("ledger.yaml")).unwrap();
        let location =
            awr_source::SoleSourceLocation::server_directory(&bound.root, "ledger.yaml").unwrap();
        let package = awr_source::prepare_publish_from_ledger_bytes(
            &location,
            &bound.root,
            &ledger,
            PROJECT,
            &awr_source::PublishPrepOptions::default(),
        )
        .unwrap();
        let workstreams = package
            .files
            .iter()
            .find(|file| file.path == "workstreams.json")
            .unwrap()
            .bytes
            .len();
        let package_bytes: usize = package.files.iter().map(|file| file.bytes.len()).sum();
        if target == 16 * 1024 * 1024 {
            assert!(workstreams <= target, "{label}: {workstreams}");
        } else {
            assert!(workstreams > target, "{label}: {workstreams}");
        }
        eprintln!(
            "PACKAGE_MEASUREMENT label={label} tasks={} ledger_bytes={} workstreams_bytes={workstreams} package_bytes={package_bytes} activation_ms={elapsed_ms} snapshot_row_pg_column_size_bytes={} snapshot_source_ref_json_bytes={} snapshot_source_ref_pg_column_size_bytes={}",
            tasks + 1,
            ledger.len(),
            row.get::<_, i32>(0),
            row.get::<_, i32>(1),
            row.get::<_, i32>(2),
        );
        client.cancel().await.unwrap();
    }
}

struct RegisteredPlanningSource {
    root: std::path::PathBuf,
}
impl Drop for RegisteredPlanningSource {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
async fn registered_planning_source(source: &awr_team_pg::SourceStore) -> RegisteredPlanningSource {
    let root = std::env::temp_dir().join(format!("awr-mcp-writeback-{}", common::nonce(0)));
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let definitions:Vec<_>=[("00000000000000000000000001","alpha"),("00000000000000000000000002","private-beta")]
        .into_iter().map(|(id,key)|json!({"id":id,"external_key":key,"title":key,"state":"active","authority_version":1,"goal_keys":[key],"acceptance_contracts":[]})).collect();
    let works: Vec<_> = [
        ("a", "alpha", vec![]),
        ("b-private", "private-beta", vec![]),
        ("c", "alpha", vec!["b-private"]),
    ]
    .into_iter()
    .map(|(id, stream, deps)| {
        json!({"id":id,"title":id,"status":"planned","workstream":stream,
            "goals":[stream],"acceptance":["verified"],"paths":["src"],"depends_on":deps})
    })
    .collect();
    let bytes=serde_json::to_vec(&json!({"workstreams":{"version":1,"definitions":definitions},
        "goals":[{"id":"alpha","title":"Alpha","status":"active"},{"id":"private-beta","title":"Private","status":"active"}],"work_items":works})).unwrap();
    std::fs::write(root.join("ledger.yaml"), &bytes).unwrap();
    let location = awr_source::SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
    let package = awr_source::prepare_publish_from_ledger_bytes(
        &location,
        &root,
        &bytes,
        PROJECT,
        &awr_source::PublishPrepOptions::default(),
    )
    .unwrap();
    let (candidate, _) = source
        .ingest_publish_candidate(awr_team_pg::IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "agent".into(),
            parser_version: package.parser_version,
            files: package
                .files
                .into_iter()
                .map(|f| awr_team_pg::SourceFile {
                    path: f.path,
                    bytes: f.bytes,
                })
                .collect(),
        })
        .await
        .unwrap();
    source
        .approve(
            TENANT,
            PROJECT,
            &candidate.proposal_id,
            "reviewer",
            &candidate.manifest_digest,
        )
        .await
        .unwrap();
    source
        .activate_workstreams(
            TENANT,
            PROJECT,
            "agent",
            &candidate.proposal_id,
            &awr_team::SourceActivationPlan {
                candidate_digest: candidate.manifest_digest.clone(),
                approved_candidate_digest: candidate.manifest_digest,
                parser_version: candidate.parser_version,
                expected_authority_epoch: candidate.base_epoch,
            },
        )
        .await
        .unwrap();
    RegisteredPlanningSource { root }
}
async fn reviewed_mcp_draft(client: &Client, key: &str) -> Value {
    let mut after = draft(key);
    after.workstream = Some("alpha".into());
    after.goals = vec!["alpha".into()];
    let created=call(client,"awr_team_planning_draft",json!({"protocol_version":1,"request_id":format!("draft-{key}"),"mode":"create",
        "changes":[DraftChange {op:DraftOpKind::CreateTask,before:None,after}],"allowed_spec_roots":["specs"],
        "project_goal_keys":["alpha"],"self_approve_policy":OrdinaryPlanningSelfApprovePolicy::ordinary_default()}),false).await;
    let selection = created["result"].clone();
    call(
        client,
        "awr_team_planning_approve",
        json!({"protocol_version":1,"request_id":format!("approve-{key}"),
        "candidate_id":selection["candidate_id"],"candidate_digest":selection["candidate_digest"]}),
        false,
    )
    .await;
    selection
}
async fn mcp_activation_facts(admin: &tokio_postgres::Client) -> (String, i64, i64, i64) {
    let row=admin.query_one("SELECT active_snapshot_id,authority_epoch,
        (SELECT count(*) FROM awr_team.events WHERE tenant_id=$1 AND project_id=$2 AND event_type='source.activated'),
        (SELECT count(*) FROM awr_team.planning_activation_receipts WHERE tenant_id=$1 AND project_id=$2)
        FROM awr_team.projects WHERE tenant_id=$1 AND id=$2", &[&TENANT,&PROJECT]).await.unwrap();
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

#[tokio::test]
async fn authenticated_mcp_queries_real_durable_phases_and_resumes_after_service_restart() {
    Box::pin(mcp_writeback_restart_cases()).await;
}

// Keep the compound source/service workflow off the test thread's small stack.
async fn mcp_writeback_restart_cases() {
    for (boundary, phase, completed) in [
        ("after_intent", "validated", false),
        ("after_source_write", "validated", false),
        ("after_source_written", "source_written", false),
        ("after_pg_activating", "pg_activating", false),
        ("before_final_commit", "pg_activating", false),
        ("after_final_commit", "completed", true),
    ] {
        eprintln!("Testing durable MCP writeback boundary: {boundary}");
        let (_g, admin, db, read) = Box::pin(setup()).await;
        enable_writes(&admin).await;
        let source = awr_team_pg::SourceStore::from_config(common::with_app_role(
            &common::test_config(),
            &db,
        ));
        let bound = Box::pin(registered_planning_source(&source)).await;
        let server = Box::pin(start(read)).await;
        let client = connect(&server, A).await;
        let selection = reviewed_mcp_draft(&client, "NEW-RECOVERY").await;
        let body = json!({"protocol_version":1,"request_id":"mcp-original-activation",
            "candidate_id":selection["candidate_id"],"candidate_digest":selection["candidate_digest"],"activate":true,"impact_proven":true});
        let req: awr_team_pg::PlanningPublishRequest =
            serde_json::from_value(body.clone()).unwrap();
        let baseline = mcp_activation_facts(&admin).await;
        // Fault injection calls the same authenticated command path; it does
        // not create journal rows, receipts, affected sets or activation facts.
        let error =
            Box::pin(source.planning_publish_abort_for_test(TENANT, PROJECT, A, &req, boundary))
                .await
                .unwrap_err();
        assert!(
            matches!(error,awr_team_pg::PgError::Protocol(ref text) if text.contains("injected")),
            "{boundary}: {error:?}"
        );
        let intent: Value = admin
            .query_one(
                "SELECT intent_json FROM awr_team.planning_writeback_journals WHERE request_id=$1",
                &[&req.request_id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            intent["planning_request"],
            serde_json::to_value(&req).unwrap()
        );
        assert_eq!(
            intent["registered_source"]["locator"],
            bound.root.to_str().unwrap()
        );
        client.cancel().await.unwrap();
        drop(server);
        let restarted =
            WorkstreamReadStore::from_config(common::with_app_role(&common::test_config(), &db));
        let server = Box::pin(start(restarted)).await;
        let client = connect(&server, A).await;
        let outcome = call(
            &client,
            "awr_team_planning_outcome",
            json!({"protocol_version":1,"request_id":req.request_id}),
            false,
        )
        .await;
        assert_eq!(outcome["already_recorded"], false);
        assert!(outcome["result"].is_null());
        assert_eq!(outcome["writeback"]["phase"], phase);
        assert_eq!(outcome["writeback"]["pending"], !completed);
        assert_eq!(outcome["writeback"]["applied"], completed);
        assert!(!outcome.to_string().contains(bound.root.to_str().unwrap()));
        let bytes = std::fs::read(bound.root.join("ledger.yaml")).unwrap();
        let different = connect(&server, B).await;
        let denied = call(&different, "awr_team_planning_publish", body.clone(), true).await;
        assert_eq!(denied["code"], "IdempotencyConflict");
        different.cancel().await.unwrap();
        let mut changed = body.clone();
        changed["stopped_work_ids"] = json!(["a"]);
        assert_eq!(
            call(&client, "awr_team_planning_publish", changed, true).await["code"],
            "IdempotencyConflict"
        );
        assert_eq!(
            std::fs::read(bound.root.join("ledger.yaml")).unwrap(),
            bytes
        );
        let recovered = call(&client, "awr_team_planning_publish", body.clone(), false).await;
        let receipt = source
            .get_planning_activation_receipt(TENANT, PROJECT, A, &req.request_id)
            .await
            .unwrap()
            .unwrap();
        let final_facts = mcp_activation_facts(&admin).await;
        assert_eq!(
            (final_facts.1, final_facts.2, final_facts.3),
            (baseline.1 + 1, baseline.2 + 1, baseline.3 + 1)
        );
        assert_eq!(receipt["activated_snapshot_id"], final_facts.0);
        let replay = call(&client, "awr_team_planning_publish", body.clone(), false).await;
        assert_eq!(replay["already_recorded"], true);
        assert_eq!(replay["result"], recovered["result"]);
        assert_eq!(mcp_activation_facts(&admin).await, final_facts);
        assert_eq!(
            std::fs::read_to_string(bound.root.join("ledger.yaml"))
                .unwrap()
                .matches("id: NEW-RECOVERY")
                .count(),
            1
        );
        let final_outcome = call(
            &client,
            "awr_team_planning_outcome",
            json!({"protocol_version":1,"request_id":req.request_id}),
            false,
        )
        .await;
        assert_eq!(final_outcome["already_recorded"], true);
        if completed {
            let bytes = std::fs::read(bound.root.join("ledger.yaml")).unwrap();
            let fingerprint = receipt["after_fingerprint"].as_str().unwrap();
            admin.execute(
                "UPDATE awr_team.planning_activation_receipts SET after_fingerprint=$2 WHERE request_id=$1",
                &[&req.request_id, &"changed-confirmation"],
            ).await.unwrap();
            let diagnostic = source
                .get_planning_writeback_status(TENANT, PROJECT, A, &req.request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(diagnostic["applied"], false);
            let inconsistent = call(
                &client,
                "awr_team_planning_outcome",
                json!({"protocol_version":1,"request_id":req.request_id}),
                false,
            )
            .await;
            assert_eq!(inconsistent["already_recorded"], false);
            assert!(inconsistent["result"].is_null());
            assert_eq!(inconsistent["writeback"]["applied"], false);
            let refused = call(&client, "awr_team_planning_publish", body.clone(), true).await;
            // Corrupt internal source provenance remains unavailable on the wire.
            assert_eq!(refused["code"], "Unavailable");
            assert!(matches!(
                Box::pin(source.planning_publish(TENANT, PROJECT, A, &req)).await,
                Err(awr_team_pg::PgError::SourceDivergence)
            ));
            assert_eq!(
                std::fs::read(bound.root.join("ledger.yaml")).unwrap(),
                bytes
            );
            assert_eq!(mcp_activation_facts(&admin).await, final_facts);
            admin.execute(
                "UPDATE awr_team.planning_activation_receipts SET after_fingerprint=$2 WHERE request_id=$1",
                &[&req.request_id, &fingerprint],
            ).await.unwrap();
            let restored = call(&client, "awr_team_planning_publish", body, false).await;
            assert_eq!(restored["already_recorded"], true);
            assert_eq!(restored["result"], recovered["result"]);
        }
        client.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn mcp_explicit_publication_must_match_the_complete_candidate_selection() {
    Box::pin(mcp_publication_selection_case()).await;
}

async fn mcp_publication_selection_case() {
    let (_g, admin, db, read) = Box::pin(setup()).await;
    enable_writes(&admin).await;
    let source =
        awr_team_pg::SourceStore::from_config(common::with_app_role(&common::test_config(), &db));
    let bound = Box::pin(registered_planning_source(&source)).await;
    let server = Box::pin(start(read)).await;
    let client = connect(&server, A).await;
    let first = reviewed_mcp_draft(&client, "FIRST").await;
    let second = reviewed_mcp_draft(&client, "SECOND").await;
    let publication=call(&client,"awr_team_planning_publish",json!({"request_id":"second-publish",
        "candidate_id":second["candidate_id"],"candidate_digest":second["candidate_digest"],"activate":false}),false).await;
    let receipt = &publication["result"]["publish"]["receipt_id"];
    let baseline = mcp_activation_facts(&admin).await;
    let bytes = std::fs::read(bound.root.join("ledger.yaml")).unwrap();
    for (i, id, digest) in [
        (
            0,
            first["candidate_id"].clone(),
            first["candidate_digest"].clone(),
        ),
        (
            1,
            second["candidate_id"].clone(),
            first["candidate_digest"].clone(),
        ),
    ] {
        let response=call(&client,"awr_team_planning_publish",json!({"request_id":format!("mismatched-selection-{i}"),
            "candidate_id":id,"candidate_digest":digest,"publish_receipt_id":receipt,"activate":true,"impact_proven":true}),true).await;
        assert_eq!(response["code"], "IdempotencyConflict");
        assert_eq!(mcp_activation_facts(&admin).await, baseline);
        assert_eq!(
            std::fs::read(bound.root.join("ledger.yaml")).unwrap(),
            bytes
        );
    }
    client.cancel().await.unwrap();
}

// A person's second agent is a different execution identity, not a second
// planning reviewer. Exercise the same scope correction through the MCP server.
async fn member_grants(
    admin: &tokio_postgres::Client,
    authorizations: &awr_team_pg::AuthorizationStore,
) {
    admin.batch_execute("
        UPDATE awr_team.actors SET kind='agent' WHERE tenant_id='reader-tenant';
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
            VALUES('reader-tenant','assistant','agent','Assistant','active');
        UPDATE awr_team.project_memberships SET role='maintainer',membership_version=membership_version+1;
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
            VALUES('reader-tenant','reader-project','assistant','maintainer');
        INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES
            ('reader-tenant','reader-project','lee','Lee','active'),
            ('reader-tenant','reader-project','sam','Sam','active');
        UPDATE awr_team.workstream_grants SET actor_id='reviewer' WHERE client_id='cli-b';
    ").await.unwrap();
    for (actor, client, person, actions) in [
        (
            "agent",
            "cli-a",
            "lee",
            json!(["inspect", "edit_planning", "publish_planning"]),
        ),
        (
            "assistant",
            "unscoped",
            "lee",
            json!(["inspect", "approve_planning"]),
        ),
        (
            "reviewer",
            "cli-b",
            "sam",
            json!(["inspect", "approve_planning"]),
        ),
    ] {
        let binding = format!("binding-{actor}");
        admin
            .execute(
                "UPDATE awr_team.credentials SET actor_id=$1 WHERE client_id=$2",
                &[&actor, &client],
            )
            .await
            .unwrap();
        admin.execute("INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
            VALUES($1,$2,$3,$4,$5,'active')", &[&TENANT,&PROJECT,&binding,&person,&actor]).await.unwrap();
        for stream in [1, 2] {
            admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
                VALUES($1,$2,$3,$4,$5,1,true,true)
                ON CONFLICT(tenant_id,project_id,actor_id,client_id,workstream_id)
                DO UPDATE SET can_read=true,can_write=true,grant_version=awr_team.workstream_grants.grant_version+1",
                &[&TENANT,&PROJECT,&actor,&client,&awr_core::Id::from(stream).to_string()]).await.unwrap();
        }
        authorizations.issue(TENANT, PROJECT, &awr_core::IssueAuthorizationRequest {
            request_key:format!("issue-{actor}"),
            authorization:serde_json::from_value(json!({
                "id":format!("grant-{actor}"), "authorizer_person_id":"lee","responsible_person_id":person,
                "subject_kind":"agent","subject_id":actor,"client_id":client,"binding_id":binding,
                "actions":actions,"scope":{"kind":"project","project_id":PROJECT},
                "status":"active","verifiable_capabilities":[],"self_reported_skill_hints":[],"created_at_ms":1000
            })).unwrap()
        }).await.unwrap();
    }
}

#[tokio::test]
async fn planning_scope_change_needs_another_member_when_self_approval_is_disabled() {
    Box::pin(member_scope_change(Some(false))).await;
}

#[tokio::test]
async fn planning_without_approval_authority_keeps_the_members_other_agent_out_by_default() {
    Box::pin(member_scope_change(None)).await;
}

#[tokio::test]
async fn approval_without_candidate_read_access_cannot_opt_into_self_approval() {
    Box::pin(member_scope_change(Some(true))).await;
}

async fn member_scope_change(requested: Option<bool>) {
    let (_guard, admin, db, read) = Box::pin(setup()).await;
    let config = common::with_app_role(&common::test_config(), &db);
    let source = awr_team_pg::SourceStore::from_config(config.clone());
    let bound = Box::pin(registered_planning_source(&source)).await;
    let authorizations = awr_team_pg::AuthorizationStore::from_config(config);
    Box::pin(member_grants(&admin, &authorizations)).await;
    if requested == Some(true) {
        // An approval grant without permission to inspect the candidate is
        // insufficient. The read grant of the editing delegation cannot be pooled.
        authorizations.issue(TENANT, PROJECT, &awr_core::IssueAuthorizationRequest {
            request_key:"approve-without-read".into(),
            authorization:serde_json::from_value(json!({
                "id":"partial", "authorizer_person_id":"lee","responsible_person_id":"lee",
                "subject_kind":"agent","subject_id":"agent","client_id":"cli-a","binding_id":"binding-agent",
                "actions":["approve_planning"],"scope":{"kind":"project","project_id":PROJECT},
                "status":"active","verifiable_capabilities":[],"self_reported_skill_hints":[],"created_at_ms":1001
            })).unwrap()
        }).await.unwrap();
    }
    Box::pin(check_legacy_approval(&source, &admin)).await;
    let server = start(read).await;
    let author = connect(&server, A).await;
    let other_agent = connect(&server, NONE).await;
    let reviewer = connect(&server, B).await;
    let prepare = json!({"protocol_version":1,"op":"work.prepare","work_id":"a"});
    let baseline = call(&author, "awr_team_query", prepare.clone(), false).await;
    let contract = &baseline["data"]["published_contract"];
    let mut before = draft("a");
    before.title = "a".into();
    before.workstream = Some("alpha".into());
    before.definition_state = DraftDefinitionState::Enabled;
    before.goals = serde_json::from_value(contract["goals"].clone()).unwrap();
    before.acceptance = serde_json::from_value(contract["acceptance"].clone()).unwrap();
    before.scope_paths = serde_json::from_value(contract["scope_paths"].clone()).unwrap();
    before.completion_policy = contract["completion_policy"].as_str().unwrap().into();
    let mut after = before.clone();
    after.scope_paths.push("tests".into());
    let mut request = json!({
        "protocol_version":1,"request_id":"extend-scope","mode":"create",
        "changes":[DraftChange{op:DraftOpKind::EditFields,before:Some(before),after}],
        "project_goal_keys":["alpha","private-beta"],"allowed_spec_roots":["src","tests"]
    });
    if let Some(allow) = requested {
        let mut policy = OrdinaryPlanningSelfApprovePolicy::ordinary_default();
        policy.allow_self_approve_ordinary = allow;
        request["self_approve_policy"] = json!(policy);
    }
    let created = call(&author, "awr_team_planning_draft", request.clone(), false).await;
    let effective = json!({
        "allow_self_approve_ordinary":false,
        "delivery_completion_policy":"independent_review"
    });
    assert_eq!(created["result"]["self_approve_policy"], effective);
    let repeated = call(&author, "awr_team_planning_draft", request.clone(), false).await;
    assert_eq!(repeated["result"], created["result"]);
    let id = &created["result"]["candidate_id"];
    let digest = &created["result"]["candidate_digest"];
    let approve = |request: &str| json!({"protocol_version":1,"request_id":request,"candidate_id":id,"candidate_digest":digest});
    let preview = call(
        &reviewer,
        "awr_team_planning_preview",
        json!({"protocol_version":1,"candidate_id":id}),
        false,
    )
    .await;
    assert_eq!(preview["diff"]["candidate_digest"], *digest);
    assert_eq!(preview["self_approve_policy"], effective);
    request["request_id"] = json!("original-intent");
    request["candidate_id"] = id.clone();
    let resumed = call(&author, "awr_team_planning_draft", request, false).await;
    assert_eq!(resumed["result"]["resumed"], true);
    assert_eq!(resumed["result"]["candidate_digest"], *digest);
    let unchanged = mcp_activation_facts(&admin).await;
    let denied = call(
        &other_agent,
        "awr_team_planning_approve",
        approve("same-member"),
        true,
    )
    .await;
    assert_eq!(denied["code"], "Forbidden");
    assert_eq!(mcp_activation_facts(&admin).await, unchanged);
    let pending = admin
        .query_one(
            "SELECT state,(SELECT count(*) FROM awr_team.planning_approvals WHERE candidate_id=$1)
         FROM awr_team.planning_candidates WHERE id=$1",
            &[&id.as_str().unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(pending.get::<_, String>(0), "drafting");
    assert_eq!(pending.get::<_, i64>(1), 0);
    let approved = call(
        &reviewer,
        "awr_team_planning_approve",
        approve("independent"),
        false,
    )
    .await;
    assert_eq!(approved["result"]["self_approved"], false);
    let replay = call(
        &reviewer,
        "awr_team_planning_approve",
        approve("independent"),
        false,
    )
    .await;
    assert_eq!(replay["result"], approved["result"]);
    let late = call(
        &other_agent,
        "awr_team_planning_approve",
        approve("another-request"),
        false,
    )
    .await;
    assert_eq!(late["result"]["code"], "PlanningCandidateClosed");
    assert_eq!(late["result"]["approval_written"], false);
    let facts = admin
        .query_one(
            "SELECT c.author_person_id,c.author_actor_id,c.author_client_id,
                a.approver_person_id,a.approver_actor_id,a.approver_client_id,a.candidate_digest
         FROM awr_team.planning_candidates c JOIN awr_team.planning_approvals a
           ON a.tenant_id=c.tenant_id AND a.project_id=c.project_id AND a.candidate_id=c.id
          AND a.draft_revision=c.draft_revision WHERE c.id=$1",
            &[&id.as_str().unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(
        (0..7)
            .map(|i| facts.get::<_, String>(i))
            .collect::<Vec<_>>(),
        [
            "lee",
            "agent",
            "cli-a",
            "sam",
            "reviewer",
            "cli-b",
            digest.as_str().unwrap()
        ]
    );
    let mut publish = approve("apply-scope");
    publish["activate"] = json!(true);
    publish["impact_proven"] = json!(true);
    let activated = call(&author, "awr_team_planning_publish", publish, false).await;
    assert!(activated["result"]["activation"]["activated_snapshot_id"].is_string());
    let prepared = call(&author, "awr_team_query", prepare, false).await;
    assert_ne!(
        prepared["data"]["contract_hash"],
        baseline["data"]["contract_hash"]
    );
    assert_eq!(
        prepared["data"]["published_contract"]["scope_paths"],
        json!(["src", "tests"])
    );
    assert!(
        std::fs::read_to_string(bound.root.join("ledger.yaml"))
            .unwrap()
            .contains("tests")
    );
}

// Seed the account-only identity fields of a pre-upgrade draft. Its creator
// must still be able to recover it, but publication needs independent evidence.
#[tokio::test]
async fn editing_an_ordinary_draft_pins_the_editor_and_keeps_the_initial_request() {
    let (_guard, admin, db, _) = Box::pin(setup()).await;
    let config = common::with_app_role(&common::test_config(), &db);
    let source = awr_team_pg::SourceStore::from_config(config.clone());
    let _bound = Box::pin(registered_planning_source(&source)).await;
    let authorizations = awr_team_pg::AuthorizationStore::from_config(config);
    Box::pin(member_grants(&admin, &authorizations)).await;
    // Sam has both permissions on one client, through two independent grants.
    authorizations.issue(TENANT, PROJECT, &awr_core::IssueAuthorizationRequest {
        request_key: "edit-grant".into(),
        authorization: serde_json::from_value(json!({
            "id":"grant-extra", "authorizer_person_id":"lee","responsible_person_id":"sam",
            "subject_kind":"agent","subject_id":"reviewer","client_id":"cli-b","binding_id":"binding-reviewer",
            "actions":["inspect","edit_planning"],"scope":{"kind":"project","project_id":PROJECT},
            "status":"active","verifiable_capabilities":[],"self_reported_skill_hints":[],"created_at_ms":1001
        })).unwrap()
    }).await.unwrap();
    let mut work = draft("review-scope");
    work.workstream = Some("alpha".into());
    let create = awr_team_pg::DraftCandidateCreate {
        changes: vec![DraftChange {
            op: DraftOpKind::CreateTask,
            before: None,
            after: work,
        }],
        suggestion_ids: vec![],
        allowed_spec_roots: vec!["specs".into()],
        project_goal_keys: vec!["delivery".into()],
        self_approve_policy: None,
        author_person_id: None,
        predetermined_candidate_id: Some("proposal".into()),
    };
    let original = source
        .create_planning_candidate(TENANT, PROJECT, B, &create)
        .await
        .unwrap();
    assert_eq!(
        original["self_approve_policy"]["allow_self_approve_ordinary"],
        true
    );
    let mut changes = create.changes.clone();
    changes[0].after.title = "Check regional availability".into();
    let edit = source
        .edit_planning_candidate(TENANT, PROJECT, A, "proposal", changes.clone())
        .await
        .unwrap();
    assert_eq!(
        edit["self_approve_policy"]["allow_self_approve_ordinary"],
        false
    );
    let resumed = source
        .create_planning_candidate(TENANT, PROJECT, B, &create)
        .await
        .unwrap();
    assert_eq!(resumed["resumed"], true);
    assert_eq!(resumed["candidate_digest"], edit["candidate_digest"]);
    assert_eq!(resumed["self_approve_policy"], edit["self_approve_policy"]);
    // Reassign the editing Agent. Lee's other Agent remains a contributor.
    admin
        .batch_execute(
            "UPDATE awr_team.person_agent_bindings SET person_id='sam' WHERE id='binding-agent'",
        )
        .await
        .unwrap();
    assert!(matches!(
        source
            .approve_planning_candidate(
                TENANT,
                PROJECT,
                NONE,
                "proposal",
                edit["candidate_digest"].as_str().unwrap(),
                None
            )
            .await,
        Err(awr_team_pg::PgError::Forbidden)
    ));
    changes[0].after.title = "Confirm availability with the regional office".into();
    let latest = source
        .edit_planning_candidate(TENANT, PROJECT, B, "proposal", changes)
        .await
        .unwrap();
    assert_eq!(latest["self_approve_policy"], edit["self_approve_policy"]);
    assert_ne!(latest["candidate_digest"], edit["candidate_digest"]);
}

async fn check_legacy_approval(source: &awr_team_pg::SourceStore, admin: &tokio_postgres::Client) {
    let mut task = draft("LEGACY");
    task.workstream = Some("alpha".into());
    let create = awr_team_pg::DraftCandidateCreate {
        changes: vec![DraftChange {
            op: DraftOpKind::CreateTask,
            before: None,
            after: task,
        }],
        suggestion_ids: vec![],
        allowed_spec_roots: vec!["specs".into()],
        project_goal_keys: vec!["delivery".into()],
        self_approve_policy: None,
        author_person_id: Some("agent".into()),
        predetermined_candidate_id: Some("legacy-plan".into()),
    };
    let candidate = source
        .create_planning_candidate(TENANT, PROJECT, A, &create)
        .await
        .unwrap();
    // An old permissive policy does not prove that the original writer
    // held a matching approval grant when this version was written.
    admin.batch_execute("UPDATE awr_team.planning_candidates SET author_person_id=author_actor_id,
        requested_allow_self_approve_ordinary=NULL,
        self_approve_policy_json=jsonb_set(self_approve_policy_json,'{allow_self_approve_ordinary}','true')
        WHERE id='legacy-plan';
        UPDATE awr_team.planning_candidate_history SET editor_person_id=NULL WHERE candidate_id='legacy-plan'").await.unwrap();
    let preview = source
        .preview_planning_candidate(TENANT, PROJECT, B, "legacy-plan")
        .await
        .unwrap();
    assert_eq!(
        preview["self_approve_policy"]["allow_self_approve_ordinary"],
        false
    );
    assert!(matches!(
        source
            .approve_planning_candidate(
                TENANT,
                PROJECT,
                NONE,
                "legacy-plan",
                candidate["candidate_digest"].as_str().unwrap(),
                None
            )
            .await,
        Err(awr_team_pg::PgError::Forbidden)
    ));
    let retry = source
        .create_planning_candidate(TENANT, PROJECT, A, &create)
        .await
        .unwrap();
    assert_eq!(retry["resumed"], true);
    assert_eq!(retry["candidate_digest"], candidate["candidate_digest"]);
    admin.batch_execute("INSERT INTO awr_team.planning_approvals
        (tenant_id,project_id,id,candidate_id,candidate_digest,draft_revision,approver_person_id,approver_actor_id,approver_client_id,self_approved)
        SELECT tenant_id,project_id,'legacy-approval',id,candidate_digest,draft_revision,'assistant','assistant','unscoped',false
        FROM awr_team.planning_candidates WHERE id='legacy-plan';
        UPDATE awr_team.planning_candidates SET state='approved' WHERE id='legacy-plan'").await.unwrap();
    assert!(matches!(
        source
            .publish_planning_candidate(
                TENANT,
                PROJECT,
                A,
                "legacy-plan",
                candidate["candidate_digest"].as_str().unwrap()
            )
            .await,
        Err(awr_team_pg::PgError::StaleApproval)
    ));
    let count:i64=admin.query_one("SELECT count(*) FROM awr_team.planning_publish_receipts WHERE candidate_id='legacy-plan'", &[]).await.unwrap().get(0);
    assert_eq!(count, 0);
}
