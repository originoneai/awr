//! End-to-end PostgreSQL tests for schema v71 production durability:
//! 1. Durable Webhook Outbox (`awr_team.webhook_outbox`): survives restarts,
//!    retries transient failures with HMAC signatures, and dead-letters after max attempts.
//! 2. Encrypted Team Web sessions (`awr_team.web_sessions`): shared across
//!    multiple `awr-server` replicas, instant cross-replica revocation, zero plaintext bearer in PG.
#![cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;

use awr_server::service::{
    ProjectBinding, RouterOptions, ServiceConfig,
    event_outbox::{
        DurableOutboxOptions, EventOutbox, EventWebhooksConfig, WebhookSubscriberSpec, sign_payload,
    },
};
use awr_team_pg::{NewWebhookOutboxEvent, WorkstreamReadStore};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use fixture::*;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::Mutex};

const TEST_SESSION_KEY: &str = "synthetic-test-web-session-key-0123456789abcdef0123456789abcdef";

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

async fn start_replica(
    store: WorkstreamReadStore,
    projects: Vec<ProjectBinding>,
    web_session_key: Option<&str>,
) -> Server {
    store.check_schema().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = "http://127.0.0.1:7381".to_string();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![origin.clone()],
        oauth: None,
        web_sso: None,
        projects,
    };
    let router = awr_server::service::router_with_options(
        config,
        address,
        store,
        RouterOptions {
            web_dist: None,
            event_webhooks: None,
            outbox_options: None,
            web_session_key: web_session_key.map(str::to_owned),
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
    let mut h = reqwest::header::HeaderMap::new();
    h.insert("origin", origin.parse().unwrap());
    h.insert("x-awr-web", "1".parse().unwrap());
    h.insert("content-type", "application/json".parse().unwrap());
    if let Some(c) = cookie {
        h.insert("cookie", c.parse().unwrap());
    }
    h
}

fn session_cookie(set_cookie: &reqwest::header::HeaderValue) -> String {
    set_cookie
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_string()
}

async fn login_cookie(server: &Server, bearer: &str) -> String {
    let response = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({"bearer": bearer}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    session_cookie(response.headers().get("set-cookie").unwrap())
}

#[tokio::test]
async fn pg_web_sessions_survive_restarts_work_across_replicas_and_never_store_plaintext_bearer() {
    let (_guard, admin, db, store1) = setup().await;
    let store2 =
        WorkstreamReadStore::from_config(common::with_app_role(&common::test_config(), &db));
    let store3 =
        WorkstreamReadStore::from_config(common::with_app_role(&common::test_config(), &db));
    let projects = vec![ProjectBinding {
        key: "one".into(),
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
    }];

    // Two independent replicas share PostgreSQL web sessions without any local file lock.
    let replica1 = start_replica(store1, projects.clone(), Some(TEST_SESSION_KEY)).await;
    let replica2 = start_replica(store2, projects.clone(), Some(TEST_SESSION_KEY)).await;

    let cookie_a1 = login_cookie(&replica1, A).await;
    let cookie_a2 = login_cookie(&replica2, A).await;
    let cookie_b = login_cookie(&replica1, B).await;

    // Audit the PostgreSQL table directly: zero plaintext bearer tokens anywhere.
    let rows = admin
        .query(
            "SELECT session_id, connection_id, tenant_id, actor_id, client_id,
                    bearer_ciphertext, bearer_fingerprint, revoked
             FROM awr_team.web_sessions",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        let session_id: String = row.get(0);
        let connection_id: String = row.get(1);
        let tenant_id: String = row.get(2);
        let actor_id: String = row.get(3);
        let client_id: String = row.get(4);
        let ciphertext: String = row.get(5);
        let fingerprint: String = row.get(6);
        assert_eq!(tenant_id, TENANT);
        assert_eq!(actor_id, "agent");
        assert!(!client_id.is_empty());
        assert!(ciphertext.starts_with("v1:"));
        assert!(fingerprint.starts_with("hmac256:"));
        for text in [&session_id, &connection_id, &ciphertext, &fingerprint] {
            assert!(!text.contains(A), "plaintext bearer A leaked to PG");
            assert!(!text.contains(B), "plaintext bearer B leaked to PG");
            assert!(!text.contains("awr1."), "raw awr1. token leaked to PG");
        }
    }

    // Cookie created on Replica 1 works seamlessly on Replica 2.
    let inspect = http()
        .get(format!("{}/v1/web/session", replica2.base))
        .headers(web_headers(&replica2.origin, Some(&cookie_a1)))
        .send()
        .await
        .unwrap();
    assert_eq!(inspect.status(), 200);
    let inspect_body: Value = inspect.json().await.unwrap();
    assert_eq!(inspect_body["projects"], json!(["one"]));

    // Connections listing on Replica 2 sees both browser sessions and reports postgres_encrypted.
    let list_resp = http()
        .post(format!(
            "{}/v1/web/projects/one/connections/list",
            replica2.base
        ))
        .headers(web_headers(&replica2.origin, Some(&cookie_a1)))
        .json(&json!({"protocol_version": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), 200);
    let list_body: Value = list_resp.json().await.unwrap();
    assert_eq!(
        list_body["data"]["derived_connections_persistence"],
        "postgres_encrypted"
    );
    let browsers: Vec<&Value> = list_body["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "browser")
        .collect();
    assert_eq!(browsers.len(), 2);
    for secret in [A, B, &cookie_a1, &cookie_a2, &cookie_b, TEST_SESSION_KEY] {
        assert!(!list_body.to_string().contains(secret));
    }

    // Drop Replica 1 and start Replica 3 to verify restart durability.
    drop(replica1);
    let replica3 = start_replica(store3, projects, Some(TEST_SESSION_KEY)).await;
    let after_restart = http()
        .get(format!("{}/v1/web/projects", replica3.base))
        .headers(web_headers(&replica3.origin, Some(&cookie_a1)))
        .send()
        .await
        .unwrap();
    assert_eq!(after_restart.status(), 200);

    // Revoke cookie_a2 via connections/revoke on Replica 2 -> immediately rejected on Replica 3.
    let other_browser_id = browsers
        .iter()
        .find(|item| item["is_current"] == false)
        .unwrap()["connection_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let revoke_conn = http()
        .post(format!(
            "{}/v1/web/projects/one/connections/revoke",
            replica2.base
        ))
        .headers(web_headers(&replica2.origin, Some(&cookie_a1)))
        .json(&json!({"protocol_version": 1, "connection_id": other_browser_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_conn.status(), 200);

    let revoked_a2 = http()
        .get(format!("{}/v1/web/session", replica3.base))
        .headers(web_headers(&replica3.origin, Some(&cookie_a2)))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_a2.status(), 401);

    // Revoke all_mine for bearer A on Replica 2 -> cookie_a1 rejected on Replica 3, bearer B stays live.
    let revoke_all = http()
        .post(format!("{}/v1/web/session/revoke", replica2.base))
        .headers(web_headers(&replica2.origin, Some(&cookie_a1)))
        .json(&json!({"all_mine": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_all.status(), 200);

    let revoked_a1 = http()
        .get(format!("{}/v1/web/session", replica3.base))
        .headers(web_headers(&replica3.origin, Some(&cookie_a1)))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_a1.status(), 401);

    let still_live_b = http()
        .get(format!("{}/v1/web/session", replica3.base))
        .headers(web_headers(&replica3.origin, Some(&cookie_b)))
        .send()
        .await
        .unwrap();
    assert_eq!(still_live_b.status(), 200);
}

#[tokio::test]
async fn durable_webhook_outbox_survives_restart_retries_and_dead_letters() {
    let (_guard, _admin, _db, store) = setup().await;
    let outbox_store = store.webhook_outbox();

    // 1. Enqueue an event BEFORE any dispatcher starts (simulating restart with pending rows).
    let pending_payload = json!({
        "schema_version": 1,
        "event_id": "evt-restart-1",
        "event_kind": "review.opened",
        "occurred_at_ms": 1000,
        "project_key": "one",
        "project_id": PROJECT,
        "work_id": "W-99",
        "source_op": "review.open",
        "target_actor_ids": ["alice"],
        "summary": "Review ready",
        "allowed_actions": ["review.decide"]
    })
    .to_string();
    outbox_store
        .enqueue_webhook_events(&[NewWebhookOutboxEvent {
            event_id: "evt-restart-1".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            project_key: "one".into(),
            subscriber_id: "flaky-ok".into(),
            event_kind: "review.opened".into(),
            payload_json: pending_payload,
            created_at_ms: 1000,
            next_attempt_at_ms: 1000,
        }])
        .await
        .unwrap();

    #[derive(Clone)]
    struct Capture {
        ok_attempts: Arc<AtomicUsize>,
        dead_attempts: Arc<AtomicUsize>,
        received: Arc<Mutex<Option<(String, String, String, Vec<u8>)>>>,
    }
    let capture = Capture {
        ok_attempts: Arc::new(AtomicUsize::new(0)),
        dead_attempts: Arc::new(AtomicUsize::new(0)),
        received: Arc::new(Mutex::new(None)),
    };
    let app = Router::new()
        .route(
            "/flaky",
            post(
                |State(cap): State<Capture>, headers: HeaderMap, body: axum::body::Bytes| async move {
                    let n = cap.ok_attempts.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        return StatusCode::INTERNAL_SERVER_ERROR;
                    }
                    let id = headers
                        .get("x-awr-event-id")
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned();
                    let kind = headers
                        .get("x-awr-event-kind")
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned();
                    let sig = headers
                        .get("x-awr-signature-256")
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned();
                    *cap.received.lock().await = Some((id, kind, sig, body.to_vec()));
                    StatusCode::OK
                },
            ),
        )
        .route(
            "/always-503",
            post(|State(cap): State<Capture>| async move {
                cap.dead_attempts.fetch_add(1, Ordering::SeqCst);
                StatusCode::SERVICE_UNAVAILABLE
            }),
        )
        .with_state(capture.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let receiver_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let config = EventWebhooksConfig {
        version: 1,
        subscribers: vec![
            WebhookSubscriberSpec {
                id: "flaky-ok".into(),
                url: format!("http://{addr}/flaky"),
                secret_env: Some("HOOK_SECRET_OK".into()),
                projects: vec!["one".into()],
                events: vec!["review.opened".into()],
            },
            WebhookSubscriberSpec {
                id: "always-fail".into(),
                url: format!("http://{addr}/always-503"),
                secret_env: None,
                projects: vec!["one".into()],
                events: vec!["work.completed".into()],
            },
        ],
    };

    let options = DurableOutboxOptions {
        poll_interval: Duration::from_millis(25),
        lease_ms: 5_000,
        max_attempts: 3,
        retry_base_delay_ms: 40,
        batch_size: 16,
    };
    let dispatcher = EventOutbox::start_durable_with_options(
        Some(config),
        outbox_store.clone(),
        options,
        |name| (name == "HOOK_SECRET_OK").then(|| "durable-hook-secret".into()),
    )
    .unwrap();

    // Also emit a live command event targeting the always-failing subscriber.
    let project = ProjectBinding {
        key: "one".into(),
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
    };
    dispatcher
        .emit_for_command(
            &project,
            "work.complete",
            Some("W-dead"),
            &json!({"data": {"summary": "will dead-letter"}}),
        )
        .await;

    // Wait for both: restart event delivered and failing event dead-lettered.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let restart_row = outbox_store
            .get_event(TENANT, PROJECT, "evt-restart-1")
            .await
            .unwrap()
            .unwrap();
        let dead_rows = outbox_store
            .list_project_events(TENANT, PROJECT, Some("dead_letter"), 10)
            .await
            .unwrap();
        if restart_row.status == "delivered" && dead_rows.len() == 1 {
            assert_eq!(restart_row.attempts, 2);
            assert!(restart_row.delivered_at_ms.is_some());
            assert_eq!(dead_rows[0].subscriber_id, "always-fail");
            assert_eq!(dead_rows[0].attempts, 3);
            assert_eq!(dead_rows[0].last_error.as_deref(), Some("http status 503"));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for durable outbox delivery & dead-letter (restart={}, dead={})",
            restart_row.status,
            dead_rows.len()
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let (id, kind, sig, body) = capture.received.lock().await.clone().unwrap();
    assert_eq!(id, "evt-restart-1");
    assert_eq!(kind, "review.opened");
    assert_eq!(sig, sign_payload("durable-hook-secret", &body));
    assert_eq!(capture.ok_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(capture.dead_attempts.load(Ordering::SeqCst), 3);

    drop(dispatcher);
    receiver_task.abort();
}

#[tokio::test]
async fn router_rejects_short_web_session_key_and_falls_back_when_unset() {
    let (_guard, _admin, _db, store) = setup().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec!["http://127.0.0.1:7381".into()],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    };
    let bad = awr_server::service::router_with_options(
        config.clone(),
        address,
        WorkstreamReadStore::new("host=127.0.0.1 port=1 dbname=unused"),
        RouterOptions {
            web_session_key: Some("too-short".into()),
            ..RouterOptions::default()
        },
        |_| None,
    );
    assert!(bad.is_err());

    let fallback = awr_server::service::router_with_options(
        config,
        address,
        store,
        RouterOptions {
            web_session_key: Some(String::new()),
            ..RouterOptions::default()
        },
        |_| None,
    );
    assert!(fallback.is_ok());
}
