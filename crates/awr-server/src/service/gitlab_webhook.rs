//! Optional GitLab webhook wakeups. Payloads only wake fresh authenticated queries
//! and never become authoritative facts (`authoritative_fact: false`).

use super::ServiceConfig;
use awr_team_pg::{DeliveryReleaseStore, WebhookDedupOutcome};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{Next, from_fn_with_state},
    response::Response,
    routing::post,
};
use ring::hmac;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read,
    net::SocketAddr,
    path::Path as FilePath,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

pub const GITLAB_WEBHOOK_CONFIG_ENV: &str = "AWR_TEAM_GITLAB_WEBHOOK_CONFIG";
const MAX_HOOKS: usize = 16;
const RECENT_DELIVERIES: usize = 512;
const RECENT_TTL: Duration = Duration::from_secs(600);
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);

fn body_limit() -> usize {
    65536
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn valid_env_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=128).contains(&bytes.len())
        && (bytes[0].is_ascii_uppercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabWebhookConfig {
    pub version: u32,
    #[serde(default = "body_limit")]
    pub max_body_bytes: usize,
    #[serde(default)]
    pub hooks: Vec<GitLabWebhookSpec>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabWebhookSpec {
    pub worker_id: String,
    pub project: String,
    pub workstream_id: String,
    pub work_id: String,
    pub connector_id: String,
    pub resource: String,
    pub gitlab_project_id: u64,
    /// Environment variable name only. Must stay separate from AWR and provider credentials.
    pub secret_env: String,
}

impl GitLabWebhookConfig {
    pub fn from_environment(service: &ServiceConfig) -> Result<Option<Self>, String> {
        let Some(path) = std::env::var_os(GITLAB_WEBHOOK_CONFIG_ENV) else {
            return Ok(None);
        };
        Self::read(FilePath::new(&path), service).map(Some)
    }

    pub fn read(path: &FilePath, service: &ServiceConfig) -> Result<Self, String> {
        let mut text = String::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(65537).read_to_string(&mut text))
            .map_err(|_| "could not read GitLab notification configuration".to_string())?;
        if text.len() > 65536 {
            return Err("GitLab notification configuration is too large".into());
        }
        let config: Self = toml::from_str(&text)
            .map_err(|_| "invalid GitLab notification configuration".to_string())?;
        config.validate(service)?;
        Ok(config)
    }

    pub fn validate(&self, service: &ServiceConfig) -> Result<(), String> {
        service.validate()?;
        if self.version != 1
            || self.hooks.len() > MAX_HOOKS
            || !(1024..=262144).contains(&self.max_body_bytes)
        {
            return Err("unsupported GitLab notification version or limits".into());
        }
        let mut ids = BTreeSet::new();
        for hook in &self.hooks {
            if !service.projects.iter().any(|p| p.key == hook.project) {
                return Err("GitLab notification project is unavailable".into());
            }
            if !valid_identifier(&hook.worker_id)
                || !ids.insert(&hook.worker_id)
                || hook.workstream_id.parse::<awr_core::Id>().is_err()
                || !valid_text(&hook.work_id, 128)
                || !valid_text(&hook.connector_id, 128)
                || !valid_text(&hook.resource, 1024)
                || hook.gitlab_project_id == 0
                || !valid_env_name(&hook.secret_env)
            {
                return Err(
                    "invalid GitLab notification identity or secret environment name".into(),
                );
            }
        }
        Ok(())
    }
}

/// Fixed operator scope. A wakeup carries no candidate, facts, or authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitLabWakeScope {
    pub worker_id: String,
    pub project: String,
    pub tenant_id: String,
    pub project_id: String,
    pub workstream_id: String,
    pub work_id: String,
    pub connector_id: String,
    pub resource: String,
    pub gitlab_project_id: u64,
}

#[derive(Clone)]
enum WakeTarget {
    Scoped(Arc<dyn Fn() -> bool + Send + Sync>),
}

impl WakeTarget {
    fn notify(&self) -> bool {
        match self {
            Self::Scoped(callback) => callback(),
        }
    }
}

struct Hook {
    scope: GitLabWakeScope,
    secret: Zeroizing<String>,
    recent: Mutex<VecDeque<(String, Instant)>>,
}

struct Hooks {
    hosts: Vec<String>,
    hooks: BTreeMap<String, Hook>,
    wakeups: RwLock<BTreeMap<String, WakeTarget>>,
    dedup_store: RwLock<Option<Arc<DeliveryReleaseStore>>>,
    permits: Semaphore,
}

/// Prepare GitLab notification routes and secrets before spawning workers.
pub struct GitLabWebhookRuntime {
    state: Arc<Hooks>,
    max_body_bytes: usize,
}

impl GitLabWebhookRuntime {
    pub fn prepare(
        service: &ServiceConfig,
        actual: SocketAddr,
        config: Option<GitLabWebhookConfig>,
        mut secret_lookup: impl FnMut(&str) -> Option<String>,
    ) -> Result<Self, String> {
        service.validate()?;
        if let Some(config) = &config {
            config.validate(service)?;
        }
        let mut hooks = BTreeMap::new();
        let max_body_bytes = config.as_ref().map_or(body_limit(), |c| c.max_body_bytes);
        for spec in config.into_iter().flat_map(|c| c.hooks) {
            let binding = service
                .projects
                .iter()
                .find(|p| p.key == spec.project)
                .ok_or_else(|| "GitLab notification project is unavailable".to_string())?;
            let secret = Zeroizing::new(
                secret_lookup(&spec.secret_env)
                    .ok_or_else(|| "GitLab notification secret is unavailable".to_string())?,
            );
            if !(32..=4096).contains(&secret.len()) || secret.chars().any(char::is_control) {
                return Err("GitLab notification secret is invalid".into());
            }
            let scope = GitLabWakeScope {
                worker_id: spec.worker_id.clone(),
                project: spec.project,
                tenant_id: binding.tenant_id.clone(),
                project_id: binding.project_id.clone(),
                workstream_id: spec.workstream_id,
                work_id: spec.work_id,
                connector_id: spec.connector_id,
                resource: spec.resource,
                gitlab_project_id: spec.gitlab_project_id,
            };
            hooks.insert(
                spec.worker_id,
                Hook {
                    scope,
                    secret,
                    recent: Mutex::new(VecDeque::new()),
                },
            );
        }
        let mut hosts = service.allowed_hosts.clone();
        if actual.ip().is_loopback() {
            hosts.push(actual.to_string());
            hosts.push(format!("localhost:{}", actual.port()));
        }
        Ok(Self {
            state: Arc::new(Hooks {
                hosts,
                hooks,
                wakeups: RwLock::new(BTreeMap::new()),
                dedup_store: RwLock::new(None),
                permits: Semaphore::new(16),
            }),
            max_body_bytes,
        })
    }

    pub fn router(&self) -> Router {
        if self.state.hooks.is_empty() {
            return Router::new();
        }
        Router::new()
            .route("/v1/hooks/gitlab/{worker}", post(notification))
            .layer(DefaultBodyLimit::max(self.max_body_bytes))
            .layer(from_fn_with_state(self.state.clone(), bounded_request))
            .with_state(self.state.clone())
    }

    /// Bind a scoped wakeup callback only when its exact configured worker scope matches.
    pub fn connect_scoped_wakeup(
        &self,
        scope: &GitLabWakeScope,
        notify: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> bool {
        if !self
            .state
            .hooks
            .get(&scope.worker_id)
            .is_some_and(|hook| hook.scope == *scope)
        {
            return false;
        }
        self.state
            .wakeups
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(scope.worker_id.clone(), WakeTarget::Scoped(notify));
        true
    }

    /// Attach a durable PostgreSQL deduplication store (`delivery_webhook_receipts`).
    pub fn with_durable_dedup(self, store: Arc<DeliveryReleaseStore>) -> Self {
        self.set_durable_dedup(store);
        self
    }

    pub fn set_durable_dedup(&self, store: Arc<DeliveryReleaseStore>) {
        *self
            .state
            .dedup_store
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(store);
    }

    pub fn is_empty(&self) -> bool {
        self.state.hooks.is_empty()
    }
}

fn single<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut all = headers.get_all(key).iter();
    let value = all.next()?.to_str().ok()?;
    if all.next().is_some() {
        return None;
    }
    Some(value)
}

/// Constant-time comparison of GitLab's `X-Gitlab-Token` shared secret header
/// using keyed HMAC-SHA256 verification (length-hiding and timing-safe).
fn verify_token(headers: &HeaderMap, secret: &str) -> bool {
    let Some(provided) = single(headers, "x-gitlab-token") else {
        return false;
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"awr-gitlab-webhook-token-v1");
    let expected = hmac::sign(&key, secret.as_bytes());
    hmac::verify(&key, provided.as_bytes(), expected.as_ref()).is_ok()
}

fn delivery_key(headers: &HeaderMap, event: &str, body: &[u8]) -> Option<String> {
    let count = headers.get_all("x-gitlab-event-uuid").iter().count();
    if count > 1 {
        return None;
    }
    if count == 1 {
        let uuid = single(headers, "x-gitlab-event-uuid")?;
        if uuid.is_empty()
            || uuid.len() > 128
            || !uuid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        return Some(uuid.to_owned());
    }
    // Older GitLab releases without `X-Gitlab-Event-UUID` fall back to a
    // deterministic SHA-256 delivery key over the event name and exact payload.
    let mut hasher = Sha256::new();
    hasher.update(event.as_bytes());
    hasher.update([0u8]);
    hasher.update(body);
    let hex = format!("{:x}", hasher.finalize());
    Some(format!("sha256:{}", &hex[..56]))
}

#[derive(Deserialize)]
struct GitLabProjectRef {
    id: u64,
}

#[derive(Deserialize)]
struct GitLabPayload {
    #[serde(default)]
    project_id: Option<u64>,
    #[serde(default)]
    project: Option<GitLabProjectRef>,
}

fn reply(status: StatusCode, code: &str) -> Response {
    super::response(status, json!({"code": code, "authoritative_fact": false}))
}

async fn bounded_request(
    State(state): State<Arc<Hooks>>,
    request: Request,
    next: Next,
) -> Response {
    let Ok(_permit) = state.permits.try_acquire() else {
        return reply(StatusCode::TOO_MANY_REQUESTS, "NotificationBusy");
    };
    match tokio::time::timeout(REQUEST_DEADLINE, next.run(request)).await {
        Ok(response) => response,
        Err(_) => reply(StatusCode::REQUEST_TIMEOUT, "NotificationTimedOut"),
    }
}

async fn notification(
    State(state): State<Arc<Hooks>>,
    Path(worker): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(hook) = state.hooks.get(&worker) else {
        return reply(StatusCode::NOT_FOUND, "NotificationUnavailable");
    };
    if headers.contains_key("origin")
        || !single(&headers, "host").is_some_and(|h| state.hosts.iter().any(|s| s == h))
        || !single(&headers, "content-type").is_some_and(|t| {
            t.split(';')
                .next()
                .is_some_and(|v| v.trim() == "application/json")
        })
        || !verify_token(&headers, &hook.secret)
    {
        return reply(StatusCode::FORBIDDEN, "NotificationDenied");
    }
    let Some(event) = single(&headers, "x-gitlab-event").filter(|s| {
        !s.trim().is_empty()
            && s.len() <= 128
            && s.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
    }) else {
        return reply(StatusCode::BAD_REQUEST, "InvalidNotification");
    };
    let Some(delivery) = delivery_key(&headers, event, &body) else {
        return reply(StatusCode::BAD_REQUEST, "InvalidNotification");
    };
    let Ok(payload) = serde_json::from_slice::<GitLabPayload>(&body) else {
        return reply(StatusCode::BAD_REQUEST, "InvalidNotification");
    };
    let project_id = match (payload.project_id, payload.project.as_ref().map(|p| p.id)) {
        (Some(a), Some(b)) if a == b => a,
        (Some(_), Some(_)) => return reply(StatusCode::FORBIDDEN, "NotificationDenied"),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return reply(StatusCode::BAD_REQUEST, "InvalidNotification"),
    };
    if project_id != hook.scope.gitlab_project_id {
        return reply(StatusCode::FORBIDDEN, "NotificationDenied");
    }
    if !matches!(
        event,
        "Push Hook"
            | "Merge Request Hook"
            | "Pipeline Hook"
            | "Job Hook"
            | "Tag Push Hook"
            | "Deployment Hook"
            | "Release Hook"
    ) {
        return reply(StatusCode::ACCEPTED, "NotificationIgnored");
    }
    let Some(wakeup) = state
        .wakeups
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&worker)
        .cloned()
    else {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "WorkerUnavailable");
    };
    let now = Instant::now();
    {
        let mut recent = hook.recent.lock().unwrap_or_else(|e| e.into_inner());
        while recent
            .front()
            .is_some_and(|(_, at)| now.duration_since(*at) >= RECENT_TTL)
        {
            recent.pop_front();
        }
        if recent.iter().any(|(id, _)| id == &delivery) {
            return reply(StatusCode::ACCEPTED, "NotificationCoalesced");
        }
    }
    let durable_store = state
        .dedup_store
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(store) = durable_store {
        let delivery_digest = format!("{:x}", Sha256::digest(&body));
        match store
            .record_webhook_receipt_dedup(
                &hook.scope.tenant_id,
                &hook.scope.project_id,
                "gitlab",
                &delivery,
                event,
                &delivery_digest,
            )
            .await
        {
            Ok(WebhookDedupOutcome::Duplicate) => {
                let mut recent = hook.recent.lock().unwrap_or_else(|e| e.into_inner());
                if recent.len() >= RECENT_DELIVERIES {
                    recent.pop_front();
                }
                recent.push_back((delivery, now));
                return reply(StatusCode::ACCEPTED, "NotificationCoalesced");
            }
            Ok(WebhookDedupOutcome::Accepted) => {}
            Err(_) => {
                return reply(StatusCode::SERVICE_UNAVAILABLE, "DedupStoreUnavailable");
            }
        }
    }
    if !wakeup.notify() {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "WorkerUnavailable");
    }
    {
        let mut recent = hook.recent.lock().unwrap_or_else(|e| e.into_inner());
        if recent.len() >= RECENT_DELIVERIES {
            recent.pop_front();
        }
        recent.push_back((delivery, now));
    }
    reply(StatusCode::ACCEPTED, "QueryWakeupRequested")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    const SECRET: &str = "gitlab-synthetic-secret-token-for-unit-tests";

    #[test]
    fn constant_time_gitlab_token_rejects_mismatched_missing_and_repeated_headers() {
        let mut valid = HeaderMap::new();
        valid.insert("x-gitlab-token", HeaderValue::from_static(SECRET));
        assert!(verify_token(&valid, SECRET));
        assert!(!verify_token(
            &valid,
            "gitlab-synthetic-secret-token-for-unit-test!"
        ));
        assert!(!verify_token(&HeaderMap::new(), SECRET));

        let mut repeated = HeaderMap::new();
        repeated.append("x-gitlab-token", HeaderValue::from_static(SECRET));
        repeated.append("x-gitlab-token", HeaderValue::from_static(SECRET));
        assert!(!verify_token(&repeated, SECRET));
    }

    #[test]
    fn delivery_key_prefers_event_uuid_and_falls_back_deterministically() {
        let mut headers = HeaderMap::new();
        let fallback_a = delivery_key(&headers, "Push Hook", b"{}").unwrap();
        let fallback_b = delivery_key(&headers, "Push Hook", b"{}").unwrap();
        assert_eq!(fallback_a, fallback_b);
        assert!(fallback_a.starts_with("sha256:"));

        headers.insert(
            "x-gitlab-event-uuid",
            HeaderValue::from_static("550e8400-e29b-41d4-a716-446655440000"),
        );
        assert_eq!(
            delivery_key(&headers, "Push Hook", b"{}").as_deref(),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );

        headers.append(
            "x-gitlab-event-uuid",
            HeaderValue::from_static("550e8400-e29b-41d4-a716-446655440000"),
        );
        assert!(delivery_key(&headers, "Push Hook", b"{}").is_none());
    }
}
