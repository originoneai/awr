#![cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;
use awr_server::service::{ProjectBinding, ServiceConfig};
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
async fn connect(server: &Server, alias: &str, token: &str) -> Result<Client, String> {
    let transport = StreamableHttpClientTransport::with_client(
        http(),
        StreamableHttpClientTransportConfig::with_uri(format!("{}/{alias}/mcp", server.url))
            .auth_header(token),
    );
    tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .map_err(|_| "timeout".to_owned())?
        .map_err(|e| e.to_string())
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
async fn prepared(client: &Client) -> Value {
    call(
        client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.prepare","work_id":"a"}),
        false,
    )
    .await
}

#[tokio::test]
async fn r3_closed_contract_shapes() {
    let (_g, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let c = connect(&server, "one", A).await.unwrap();
    let tools = c.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|t| t.name == "awr_team_command")
        .unwrap()
        .input_schema;
    let fields = |s: &str| {
        s.split_ascii_whitespace()
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
    };
    for (op, required, optional) in [
        (
            "claim.acquire",
            "expected_work_version ttl_seconds",
            "parallel_intent",
        ),
        (
            "claim.renew",
            "claim_id expected_fence expected_lease_version ttl_seconds",
            "",
        ),
        (
            "claim.release",
            "claim_id expected_fence expected_lease_version",
            "",
        ),
        (
            "delivery.release.record",
            "target_environment release_version artifact_digest delivery_receipt_ref post_release_check_status trust_level automatically_verified",
            "completion_receipt_id recipient reason",
        ),
        (
            "delivery.release.rollback",
            "rollback_of_release_id restored_release_version restored_artifact_digest delivery_receipt_ref post_release_check_status trust_level automatically_verified reason",
            "",
        ),
        (
            "lesson.adopt",
            "lesson_id expected_lesson_version",
            "offer_token action_ref note",
        ),
        (
            "lesson.adjust",
            "lesson_id expected_lesson_version reason",
            "offer_token action_ref note",
        ),
        (
            "lesson.mark_not_applicable",
            "lesson_id expected_lesson_version reason",
            "offer_token",
        ),
        (
            "lesson.confirm",
            "lesson_id expected_lesson_version",
            "content",
        ),
        ("lesson.propose", "content", ""),
        ("lesson.promote", "lesson_id expected_lesson_version", ""),
        (
            "lesson.revoke",
            "lesson_id expected_lesson_version",
            "revocation_reason",
        ),
    ] {
        let branch = &schema["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["if"]["properties"]["op"]["const"] == op)
            .unwrap()["then"]["properties"]["args"];
        let result = call(
            &c,
            "awr_team_input_contract",
            json!({"protocol_version":1,"op":op,"tool":"awr_team_command"}),
            false,
        )
        .await;
        let projected = &result["schema"]["properties"]["args"];
        let req = format!("session_id expected_session_version {required}");
        for shape in [branch, projected] {
            assert_eq!(shape["additionalProperties"], false, "{op}");
            assert_eq!(
                shape["properties"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>(),
                fields(&format!("{req} {optional}")),
                "{op}"
            );
            assert_eq!(
                shape["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap().to_owned())
                    .collect::<std::collections::BTreeSet<_>>(),
                fields(&req),
                "{op}"
            );
        }
        if op == "claim.acquire" {
            let pi = &branch["properties"]["parallel_intent"];
            let mut constraints = pi.clone();
            constraints.as_object_mut().unwrap().remove("description");
            assert_eq!(constraints, projected["properties"]["parallel_intent"]);
            assert_eq!(pi["additionalProperties"], false);
            assert_eq!(pi["required"], json!(["channel_id"]));
            assert_eq!(pi["properties"]["declared_scope"]["maxItems"], 128);
            assert_eq!(pi["properties"]["budget_note"]["maxLength"], 1024);
        }
        eprintln!("{op}: closed sets of allowed and required fields agree");
    }
    let mut request=serde_json::to_value(command(&prepared(&c).await,"r3-narrow","claim.acquire",json!({
      "session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60,
      "parallel_intent":{"channel_id":"reports","declared_scope":["src/export"],"budget_note":"One check","unlisted":2}
    }))).unwrap();
    let rejected = call(&c, "awr_team_command", request.clone(), true).await;
    assert_eq!(rejected["code"], "InvalidInput");
    request["args"]["parallel_intent"]
        .as_object_mut()
        .unwrap()
        .remove("unlisted");
    request["request_id"] = json!("r3-good");
    let ok = call(&c, "awr_team_command", request, false).await;
    assert!(ok["receipt"]["data"]["claim_id"].is_string());
}
