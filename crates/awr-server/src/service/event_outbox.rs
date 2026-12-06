//! Signed Event Outbox & Webhook dispatcher (`AWR-TGA-006`, durable PG outbox in schema v71).
//!
//! Emits 4 high-signal Team lifecycle events (`review.opened`, `decision.requested`,
//! `execution.blocked_or_unknown`, `work.completed`) after committed Team commands,
//! signing each HTTP delivery with HMAC-SHA256 (`X-AWR-Signature-256`).
//!
//! When backed by `WebhookOutboxStore` (production PostgreSQL `serve()`), matching
//! deliveries are persisted into `awr_team.webhook_outbox` before returning and
//! dispatched asynchronously via `FOR UPDATE SKIP LOCKED` with leases, exponential
//! backoff retries, and dead-lettering after `max_attempts`, surviving restarts and
//! coordinating safely across multiple `awr-server` replicas.

use crate::service::{ProjectBinding, ServiceConfig};
use awr_core::Id;
use awr_team_pg::{ClaimedWebhookEvent, NewWebhookOutboxEvent, WebhookOutboxStore};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, mpsc, watch};
use url::Url;

pub const EVENT_WEBHOOKS_CONFIG_ENV: &str = "AWR_TEAM_EVENT_WEBHOOKS_CONFIG";
const MAX_SUBSCRIBERS: usize = 32;
const OUTBOX_CAPACITY: usize = 256;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_DELAYS_MS: &[u64] = &[200, 600, 1800];

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const DEFAULT_LEASE_MS: i64 = 30_000;
const DEFAULT_MAX_ATTEMPTS: i32 = 5;
const DEFAULT_RETRY_BASE_DELAY_MS: u64 = 1_000;
const MAX_RETRY_DELAY_MS: u64 = 300_000;
const DEFAULT_BATCH_SIZE: i64 = 16;
const ENQUEUE_TIMEOUT: Duration = Duration::from_secs(5);

pub const HIGH_SIGNAL_EVENTS: &[&str] = &[
    "review.opened",
    "decision.requested",
    "execution.blocked_or_unknown",
    "work.completed",
];

#[derive(Clone, Debug)]
pub struct DurableOutboxOptions {
    pub poll_interval: Duration,
    pub lease_ms: i64,
    pub max_attempts: i32,
    pub retry_base_delay_ms: u64,
    pub batch_size: i64,
}

impl Default for DurableOutboxOptions {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
            lease_ms: DEFAULT_LEASE_MS,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            retry_base_delay_ms: DEFAULT_RETRY_BASE_DELAY_MS,
            batch_size: DEFAULT_BATCH_SIZE,
        }
    }
}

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

impl ResolvedSubscriber {
    fn matches(&self, project_key: &str, event_kind: &str) -> bool {
        (self.projects.is_empty() || self.projects.contains(project_key))
            && (self.events.is_empty() || self.events.contains(event_kind))
    }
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

struct DispatcherGuard {
    stop: watch::Sender<bool>,
}

impl Drop for DispatcherGuard {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

struct DurableOutboxHandle {
    store: WebhookOutboxStore,
    subscribers: Arc<Vec<ResolvedSubscriber>>,
    notify: Arc<Notify>,
    _guard: DispatcherGuard,
}

#[derive(Clone, Default)]
enum OutboxMode {
    #[default]
    Disabled,
    InMemory(mpsc::Sender<TeamOutboundEvent>),
    Durable(Arc<DurableOutboxHandle>),
}

#[derive(Clone, Default)]
pub struct EventOutbox {
    mode: OutboxMode,
}

fn resolve_subscribers<F>(
    config: EventWebhooksConfig,
    get_env: F,
) -> Result<Vec<ResolvedSubscriber>, String>
where
    F: Fn(&str) -> Option<String>,
{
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
    Ok(resolved)
}

impl EventOutbox {
    pub fn disabled() -> Self {
        Self {
            mode: OutboxMode::Disabled,
        }
    }

    /// Lightweight in-memory dispatcher used when no PostgreSQL outbox store is attached.
    pub fn start_with_env<F>(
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
        let resolved = resolve_subscribers(config, get_env)?;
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
        Ok(Self {
            mode: OutboxMode::InMemory(tx),
        })
    }

    /// Production durable PostgreSQL dispatcher with default polling, leasing, and retry bounds.
    pub fn start_durable_with_env<F>(
        config: Option<EventWebhooksConfig>,
        store: WebhookOutboxStore,
        get_env: F,
    ) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::start_durable_with_options(config, store, DurableOutboxOptions::default(), get_env)
    }

    /// Durable PostgreSQL dispatcher with explicit polling, lease, and retry options.
    pub fn start_durable_with_options<F>(
        config: Option<EventWebhooksConfig>,
        store: WebhookOutboxStore,
        options: DurableOutboxOptions,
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
        if options.lease_ms <= 0 || options.max_attempts < 1 || options.batch_size <= 0 {
            return Err("invalid durable webhook outbox options".into());
        }
        let resolved = resolve_subscribers(config, get_env)?;
        let subscribers = Arc::new(resolved);
        let notify = Arc::new(Notify::new());
        let (stop_tx, stop_rx) = watch::channel(false);

        let bg_store = store.clone();
        let bg_subs = subscribers.clone();
        let bg_notify = notify.clone();
        tokio::spawn(async move {
            run_durable_dispatcher(bg_store, bg_subs, bg_notify, stop_rx, options).await;
        });

        Ok(Self {
            mode: OutboxMode::Durable(Arc::new(DurableOutboxHandle {
                store,
                subscribers,
                notify,
                _guard: DispatcherGuard { stop: stop_tx },
            })),
        })
    }

    pub async fn emit_for_command(
        &self,
        project: &ProjectBinding,
        op: &str,
        work_id: Option<&str>,
        response_value: &Value,
    ) {
        match &self.mode {
            OutboxMode::Disabled => {}
            OutboxMode::InMemory(tx) => {
                if let Some(event) = classify_command_event(project, op, work_id, response_value) {
                    let _ = tx.try_send(event);
                }
            }
            OutboxMode::Durable(handle) => {
                let Some(event) = classify_command_event(project, op, work_id, response_value)
                else {
                    return;
                };
                let rows = build_outbox_rows(project, &handle.subscribers, &event);
                if rows.is_empty() {
                    return;
                }
                match tokio::time::timeout(
                    ENQUEUE_TIMEOUT,
                    handle.store.enqueue_webhook_events(&rows),
                )
                .await
                {
                    Ok(Ok(inserted)) if inserted > 0 => handle.notify.notify_one(),
                    Ok(Ok(_)) => {}
                    Ok(Err(_)) | Err(_) => {
                        // Do not turn an already-committed Team command into a retryable error.
                        eprintln!("awr-server: durable webhook outbox enqueue failed");
                    }
                }
            }
        }
    }

    /// Wake the durable background dispatcher immediately (useful after restart or manual seed).
    pub fn wake(&self) {
        if let OutboxMode::Durable(handle) = &self.mode {
            handle.notify.notify_one();
        }
    }
}

fn build_outbox_rows(
    project: &ProjectBinding,
    subscribers: &[ResolvedSubscriber],
    event: &TeamOutboundEvent,
) -> Vec<NewWebhookOutboxEvent> {
    let mut rows = Vec::new();
    let created_at_ms = i64::try_from(event.occurred_at_ms).unwrap_or(0);
    for sub in subscribers {
        if !sub.matches(&event.project_key, &event.event_kind) {
            continue;
        }
        let mut delivery_event = event.clone();
        if !rows.is_empty() {
            delivery_event.event_id = Id::new().to_string();
        }
        let Ok(payload_json) = serde_json::to_string(&delivery_event) else {
            continue;
        };
        rows.push(NewWebhookOutboxEvent {
            event_id: delivery_event.event_id,
            tenant_id: project.tenant_id.clone(),
            project_id: project.project_id.clone(),
            project_key: project.key.clone(),
            subscriber_id: sub.id.clone(),
            event_kind: delivery_event.event_kind,
            payload_json,
            created_at_ms,
            next_attempt_at_ms: created_at_ms,
        });
    }
    rows
}

fn now_ms_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

pub fn retry_backoff_delay_ms(prior_attempts: i32, base_delay_ms: u64) -> u64 {
    let shift = u32::try_from(prior_attempts.max(0)).unwrap_or(0).min(10);
    base_delay_ms
        .saturating_mul(1u64 << shift)
        .min(MAX_RETRY_DELAY_MS)
}

async fn run_durable_dispatcher(
    store: WebhookOutboxStore,
    subscribers: Arc<Vec<ResolvedSubscriber>>,
    notify: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
    options: DurableOutboxOptions,
) {
    let sub_map: Arc<BTreeMap<String, ResolvedSubscriber>> = Arc::new(
        subscribers
            .iter()
            .cloned()
            .map(|s| (s.id.clone(), s))
            .collect(),
    );
    let subscriber_ids: Vec<String> = subscribers.iter().map(|s| s.id.clone()).collect();

    loop {
        if *stop.borrow() {
            break;
        }
        let claimed = match store
            .claim_due_webhook_events(
                Some(&subscriber_ids),
                now_ms_i64(),
                options.lease_ms,
                options.batch_size,
            )
            .await
        {
            Ok(batch) => batch,
            Err(_) => {
                tokio::select! {
                    biased;
                    _ = stop.changed() => break,
                    _ = tokio::time::sleep(options.poll_interval) => continue,
                }
            }
        };

        if !claimed.is_empty() {
            let mut tasks = Vec::with_capacity(claimed.len());
            for row in claimed {
                let store = store.clone();
                let sub_map = sub_map.clone();
                let opts = options.clone();
                tasks.push(tokio::spawn(async move {
                    process_claimed_event(&store, &sub_map, &opts, row).await;
                }));
            }
            for task in tasks {
                let _ = task.await;
            }
            // Immediately check for another due batch before sleeping.
            continue;
        }

        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = notify.notified() => {},
            _ = tokio::time::sleep(options.poll_interval) => {},
        }
    }
}

async fn process_claimed_event(
    store: &WebhookOutboxStore,
    sub_map: &BTreeMap<String, ResolvedSubscriber>,
    options: &DurableOutboxOptions,
    row: ClaimedWebhookEvent,
) {
    let Some(sub) = sub_map.get(&row.subscriber_id) else {
        let next_at = now_ms_i64()
            .saturating_add(
                retry_backoff_delay_ms(row.attempts, options.retry_base_delay_ms) as i64,
            );
        let _ = store
            .mark_webhook_retry_or_dead_letter(
                &row.event_id,
                "subscriber not configured",
                next_at,
                options.max_attempts,
            )
            .await;
        return;
    };
    match deliver_single_http(
        sub,
        &row.event_id,
        &row.event_kind,
        row.payload_json.as_bytes(),
    )
    .await
    {
        Ok(()) => {
            let _ = store
                .mark_webhook_delivered(&row.event_id, now_ms_i64())
                .await;
        }
        Err(err_summary) => {
            let delay_ms = retry_backoff_delay_ms(row.attempts, options.retry_base_delay_ms);
            let next_at = now_ms_i64().saturating_add(delay_ms as i64);
            let _ = store
                .mark_webhook_retry_or_dead_letter(
                    &row.event_id,
                    &err_summary,
                    next_at,
                    options.max_attempts,
                )
                .await;
        }
    }
}

async fn deliver_single_http(
    sub: &ResolvedSubscriber,
    event_id: &str,
    event_kind: &str,
    body: &[u8],
) -> Result<(), String> {
    let url = sub.url.clone();
    let event_id = event_id.to_owned();
    let event_kind = event_kind.to_owned();
    let sig = sub.secret.as_deref().map(|s| sign_payload(s, body));
    let payload = body.to_vec();
    tokio::task::spawn_blocking(move || {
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
            Ok(resp) => {
                let code = resp.status().as_u16();
                if (200..300).contains(&code) {
                    Ok(())
                } else {
                    Err(format!("http status {code}"))
                }
            }
            Err(_) => Err("http transport error".into()),
        }
    })
    .await
    .unwrap_or_else(|_| Err("delivery task failed".into()))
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
        if !sub.matches(&event.project_key, &event.event_kind) {
            continue;
        }
        for attempt in 0..=RETRY_DELAYS_MS.len() {
            if deliver_single_http(sub, &event.event_id, &event.event_kind, &body)
                .await
                .is_ok()
            {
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

    #[test]
    fn retry_backoff_scales_exponentially_and_caps() {
        assert_eq!(retry_backoff_delay_ms(0, 1_000), 1_000);
        assert_eq!(retry_backoff_delay_ms(1, 1_000), 2_000);
        assert_eq!(retry_backoff_delay_ms(2, 1_000), 4_000);
        assert_eq!(retry_backoff_delay_ms(3, 1_000), 8_000);
        assert_eq!(retry_backoff_delay_ms(20, 1_000), MAX_RETRY_DELAY_MS);
    }

    #[test]
    fn build_outbox_rows_assigns_unique_event_ids_per_matching_subscriber() {
        let project = sample_project();
        let event = classify_command_event(
            &project,
            "work.complete",
            Some("W-7"),
            &json!({"data": {"summary": "done"}}),
        )
        .unwrap();
        let subs = vec![
            ResolvedSubscriber {
                id: "sub-a".into(),
                url: "https://example.invalid/a".into(),
                secret: None,
                projects: BTreeSet::from(["awr".into()]),
                events: BTreeSet::from(["work.completed".into()]),
            },
            ResolvedSubscriber {
                id: "sub-b".into(),
                url: "https://example.invalid/b".into(),
                secret: None,
                projects: BTreeSet::new(),
                events: BTreeSet::new(),
            },
            ResolvedSubscriber {
                id: "sub-other".into(),
                url: "https://example.invalid/c".into(),
                secret: None,
                projects: BTreeSet::from(["other".into()]),
                events: BTreeSet::new(),
            },
        ];
        let rows = build_outbox_rows(&project, &subs, &event);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].subscriber_id, "sub-a");
        assert_eq!(rows[1].subscriber_id, "sub-b");
        assert_ne!(rows[0].event_id, rows[1].event_id);
        let parsed0: TeamOutboundEvent = serde_json::from_str(&rows[0].payload_json).unwrap();
        let parsed1: TeamOutboundEvent = serde_json::from_str(&rows[1].payload_json).unwrap();
        assert_eq!(parsed0.event_id, rows[0].event_id);
        assert_eq!(parsed1.event_id, rows[1].event_id);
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

        outbox
            .emit_for_command(
                &sample_project(),
                "delivery.submit_and_request_review",
                Some("W-42"),
                &json!({"data": {"reviewer_id": "bob"}}),
            )
            .await;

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
