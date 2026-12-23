//! Optional Gitea / Forgejo signed webhook wakeups. Payloads only wake fresh
//! authenticated queries and never become authoritative facts (`authoritative_fact: false`).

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

pub const GITEA_WEBHOOK_CONFIG_ENV: &str = "AWR_TEAM_GITEA_WEBHOOK_CONFIG";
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
pub struct GiteaWebhookConfig {
    pub version: u32,
    #[serde(default = "body_limit")]
    pub max_body_bytes: usize,
    #[serde(default)]
    pub hooks: Vec<GiteaWebhookSpec>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiteaWebhookSpec {
    pub worker_id: String,
    pub project: String,
    pub workstream_id: String,
    pub work_id: String,
    pub connector_id: String,
    pub resource: String,
    pub repository_id: u64,
    /// Environment variable name only. Must stay separate from AWR and provider credentials.
    pub secret_env: String,
}

impl GiteaWebhookConfig {
    pub fn from_environment(service: &ServiceConfig) -> Result<Option<Self>, String> {
        let Some(path) = std::env::var_os(GITEA_WEBHOOK_CONFIG_ENV) else {
            return Ok(None);
        };
        Self::read(FilePath::new(&path), service).map(Some)
    }

    pub fn read(path: &FilePath, service: &ServiceConfig) -> Result<Self, String> {
        let mut text = String::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(65537).read_to_string(&mut text))
            .map_err(|_| "could not read Gitea notification configuration".to_string())?;
        if text.len() > 65536 {
            return Err("Gitea notification configuration is too large".into());
        }
        let config: Self = toml::from_str(&text)
            .map_err(|_| "invalid Gitea notification configuration".to_string())?;
        config.validate(service)?;
        Ok(config)
    }

    pub fn validate(&self, service: &ServiceConfig) -> Result<(), String> {
        service.validate()?;
        if self.version != 1
            || self.hooks.len() > MAX_HOOKS
            || !(1024..=262144).contains(&self.max_body_bytes)
        {
            return Err("unsupported Gitea notification version or limits".into());
        }
        let mut ids = BTreeSet::new();
        for hook in &self.hooks {
            if !service.projects.iter().any(|p| p.key == hook.project) {
                return Err("Gitea notification project is unavailable".into());
            }
            if !valid_identifier(&hook.worker_id)
                || !ids.insert(&hook.worker_id)
                || hook.workstream_id.parse::<awr_core::Id>().is_err()
                || !valid_text(&hook.work_id, 128)
                || !valid_text(&hook.connector_id, 128)
                || !valid_text(&hook.resource, 1024)
                || hook.repository_id == 0
                || !valid_env_name(&hook.secret_env)
            {
                return Err(
                    "invalid Gitea notification identity or secret environment name".into(),
                );
            }
        }
        Ok(())
    }
}

/// Fixed operator scope. A wakeup carries no candidate, facts, or authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiteaWakeScope {
    pub worker_id: String,
    pub project: String,
    pub tenant_id: String,
    pub project_id: String,
    pub workstream_id: String,
    pub work_id: String,
    pub connector_id: String,
    pub resource: String,
    pub repository_id: u64,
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
    scope: GiteaWakeScope,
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

/// Prepare Gitea / Forgejo notification routes and secrets before spawning workers.
pub struct GiteaWebhookRuntime {
    state: Arc<Hooks>,
    max_body_bytes: usize,
}

impl GiteaWebhookRuntime {
    pub fn prepare(
        service: &ServiceConfig,
        actual: SocketAddr,
        config: Option<GiteaWebhookConfig>,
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
                .ok_or_else(|| "Gitea notification project is unavailable".to_string())?;
            let secret = Zeroizing::new(
                secret_lookup(&spec.secret_env)
                    .ok_or_else(|| "Gitea notification secret is unavailable".to_string())?,
            );
            if !(32..=4096).contains(&secret.len()) || secret.chars().any(char::is_control) {
                return Err("Gitea notification secret is invalid".into());
            }
            let scope = GiteaWakeScope {
                worker_id: spec.worker_id.clone(),
                project: spec.project,
                tenant_id: binding.tenant_id.clone(),
                project_id: binding.project_id.clone(),
                workstream_id: spec.workstream_id,
                work_id: spec.work_id,
                connector_id: spec.connector_id,
                resource: spec.resource,
                repository_id: spec.repository_id,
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
            .route("/v1/hooks/gitea/{worker}", post(notification))
            .layer(DefaultBodyLimit::max(self.max_body_bytes))
            .layer(from_fn_with_state(self.state.clone(), bounded_request))
            .with_state(self.state.clone())
    }

    /// Bind a scoped wakeup callback only when its exact configured worker scope matches.
    pub fn connect_scoped_wakeup(
        &self,
        scope: &GiteaWakeScope,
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

fn single_pair<'a>(headers: &'a HeaderMap, primary: &str, alias: &str) -> Option<&'a str> {
    let c1 = headers.get_all(primary).iter().count();
    let c2 = headers.get_all(alias).iter().count();
    if c1 > 1 || c2 > 1 {
        return None;
    }
    match (single(headers, primary), single(headers, alias)) {
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(_), Some(_)) => None,
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn verify_hex_hmac_sha256(hex_sig: &str, body: &[u8], secret: &str) -> bool {
    if hex_sig.len() != 64
        || !hex_sig
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return false;
    }
    let mut decoded = [0u8; 32];
    for (i, byte) in decoded.iter_mut().enumerate() {
        let Ok(parsed) = u8::from_str_radix(&hex_sig[i * 2..i * 2 + 2], 16) else {
            return false;
        };
        *byte = parsed;
    }
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()),
        body,
        &decoded,
    )
    .is_ok()
}

/// Verify Gitea / Forgejo HMAC-SHA256 webhook signature (`X-Gitea-Signature`,
/// `X-Forgejo-Signature`, and/or `X-Hub-Signature-256`). At least one valid
/// signature header must be present; if multiple are sent, every present header
/// must be single-valued and verify against the exact raw body.
fn verify_signature(headers: &HeaderMap, body: &[u8], secret: &str) -> bool {
    let gitea_count = headers.get_all("x-gitea-signature").iter().count();
    let forgejo_count = headers.get_all("x-forgejo-signature").iter().count();
    let hub_count = headers.get_all("x-hub-signature-256").iter().count();
    if gitea_count > 1 || forgejo_count > 1 || hub_count > 1 {
        return false;
    }
    if gitea_count == 0 && forgejo_count == 0 && hub_count == 0 {
        return false;
    }
    if gitea_count == 1 {
        let Some(sig) = single(headers, "x-gitea-signature") else {
            return false;
        };
        if !verify_hex_hmac_sha256(sig, body, secret) {
            return false;
        }
    }
    if forgejo_count == 1 {
        let Some(sig) = single(headers, "x-forgejo-signature") else {
            return false;
        };
        if !verify_hex_hmac_sha256(sig, body, secret) {
            return false;
        }
    }
    if hub_count == 1 {
        let Some(sig) =
            single(headers, "x-hub-signature-256").and_then(|v| v.strip_prefix("sha256="))
        else {
            return false;
        };
        if !verify_hex_hmac_sha256(sig, body, secret) {
            return false;
        }
    }
    true
}

#[derive(Deserialize)]
struct GiteaPayload {
    repository: GiteaRepositoryRef,
}

#[derive(Deserialize)]
struct GiteaRepositoryRef {
    id: u64,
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
        || !verify_signature(&headers, &body, &hook.secret)
    {
        return reply(StatusCode::FORBIDDEN, "NotificationDenied");
    }
    let Some(delivery) =
        single_pair(&headers, "x-gitea-delivery", "x-forgejo-delivery").filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    else {
        return reply(StatusCode::BAD_REQUEST, "InvalidNotification");
    };
    let Some(event) = single_pair(&headers, "x-gitea-event", "x-forgejo-event").filter(|s| {
        !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    }) else {
        return reply(StatusCode::BAD_REQUEST, "InvalidNotification");
    };
    let Ok(payload) = serde_json::from_slice::<GiteaPayload>(&body) else {
        return reply(StatusCode::BAD_REQUEST, "InvalidNotification");
    };
    if payload.repository.id != hook.scope.repository_id {
        return reply(StatusCode::FORBIDDEN, "NotificationDenied");
    }
    if !matches!(
        event,
        "push"
            | "pull_request"
            | "pull_request_approved"
            | "pull_request_rejected"
            | "pull_request_sync"
            | "status"
            | "release"
            | "create"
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
        if recent.iter().any(|(id, _)| id == delivery) {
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
                "gitea",
                delivery,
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
                recent.push_back((delivery.to_owned(), now));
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
        recent.push_back((delivery.to_owned(), now));
    }
    reply(StatusCode::ACCEPTED, "QueryWakeupRequested")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    const SECRET: &str = "It's a Secret to Everybody";
    const BODY: &[u8] = b"Hello, World!";
    const RAW_HEX: &str = "757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

    #[test]
    fn gitea_and_hub_signatures_verify_and_reject_mismatches() {
        let mut gitea_only = HeaderMap::new();
        gitea_only.insert("x-gitea-signature", HeaderValue::from_static(RAW_HEX));
        assert!(verify_signature(&gitea_only, BODY, SECRET));
        assert!(!verify_signature(&gitea_only, b"Hello, World?", SECRET));

        let mut hub_only = HeaderMap::new();
        hub_only.insert(
            "x-hub-signature-256",
            HeaderValue::from_str(&format!("sha256={RAW_HEX}")).unwrap(),
        );
        assert!(verify_signature(&hub_only, BODY, SECRET));

        let mut both_valid = gitea_only.clone();
        both_valid.insert(
            "x-hub-signature-256",
            HeaderValue::from_str(&format!("sha256={RAW_HEX}")).unwrap(),
        );
        assert!(verify_signature(&both_valid, BODY, SECRET));

        // If one signature header is forged while the other matches, fail closed.
        let mut mixed = gitea_only.clone();
        mixed.insert(
            "x-hub-signature-256",
            HeaderValue::from_str(&format!("sha256={}", "0".repeat(64))).unwrap(),
        );
        assert!(!verify_signature(&mixed, BODY, SECRET));

        assert!(!verify_signature(&HeaderMap::new(), BODY, SECRET));
    }
}
