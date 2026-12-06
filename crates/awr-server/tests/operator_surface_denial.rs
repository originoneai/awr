//! WS-014 acceptance: real HTTP/MCP clients with provisioned workstream
//! credentials cannot reach schema-owner operator surfaces. Those remain on
//! `awr-server access` only (recovery-inspect, history migration, claim/
//! execution quarantine, planning writeback close, execution attribution,
//! backup/fencing/rebuild).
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
use std::process::Command;
use std::time::Duration;

type McpClient = RunningService<RoleClient, ()>;

/// Operator-only surfaces (CLI names + plausible dotted aliases).
const OPERATOR_OPS: &[&str] = &[
    "recovery-inspect",
    "recovery.inspect",
    "history-preview",
    "history-apply",
    "history-outcome",
    "history.preview",
    "history.apply",
    "history.outcome",
    "quarantine-preview",
    "quarantine-apply",
    "quarantine-outcome",
    "quarantine.preview",
    "quarantine.apply",
    "quarantine.outcome",
    "writeback-inspect",
    "writeback-abandon",
    "writeback-close-unlogged",
    "writeback.inspect",
    "writeback.abandon",
    "writeback.close_unlogged",
    "execution-attribution-preview",
    "execution-attribution-apply",
    "execution-attribution-outcome",
    "execution.attribution",
    "backup-create",
    "backup-inspect",
    "backup-restore-preview",
    "backup-restore-apply",
    "backup-restore-outcome",
    "backup-rebuild-preview",
    "backup-rebuild-apply",
    "backup-rebuild-outcome",
    "backup.create",
    "backup.restore",
    "backup.rebuild",
];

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
    store.check_schema().await.unwrap();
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

async fn post_query(server: &Server, token: &str, body: Value) -> reqwest::Response {
    http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn post_command(server: &Server, token: &str, body: Value) -> reqwest::Response {
    http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn connect(server: &Server, token: &str) -> McpClient {
    let transport = StreamableHttpClientTransport::with_client(
        http(),
        StreamableHttpClientTransportConfig::with_uri(format!("{}/one/mcp", server.url))
            .auth_header(token),
    );
    tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .expect("mcp connect timeout")
        .expect("mcp connect failed")
}

async fn mcp_call(client: &McpClient, name: &str, args: Value) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(result.is_error.unwrap_or(false), true, "{result:?}");
    result.structured_content.unwrap()
}

fn owner_url(db: &str) -> String {
    let raw = common::test_database_url_raw();
    if raw.starts_with("postgres://") || raw.starts_with("postgresql://") {
        let mut u = reqwest::Url::parse(&raw).unwrap();
        u.set_path(&format!("/{db}"));
        let pairs = u
            .query_pairs()
            .filter(|(k, _)| k != "dbname")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<Vec<_>>();
        u.set_query(None);
        if !pairs.is_empty() {
            u.query_pairs_mut().extend_pairs(pairs);
        }
        u.to_string()
    } else {
        format!("{raw} dbname={db}")
    }
}

fn owner_cli(connection: &str, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_awr-server"))
        .env("AWR_TEAM_DATABASE_URL", connection)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "owner CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fake_command(op: &str) -> Value {
    json!({
        "protocol_version": 1,
        "request_id": "operator-denied",
        "op": op,
        "workstream_id": awr_core::Id::from(1),
        "work_id": "a",
        "coordinator_epoch": "epoch-a",
        "expected_project_revision": "1",
        "expected_authority_version": "1",
        "expected_ownership_version": "1",
        "expected_contract_hash": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "args": {}
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_and_mcp_clients_cannot_reach_operator_only_surfaces() {
    let (_guard, _admin, db, store) = setup().await;
    let server = start(store).await;

    // Capabilities must not advertise operator surfaces.
    let caps: Value = post_query(
        &server,
        A,
        json!({"protocol_version": 1, "op": "capabilities"}),
    )
    .await
    .json()
    .await
    .unwrap();
    let listed = format!("{}{}", caps["queries"], caps["commands"]);
    for op in OPERATOR_OPS {
        assert!(
            !listed.contains(op),
            "capabilities advertised operator op {op}: {listed}"
        );
    }

    // HTTP query path: authenticated client → Unsupported (501), never success.
    for op in OPERATOR_OPS {
        let response = post_query(&server, A, json!({"protocol_version": 1, "op": op})).await;
        assert_eq!(response.status().as_u16(), 501, "HTTP query op={op} status");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["code"], "Unsupported", "HTTP query op={op}: {body}");
        assert!(body.get("data").is_none());
        assert!(!body.to_string().contains(A));
    }

    // HTTP command path: same denial for operator-shaped ops.
    for op in OPERATOR_OPS {
        let response = post_command(&server, A, fake_command(op)).await;
        assert_eq!(
            response.status().as_u16(),
            501,
            "HTTP command op={op} status"
        );
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["code"], "Unsupported", "HTTP command op={op}: {body}");
    }

    // No dedicated HTTP operator routes under the project binding.
    for path in [
        "one/access/recovery-inspect",
        "one/access/history-preview",
        "one/access/quarantine-preview",
        "one/access/writeback-inspect",
        "one/access/writeback-abandon",
        "one/access/writeback-close-unlogged",
        "one/access/execution-attribution-preview",
        "one/access/backup-create",
        "one/operator/recovery-inspect",
        "one/operator/writeback-inspect",
        "one/operator/writeback-abandon",
        "one/operator/writeback-close-unlogged",
    ] {
        let response = http()
            .post(format!("{}/{path}", server.url))
            .bearer_auth(A)
            .json(&json!({"protocol_version": 1}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status().as_u16(),
            404,
            "unexpected operator HTTP route {path}"
        );
    }

    // MCP SDK client: tools enum omits owner-only operator ops; project-admin
    // access tools (TMCP-012) are separate and never expose recovery/SQL/owner CLI.
    let mcp = connect(&server, A).await;
    let tools = mcp.list_all_tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    assert!(names.contains(&"awr_team_query".into()));
    assert!(names.contains(&"awr_team_command".into()));
    assert!(names.contains(&"awr_team_access_preview".into()));
    let contract = tools
        .iter()
        .find(|tool| tool.name == "awr_team_input_contract")
        .unwrap();
    assert_eq!(
        contract.annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    // Public planning tools are project-scoped; they are not owner operations.
    // Assert the approved surface, rather than a historical tool count.
    let approved = [
        "awr_team_query",
        "awr_team_command",
        "awr_team_input_contract",
        "awr_team_access_inspect",
        "awr_team_access_preview",
        "awr_team_access_apply",
        "awr_team_access_outcome",
        "awr_team_connections_list",
        "awr_team_connections_revoke",
        "awr_team_directory_read",
        "awr_team_directory_preview",
        "awr_team_directory_apply",
        "awr_team_directory_outcome",
        "awr_team_portfolio_overview",
        "awr_team_update_record",
        "awr_team_planning_suggest",
        "awr_team_planning_draft",
        "awr_team_planning_preview",
        "awr_team_planning_approve",
        "awr_team_planning_reject",
        "awr_team_planning_publish",
        "awr_team_planning_outcome",
    ];
    assert_eq!(
        names
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>(),
        approved
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
    );
    for tool in &tools {
        let enum_ops = tool.input_schema["properties"]["op"]["enum"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let joined = serde_json::to_string(&enum_ops).unwrap();
        for op in OPERATOR_OPS {
            assert!(
                !joined.contains(op),
                "MCP tool {} enum contains operator op {op}",
                tool.name
            );
        }
        assert!(
            !tool.name.contains("recovery")
                && !tool.name.contains("quarantine")
                && !tool.name.contains("backup")
                && !tool.name.contains("history"),
            "owner operator tool exposed: {}",
            tool.name
        );
    }
    for op in OPERATOR_OPS {
        let denied = mcp_call(
            &mcp,
            "awr_team_query",
            json!({"protocol_version": 1, "op": op}),
        )
        .await;
        assert_eq!(denied["code"], "Unsupported", "MCP query op={op}: {denied}");
        let denied = mcp_call(&mcp, "awr_team_command", fake_command(op)).await;
        assert_eq!(
            denied["code"], "Unsupported",
            "MCP command op={op}: {denied}"
        );
    }
    // Invented operator tool names are also unavailable.
    for name in [
        "awr_team_operator_recovery",
        "awr_team_writeback_inspect",
        "awr_team_writeback_abandon",
        "awr_team_writeback_close_unlogged",
    ] {
        let denied = mcp_call(
            &mcp,
            name,
            json!({"protocol_version": 1, "op": "writeback-abandon"}),
        )
        .await;
        assert_eq!(denied["code"], "Unsupported", "operator tool {name}");
    }
    mcp.cancel().await.unwrap();

    // Cheap positive check: schema-owner CLI still reaches recovery-inspect /
    // history-preview on the same project the client was denied for.
    let owner = owner_url(&db);
    let report = owner_cli(
        &owner,
        &[
            "access",
            "recovery-inspect",
            "--tenant-id",
            TENANT,
            "--project-id",
            PROJECT,
        ],
    );
    assert_eq!(report["protocol"], "awr-operator-recovery-inspect-v1");
    assert_eq!(report["read_only"], true);
    let preview = owner_cli(
        &owner,
        &[
            "access",
            "history-preview",
            "--tenant-id",
            TENANT,
            "--project-id",
            PROJECT,
        ],
    );
    assert_eq!(preview["protocol"], "awr-operator-history-migration-v1");
    assert!(preview["state_digest"].as_str().is_some());
    assert!(preview["plan_digest"].as_str().is_some());
    // The planning-writeback commands are on the same owner CLI: listing works, and closing an
    // unknown request is refused by the command itself (not by the argument parser).
    let writeback = owner_cli(
        &owner,
        &[
            "access",
            "writeback-inspect",
            "--tenant-id",
            TENANT,
            "--project-id",
            PROJECT,
        ],
    );
    assert_eq!(writeback["protocol"], "awr-operator-planning-writeback-v1");
    assert_eq!(writeback["read_only"], true);
    assert_eq!(writeback["items"], json!([]));
    let refused = Command::new(env!("CARGO_BIN_EXE_awr-server"))
        .env("AWR_TEAM_DATABASE_URL", &owner)
        .args([
            "access",
            "writeback-abandon",
            "--tenant-id",
            TENANT,
            "--project-id",
            PROJECT,
            "--request-id",
            "never-existed",
            "--expected-phase",
            "validated",
            "--expected-intent-hash",
            "unbound",
            "--expected-source-state",
            "unknown",
            "--retain-source",
            "--reason",
            "smoke",
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let stderr: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(stderr["code"], "WritebackRefused");
    let refused_unlogged = Command::new(env!("CARGO_BIN_EXE_awr-server"))
        .env("AWR_TEAM_DATABASE_URL", &owner)
        .args([
            "access",
            "writeback-close-unlogged",
            "--tenant-id",
            TENANT,
            "--project-id",
            PROJECT,
            "--request-id",
            "never-existed-unlogged",
            "--expected-candidate-id",
            "synthetic-candidate",
            "--expected-candidate-digest",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "--expected-publish-receipt-id",
            "synthetic-publication",
            "--expected-request-hash",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "--reason",
            "smoke",
        ])
        .output()
        .unwrap();
    assert!(!refused_unlogged.status.success());
    let stderr: Value = serde_json::from_slice(&refused_unlogged.stderr).unwrap();
    assert_eq!(stderr["code"], "WritebackRefused");
}
