//! Lightweight signed Event Outbox & Webhook dispatcher (`AWR-TGA-006`).
//!
//! Emits 4 high-signal Team lifecycle events (`review.opened`, `decision.requested`,
//! `execution.blocked_or_unknown`, `work.completed`) asynchronously after committed Team
//! commands, signing each HTTP delivery with HMAC-SHA256 (`X-AWR-Signature-256`).

use crate::service::{ProjectBinding, ServiceConfig};
use awr_core::Id;
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    io::Read,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use url::Url;

pub const EVENT_WEBHOOKS_CONFIG_ENV: &str = "AWR_TEAM_EVENT_WEBHOOKS_CONFIG";
const MAX_SUBSCRIBERS: usize = 32;
const OUTBOX_CAPACITY: usize = 256;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_DELAYS_MS: &[u64] = &[200, 600, 1800];

pub const HIGH_SIGNAL_EVENTS: &[&str] = &[
    "review.opened",
    "decision.requested",
    "execution.blocked_or_unknown",
    "work.completed",
];

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventWebhooksConfig {
    pub version: u32,
    #[serde(default)]
    pub subscribers: Vec<WebhookSubscriberSpec>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookSubscriberSpec {
    pub id: String,
    pub url: String,
    /// Environment variable name holding the HMAC signing secret (never inline secrets).
    pub secret_env: Option<String>,
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub events: Vec<String>,
}

#[derive(Clone)]
struct ResolvedSubscriber {
    id: String,
    url: String,
    secret: Option<String>,
    projects: BTreeSet<String>,
    events: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TeamOutboundEvent {
    pub schema_version: u32,
    pub event_id: String,
    pub event_kind: String,
    pub occurred_at_ms: u64,
    pub project_key: String,
    pub project_id: String,
    pub work_id: Option<String>,
    pub source_op: String,
    pub target_actor_ids: Vec<String>,
    pub summary: String,
    pub allowed_actions: Vec<String>,
}

impl EventWebhooksConfig {
    pub fn from_environment(service: &ServiceConfig) -> Result<Option<Self>, String> {
        let Some(path) = std::env::var_os(EVENT_WEBHOOKS_CONFIG_ENV) else {
            return Ok(None);
        };
        Self::read(Path::new(&path), service).map(Some)
    }

    pub fn read(path: &Path, service: &ServiceConfig) -> Result<Self, String> {
        let mut text = String::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(65537).read_to_string(&mut text))
            .map_err(|_| "could not read event webhook configuration".to_string())?;
        if text.len() > 65536 {
            return Err("event webhook configuration is too large".into());
        }
        let config: Self =
            toml::from_str(&text).map_err(|_| "invalid event webhook configuration".to_string())?;
        config.validate(service)?;
        Ok(config)
    }

    pub fn validate(&self, service: &ServiceConfig) -> Result<(), String> {
        if self.version != 1 || self.subscribers.len() > MAX_SUBSCRIBERS {
            return Err("unsupported event webhook version or subscriber count".into());
        }
        let known_projects: BTreeSet<&str> =
            service.projects.iter().map(|p| p.key.as_str()).collect();
        let mut ids = BTreeSet::new();
        for sub in &self.subscribers {
            if sub.id.is_empty()
                || sub.id.len() > 128
                || !sub
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                || !ids.insert(&sub.id)
            {
                return Err("invalid or duplicate webhook subscriber id".into());
            }
            let parsed = Url::parse(&sub.url)
                .map_err(|_| "webhook subscriber url must be a valid http(s) URL".to_string())?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err("webhook subscriber url must use http or https".into());
            }
            if let Some(env_name) = &sub.secret_env {
                let bytes = env_name.as_bytes();
                if !(1..=128).contains(&bytes.len())
                    || (!bytes[0].is_ascii_uppercase() && bytes[0] != b'_')
                    || !bytes
                        .iter()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
                {
                    return Err(
                        "webhook secret_env must be a valid environment variable name".into(),
                    );
                }
            }
            for project in &sub.projects {
                if !known_projects.contains(project.as_str()) {
                    return Err(format!(
                        "webhook subscriber references unknown project {project}"
                    ));
                }
            }
            for event in &sub.events {
                if !HIGH_SIGNAL_EVENTS.contains(&event.as_str()) {
                    return Err(format!("unsupported webhook event kind {event}"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(crate) struct EventOutbox {
    tx: Option<mpsc::Sender<TeamOutboundEvent>>,
}

impl EventOutbox {
    pub(crate) fn disabled() -> Self {
        Self { tx: None }
    }

    pub(crate) fn start_with_env<F>(
        config: Option<EventWebhooksConfig>,
        get_env: F,
    ) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let Some(config) = config else {
            return Ok(Self::disabled());
        };
        if config.subscribers.is_empty() {
            return Ok(Self::disabled());
        }
        let mut resolved = Vec::with_capacity(config.subscribers.len());
        for sub in config.subscribers {
            let secret = match sub.secret_env {
                Some(ref env_name) => {
                    let val = get_env(env_name).filter(|s| !s.is_empty()).ok_or_else(|| {
                        format!("missing webhook signing secret environment variable {env_name}")
                    })?;
                    Some(val)
                }
                None => None,
            };
            resolved.push(ResolvedSubscriber {
                id: sub.id,
                url: sub.url,
                secret,
                projects: sub.projects.into_iter().collect(),
                events: sub.events.into_iter().collect(),
            });
        }

        let (tx, mut rx) = mpsc::channel::<TeamOutboundEvent>(OUTBOX_CAPACITY);
        let subscribers = Arc::new(resolved);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let subs = subscribers.clone();
                tokio::spawn(async move {
                    deliver_event(&subs, &event).await;
                });
            }
        });
        Ok(Self { tx: Some(tx) })
    }

    pub(crate) fn emit_for_command(
        &self,
        project: &ProjectBinding,
        op: &str,
        work_id: Option<&str>,
        response_value: &Value,
    ) {
        let Some(tx) = &self.tx else {
            return;
        };
        let Some(event) = classify_command_event(project, op, work_id, response_value) else {
            return;
        };
        let _ = tx.try_send(event);
    }
}

pub fn classify_command_event(
    project: &ProjectBinding,
    op: &str,
    work_id: Option<&str>,
    response_value: &Value,
) -> Option<TeamOutboundEvent> {
    let (event_kind, allowed_actions, default_summary): (&str, Vec<&str>, String) = match op {
        "review.open" | "delivery.submit_and_request_review" => (
            "review.opened",
            vec!["review.decide"],
            format!(
                "Review requested for {}",
                work_id.unwrap_or(&project.project_id)
            ),
        ),
        "decision.request" | "planning.suggest" | "handoff.propose" => (
            "decision.requested",
            vec!["decision.respond", "admission.decide", "handoff.accept"],
            format!(
                "Decision or approval requested via {op} for {}",
                work_id.unwrap_or(&project.project_id)
            ),
        ),
        "execution.report" => {
            let text = response_value.to_string().to_ascii_lowercase();
            if text.contains("unknown_outcome")
                || text.contains("\"failed\"")
                || text.contains("\"blocked\"")
            {
                (
                    "execution.blocked_or_unknown",
                    vec!["execution.reconcile"],
                    format!(
                        "Execution requires attention for {}",
                        work_id.unwrap_or(&project.project_id)
                    ),
                )
            } else {
                return None;
            }
        }
        "work.complete" | "delivery.finalize" => (
            "work.completed",
            vec![],
            format!(
                "Work completed for {}",
                work_id.unwrap_or(&project.project_id)
            ),
        ),
        _ => return None,
    };

    let target_actor_ids = extract_target_actors(response_value);
    let summary = response_value
        .pointer("/data/summary")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or(default_summary);
    let occurred_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    Some(TeamOutboundEvent {
        schema_version: 1,
        event_id: Id::new().to_string(),
        event_kind: event_kind.into(),
        occurred_at_ms,
        project_key: project.key.clone(),
        project_id: project.project_id.clone(),
        work_id: work_id.map(str::to_owned),
        source_op: op.into(),
        target_actor_ids,
        summary,
        allowed_actions: allowed_actions.into_iter().map(str::to_owned).collect(),
    })
}

fn extract_target_actors(value: &Value) -> Vec<String> {
    let mut actors = BTreeSet::new();
    for pointer in [
        "/data/reviewer_id",
        "/data/to_actor_id",
        "/data/target_actor_id",
        "/data/responsibility/independent_reviewer",
    ] {
        if let Some(id) = value.pointer(pointer).and_then(Value::as_str)
            && !id.is_empty()
        {
            actors.insert(id.to_owned());
        }
    }
    if let Some(arr) = value
        .pointer("/data/target_actor_ids")
        .and_then(Value::as_array)
    {
        for item in arr {
            if let Some(id) = item.as_str()
                && !id.is_empty()
            {
                actors.insert(id.to_owned());
            }
        }
    }
    actors.into_iter().collect()
}

pub fn sign_payload(secret: &str, payload: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, payload);
    let mut hex = String::with_capacity(7 + tag.as_ref().len() * 2);
    hex.push_str("sha256=");
    for b in tag.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

async fn deliver_event(subscribers: &[ResolvedSubscriber], event: &TeamOutboundEvent) {
    let Ok(body) = serde_json::to_vec(event) else {
        return;
    };
    for sub in subscribers {
        if !sub.projects.is_empty() && !sub.projects.contains(&event.project_key) {
            continue;
        }
        if !sub.events.is_empty() && !sub.events.contains(&event.event_kind) {
            continue;
        }
        let signature = sub.secret.as_deref().map(|s| sign_payload(s, &body));
        for attempt in 0..=RETRY_DELAYS_MS.len() {
            let url = sub.url.clone();
            let event_id = event.event_id.clone();
            let event_kind = event.event_kind.clone();
            let sig = signature.clone();
            let payload = body.clone();
            let _sub_id = sub.id.clone();
            let sent = tokio::task::spawn_blocking(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(DELIVERY_TIMEOUT))
                    .http_status_as_error(false)
                    .build()
                    .into();
                let mut req = agent
                    .post(&url)
                    .header("Content-Type", "application/json")
                    .header("X-AWR-Event-Id", &event_id)
                    .header("X-AWR-Event-Kind", &event_kind);
                if let Some(sig) = &sig {
                    req = req.header("X-AWR-Signature-256", sig);
                }
                match req.send(payload.as_slice()) {
                    Ok(resp) => (200..300).contains(&resp.status().as_u16()),
                    Err(_) => false,
                }
            })
            .await
            .unwrap_or(false);
            if sent {
                break;
            }
            if let Some(delay_ms) = RETRY_DELAYS_MS.get(attempt) {
                tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    fn sample_project() -> ProjectBinding {
        ProjectBinding {
            key: "awr".into(),
            tenant_id: "tenant".into(),
            project_id: "PRJ-1".into(),
        }
    }

    #[test]
    fn classifies_high_signal_commands_and_ignores_routine_ops() {
        let project = sample_project();
        let review = classify_command_event(
            &project,
            "delivery.submit_and_request_review",
            Some("W-1"),
            &json!({"data": {"reviewer_id": "alice", "summary": "PR #779 ready"}}),
        )
        .unwrap();
        assert_eq!(review.event_kind, "review.opened");
        assert_eq!(review.target_actor_ids, vec!["alice"]);
        assert_eq!(review.allowed_actions, vec!["review.decide"]);

        let ok_exec = classify_command_event(
            &project,
            "execution.report",
            Some("W-1"),
            &json!({"data": {"outcome": "succeeded"}}),
        );
        assert!(ok_exec.is_none());

        let unknown_exec = classify_command_event(
            &project,
            "execution.report",
            Some("W-1"),
            &json!({"data": {"outcome": "unknown_outcome"}}),
        )
        .unwrap();
        assert_eq!(unknown_exec.event_kind, "execution.blocked_or_unknown");

        assert!(
            classify_command_event(&project, "session.checkpoint", Some("W-1"), &json!({}))
                .is_none()
        );
    }

    #[tokio::test]
    async fn retries_transient_failure_and_delivers_valid_hmac_signature() {
        #[derive(Clone)]
        struct Capture {
            attempts: Arc<AtomicUsize>,
            received: Arc<Mutex<Option<(String, String, Vec<u8>)>>>,
        }

        let capture = Capture {
            attempts: Arc::new(AtomicUsize::new(0)),
            received: Arc::new(Mutex::new(None)),
        };
        let app =
            Router::new()
                .route(
                    "/hook",
                    post(
                        |State(cap): State<Capture>,
                         headers: HeaderMap,
                         body: axum::body::Bytes| async move {
                            let n = cap.attempts.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                return StatusCode::INTERNAL_SERVER_ERROR;
                            }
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
                            *cap.received.lock().await = Some((kind, sig, body.to_vec()));
                            StatusCode::OK
                        },
                    ),
                )
                .with_state(capture.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let config = EventWebhooksConfig {
            version: 1,
            subscribers: vec![WebhookSubscriberSpec {
                id: "tellme".into(),
                url: format!("http://{addr}/hook"),
                secret_env: Some("TEST_HOOK_SECRET".into()),
                projects: vec!["awr".into()],
                events: vec!["review.opened".into()],
            }],
        };
        let outbox = EventOutbox::start_with_env(Some(config), |name| {
            (name == "TEST_HOOK_SECRET").then(|| "super-secret-key".into())
        })
        .unwrap();

        outbox.emit_for_command(
            &sample_project(),
            "delivery.submit_and_request_review",
            Some("W-42"),
            &json!({"data": {"reviewer_id": "bob"}}),
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if capture.received.lock().await.is_some() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for webhook delivery"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        assert_eq!(capture.attempts.load(Ordering::SeqCst), 2);
        let (kind, sig, bytes) = capture.received.lock().await.clone().unwrap();
        assert_eq!(kind, "review.opened");
        assert_eq!(sig, sign_payload("super-secret-key", &bytes));
        let parsed: TeamOutboundEvent = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.work_id.as_deref(), Some("W-42"));
        assert_eq!(parsed.target_actor_ids, vec!["bob"]);
    }
}
