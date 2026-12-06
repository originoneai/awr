#![cfg(feature = "pg-tests")]
//! Synthetic SDK/HTTP regressions, not native team business acceptance.
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;
#[path = "../../awr-team-pg/tests/fixtures/manifest_codec.rs"]
mod manifest_codec;

use awr_server::service::{ProjectBinding, ServiceConfig};
use awr_team::delivery::*;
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
use sha2::{Digest, Sha256};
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
        projects: vec![
            ProjectBinding {
                key: "one".into(),
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
            },
            ProjectBinding {
                key: "other".into(),
                tenant_id: "other-tenant".into(),
                project_id: PROJECT.into(),
            },
        ],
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
    let transport = StreamableHttpClientTransport::with_client(
        http(),
        StreamableHttpClientTransportConfig::with_uri(format!("{}/one/mcp", server.url))
            .auth_header(token),
    );
    tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .unwrap()
        .unwrap()
}
async fn call(client: &Client, name: &str, args: Value, error: bool) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(result.is_error.unwrap_or(false), error, "{result:?}");
    result.structured_content.unwrap()
}
async fn request(
    server: &Server,
    alias: &str,
    token: &str,
    path: &str,
    args: &Value,
) -> (reqwest::StatusCode, Value) {
    let response = http()
        .post(format!("{}/{alias}/{path}", server.url))
        .bearer_auth(token)
        .json(args)
        .send()
        .await
        .unwrap();
    (response.status(), response.json().await.unwrap())
}
fn neutral(p: &Value, key: &str, op: &str, mut args: Value) -> Value {
    args["source_snapshot_id"] = p["source_snapshot_id"].clone();
    serde_json::to_value(command(p, key, op, args)).unwrap()
}
fn read(op: &str, key: Option<&str>) -> Value {
    let mut q = json!({"protocol_version":1,"op":op,"work_id":"a"});
    if let Some(key) = key {
        q["request_id"] = json!(key);
    }
    q
}
fn candidate(p: &Value) -> DeliveryCandidate {
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "sdk-artifact".into(),
            sha256: "e".repeat(64),
            byte_length: "12".into(),
            locator: "fixture://artifact/report".into(),
        }],
    };
    serde_json::from_value(json!({"binding":{
        "tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":p["workstream_id"],
        "work_id":"a","candidate_id":"sdk-candidate","candidate_version":"1","contract_hash":p["data"]["contract_hash"],
        "manifest_digest":manifest.digest().unwrap(),"source_revision":null,"required_checks":["report"],
        "target":{"resource":"fixture://sdk-artifacts","reference":null,"precondition":{"kind":"missing"}}
    },"manifest":manifest})).unwrap()
}

#[tokio::test]
async fn neutral_sdk_http_parity_reconnect_and_discovery_preserve_domain_receipts() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a'",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let tools = client.list_all_tools().await.unwrap();
    let command_tool = tools
        .iter()
        .find(|tool| tool.name == "awr_team_command")
        .unwrap();
    let query_tool = tools
        .iter()
        .find(|tool| tool.name == "awr_team_query")
        .unwrap();
    for op in [
        "delivery.connector.configure",
        "delivery.candidate.select",
        "delivery.inspection.reserve",
        "delivery.facts.ingest",
        "delivery.source.prepare",
        "delivery.source.renew",
        "delivery.source.write",
        "delivery.source.confirm",
        "delivery.source.abandon",
    ] {
        assert!(
            command_tool.input_schema["properties"]["op"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(op))
        );
        let rule = command_tool.input_schema["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| rule["if"]["properties"]["op"]["const"] == op)
            .unwrap();
        assert!(
            rule["then"]["properties"]["args"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("source_snapshot_id"))
        );
    }
    let fields = &command_tool.input_schema["properties"]["args"]["properties"];
    assert_eq!(
        fields["records"]["items"]["properties"]["protocol"]["const"],
        DELIVERY_PROTOCOL
    );
    assert_eq!(
        fields["candidate"]["required"],
        json!(["binding", "manifest"])
    );
    assert!(!fields.as_object().unwrap().contains_key("read_set"));
    for op in [
        "delivery.neutral.inspect",
        "delivery.submission.describe",
        "delivery.neutral.outcome",
        "delivery.source.status",
    ] {
        assert!(
            query_tool.input_schema["properties"]["op"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(op))
        );
    }
    let query_rules = query_tool.input_schema["allOf"].as_array().unwrap();
    for op in ["delivery.neutral.outcome", "delivery.integration.inspect"] {
        assert!(
            query_rules.iter().any(|rule| {
                rule["if"]["properties"]["op"]["enum"]
                    .as_array()
                    .is_some_and(|ops| ops.contains(&json!(op)))
                    && rule["then"]["required"] == json!(["request_id"])
            }),
            "{op} must require request_id"
        );
    }
    let caps = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    assert_eq!(caps["neutral_delivery"]["background_scheduling"], false);
    assert_eq!(
        caps["neutral_delivery"]["outcome_query"],
        "delivery.neutral.outcome"
    );
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let claim=call(&client,"awr_team_command",serde_json::to_value(command(&p,"sdk-claim","task.claim_available",json!({
        "session_id":"session-a","expected_session_version":"1","expected_work_version":"0",
        "expected_responsibility_version":p["data"]["responsibility"]["version"],"ttl_seconds":3600,
    }))).unwrap(),false).await["receipt"]["data"].clone();
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let candidate = candidate(&p);
    let selected=call(&client,"awr_team_command",neutral(&p,"sdk-select","delivery.candidate.select",json!({
        "expected_selected_digest":null,"session_id":"session-a","claim_id":claim["claim_id"],
        "fence":claim["fence"],"lease_version":claim["lease_version"],"candidate":candidate,
    })),false).await;
    assert_eq!(selected["execution_authorized"], false);
    assert_eq!(selected["receipt"]["protocol"], "awr-delivery-sync-v1");
    let configure = neutral(
        &p,
        "sdk-configure",
        "delivery.connector.configure",
        json!({
            "expected_connector_version":"0","mapping":{"connector_id":"sdk-connector","provider":"reference",
                "resource":"fixture://sdk-artifacts","principal_actor_id":"agent","principal_client_id":"cli-a",
                "fact_source":"caller_declared","enabled":true},
        }),
    );
    let (status, configured) = request(&server, "one", A, "command", &configure).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    let replay = call(&client, "awr_team_command", configure, false).await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receipt"]["data"], configured["receipt"]["data"]);
    let reserved=call(&client,"awr_team_command",neutral(&p,"sdk-reserve","delivery.inspection.reserve",json!({
        "connector_id":"sdk-connector","connector_version":"1","candidate_digest":candidate.binding.digest().unwrap(),"lease_seconds":60,
    })),false).await;
    let envelope = DeliveryEnvelope {
        protocol: DELIVERY_PROTOCOL.into(),
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        record: DeliveryRecord::Verification(VerificationRun {
            binding: candidate.binding,
            run_id: "sdk-run".into(),
            check: "report".into(),
            outcome: VerificationOutcome::Unknown,
            result_artifact: None,
            provenance: FactProvenance {
                source: FactSource::CallerDeclared,
                reference: "fixture://sdk/result".into(),
                observed_at_unix_ms: None,
                recorded_at_unix_ms: 42,
            },
        }),
    };
    let ingest = neutral(
        &p,
        "sdk-ingest",
        "delivery.facts.ingest",
        json!({
            "connector_id":"sdk-connector","inspection_id":reserved["receipt"]["data"]["inspection_id"],"event_id":"sdk-event","records":[envelope],
        }),
    );
    let (status, ingested) = request(&server, "one", A, "command", &ingest).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    let replay = call(&client, "awr_team_command", ingest, false).await;
    assert_eq!(replay["receipt"]["data"], ingested["receipt"]["data"]);
    let facts = call(
        &client,
        "awr_team_query",
        read("delivery.neutral.inspect", None),
        false,
    )
    .await;
    let (status, via_http) = request(
        &server,
        "one",
        A,
        "query",
        &read("delivery.neutral.inspect", None),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(facts, via_http);
    assert_eq!(facts["project_revision"], facts["data"]["project_revision"]);
    assert_eq!(facts["data"]["facts"][0]["current"], true);
    assert_eq!(facts["data"]["acceptance_ready"], false);
    client.cancel().await.unwrap();
    let resumed = connect(&server, A).await;
    let outcome = call(
        &resumed,
        "awr_team_query",
        read("delivery.neutral.outcome", Some("sdk-ingest")),
        false,
    )
    .await;
    assert_eq!(outcome["data"]["receipt"], ingested["receipt"]);
    assert_eq!(outcome["data"]["state_basis"], "at_commit");
    assert_eq!(outcome["data"]["execution_authorized"], false);
    let legacy = call(
        &resumed,
        "awr_team_query",
        read("command.inspect", Some("sdk-ingest")),
        false,
    )
    .await;
    assert_eq!(legacy["data"]["state"], "unknown");
    // This fixture has no configured source writer; do not fabricate a status.
    let unavailable = call(
        &resumed,
        "awr_team_query",
        read("delivery.source.status", None),
        true,
    )
    .await;
    let (status, via_http) = request(
        &server,
        "one",
        A,
        "query",
        &read("delivery.source.status", None),
    )
    .await;
    assert!(!status.is_success());
    assert_eq!(unavailable, via_http);
    assert_eq!(unavailable["code"], "Unavailable");
    let row=admin.query_one("SELECT (SELECT count(*) FROM awr_team.delivery_sync_requests),(SELECT count(*) FROM awr_team.operations),(SELECT count(*) FROM awr_team.claims WHERE state='active')",&[]).await.unwrap();
    assert_eq!(row.get::<_, i64>(0), 4);
    assert_eq!(row.get::<_, i64>(1), 1);
    assert_eq!(row.get::<_, i64>(2), 1);
    resumed.cancel().await.unwrap();
}

#[tokio::test]
async fn lazy_submission_contract_has_http_mcp_parity_and_preserves_command_authority() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, A).await;
    let input = read("delivery.submission.describe", None);
    let (status, http_contract) = request(&server, "one", A, "query", &input).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    let mcp_contract = call(&client, "awr_team_query", input.clone(), false).await;
    assert_eq!(http_contract["data"], mcp_contract["data"]);
    assert_eq!(mcp_contract["data"]["read_only"], true);
    assert_eq!(mcp_contract["data"]["stored_selection"], Value::Null);
    assert_eq!(mcp_contract["data"]["execution_authorized"], false);
    assert_eq!(mcp_contract["data"]["acceptance_ready"], false);
    assert!(serde_json::to_vec(&mcp_contract).unwrap().len() < 16384);
    let tools = client.list_all_tools().await.unwrap();
    let tool = tools
        .iter()
        .find(|tool| tool.name == "awr_team_query")
        .unwrap();
    assert!(
        tool.input_schema["properties"]["op"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("delivery.submission.describe"))
    );
    assert!(
        tool.input_schema["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["if"]["properties"]["op"]["enum"]
                .as_array()
                .is_some_and(|ops| ops.contains(&json!("delivery.submission.describe")))
                && rule["then"]["required"] == json!(["work_id"]))
    );
    let ordinary = call(
        &client,
        "awr_team_query",
        read("delivery.neutral.inspect", None),
        false,
    )
    .await;
    assert_eq!(ordinary["data"]["submission"]["describe_query"], input);
    assert!(ordinary["data"]["submission"].get("args_schema").is_none());
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let claim = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &p,
            "describe-claim",
            "task.claim_available",
            json!({"session_id":"session-a",
            "expected_session_version":"1","expected_work_version":"0",
            "expected_responsibility_version":p["data"]["responsibility"]["version"],
            "ttl_seconds":3600}),
        ))
        .unwrap(),
        false,
    )
    .await["receipt"]["data"]
        .clone();
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let content = "客户支持\n";
    let manifest = json!({"entries":[
        {"artifact_id":"empty","sha256":format!("{:x}", Sha256::digest(b"")),
            "byte_length":"0","locator":"fixture://private-manifest-locator"},
        {"artifact_id":"结果","sha256":format!("{:x}", Sha256::digest(content.as_bytes())),
            "byte_length":content.len().to_string(),"locator":"artifact:结果.txt"}]});
    let manifest_digest = manifest_codec::manifest_digest(&mcp_contract["data"], &manifest);
    let mut selected = json!({"binding":{
        "candidate_id":"described-candidate","candidate_version":"1","manifest_digest":manifest_digest,
        "source_revision":null,"target":{"resource":"fixture://sdk-artifacts","precondition":{"kind":"missing"}}
    },"manifest":manifest});
    let mut binding = mcp_contract["data"]["binding_values"]
        .as_object()
        .unwrap()
        .clone();
    for key in [
        "candidate_id",
        "candidate_version",
        "manifest_digest",
        "source_revision",
        "target",
    ] {
        binding.insert(key.into(), selected["binding"][key].clone());
    }
    selected["binding"] = Value::Object(binding);
    let selection_args = json!({
        "session_id":"session-a","claim_id":claim["claim_id"],"fence":claim["fence"],
        "lease_version":claim["lease_version"],"expected_selected_digest":null,
        "candidate":selected});
    for incorrect in [
        manifest_codec::digest_json(
            &json!({"codec":"awr-delivery-manifest-v1","manifest":manifest}),
        ),
        "0".repeat(64),
    ] {
        let mut rejected = selection_args.clone();
        rejected["candidate"]["binding"]["manifest_digest"] = json!(incorrect);
        let input = neutral(&p, "describe-select", "delivery.candidate.select", rejected);
        let (status, http_error) = request(&server, "one", A, "command", &input).await;
        let mcp_error = call(&client, "awr_team_command", input, true).await;
        assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(http_error, mcp_error);
        assert_eq!(mcp_error["reason"], "manifest_digest_mismatch");
        assert_eq!(
            mcp_error["invalid_field"],
            "/args/candidate/binding/manifest_digest"
        );
        assert_eq!(mcp_error["constraint"], "digest_mismatch");
        assert_eq!(
            mcp_error["action_guidance"]["action"]["op"],
            "delivery.submission.describe"
        );
        assert!(!mcp_error.to_string().contains("private-manifest-locator"));
        assert!(!mcp_error.to_string().contains("结果"));
        assert!(serde_json::to_vec(&mcp_error).unwrap().len() < 1024);
        assert_eq!(
            admin
                .query_one(
                    "SELECT
            (SELECT count(*) FROM awr_team.delivery_candidates) +
            (SELECT count(*) FROM awr_team.delivery_selections) +
            (SELECT count(*) FROM awr_team.delivery_sync_requests)",
                    &[]
                )
                .await
                .unwrap()
                .get::<_, i64>(0),
            0
        );
    }
    let mut malformed = selection_args.clone();
    malformed["candidate"]["manifest"]["entries"][0]["byte_length"] = json!(0);
    let malformed_input = neutral(
        &p,
        "describe-malformed",
        "delivery.candidate.select",
        malformed,
    );
    let (status, error) = request(&server, "one", A, "command", &malformed_input).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        error,
        call(&client, "awr_team_command", malformed_input, true).await
    );
    assert_eq!(error["code"], "InvalidInput");
    assert!(error.get("reason").is_none());
    // The corrected request reuses the rejected request ID; no failed selection was stored.
    let selected = call(
        &client,
        "awr_team_command",
        neutral(
            &p,
            "describe-select",
            mcp_contract["data"]["command"]["op"].as_str().unwrap(),
            selection_args.clone(),
        ),
        false,
    )
    .await;
    let state = call(&client, "awr_team_query", input.clone(), false).await;
    assert_eq!(
        state["data"]["stored_selection"]["binding_digest"],
        selected["receipt"]["data"]["candidate_digest"]
    );
    assert_eq!(state["data"]["stored_selection"]["current"], true);
    let digest = selected["receipt"]["data"]["candidate_digest"]
        .as_str()
        .unwrap();
    let mut bound_report = Value::Null;
    for (key, text) in [("bound-empty", ""), ("bound-result", content)] {
        let prepared = call(&client, "awr_team_query", read("work.prepare", None), false).await;
        bound_report = call(
            &client,
            "awr_team_command",
            serde_json::to_value(command(
                &prepared,
                key,
                "delivery.evidence.submit",
                json!({
                    "session_id":"session-a","expected_session_version":"1","dirty_tree":false,
                    "artifact_text":text, "delivery_payload":{"delivery_candidate_digest":digest,
                    "passed":true,"output_digest":format!("{:x}", Sha256::digest(text.as_bytes()))}
                }),
            ))
            .unwrap(),
            false,
        )
        .await;
    }
    // A real review request must diagnose the selected report, consistently
    // through both transports, without committing a failed submission.
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let report = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &p,
            "unbound-primary",
            "evidence.submit",
            json!({
                "session_id":"session-a","expected_session_version":"1","dirty_tree":false,
                "artifact_text":"private-report-sentinel", "payload":{"passed":true}
            }),
        ))
        .unwrap(),
        false,
    )
    .await;
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let open = serde_json::to_value(command(
        &p,
        "unbound-review",
        "review.open",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "evidence_id":report["receipt"]["data"]["evidence_id"]
        }),
    ))
    .unwrap();
    let counts = "SELECT json_build_array((SELECT count(*) FROM awr_team.operations),
        (SELECT count(*) FROM awr_team.review_rounds), (SELECT count(*) FROM awr_team.events))";
    let before: Value = admin.query_one(counts, &[]).await.unwrap().get(0);
    let (status, error) = request(&server, "one", A, "command", &open).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(
        error,
        call(&client, "awr_team_command", open.clone(), true).await
    );
    assert_eq!(error["code"], "ReviewSubmissionIncomplete");
    assert_eq!(error["reason"], "candidate_not_bound_in_evidence");
    for field in ["condition", "basis", "next_action", "recheck"] {
        assert!(
            error["action_guidance"][field]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
    assert!(serde_json::to_vec(&error).unwrap().len() < 4096);
    assert!(!error.to_string().contains("private-report-sentinel"));
    let after: Value = admin.query_one(counts, &[]).await.unwrap().get(0);
    assert_eq!(before, after);
    let refreshed = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    assert_eq!(p["project_revision"], refreshed["project_revision"]);
    let report_id = report["receipt"]["data"]["evidence_id"].as_str().unwrap();
    let original_payload: Value = admin.query_one(
        "SELECT payload_json FROM awr_team.evidence WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&TENANT, &PROJECT, &report_id],
    ).await.unwrap().get(0);
    let mut corrupt_payload = original_payload.clone();
    corrupt_payload["passed"] = json!(false);
    admin.execute(
        "UPDATE awr_team.evidence SET payload_json=$4 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&TENANT, &PROJECT, &report_id, &corrupt_payload],
    ).await.unwrap();
    let (status, corrupt) = request(&server, "one", A, "command", &open).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(
        corrupt,
        call(&client, "awr_team_command", open.clone(), true).await
    );
    assert_eq!(corrupt["reason"], "evidence_integrity_unavailable");
    assert!(!corrupt.to_string().contains("private-report-sentinel"));
    assert_eq!(
        before,
        admin
            .query_one(counts, &[])
            .await
            .unwrap()
            .get::<_, Value>(0)
    );
    admin.execute(
        "UPDATE awr_team.evidence SET payload_json=$4 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&TENANT, &PROJECT, &report_id, &original_payload],
    ).await.unwrap();
    admin.execute(
        "UPDATE awr_team.delivery_selections SET fence=fence+1 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
        &[&TENANT, &PROJECT],
    ).await.unwrap();
    let (status, stale) = request(&server, "one", A, "command", &open).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(
        stale,
        call(&client, "awr_team_command", open.clone(), true).await
    );
    assert_eq!(stale["reason"], "submission_incomplete");
    assert_eq!(
        before,
        admin
            .query_one(counts, &[])
            .await
            .unwrap()
            .get::<_, Value>(0)
    );
    admin.execute(
        "UPDATE awr_team.delivery_selections SET fence=fence-1 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
        &[&TENANT, &PROJECT],
    ).await.unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,contract_hash,
         evidence_kind,trust_basis,digest,payload_json,created_by)
         VALUES($1,$2,'foreign-private-sentinel','b-private',$3,'report','caller_asserted',
         'foreign-digest','{\"passed\":true}','agent')",
            &[
                &TENANT,
                &PROJECT,
                &p["data"]["contract_hash"].as_str().unwrap(),
            ],
        )
        .await
        .unwrap();
    for evidence_id in ["unknown-private-sentinel", "foreign-private-sentinel"] {
        let mut denied_open = open.clone();
        denied_open["args"]["evidence_id"] = json!(evidence_id);
        let (status, denied) = request(&server, "one", A, "command", &denied_open).await;
        assert!(!status.is_success());
        assert_eq!(
            denied,
            call(&client, "awr_team_command", denied_open, true).await
        );
        assert!(denied.get("reason").is_none());
        assert!(!denied.to_string().contains(evidence_id));
    }
    let prepared = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let corrected = serde_json::to_value(command(
        &prepared,
        "bound-review",
        "review.open",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "evidence_id":bound_report["receipt"]["data"]["evidence_id"]
        }),
    ))
    .unwrap();
    let (status, opened) = request(&server, "one", A, "command", &corrected).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(opened["receipt"]["data"]["state"], "open");
    let other = connect(&server, B).await;
    let denied = call(&other, "awr_team_query", input.clone(), true).await;
    assert_eq!(
        denied,
        json!({"code":"Forbidden","message":"access denied"})
    );
    assert_eq!(
        request(&server, "other", A, "query", &input).await.0,
        reqwest::StatusCode::FORBIDDEN
    );
    let mut bounded = input.clone();
    bounded["max_context_bytes"] = json!(64);
    let (status, error) = request(&server, "one", A, "query", &bounded).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(error, call(&client, "awr_team_query", bounded, true).await);
    // Read permission remains sufficient to describe, and insufficient to select.
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_grants SET can_write=false WHERE client_id='cli-a'",
        )
        .await
        .unwrap();
    assert_eq!(
        call(&client, "awr_team_query", input, false).await["data"]["read_only"],
        true
    );
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let mut denied_args = selection_args;
    denied_args["expected_selected_digest"] =
        selected["receipt"]["data"]["candidate_digest"].clone();
    let denied = call(
        &client,
        "awr_team_command",
        neutral(
            &p,
            "readonly-select",
            "delivery.candidate.select",
            denied_args,
        ),
        true,
    )
    .await;
    assert_eq!(
        denied,
        json!({"code":"Forbidden","message":"access denied"})
    );
    other.cancel().await.unwrap();
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn neutral_transport_refuses_injection_cross_scope_and_revoked_clients() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a'",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let valid = neutral(
        &p,
        "auth-configure",
        "delivery.connector.configure",
        json!({
            "expected_connector_version":"0","mapping":{"connector_id":"auth-connector","provider":"reference",
                "resource":"fixture://sdk-artifacts","principal_actor_id":"agent","principal_client_id":"cli-a",
                "fact_source":"caller_declared","enabled":true},
        }),
    );
    call(&client, "awr_team_command", valid.clone(), false).await;
    for field in ["read_set", "request_id", "actor_id", "source_path"] {
        let mut forged = valid.clone();
        forged["request_id"] = json!(format!("forged-{field}"));
        forged["args"][field] = json!("injected");
        let mcp = call(&client, "awr_team_command", forged.clone(), true).await;
        let (status, http) = request(&server, "one", A, "command", &forged).await;
        assert!(!status.is_success());
        assert_eq!(mcp, http);
    }
    let mut wrong = read("delivery.neutral.outcome", Some("auth-configure"));
    wrong["work_id"] = json!("c");
    let mcp = call(&client, "awr_team_query", wrong.clone(), true).await;
    let (status, http) = request(&server, "one", A, "query", &wrong).await;
    assert_eq!(status, reqwest::StatusCode::FORBIDDEN);
    assert_eq!(mcp, http);
    let (status, _) = request(
        &server,
        "other",
        A,
        "query",
        &read("delivery.neutral.inspect", None),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::FORBIDDEN);
    let other = connect(&server, B).await;
    assert_eq!(
        call(&other, "awr_team_command", valid, true).await["code"],
        "Forbidden"
    );
    let mut missing = read("delivery.neutral.outcome", Some("auth-configure"));
    missing.as_object_mut().unwrap().remove("work_id");
    assert!(
        call(&client, "awr_team_query", missing, true)
            .await
            .get("code")
            .is_some()
    );
    admin
        .batch_execute(
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='reader-a'",
        )
        .await
        .unwrap();
    assert!(
        client
            .call_tool(
                CallToolRequestParams::new("awr_team_query").with_arguments(
                    read("delivery.neutral.outcome", Some("auth-configure"))
                        .as_object()
                        .unwrap()
                        .clone()
                )
            )
            .await
            .is_err()
    );
    assert!(client.list_all_tools().await.is_err());
    let (status, _) = request(
        &server,
        "one",
        A,
        "query",
        &read("delivery.neutral.outcome", Some("auth-configure")),
    )
    .await;
    assert!(!status.is_success());
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.delivery_sync_requests", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        1
    );
    other.cancel().await.unwrap();
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn an_elapsed_claim_names_its_recovery_when_selecting_a_candidate_over_http_and_mcp() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a'",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, A).await;
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let claim = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &p,
            "elapsed-take",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await["receipt"]["data"]
        .clone();
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second'",
        )
        .await
        .unwrap();
    let p = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let candidate = candidate(&p);
    let select = |p: &Value, key: &str, claim: &Value| {
        neutral(
            p,
            key,
            "delivery.candidate.select",
            json!({"expected_selected_digest":null,"session_id":"session-a",
                "claim_id":claim["claim_id"],"fence":claim["fence"],
                "lease_version":claim["lease_version"],"candidate":candidate}),
        )
    };

    let refused = select(&p, "elapsed-sentinel-select", &claim);
    let over_mcp = call(&client, "awr_team_command", refused.clone(), true).await;
    let (status, over_http) = request(&server, "one", A, "command", &refused).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(over_mcp, over_http);
    // Nothing the caller supplied (request, claim, session, candidate or artifact) comes back.
    assert_claim_lease_expired(
        &over_http,
        &[
            "elapsed-sentinel-select",
            "delivery.candidate.select",
            claim["claim_id"].as_str().unwrap(),
            "session-a",
            "sdk-candidate",
            "sdk-artifact",
            "fixture://sdk-artifacts",
            "fixture://artifact/report",
            A,
            TENANT,
            PROJECT,
        ],
    );
    // The refusal recorded nothing and left the request ID unused.
    for table in [
        "delivery_sync_requests",
        "delivery_candidates",
        "delivery_selections",
    ] {
        let count: i64 = admin
            .query_one(&format!("SELECT count(*) FROM awr_team.{table}"), &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(count, 0, "{table}");
    }

    // Follow next_step literally: read the state, acquire again, select with the new claim.
    let inspected = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"session.inspect","work_id":"a","session_id":"session-a"}),
        false,
    )
    .await;
    let session = &inspected["data"]["items"][0];
    assert_eq!(session["state"], "active");
    let current = call(&client, "awr_team_query", read("work.prepare", None), false).await;
    let fresh = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &current,
            "elapsed-reacquire",
            "claim.acquire",
            json!({"session_id":session["session_id"],
                "expected_session_version":session["session_version"],
                "expected_work_version":current["data"]["runtime"]["work_version"],
                "ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await["receipt"]["data"]
        .clone();
    assert_eq!(fresh["fence"], "2");
    // The old claim is still refused with the same fixed body; the new claim selects.
    let again = select(&current, "elapsed-sentinel-again", &claim);
    let (status, body) = request(&server, "one", A, "command", &again).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_claim_lease_expired(&body, &["elapsed-sentinel-again"]);
    let selected = call(
        &client,
        "awr_team_command",
        select(&current, "elapsed-select", &fresh),
        false,
    )
    .await;
    assert_eq!(selected["receipt"]["protocol"], "awr-delivery-sync-v1");
    assert_eq!(selected["execution_authorized"], false);
    client.cancel().await.unwrap();
}
