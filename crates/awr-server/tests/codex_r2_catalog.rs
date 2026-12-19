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
async fn r2_parallel_intent_catalog_vs_live_server() {
    let (_g, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let c = connect(&server, "one", A).await.unwrap();
    let tools = c.list_all_tools().await.unwrap();
    let cmd = &tools
        .iter()
        .find(|t| t.name == "awr_team_command")
        .unwrap()
        .input_schema;
    for (op, expected) in [
        ("lesson.adopt", "action_ref"),
        ("lesson.adjust", "reason"),
        ("delivery.release.record", "completion_receipt_id"),
        ("delivery.release.rollback", "rollback_of_release_id"),
        ("claim.acquire", "parallel_intent"),
    ] {
        let args = &cmd["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["if"]["properties"]["op"]["const"] == op)
            .unwrap()["then"]["properties"]["args"];
        let desc = call(
            &c,
            "awr_team_input_contract",
            json!({"protocol_version":1,"tool":"awr_team_command","op":op}),
            false,
        )
        .await;
        let live = &desc["schema"]["properties"]["args"];
        let listed = args["properties"].get(expected).is_some();
        let projected = live["properties"].get(expected).is_some();
        eprintln!(
            "{op} {expected} listed={listed} projected={projected} additionalProperties={}",
            args["additionalProperties"]
        );
        if op == "claim.acquire" {
            let request=serde_json::to_value(command(&prepared(&c).await,"r2-narrow","claim.acquire",
                json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60,
                       "parallel_intent":{"channel_id":"exports","declared_scope":["src/export"]}}))).unwrap();
            let receipt = call(&c, "awr_team_command", request, false).await;
            assert!(receipt["receipt"]["data"]["claim_id"].is_string());
            eprintln!("same MCP server accepted a narrowed claim");
        }
        assert!(
            listed && projected,
            "runtime parameter missing from closed command schema"
        );
    }
}
