//! Real PostgreSQL integration tests verifying that MCP mutating tool calls
//! immediately broadcast SSE invalidation events carrying committed revisions
//! and that Web/HTTP/MCP reads observe the exact same committed revision.
#![cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;

use awr_core::{
    AgentAuthorization, AuthorizationScope, AuthorizationStatus, AuthorizedAction,
    ExecutionSubjectKind, IssueAuthorizationRequest, PersonId,
};
use awr_server::service::{ProjectBinding, RouterOptions, ServiceConfig, event_outbox};
use awr_team_pg::{AuthorizationStore, WorkstreamReadStore};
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
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::sync::Mutex;

type McpClient = RunningService<RoleClient, ()>;

struct Server {
    base: String,
    origin: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_server(
    store: WorkstreamReadStore,
    event_webhooks: Option<event_outbox::EventWebhooksConfig>,
) -> Server {
    store.check_schema().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = "http://127.0.0.1:7381".to_owned();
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
    let router = awr_server::service::router_with_options(
        config,
        address,
        store,
        RouterOptions {
            event_webhooks,
            outbox_options: Some(event_outbox::DurableOutboxOptions {
                poll_interval: Duration::from_millis(25),
                ..event_outbox::DurableOutboxOptions::default()
            }),
            ..RouterOptions::default()
        },
        |_| None,
    )
    .unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Server {
        base: format!("http://{address}"),
        origin,
        task,
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

fn web_headers(origin: &str, cookie: Option<&str>) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("origin", origin.parse().unwrap());
    headers.insert("x-awr-web", "1".parse().unwrap());
    headers.insert("content-type", "application/json".parse().unwrap());
    if let Some(cookie) = cookie {
        headers.insert("cookie", cookie.parse().unwrap());
    }
    headers
}

async fn login_cookie(server: &Server, bearer: &str) -> String {
    let response = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({ "bearer": bearer }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let raw = response
        .headers()
        .get("set-cookie")
        .expect("set-cookie header")
        .to_str()
        .unwrap();
    raw.split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_owned()
}

async fn connect_mcp(server: &Server, token: &str) -> McpClient {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let transport = StreamableHttpClientTransport::with_client(
        client,
        StreamableHttpClientTransportConfig::with_uri(format!(
            "{}/v1/projects/one/mcp",
            server.base
        ))
        .auth_header(token),
    );
    ().serve(transport).await.unwrap()
}

async fn call_mcp(client: &McpClient, name: &str, args: Value) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(result.is_error.unwrap_or(false), false, "{result:?}");
    result.structured_content.unwrap()
}

struct SseReader {
    response: reqwest::Response,
    buffer: String,
}

impl SseReader {
    async fn open(server: &Server, cookie: &str) -> Self {
        let mut headers = web_headers(&server.origin, Some(cookie));
        headers.insert("accept", "text/event-stream".parse().unwrap());
        let response = http()
            .get(format!("{}/v1/web/projects/one/events", server.base))
            .headers(headers)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        Self {
            response,
            buffer: String::new(),
        }
    }

    async fn next_event(&mut self, timeout: Duration) -> (String, Value) {
        tokio::time::timeout(timeout, async {
            loop {
                if let Some(frame) = self.take_frame() {
                    if let Some(parsed) = parse_sse_frame(&frame) {
                        return parsed;
                    }
                }
                let chunk = self
                    .response
                    .chunk()
                    .await
                    .expect("SSE chunk read")
                    .expect("SSE stream ended before expected event");
                self.buffer.push_str(&String::from_utf8_lossy(&chunk));
            }
        })
        .await
        .expect("timed out waiting for SSE event")
    }

    fn take_frame(&mut self) -> Option<String> {
        let normalized = self.buffer.replace("\r\n", "\n");
        let idx = normalized.find("\n\n")?;
        let frame = normalized[..idx].to_owned();
        self.buffer = normalized[idx + 2..].to_owned();
        Some(frame)
    }
}

fn parse_sse_frame(frame: &str) -> Option<(String, Value)> {
    let mut event_name: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for line in frame.lines() {
        if line.starts_with(':') || line.is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix("event:") {
            event_name = Some(value.trim().to_owned());
        } else if let Some(value) = line.strip_prefix("data:") {
            data_lines.push(value.trim_start());
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let data = serde_json::from_str(&data_lines.join("\n")).expect("valid SSE JSON payload");
    Some((event_name.unwrap_or_else(|| "message".to_owned()), data))
}

async fn grant_supervisor_update_authority(admin: &tokio_postgres::Client, db: &str) {
    admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='agent' WHERE tenant_id='reader-tenant' AND id='agent';
            UPDATE awr_team.project_memberships SET role='maintainer',business_roles='[\"supervisor\"]'::jsonb
              WHERE tenant_id='reader-tenant' AND project_id='reader-project' AND actor_id='agent';
            INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status)
              VALUES('reader-tenant','reader-project','lead','Jordan Lee','active');
            INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
              VALUES('reader-tenant','reader-project','lead-binding','lead','agent','active');
            INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,
              authority_version,can_read,can_write,active)
              VALUES('reader-tenant','reader-project','agent','cli-a','00000000000000000000000002',1,true,true,true);
            UPDATE awr_team.workstream_grants SET can_write=true,grant_version=grant_version+1
              WHERE tenant_id='reader-tenant' AND project_id='reader-project' AND actor_id='agent' AND client_id='cli-a';",
        )
        .await
        .unwrap();
    let authorization = AgentAuthorization {
        id: "update-project".into(),
        authorizer_person_id: PersonId::new("lead").unwrap(),
        responsible_person_id: PersonId::new("lead").unwrap(),
        subject_kind: ExecutionSubjectKind::Agent,
        subject_id: "agent".into(),
        client_id: "cli-a".into(),
        session_id: None,
        model_id: None,
        scope: AuthorizationScope::Project {
            project_id: PROJECT.into(),
        },
        actions: BTreeSet::from([AuthorizedAction::Inspect, AuthorizedAction::EditPlanning]),
        expires_at_ms: None,
        status: AuthorizationStatus::Active,
        revoked_at_ms: None,
        revoked_by: None,
        verifiable_capabilities: vec![],
        self_reported_skill_hints: vec![],
        parent_authorization_id: None,
        maintainer_person_id: None,
        created_at_ms: 1000,
        binding_id: Some("lead-binding".into()),
    };
    AuthorizationStore::from_config(common::with_app_role(&common::test_config(), db))
        .issue(
            TENANT,
            PROJECT,
            &IssueAuthorizationRequest {
                request_key: "issue-update-project".into(),
                authorization,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn mcp_checkpoint_emits_sse_immediately_and_matches_http_web_and_mcp_observe() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    let server = start_server(store, None).await;

    let cookie = login_cookie(&server, A).await;
    let mut sse = SseReader::open(&server, &cookie).await;
    let (ready_event, ready_data) = sse.next_event(Duration::from_secs(2)).await;
    assert_eq!(ready_event, "ready");
    assert_eq!(ready_data["project"], "one");

    let mcp = connect_mcp(&server, A).await;
    let prepared = call_mcp(
        &mcp,
        "awr_team_query",
        json!({ "protocol_version": 1, "op": "work.prepare", "work_id": "a" }),
    )
    .await;

    let checkpoint_cmd = serde_json::to_value(command(
        &prepared,
        "mcp-live-checkpoint-blocked",
        "session.checkpoint",
        json!({
            "session_id": "session-a",
            "expected_session_version": "1",
            "context_hash": prepared["data"]["context_hash"],
            "next_action": "Wait for API contract confirmation",
            "open_loops": ["Confirm response pagination field"],
            "client_info": {
                "product": "Example Agent",
                "capabilities": {
                    "model": "unsupported",
                    "usage": "unsupported",
                    "progress": "supported"
                }
            },
            "progress": {
                "phase": "blocked",
                "summary": "Blocked awaiting API contract sign-off."
            }
        }),
    ))
    .unwrap();

    let receipt = call_mcp(&mcp, "awr_team_command", checkpoint_cmd).await;
    let committed_revision = receipt["receipt"]["committed_project_revision"]
        .as_str()
        .expect("committed_project_revision")
        .to_owned();
    let committed_snapshot = receipt["receipt"]["source_snapshot_id"]
        .as_str()
        .expect("source_snapshot_id")
        .to_owned();

    // 1. SSE event: change must arrive immediately (< 1s) carrying op, work_id, and project_revision.
    let (change_event, change_data) = sse.next_event(Duration::from_secs(1)).await;
    assert_eq!(change_event, "change");
    assert_eq!(change_data["project"], "one");
    assert_eq!(change_data["op"], "session.checkpoint");
    assert_eq!(change_data["work_id"], "a");
    assert_eq!(change_data["project_revision"], committed_revision);
    assert_eq!(change_data["source_snapshot_id"], committed_snapshot);

    // 2. work.observe over MCP, Web, and HTTP must all return the exact same project_revision and blocked phase.
    let observe_query = json!({
        "protocol_version": 1,
        "op": "work.observe",
        "work_id": "a",
        "session_id": "session-a"
    });
    let mcp_observe = call_mcp(&mcp, "awr_team_query", observe_query.clone()).await;

    let web_resp = http()
        .post(format!("{}/v1/web/projects/one/query", server.base))
        .headers(web_headers(&server.origin, Some(&cookie)))
        .json(&observe_query)
        .send()
        .await
        .unwrap();
    assert_eq!(web_resp.status(), 200);
    let web_observe: Value = web_resp.json().await.unwrap();

    let http_resp = http()
        .post(format!("{}/v1/projects/one/query", server.base))
        .bearer_auth(A)
        .json(&observe_query)
        .send()
        .await
        .unwrap();
    assert_eq!(http_resp.status(), 200);
    let http_observe: Value = http_resp.json().await.unwrap();

    for (surface, body) in [
        ("mcp", &mcp_observe),
        ("web", &web_observe),
        ("http", &http_observe),
    ] {
        assert_eq!(
            body["project_revision"], committed_revision,
            "{surface} work.observe project_revision mismatch"
        );
        assert_eq!(
            body["source_snapshot_id"], committed_snapshot,
            "{surface} work.observe source_snapshot_id mismatch"
        );
        assert_eq!(
            body["data"]["progress"]["phase"], "blocked",
            "{surface} work.observe progress.phase mismatch"
        );
    }

    mcp.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_update_record_emits_sse_with_committed_revision() {
    let (_guard, admin, db, store) = setup().await;
    grant_supervisor_update_authority(&admin, &db).await;
    let server = start_server(store, None).await;

    let cookie = login_cookie(&server, A).await;
    let mut sse = SseReader::open(&server, &cookie).await;
    let (ready_event, _) = sse.next_event(Duration::from_secs(2)).await;
    assert_eq!(ready_event, "ready");

    let mcp = connect_mcp(&server, A).await;
    let recorded = call_mcp(
        &mcp,
        "awr_team_update_record",
        json!({
            "protocol_version": 1,
            "request_id": "mcp-live-update-w48",
            "period_kind": "week",
            "period_key": "2026-W48",
            "starts_on": "2026-11-23",
            "ends_on": "2026-11-29",
            "status": "ok",
            "summary": "All milestones are on track."
        }),
    )
    .await;
    let committed_revision = recorded["receipt"]["committed_project_revision"]
        .as_str()
        .expect("committed_project_revision")
        .to_owned();

    let (change_event, change_data) = sse.next_event(Duration::from_secs(1)).await;
    assert_eq!(change_event, "change");
    assert_eq!(change_data["project"], "one");
    assert_eq!(change_data["op"], "update.record");
    assert_eq!(change_data["project_revision"], committed_revision);

    mcp.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_command_emits_durable_outbox_event_parity_with_http() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;

    // Spin up a local webhook receiver to verify MCP awr_team_command emits to event_outbox.
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let received_clone = received.clone();
    let hook_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = hook_listener.local_addr().unwrap();
    let hook_app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move |body: axum::body::Bytes| {
            let sink = received_clone.clone();
            async move {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                sink.lock().await.push(payload);
                axum::http::StatusCode::OK
            }
        }),
    );
    let hook_task = tokio::spawn(async move {
        axum::serve(hook_listener, hook_app).await.unwrap();
    });

    let webhooks = event_outbox::EventWebhooksConfig {
        version: 1,
        subscribers: vec![event_outbox::WebhookSubscriberSpec {
            id: "mcp-parity-sub".into(),
            url: format!("http://{hook_addr}/hook"),
            secret_env: None,
            projects: vec!["one".into()],
            events: vec!["decision.requested".into()],
        }],
    };
    let server = start_server(store, Some(webhooks)).await;
    let mcp = connect_mcp(&server, A).await;

    let prepared_session = call_mcp(
        &mcp,
        "awr_team_query",
        json!({ "protocol_version": 1, "op": "work.prepare", "work_id": "a" }),
    )
    .await;
    let start_cmd = serde_json::to_value(command(
        &prepared_session,
        "mcp-outbox-session-1",
        "session.start",
        json!({ "conversation_id": "mcp-outbox-conv" }),
    ))
    .unwrap();
    let started = call_mcp(&mcp, "awr_team_command", start_cmd).await;
    let session_id = started["receipt"]["data"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_owned();

    let prepared = call_mcp(
        &mcp,
        "awr_team_query",
        json!({ "protocol_version": 1, "op": "work.prepare", "work_id": "a" }),
    )
    .await;
    let work_version = prepared["data"]["runtime"]["work_version"]
        .as_str()
        .unwrap_or("0");
    let claim_cmd = serde_json::to_value(command(
        &prepared,
        "mcp-outbox-claim-1",
        "task.claim_available",
        json!({
            "session_id": session_id,
            "expected_session_version": "1",
            "expected_responsibility_version": prepared["data"]["responsibility"]["version"],
            "expected_work_version": work_version,
            "ttl_seconds": 3600
        }),
    ))
    .unwrap();
    let claim = call_mcp(&mcp, "awr_team_command", claim_cmd).await;

    let prepared_after_claim = call_mcp(
        &mcp,
        "awr_team_query",
        json!({ "protocol_version": 1, "op": "work.prepare", "work_id": "a" }),
    )
    .await;
    let decision_cmd = serde_json::to_value(command(
        &prepared_after_claim,
        "mcp-outbox-decision-1",
        "decision.request",
        json!({
            "session_id": claim["receipt"]["data"]["session_id"],
            "expected_session_version": "1",
            "claim_id": claim["receipt"]["data"]["claim_id"],
            "expected_fence": claim["receipt"]["data"]["fence"],
            "expected_lease_version": claim["receipt"]["data"]["lease_version"],
            "request_key": "decide-api-shape",
            "question": "Should the endpoint paginate by cursor?",
            "impact": "Affects mobile client caching.",
            "allowed_responder_person_ids": ["agent"]
        }),
    ))
    .unwrap();
    let decision_receipt = call_mcp(&mcp, "awr_team_command", decision_cmd).await;
    assert_eq!(decision_receipt["receipt"]["op"], "decision.request");

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !received.lock().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("expected webhook delivery from MCP awr_team_command");

    let events = received.lock().await;
    assert_eq!(events[0]["event_kind"], "decision.requested");
    assert_eq!(events[0]["source_op"], "decision.request");
    assert_eq!(events[0]["work_id"], "a");

    mcp.cancel().await.unwrap();
    hook_task.abort();
}
