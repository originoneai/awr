//! Operator-bound multi-project HTTP/MCP service. Every request authenticates
//! inside PostgreSQL; tenant/actor/client/grants are never taken from its JSON.
mod action_auth;
mod connections;
pub mod delivery_sync;
pub mod delivery_workers;
mod directory;
pub mod event_outbox;
pub mod gitea_webhook;
pub mod github_webhook;
pub mod github_worker;
pub mod gitlab_webhook;
pub(crate) mod live_events;
pub mod local_git_worker;
mod mcp;
mod oauth;
mod portfolio;
pub(crate) mod project_registry;
pub(crate) mod sso;
mod web;
mod web_static;

pub use crate::named_agent_host::{
    named_agent_host_capabilities, negotiate_named_adapter, usable_named_clients,
};
pub use action_auth::{
    action_authorization_capabilities, command_action_name, query_action_name,
    reject_access_management_forgeries, reject_forged_authority_fields,
};
pub use oauth::OAuthConfig;
pub use web::WEB_SESSION_KEY_ENV;

pub const MANAGED_SOURCES_DIR_ENV: &str = "AWR_MANAGED_SOURCES_DIR";

use awr_team_pg::{
    AdminAccessPlan, PgError, PlanningApproveRequest, PlanningDraftRequest, PlanningPublishRequest,
    PlanningRejectRequest, PlanningSuggestRequest, WorkstreamCommand, WorkstreamCommandStore,
    WorkstreamQuery, WorkstreamReadStore,
};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::{Future, IntoFuture},
    net::SocketAddr,
    path::Path as FilePath,
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectBinding {
    pub key: String,
    pub tenant_id: String,
    pub project_id: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceConfig {
    pub version: u32,
    pub listen: SocketAddr,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Exact browser Origins allowed to use the designed `/v1/web/*` entry (WS-044).
    /// Classic `/v1/projects/*` and MCP continue to reject any Origin.
    #[serde(default)]
    pub allowed_web_origins: Vec<String>,
    /// Opt-in browser authorization for MCP; never used by classic HTTP/Web.
    #[serde(default)]
    pub oauth: Option<OAuthConfig>,
    /// Opt-in official human SSO (OIDC / GitHub OAuth 2.0) for Team Web sign-in.
    #[serde(default)]
    pub web_sso: Option<sso::WebSsoConfig>,
    pub projects: Vec<ProjectBinding>,
}

impl ServiceConfig {
    pub fn read(path: &FilePath) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|_| "could not read service configuration".to_string())?;
        if text.len() > 262144 {
            return Err("service configuration is too large".into());
        }
        let config: Self =
            toml::from_str(&text).map_err(|_| "invalid service configuration".to_string())?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 || self.projects.is_empty() || self.projects.len() > 1024 {
            return Err("unsupported version or project count".into());
        }
        let mut keys = std::collections::BTreeSet::new();
        for p in &self.projects {
            if p.key.is_empty()
                || p.key.len() > 128
                || !p
                    .key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                || !keys.insert(&p.key)
                || [&p.tenant_id, &p.project_id]
                    .iter()
                    .any(|s| s.is_empty() || s.len() > 128 || s.chars().any(char::is_control))
            {
                return Err("invalid or duplicate project binding".into());
            }
        }
        if self.allowed_hosts.len() > 64
            || self.allowed_hosts.iter().any(|s| {
                s.is_empty()
                    || s.len() > 255
                    || s.chars().any(|c| c.is_whitespace())
                    || s.contains(['*', '/', '@'])
            })
        {
            return Err("allowed_hosts must be exact host authorities".into());
        }
        if !self.listen.ip().is_loopback() && self.allowed_hosts.is_empty() {
            return Err(
                "remote listeners require explicit allowed_hosts and operator TLS termination"
                    .into(),
            );
        }
        if self.allowed_web_origins.len() > 64
            || self.allowed_web_origins.iter().any(|s| {
                s.is_empty()
                    || s.len() > 255
                    || !(s.starts_with("http://") || s.starts_with("https://"))
                    || s.chars().any(|c| c.is_whitespace())
                    || s.contains('*')
            })
        {
            return Err("allowed_web_origins must be exact http(s) Origins".into());
        }
        if let Some(oauth) = &self.oauth {
            oauth.validate(&self.allowed_hosts)?;
        }
        if let Some(web_sso) = &self.web_sso {
            let known_tenants: std::collections::BTreeSet<&str> =
                self.projects.iter().map(|p| p.tenant_id.as_str()).collect();
            web_sso.validate(&known_tenants)?;
        }
        Ok(())
    }
}

pub(crate) struct StateData {
    store: WorkstreamReadStore,
    commands: WorkstreamCommandStore,
    projects: project_registry::ProjectRegistry,
    hosts: Vec<String>,
    web_origins: Vec<String>,
    web_sessions: Arc<web::WebSessionStore>,
    oauth: Option<oauth::OAuthRuntime>,
    web_sso: Option<sso::SsoRuntime>,
    event_outbox: event_outbox::EventOutbox,
    live_events: live_events::LiveEventBus,
    managed_sources_dir: Option<std::path::PathBuf>,
    permits: Arc<tokio::sync::Semaphore>,
}

#[derive(Default)]
pub struct RouterOptions<'a> {
    pub web_dist: Option<&'a FilePath>,
    pub event_webhooks: Option<event_outbox::EventWebhooksConfig>,
    pub outbox_options: Option<event_outbox::DurableOutboxOptions>,
    pub web_session_key: Option<String>,
    pub managed_sources_dir: Option<&'a FilePath>,
}

pub fn router(
    config: ServiceConfig,
    actual: SocketAddr,
    store: WorkstreamReadStore,
) -> Result<Router, String> {
    router_with_web_dist(config, actual, store, None)
}

pub fn router_with_web_dist(
    config: ServiceConfig,
    actual: SocketAddr,
    store: WorkstreamReadStore,
    web_dist: Option<&FilePath>,
) -> Result<Router, String> {
    let event_webhooks = event_outbox::EventWebhooksConfig::from_environment(&config)?;
    let web_session_key = std::env::var(web::WEB_SESSION_KEY_ENV)
        .ok()
        .filter(|value| !value.is_empty());
    let managed_sources_dir = std::env::var_os(MANAGED_SOURCES_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    router_with_options(
        config,
        actual,
        store,
        RouterOptions {
            web_dist,
            event_webhooks,
            outbox_options: None,
            web_session_key,
            managed_sources_dir: managed_sources_dir.as_deref(),
        },
        |name| std::env::var(name).ok(),
    )
}

pub fn router_with_options<F>(
    config: ServiceConfig,
    actual: SocketAddr,
    store: WorkstreamReadStore,
    options: RouterOptions<'_>,
    get_env: F,
) -> Result<Router, String>
where
    F: Fn(&str) -> Option<String>,
{
    let static_root = options
        .web_dist
        .map(web_static::WebStaticRoot::open)
        .transpose()?;
    config.validate()?;
    if let Some(webhooks) = &options.event_webhooks {
        webhooks.validate(&config)?;
    }
    let oauth = config
        .oauth
        .as_ref()
        .map(|c| oauth::OAuthRuntime::new(c, &config.projects))
        .transpose()?;
    let known_tenants: std::collections::BTreeSet<&str> = config
        .projects
        .iter()
        .map(|p| p.tenant_id.as_str())
        .collect();
    let web_sso = config
        .web_sso
        .map(|c| sso::SsoRuntime::from_config(c, &known_tenants, &get_env))
        .transpose()?;
    let event_outbox = event_outbox::EventOutbox::start_durable_with_options(
        options.event_webhooks,
        store.webhook_outbox(),
        options.outbox_options.unwrap_or_default(),
        &get_env,
    )?;
    let web_sessions = match options.web_session_key.as_deref().filter(|k| !k.is_empty()) {
        Some(key) => Arc::new(web::WebSessionStore::new_postgres(
            store.web_sessions(),
            key,
        )?),
        None => Arc::new(web::WebSessionStore::new(
            oauth.as_ref().map(|runtime| runtime.store.clone()),
        )),
    };
    let mut hosts = config.allowed_hosts;
    if actual.ip().is_loopback() {
        hosts.push(actual.to_string());
        hosts.push(format!("localhost:{}", actual.port()));
    }
    let web_origins = config.allowed_web_origins;
    let managed_sources_dir = match options.managed_sources_dir {
        Some(dir) => {
            if !dir.is_absolute()
                || dir.components().any(|c| {
                    matches!(
                        c,
                        std::path::Component::ParentDir | std::path::Component::CurDir
                    )
                })
            {
                return Err("managed_sources_dir must be a clean absolute path".into());
            }
            Some(dir.to_path_buf())
        }
        None => None,
    };
    let state = Arc::new(StateData {
        commands: store.commands(),
        store,
        projects: project_registry::ProjectRegistry::from_bindings(config.projects),
        hosts,
        web_origins,
        web_sessions,
        oauth,
        web_sso,
        event_outbox,
        live_events: live_events::LiveEventBus::new(),
        managed_sources_dir,
        permits: Arc::new(tokio::sync::Semaphore::new(64)),
    });
    let mut router = Router::new()
        .route("/v1/projects", post(create_project))
        .route("/v1/projects/{project}/delete", post(delete_project))
        .route("/v1/projects/{project}/query", post(query))
        .route("/v1/projects/{project}/command", post(command))
        .route(
            "/v1/projects/{project}/directory/{operation}",
            post(directory::dispatch),
        )
        .route(
            "/v1/projects/{project}/access/inspect",
            post(access_inspect),
        )
        .route(
            "/v1/projects/{project}/access/preview",
            post(access_preview),
        )
        .route("/v1/projects/{project}/access/apply", post(access_apply))
        .route(
            "/v1/projects/{project}/access/outcome",
            post(access_outcome),
        )
        .route(
            "/v1/projects/{project}/planning/suggest",
            post(planning_suggest),
        )
        .route(
            "/v1/projects/{project}/planning/draft",
            post(planning_draft),
        )
        .route(
            "/v1/projects/{project}/planning/preview",
            post(planning_preview),
        )
        .route(
            "/v1/projects/{project}/planning/approve",
            post(planning_approve),
        )
        .route(
            "/v1/projects/{project}/planning/reject",
            post(planning_reject),
        )
        .route(
            "/v1/projects/{project}/planning/publish",
            post(planning_publish),
        )
        .route(
            "/v1/projects/{project}/planning/outcome",
            post(planning_outcome),
        )
        .layer(DefaultBodyLimit::max(65536))
        .merge(
            Router::new()
                .route("/v1/projects/{project}/bootstrap", post(bootstrap_project))
                .route(
                    "/v1/projects/{project}/sync-personal",
                    post(sync_personal_project),
                )
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .with_state(state.clone());
    router = router.merge(mcp::router(state.clone()));
    router = router.merge(web::router(state.clone()));
    if state.oauth.is_some() {
        router = router.merge(oauth::router(state));
    }
    if let Some(static_root) = static_root {
        router = router.merge(static_root.fallback_router());
    }
    Ok(router)
}

pub(crate) fn response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [
            ("content-type", "application/json"),
            ("cache-control", "no-store"),
        ],
        value.to_string(),
    )
        .into_response()
}

pub(crate) fn denied() -> Response {
    response(
        StatusCode::FORBIDDEN,
        json!({"code":"Forbidden","message":"access denied"}),
    )
}

async fn query(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    dispatch(state, key, headers, body, false).await
}

async fn command(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    dispatch(state, key, headers, body, true).await
}

/// The audit result of a request: a refusal the service decided on itself is `denied` or `failed`; an error whose effect
/// on the stored state is not certain stays `unknown` until command.inspect resolves it.
fn audit_status(result: &Result<Value, PgError>) -> &'static str {
    match result {
        Ok(_) => "succeeded",
        Err(PgError::Forbidden) => "denied",
        Err(error) if error.is_expired_agent_authorization() => "denied",
        Err(error) if error.source_storage_reason().is_some() => "unknown",
        Err(
            PgError::Protocol(_)
            | PgError::Unsupported(_)
            | PgError::PreconditionsChanged
            | PgError::IdempotencyConflict
            | PgError::PriorWorkPending
            | PgError::AdmissionRequired { .. }
            | PgError::FindingsBlock { .. }
            | PgError::EvidenceResultBinding { .. },
        ) => "failed",
        Err(_) => "unknown",
    }
}

async fn dispatch(
    state: Arc<StateData>,
    key: String,
    headers: HeaderMap,
    body: Bytes,
    write: bool,
) -> Response {
    if !allowed_request(&state, &headers) {
        return denied();
    }
    let Some(token) = bearer(&headers) else {
        return denied();
    };
    dispatch_authorized(state, key, token, body, write).await
}

/// Shared query/command path used by classic bearer transport and the Web entry.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineCreateProjectBody {
    protocol_version: u32,
    #[serde(default)]
    tenant_id: Option<String>,
    key: String,
    title: String,
    #[serde(default)]
    workstream_key: Option<String>,
    #[serde(default)]
    workstream_title: Option<String>,
    #[serde(default)]
    time_zone: Option<String>,
}

async fn create_project(
    State(state): State<Arc<StateData>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !allowed_request(&state, &headers) {
        return denied();
    }
    let Some(token) = bearer(&headers) else {
        return denied();
    };
    let parsed: MachineCreateProjectBody = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(PgError::invalid_command_fields()),
    };
    let tenant_id = match parsed.tenant_id.as_deref() {
        Some(t) if state.projects.known_tenants().iter().any(|k| k == t) => t,
        Some(_) => return denied(),
        None => match state.projects.primary_tenant() {
            Some(t) => t,
            None => return error_response(PgError::invalid_command_fields()),
        },
    };
    let request = awr_team_pg::CreateProjectRequest {
        protocol_version: parsed.protocol_version,
        key: parsed.key,
        title: parsed.title,
        workstream_key: parsed.workstream_key,
        workstream_title: parsed.workstream_title,
        time_zone: parsed.time_zone,
    };
    if request.validate().is_err() {
        return error_response(PgError::invalid_command_fields());
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"}));
    };
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        state
            .store
            .project_registry()
            .create_project_with_source_dir(
                tenant_id,
                token,
                &request,
                state.managed_sources_dir.as_deref(),
            ),
    )
    .await;
    match result {
        Ok(Ok(receipt)) => {
            state.projects.insert_registered(&receipt.project);
            response(
                StatusCode::OK,
                serde_json::to_value(receipt).expect("create project receipt serializes"),
            )
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => unavailable(),
    }
}

async fn delete_project(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !allowed_request(&state, &headers) {
        return denied();
    }
    let Some(token) = bearer(&headers) else {
        return denied();
    };
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return denied();
    };
    if let Ok(raw) = serde_json::from_slice::<Value>(&body) {
        if reject_forged_authority_fields(&raw).is_err() {
            return denied();
        }
    }
    let parsed: awr_team_pg::DeleteProjectRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(PgError::invalid_command_fields()),
    };
    if parsed.validate().is_err() {
        return error_response(PgError::invalid_command_fields());
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"}));
    };
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        audited(&state, &project, token, "project.delete", None, async {
            let receipt = state
                .store
                .project_registry()
                .delete_project_with_source_dir(
                    &project.tenant_id,
                    &project.project_id,
                    &project.key,
                    token,
                    &parsed,
                    state.managed_sources_dir.as_deref(),
                )
                .await?;
            state
                .projects
                .remove_project(&project.tenant_id, &project.project_id);
            Ok(serde_json::to_value(receipt).expect("delete project receipt serializes"))
        }),
    )
    .await;
    match result {
        Ok(Ok(value)) => response(StatusCode::OK, value),
        Ok(Err(error)) => error_response(error),
        Err(_) => unavailable(),
    }
}

fn publish_personal_activation(
    events: &live_events::LiveEventBus,
    project: &ProjectBinding,
    replayed: bool,
    revision: &str,
    snapshot: &str,
) {
    // A replay can refer to a snapshot superseded by a later push.
    if !replayed {
        events.publish_with_revision(
            project,
            "source.activated",
            None,
            Some(revision),
            Some(snapshot),
        );
    }
}

async fn bootstrap_project(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !allowed_request(&state, &headers) {
        return denied();
    }
    let Some(token) = bearer(&headers) else {
        return denied();
    };
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return denied();
    };
    if let Ok(raw) = serde_json::from_slice::<Value>(&body) {
        if reject_forged_authority_fields(&raw).is_err() {
            return denied();
        }
    }
    let parsed: awr_team_pg::BootstrapProjectRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(PgError::invalid_command_fields()),
    };
    if parsed.validate().is_err() {
        return error_response(PgError::invalid_command_fields());
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"}));
    };
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        audited(&state, &project, token, "project.bootstrap", None, async {
            let receipt = state
                .store
                .source()
                .bootstrap_initial_ledger(
                    &project.tenant_id,
                    &project.project_id,
                    token,
                    &parsed,
                    state.managed_sources_dir.as_deref(),
                )
                .await?;
            publish_personal_activation(
                &state.live_events,
                &project,
                receipt.replayed,
                &receipt.project_revision,
                &receipt.snapshot_id,
            );
            Ok(serde_json::to_value(receipt).expect("bootstrap receipt serializes"))
        }),
    )
    .await;
    match result {
        Ok(Ok(value)) => response(StatusCode::OK, value),
        Ok(Err(error)) => error_response(error),
        Err(_) => unavailable(),
    }
}

async fn sync_personal_project(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !allowed_request(&state, &headers) {
        return denied();
    }
    let Some(token) = bearer(&headers) else {
        return denied();
    };
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return denied();
    };
    if let Ok(raw) = serde_json::from_slice::<Value>(&body) {
        if reject_forged_authority_fields(&raw).is_err() {
            return denied();
        }
    }
    let parsed: awr_team_pg::SyncPersonalRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(PgError::invalid_command_fields()),
    };
    if parsed.validate().is_err() {
        return error_response(PgError::invalid_command_fields());
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"}));
    };
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        audited(
            &state,
            &project,
            token,
            "project.sync_personal",
            None,
            async {
                let receipt = state
                    .store
                    .source()
                    .sync_personal_ledger(
                        &project.tenant_id,
                        &project.project_id,
                        token,
                        &parsed,
                        state.managed_sources_dir.as_deref(),
                    )
                    .await?;
                publish_personal_activation(
                    &state.live_events,
                    &project,
                    receipt.replayed,
                    &receipt.project_revision,
                    &receipt.snapshot_id,
                );
                Ok(serde_json::to_value(receipt).expect("sync personal receipt serializes"))
            },
        ),
    )
    .await;
    match result {
        Ok(Ok(value)) => response(StatusCode::OK, value),
        Ok(Err(error)) => error_response(error),
        Err(_) => unavailable(),
    }
}

pub(crate) async fn dispatch_authorized(
    state: Arc<StateData>,
    key: String,
    token: &str,
    body: Bytes,
    write: bool,
) -> Response {
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return denied();
    };
    let project = &project;
    enum Request {
        Query(WorkstreamQuery),
        Command(WorkstreamCommand),
    }
    // Body/selectors never supply identity or grants (TMCP-011).
    let raw = serde_json::from_slice::<Value>(&body).ok();
    if let Some(raw) = &raw {
        if reject_forged_authority_fields(raw).is_err() {
            return denied();
        }
    }
    let parsed = if write {
        serde_json::from_slice(&body).map(Request::Command)
    } else {
        serde_json::from_slice(&body).map(Request::Query)
    };
    let request = match parsed {
        Ok(r) => r,
        Err(_) => {
            let (_, mut error) = public_error(if write {
                PgError::invalid_command_fields()
            } else {
                PgError::Protocol("invalid query".into())
            });
            if let Some(raw) = &raw {
                mcp::add_input_diagnostic(&mut error, raw, write);
            }
            if write {
                mark_rejected_command_input(&mut error);
            }
            return response(StatusCode::BAD_REQUEST, error);
        }
    };
    let Ok(_permit) = state.permits.try_acquire() else {
        return response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"}));
    };
    let (action, work) = match &request {
        Request::Query(q) => (
            if WorkstreamQuery::OPERATIONS.contains(&q.op.as_str()) {
                q.op.clone()
            } else {
                "invalid.query".into()
            },
            q.work_id.clone(),
        ),
        Request::Command(c) => (
            if action_auth::is_auditable_command(&c.op) {
                c.op.clone()
            } else {
                "invalid.command".into()
            },
            Some(c.work_id.clone()),
        ),
    };
    let mut rejected_input = false;
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        audited(&state, project, token, &action, work.as_deref(), async {
            match request {
                Request::Query(q) => {
                    state
                        .store
                        .query(&project.tenant_id, &project.project_id, token, q)
                        .await
                }
                Request::Command(c) => {
                    state
                        .commands
                        .prepare_dispatch(&project.tenant_id, &project.project_id, token, c)
                        .inspect_err(|_| rejected_input = true)?
                        .await
                }
            }
        }),
    )
    .await;
    match result {
        Ok(Ok(value)) => {
            if write {
                let (project_revision, source_snapshot_id) =
                    live_events::extract_revision_metadata(&value);
                state.live_events.publish_with_revision(
                    project,
                    &action,
                    work.as_deref(),
                    project_revision.as_deref(),
                    source_snapshot_id.as_deref(),
                );
                state
                    .event_outbox
                    .emit_for_command(project, &action, work.as_deref(), &value)
                    .await;
            }
            response(StatusCode::OK, value)
        }
        Ok(Err(error)) => {
            let (status, mut value) = command_failure(&action, error);
            if let Some(raw) = &raw {
                mcp::add_input_diagnostic(&mut value, raw, write);
            }
            if rejected_input {
                mark_rejected_command_input(&mut value);
            }
            response(status, value)
        }
        Err(_) => unavailable(),
    }
}

/// A schema hint alone cannot distinguish a decode failure from a later domain error.
/// A previous use of the same ID may still have committed.
fn mark_rejected_command_input(error: &mut Value) {
    if error["code"] == "InvalidInput" && error.get("request_reserved").is_none() {
        error["request_reserved"] = json!(false);
        error["reservation_scope"] = json!("this_attempt");
    }
}

/// Metadata is recorded before dispatch; interrupted requests remain unknown.
/// Business receipts remain authoritative when final audit recording fails.
pub(crate) async fn audited(
    state: &StateData,
    project: &ProjectBinding,
    token: &str,
    action: &str,
    work: Option<&str>,
    future: impl std::future::Future<Output = Result<Value, PgError>>,
) -> Result<Value, PgError> {
    let id = state
        .store
        .request_audit_begin(&project.tenant_id, &project.project_id, token, action, work)
        .await?;
    let result = future.await;
    let status = audit_status(&result);
    // Do not turn a committed command into a retryable failure. Its access record
    // stays unknown if the final metadata write fails; command.inspect resolves it.
    let _ = state
        .store
        .request_audit_finish(&project.tenant_id, &project.project_id, &id, status)
        .await;
    result
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessInspectBody {
    protocol_version: u32,
    subject_actor_id: Option<String>,
    subject_client_id: Option<String>,
    cursor: Option<String>,
    limit: Option<u32>,
}

impl AccessInspectBody {
    async fn inspect(
        self,
        state: &StateData,
        project: &ProjectBinding,
        token: &str,
    ) -> Result<Value, PgError> {
        if self.protocol_version != 1 {
            return Err(PgError::Protocol("invalid access inspect".into()));
        }
        let access = state.store.project_access();
        match (self.subject_actor_id, self.subject_client_id) {
            (Some(actor), Some(client)) if self.cursor.is_none() && self.limit.is_none() => {
                access
                    .inspect(
                        &project.tenant_id,
                        &project.project_id,
                        token,
                        &actor,
                        &client,
                    )
                    .await
            }
            (None, None) => {
                access
                    .members(
                        &project.tenant_id,
                        &project.project_id,
                        token,
                        self.cursor.as_deref(),
                        self.limit.unwrap_or(50),
                    )
                    .await
            }
            _ => Err(PgError::Protocol(
                "supply both subject selectors or neither".into(),
            )),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessPreviewBody {
    protocol_version: u32,
    plan: AdminAccessPlan,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessApplyBody {
    protocol_version: u32,
    request_id: String,
    expected_state: String,
    expected_plan: String,
    plan: AdminAccessPlan,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessOutcomeBody {
    protocol_version: u32,
    request_id: String,
}

async fn access_inspect(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    access_dispatch(state, key, headers, body, AccessOp::Inspect).await
}
async fn access_preview(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    access_dispatch(state, key, headers, body, AccessOp::Preview).await
}
async fn access_apply(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    access_dispatch(state, key, headers, body, AccessOp::Apply).await
}
async fn access_outcome(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    access_dispatch(state, key, headers, body, AccessOp::Outcome).await
}

pub(crate) enum AccessOp {
    Inspect,
    Preview,
    Apply,
    Outcome,
}

pub(crate) async fn access_dispatch(
    state: Arc<StateData>,
    key: String,
    headers: HeaderMap,
    body: Bytes,
    op: AccessOp,
) -> Response {
    if !allowed_request(&state, &headers) {
        return denied();
    }
    let Some(token) = bearer(&headers) else {
        return denied();
    };
    access_dispatch_authorized(state, key, token, body, op).await
}

pub(crate) async fn access_dispatch_authorized(
    state: Arc<StateData>,
    key: String,
    token: &str,
    body: Bytes,
    op: AccessOp,
) -> Response {
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return denied();
    };
    let project = &project;
    if let Ok(raw) = serde_json::from_slice::<Value>(&body) {
        if reject_access_management_forgeries(&raw).is_err() {
            return denied();
        }
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"}));
    };
    let action = match op {
        AccessOp::Inspect => "access.inspect",
        AccessOp::Preview => "access.preview",
        AccessOp::Apply => "access.apply",
        AccessOp::Outcome => "access.outcome",
    };
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        audited(&state, project, token, action, None, async {
            match op {
                AccessOp::Inspect => {
                    let req: AccessInspectBody = serde_json::from_slice(&body)
                        .map_err(|_| PgError::Protocol("invalid access inspect".into()))?;
                    req.inspect(&state, project, token).await
                }
                AccessOp::Preview => {
                    let req: AccessPreviewBody = serde_json::from_slice(&body)
                        .map_err(|_| PgError::Protocol("invalid access preview".into()))?;
                    if req.protocol_version != 1 {
                        return Err(PgError::Protocol("invalid access preview".into()));
                    }
                    state
                        .store
                        .project_access()
                        .preview(&project.tenant_id, &project.project_id, token, &req.plan)
                        .await
                }
                AccessOp::Apply => {
                    let req: AccessApplyBody = serde_json::from_slice(&body)
                        .map_err(|_| PgError::Protocol("invalid access apply".into()))?;
                    if req.protocol_version != 1 {
                        return Err(PgError::Protocol("invalid access apply".into()));
                    }
                    state
                        .store
                        .project_access()
                        .apply(
                            &project.tenant_id,
                            &project.project_id,
                            token,
                            &req.plan,
                            &req.request_id,
                            &req.expected_state,
                            &req.expected_plan,
                        )
                        .await
                }
                AccessOp::Outcome => {
                    let req: AccessOutcomeBody = serde_json::from_slice(&body)
                        .map_err(|_| PgError::Protocol("invalid access outcome".into()))?;
                    if req.protocol_version != 1 {
                        return Err(PgError::Protocol("invalid access outcome".into()));
                    }
                    state
                        .store
                        .project_access()
                        .outcome(
                            &project.tenant_id,
                            &project.project_id,
                            token,
                            &req.request_id,
                        )
                        .await
                }
            }
        }),
    )
    .await;
    match result {
        Ok(Ok(value)) => {
            if matches!(op, AccessOp::Apply) {
                let (project_revision, source_snapshot_id) =
                    live_events::extract_revision_metadata(&value);
                state.live_events.publish_with_revision(
                    project,
                    "access.apply",
                    None,
                    project_revision.as_deref(),
                    source_snapshot_id.as_deref(),
                );
            }
            response(StatusCode::OK, value)
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => unavailable(),
    }
}

fn allowed_request(state: &StateData, headers: &HeaderMap) -> bool {
    !headers.contains_key("origin")
        && headers.get_all("host").iter().count() == 1
        && headers
            .get("host")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| {
                state
                    .hosts
                    .iter()
                    .any(|allowed| h.eq_ignore_ascii_case(allowed))
            })
}

pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all("authorization").iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value
        .to_str()
        .ok()?
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, token)| token)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanningPreviewBody {
    protocol_version: u32,
    candidate_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanningOutcomeBody {
    protocol_version: u32,
    request_id: String,
}

async fn planning_suggest(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    planning_dispatch(state, key, headers, body, PlanningOp::Suggest).await
}
async fn planning_draft(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    planning_dispatch(state, key, headers, body, PlanningOp::Draft).await
}
async fn planning_preview(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    planning_dispatch(state, key, headers, body, PlanningOp::Preview).await
}
async fn planning_approve(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    planning_dispatch(state, key, headers, body, PlanningOp::Approve).await
}
async fn planning_reject(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    planning_dispatch(state, key, headers, body, PlanningOp::Reject).await
}
async fn planning_publish(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    planning_dispatch(state, key, headers, body, PlanningOp::Publish).await
}
async fn planning_outcome(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    planning_dispatch(state, key, headers, body, PlanningOp::Outcome).await
}

pub(super) enum PlanningOp {
    Suggest,
    Draft,
    Preview,
    Approve,
    Reject,
    Publish,
    Outcome,
}

async fn planning_dispatch(
    state: Arc<StateData>,
    key: String,
    headers: HeaderMap,
    body: Bytes,
    op: PlanningOp,
) -> Response {
    if !allowed_request(&state, &headers) {
        return denied();
    }
    let Some(token) = bearer(&headers) else {
        return denied();
    };
    planning_dispatch_authorized(state, key, token, body, op).await
}

pub(super) async fn planning_dispatch_authorized(
    state: Arc<StateData>,
    key: String,
    token: &str,
    body: Bytes,
    op: PlanningOp,
) -> Response {
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return denied();
    };
    let project = &project;
    if let Ok(raw) = serde_json::from_slice::<Value>(&body) {
        if reject_forged_authority_fields(&raw).is_err() {
            return denied();
        }
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"}));
    };
    let action = match op {
        PlanningOp::Suggest => "planning.suggest",
        PlanningOp::Draft => "planning.draft",
        PlanningOp::Preview => "planning.preview",
        PlanningOp::Approve => "planning.approve",
        PlanningOp::Reject => "planning.reject",
        PlanningOp::Publish => "planning.publish",
        PlanningOp::Outcome => "planning.outcome",
    };
    let result = tokio::time::timeout(Duration::from_secs(30), audited(&state, project, token, action, None, async {
        let source = state.store.source();
        match op {
            PlanningOp::Suggest => {
                let req: PlanningSuggestRequest = serde_json::from_slice(&body)
                    .map_err(|_| PgError::Protocol("invalid planning suggest".into()))?;
                // protocol_version is transport-level; strip if present via wrapper
                source
                    .planning_suggest(&project.tenant_id, &project.project_id, token, &req)
                    .await
            }
            PlanningOp::Draft => {
                let req: PlanningDraftRequest = serde_json::from_slice(&body)
                    .map_err(|_| PgError::Protocol("invalid planning draft".into()))?;
                source
                    .planning_draft(&project.tenant_id, &project.project_id, token, &req)
                    .await
            }
            PlanningOp::Preview => {
                let req: PlanningPreviewBody = serde_json::from_slice(&body)
                    .map_err(|_| PgError::Protocol("invalid planning preview".into()))?;
                if req.protocol_version != 1 {
                    return Err(PgError::Protocol("invalid planning preview".into()));
                }
                source
                    .preview_planning_candidate(
                        &project.tenant_id,
                        &project.project_id,
                        token,
                        &req.candidate_id,
                    )
                    .await
            }
            PlanningOp::Approve => {
                let req: PlanningApproveRequest = serde_json::from_slice(&body)
                    .map_err(|_| PgError::Protocol("invalid planning approve".into()))?;
                source
                    .planning_approve(&project.tenant_id, &project.project_id, token, &req)
                    .await
            }
            PlanningOp::Reject => {
                let req: PlanningRejectRequest = serde_json::from_slice(&body)
                    .map_err(|_| PgError::Protocol("invalid planning rejection".into()))?;
                source.planning_reject(&project.tenant_id, &project.project_id, token, &req).await
            }
            PlanningOp::Publish => {
                let req: PlanningPublishRequest = serde_json::from_slice(&body)
                    .map_err(PlanningPublishRequest::decode_error)?;
                source
                    .planning_publish(&project.tenant_id, &project.project_id, token, &req)
                    .await
            }
            PlanningOp::Outcome => {
                let req: PlanningOutcomeBody = serde_json::from_slice(&body)
                    .map_err(|_| PgError::Protocol("invalid planning outcome".into()))?;
                if req.protocol_version != 1 {
                    return Err(PgError::Protocol("invalid planning outcome".into()));
                }
                match source
                    .get_planning_command_receipt(
                        &project.tenant_id,
                        &project.project_id,
                        token,
                        &req.request_id,
                    )
                    .await?
                {
                    Some(v) => Ok(v),
                    None => Ok(json!({
                        "protocol":"awr-team-planning-command-v1",
                        "request_id":req.request_id,
                        "already_recorded":false,
                        "result":null,
                        "next_step":"absent receipt is unknown — wait/retry outcome before submitting a new request_id"
                    })),
                }
            }
        }
    }))
    .await;
    match result {
        Ok(Ok(value)) => {
            if matches!(
                op,
                PlanningOp::Suggest
                    | PlanningOp::Draft
                    | PlanningOp::Approve
                    | PlanningOp::Reject
                    | PlanningOp::Publish
            ) {
                let (project_revision, source_snapshot_id) =
                    live_events::extract_revision_metadata(&value);
                state.live_events.publish_with_revision(
                    project,
                    action,
                    None,
                    project_revision.as_deref(),
                    source_snapshot_id.as_deref(),
                );
            }
            response(StatusCode::OK, value)
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => unavailable(),
    }
}

fn unavailable_value() -> Value {
    json!({"code":"Unavailable","message":"request outcome unavailable; inspect a command before retrying with its original identity"})
}

pub(crate) fn unavailable() -> Response {
    response(StatusCode::SERVICE_UNAVAILABLE, unavailable_value())
}

pub(crate) fn error_response(error: PgError) -> Response {
    let (status, value) = public_error(error);
    response(status, value)
}

/// A deadlock or serialization failure rolled the transaction back, so nothing was
/// committed and the same request can be repeated with its original request ID.
fn retryable_value() -> Value {
    json!({
        "code":"Retryable",
        "message":"the database rolled the request back after a lock conflict; nothing was committed",
        "next_step":"repeat the same request with its original request ID"
    })
}

// Shared by HTTP and MCP; never expose SQL, URLs, credentials or source bodies.
fn public_error(error: PgError) -> (StatusCode, Value) {
    if let PgError::SourcePackageTooLarge {
        limit_kind,
        file,
        actual,
        limit,
        package_bytes,
        files,
    } = &error
    {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({
                "code":"SourcePackageTooLarge",
                "message":"source package or server ledger exceeds a deterministic size limit",
                "limit_kind":limit_kind.as_str(),
                "file":file,
                "actual":actual,
                "limit":limit,
                "package_bytes":package_bytes,
                "files":files,
                "next_step":"Reduce the plan content that generated this package, or ask a service operator to review and adjust the fixed limits; then retry the reviewed operation."
            }),
        );
    }
    if let Some(diagnostic) = error.evidence_input_binding_diagnostic() {
        return (StatusCode::CONFLICT, diagnostic);
    }
    if let Some(diagnostic) = error.review_finding_input_diagnostic() {
        return (StatusCode::BAD_REQUEST, diagnostic);
    }
    if let Some(diagnostic) = error.planning_input_diagnostic() {
        let status = if diagnostic["code"] == "Forbidden" {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::BAD_REQUEST
        };
        return (status, diagnostic);
    }
    if let Some(diagnostic) = error.query_input_diagnostic() {
        return (StatusCode::BAD_REQUEST, diagnostic);
    }
    if let Some(diagnostic) = error.delivery_payload_invalid_diagnostic() {
        return (StatusCode::BAD_REQUEST, diagnostic);
    }
    if let Some(diagnostic) = error.settlement_declaration_incomplete_diagnostic() {
        return (StatusCode::BAD_REQUEST, diagnostic);
    }
    if error.is_expired_agent_authorization() {
        return (
            StatusCode::FORBIDDEN,
            json!({
                "code":"AgentAuthorizationExpired",
                "message":"Your Agent delegation has expired; logging in again will not renew it.",
                "condition":"No live delegation remains for this authenticated client.",
                "evidence":"The credential, membership and person binding are valid; a matching read delegation has elapsed.",
                "next_step":"Ask the responsible member or authorized operator to renew the Agent delegation through the reviewed authorization workflow.",
                "recheck_when":"After renewal, reconnect and inspect current work, session, claim and execution before resuming. Do not replay an old run."
            }),
        );
    }
    if error.is_retryable() {
        return (StatusCode::SERVICE_UNAVAILABLE, retryable_value());
    }
    if let Some(reason) = error.source_storage_reason() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "code":"SourceStorageUnavailable",
                "message":"authoritative source storage could not be read or updated",
                "reason": reason,
                "next_step":"Ask the service operator to check source storage, free space, service-account read/write access and parent-directory access for atomic replacement, and inspect the writeback journal. Query planning.outcome for the original request_id before resuming that same request; do not create a new request or assume no changes occurred."
            }),
        );
    }
    if error.is_work_next_selectors() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput",
                "message":"work.next does not accept workstream_id, work_id, or session_id",
                "next_step":"Retry work.next without those selectors; limit and cursor are optional. Follow resume or an item's next_query to inspect selected work."}),
        );
    }
    if error.is_missing_review_session_version() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput",
                "message":"args.expected_session_version is required",
                "next_step":"Inspect your current session with session.inspect or use selector-free work.next resume. Retry with its current session_version as a JSON decimal string in args.expected_session_version."}),
        );
    }
    if error.is_missing_simulated_evidence_execution() {
        return (
            StatusCode::CONFLICT,
            json!({"code":"EvidenceInvalid","message":"args.execution_id is required",
            "invalid_field":"/args/execution_id","constraint":"required_by_completion_policy",
            "action_guidance":{
                "when":"evidence.submit or delivery.evidence.submit under simulated-member completion, including auxiliary files",
                "because":"Every evidence item must retain the actual executor's member identity.",
                "action":"Inspect this work's actual execution with work.observe, then submit its execution_id in args.",
                "recheck_on":"Session, contract, execution or authority changes."
            }}),
        );
    }
    if error.is_manifest_digest_mismatch() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput","reason":"manifest_digest_mismatch",
                "message":"args.candidate.binding.manifest_digest does not match the canonical manifest",
                "invalid_field":"/args/candidate/binding/manifest_digest","constraint":"digest_mismatch",
                "next_step":"Use delivery.submission.describe for this work; replace the declared manifest pointer and SHA-256 the complete envelope once using its codec. Refresh work.prepare and claim.inspect before retrying.",
                "action_guidance":{"when":"a structurally valid candidate has a mismatched manifest digest",
                    "because":"the digest must bind the complete canonical manifest envelope",
                    "action":{"op":"delivery.submission.describe"},
                    "recheck_on":"manifest, contract, selection, claim or authority changes"}}),
        );
    }
    if let Some(diagnostic) = error.evidence_result_binding_diagnostic() {
        return (StatusCode::CONFLICT, diagnostic);
    }
    if let Some(diagnostic) = error.integration_not_confirmed_diagnostic() {
        return (StatusCode::CONFLICT, diagnostic);
    }
    if let Some(diagnostic) = error.delivery_route_reuse_diagnostic() {
        return (StatusCode::CONFLICT, diagnostic);
    }
    if error.is_review_submission_incomplete() {
        if let Some(diagnostic) = error.review_submission_incomplete_diagnostic() {
            return (StatusCode::CONFLICT, diagnostic);
        }
        return (
            StatusCode::CONFLICT,
            json!({"code":"ReviewSubmissionIncomplete",
                "message":"review requires a current candidate and its readable manifest evidence",
                "next_step":"Inspect delivery.neutral.inspect for submission context; refresh before retrying.",
                "action_guidance":{"when":"neutral submission is missing, incomplete or changed",
                    "because":"the original candidate and exact stored artifacts must match",
                    "action":{"op":"delivery.neutral.inspect"},
                    "recheck_on":"candidate, contract, artifact or authority changes"}}),
        );
    }
    if error.is_missing_execution_prepare_session_binding() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput",
                "message":"args.session_id and args.expected_session_version are required for execution.prepare",
                "next_step":"Inspect your owned session with session.inspect or follow work.next resume, then retry with that session_id and its current session_version as a JSON decimal string."}),
        );
    }
    if error.is_missing_session_start_conversation_id() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput",
                "message":"args.conversation_id is required for session.start",
                "next_step":"Retry session.start with args.conversation_id set to a stable, nonempty host conversation, thread, or session identifier that is at most 128 UTF-8 bytes and contains no control characters."}),
        );
    }
    if error.is_handoff_recipient_unresolved() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput","invalid_field":"/args/to_person_name",
                "message":"The name does not identify a single eligible recipient.",
                "next_step":"Confirm the exact project member name or use a known person ID instead. Do not guess the ID from an agent account."}),
        );
    }
    if error.is_handoff_unavailable() {
        return (
            StatusCode::NOT_FOUND,
            json!({"code":"HandoffUnavailable",
                "message":"handoff is unavailable in the selected work",
                "next_step":"Read handoff.id from the sender's proposal receipt; an event, request or checkpoint ID is not a handoff ID. Confirm the selected work and query handoff.inspect with that ID. Use only your own session; receiving still requires current context, versions, fence and your authenticated person identity."}),
        );
    }
    if error.is_missing_handoff_fence() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput",
                "message":"args.expected_current_fence is required for handoff.accept when work runtime exists",
                "next_step":"Inspect work.prepare for runtime.last_fence, re-prepare the receiving session context, then retry with that current fence as a JSON decimal string. A terminal sender or expired claim does not remove the runtime fence."}),
        );
    }
    if error.is_invalid_command_fields() {
        return (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput","message":"command fields or bounds are invalid",
                "next_step":"Check the operation's required args. Version and fence fields are JSON decimal strings (for example \"1\"); use the schema for zero and omitted values."}),
        );
    }
    match error {
        PgError::Forbidden => (
            StatusCode::FORBIDDEN,
            json!({"code":"Forbidden","message":"access denied"}),
        ),
        PgError::ProjectAlreadyExists => (
            StatusCode::CONFLICT,
            json!({"code":"ProjectAlreadyExists","message":"a project with this key already exists"}),
        ),
        PgError::Workstream(e) => match e.code() {
            "WorkstreamAccessDenied" | "WorkstreamUnavailable" => public_error(PgError::Forbidden),
            _ => (
                StatusCode::CONFLICT,
                json!({"code":e.code(),"message":e.to_string()}),
            ),
        },
        PgError::Unsupported(msg) => (
            StatusCode::NOT_IMPLEMENTED,
            json!({
                "code":"Unsupported",
                "message": msg,
                "next_step":"use a supported adapter (server_directory sole source) or an implemented planning op; do not hand-edit JSON/SQL"
            }),
        ),
        PgError::ClaimBlocksActivation => (
            StatusCode::CONFLICT,
            json!({
                "code":"ClaimBlocksActivation",
                "message":"publish/activation blocked by in-flight claimed work",
                "next_step":"stop/reconcile/replan affected works, then replay the same request_id with activate=true and stopped_work_ids"
            }),
        ),
        PgError::ActivationImpactUnproven(msg) => (
            StatusCode::CONFLICT,
            json!({
                "code":"ActivationImpactUnproven",
                "message": msg,
                "next_step":"prove impact scope or stop affected in-flight work; cancel/expiry/session-end do not prove process stopped"
            }),
        ),
        PgError::WritebackRefused(msg) => (
            StatusCode::CONFLICT,
            json!({
                "code":"WritebackRefused",
                "message": msg,
                "next_step":"fix the refused source write condition, then inspect planning.outcome before any new request_id"
            }),
        ),
        PgError::CandidateNotApproved => (
            StatusCode::CONFLICT,
            json!({
                "code":"CandidateNotApproved",
                "message":"candidate is not approved for publish",
                "next_step":"approve the current candidate_digest, then publish with the same digest"
            }),
        ),
        PgError::ContextIncomplete => (
            StatusCode::CONFLICT,
            json!({
                "code":"ContextIncomplete",
                "message":"required context exceeds the requested budget or required specs are missing",
                "next_step":"raise max_context_bytes, fetch source.content/artifact.content for missing refs, or restore authorized published specs"
            }),
        ),
        PgError::EvidenceInvalid => (
            StatusCode::CONFLICT,
            json!({
                "code":"EvidenceInvalid",
                "message":"evidence does not satisfy the current work contract or execution binding",
                "next_step":"Inspect evidence.inspect and execution.inspect for this work. Correct the report, artifact or execution binding before submitting new evidence. If the original caller report has a scope violation, run a fresh correctly scoped execution; reconciliation does not erase that report. Do not retry unchanged completion arguments."
            }),
        ),
        PgError::ReviewRequired => (
            StatusCode::CONFLICT,
            json!({
                "code":"ReviewRequired",
                "message":"a current authorized review is required",
                "next_step":"Inspect review.inspect for the evidence and delivery head. Obtain the review required by the current contract; changed evidence or a changed head requires a fresh review. Retry completion only after the review is accepted."
            }),
        ),
        PgError::ReworkRequiresReturnedReview => (
            StatusCode::CONFLICT,
            json!({
                "code":"ReworkRequiresReturnedReview",
                "message":"work.rework requires a returned review",
                "action_guidance":{
                    "condition":"The selected review has not been returned.",
                    "basis":{"operation":"work.rework","required_review_state":"rejected","inspect":"review.inspect"},
                    "next_action":"Inspect the current review. Await its authorized independent decision; for changed results, submit new evidence and open a new review.",
                    "recheck":"After a review decision or evidence/contract change."
                }
            }),
        ),
        PgError::ReviewUnavailable => (
            StatusCode::NOT_FOUND,
            json!({
                "code":"ReviewUnavailable",
                "message":"review is unavailable in the selected work",
                "action_guidance":{
                    "condition":"The selected review cannot be found.",
                    "basis":{"operation":"work.rework","inspect":"review.inspect"},
                    "next_action":"Use round_id from the review.open receipt for this work and inspect it as review_round_id. Refresh work.prepare if the work or session changed.",
                    "recheck":"After correcting the review selector or refreshing current work/session facts."
                }
            }),
        ),
        PgError::CompletionRejected => (
            StatusCode::CONFLICT,
            json!({
                "code":"CompletionRejected",
                "message":"the completion gates are not satisfied",
                "next_step":"Inspect work.prepare, evidence.inspect and review.inspect. Resolve failed or missing verification and acceptance gates, then submit matching evidence and review before retrying completion. Do not treat this rejection as an unknown outcome or downgrade the contract."
            }),
        ),
        e @ PgError::PriorWorkPending => (
            StatusCode::CONFLICT,
            json!({
                "code":"PriorWorkPending",
                "message":e.to_string(),
                "execution_authorized":false,
                "next_step":"Read work.next and inspect your prior sessions. Report stopped executions or reconcile uncertain effects before continuing. Save unfinished work and release or hand off the prior claim before taking another task."
            }),
        ),
        PgError::AdmissionRequired {
            code: "rework_budget_exceeded",
            detail,
        } => (
            StatusCode::CONFLICT,
            json!({
                "code":"AdmissionRequired","reason":"rework_budget_exceeded",
                "message":"This work needs a decision on further rework.",
                "detail":detail,
                "next_step":"Read work.admission and review.inspect. If a decision is open, ask an authorized human supervisor to decide whether to allow one more revision using work.rework.resolve. Keep open findings and evidence. A scope change requires reviewed planning. Recovery and checkpoints remain available."
            }),
        ),
        PgError::AdmissionRequired { code, detail } => (
            StatusCode::CONFLICT,
            json!({
                "code":"AdmissionRequired",
                "reason":code,
                "message":"governed work needs a current approved admission decision",
                "detail":detail,
                "next_step":"Read work.admission for the reason and the scope, then have a maintainer record admission.decide for exactly that scope. Inspection, checkpoints and recovery stay available."
            }),
        ),
        PgError::FindingsBlock { detail } => (
            StatusCode::CONFLICT,
            json!({
                "code":"FindingsBlock",
                "message":"the findings of this work do not allow that decision",
                "detail":detail,
                "next_step":"Inspect review.inspect for the findings. A return needs a current blocking finding on this decision (a required criterion or hard rule broken, shown with a counterexample, or a stated security or data-loss risk); other findings are deferred records. An approval must resolve every open blocking finding, and a completion needs none open."
            }),
        ),
        PgError::PolicyDowngrade => (
            StatusCode::CONFLICT,
            json!({
                "code":"PolicyDowngrade",
                "message":"the requested policy does not match the current completion contract",
                "next_step":"Read the current contract in work.prepare and use its completion policy. Resolve its evidence and review requirements; do not replace them with a weaker policy or retry the unchanged request."
            }),
        ),
        PgError::Protocol(_) => (
            StatusCode::BAD_REQUEST,
            json!({"code":"InvalidInput","message":"query fields or bounds are invalid"}),
        ),
        PgError::CursorExpired => (
            StatusCode::CONFLICT,
            json!({"code":"CursorExpired","message":"refresh the scoped query"}),
        ),
        e @ PgError::PreconditionsChanged => (
            StatusCode::CONFLICT,
            json!({
                "code":"PreconditionsChanged",
                "message":e.to_string(),
                "next_step":"if this was session.checkpoint, inspect the session, consume a fresh work.prepare for the same session/work, and rebuild with the current session_version and fresh context_hash; session.inspect's context_hash is historical"
            }),
        ),
        e @ (PgError::IdempotencyConflict
        | PgError::EpochChanged
        | PgError::ProjectNotAvailable
        | PgError::RecoveryBlocked
        | PgError::ClaimHeld
        | PgError::LeaseExpired
        | PgError::StaleFence
        | PgError::ScopeExceeded
        | PgError::ResourceConflict
        | PgError::BindingInvalid
        | PgError::WaitOpen) => {
            let code = match e {
                PgError::IdempotencyConflict => "IdempotencyConflict",
                PgError::EpochChanged => "EpochChanged",
                PgError::ProjectNotAvailable => "ProjectNotAvailable",
                PgError::ClaimHeld => "ClaimHeld",
                PgError::LeaseExpired => "LeaseExpired",
                PgError::StaleFence => "StaleFence",
                PgError::ScopeExceeded => "ScopeExceeded",
                PgError::ResourceConflict => "ResourceConflict",
                PgError::BindingInvalid => "BindingInvalid",
                PgError::WaitOpen => "WaitOpen",
                _ => "RecoveryBlocked",
            };
            (
                StatusCode::CONFLICT,
                json!({"code":code,"message":e.to_string()}),
            )
        }
        PgError::ResponseTooLarge => (
            StatusCode::CONFLICT,
            json!({"code":"ResponseTooLarge","message":"response exceeds service limit; use a smaller page or a narrower selector; inspect a command before retrying"}),
        ),
        _ => (StatusCode::SERVICE_UNAVAILABLE, unavailable_value()),
    }
}

/// The public status and body of a failed Team command or query. HTTP, the Web entry and MCP all
/// render a refusal through this one function, so they answer it with the same fields.
pub(crate) fn command_failure(action: &str, error: PgError) -> (StatusCode, Value) {
    let rejection =
        claim_rejection(action, &error).or_else(|| session_end_rejection(action, &error));
    let expired = claim_lease_expired_guidance(action, &error);
    let error = legacy_claim_acquire_error(action, error);
    let (status, mut value) = public_error(legacy_session_end_error(action, error));
    if let Some(rejection) = rejection {
        value["rejection"] = rejection;
    }
    // Added to the unchanged `code` and `message`; no other field of the body moves.
    if let (Some(Value::Object(fields)), Some(body)) = (expired, value.as_object_mut()) {
        body.extend(fields);
    }
    (status, value)
}

/// Keep the error code `claim.acquire` already published before this change.
///
/// The coordinator now separates a changed epoch and a stale fence from the same
/// row facts, but `claim.acquire` answered all three with `RecoveryBlocked` and
/// callers branch on that code. The finer fact is published only in
/// `rejection.reason`; the code, status and body of the rejection stay as they
/// were.
fn legacy_claim_acquire_error(action: &str, error: PgError) -> PgError {
    if action != "claim.acquire" {
        return error;
    }
    match error {
        PgError::EpochChanged | PgError::StaleFence => PgError::RecoveryBlocked,
        other => other,
    }
}

/// Keep the published `session.end` rejection envelope stable.
///
/// The command layer uses existing finite errors to retain the first safe next
/// action. Callers still receive the original `RecoveryBlocked` code and status;
/// the bounded `rejection` object carries the finer diagnosis.
fn legacy_session_end_error(action: &str, error: PgError) -> PgError {
    if action != "session.end" {
        return error;
    }
    match error {
        PgError::ClaimHeld | PgError::WaitOpen => PgError::RecoveryBlocked,
        other => other,
    }
}

/// Name the existing rejection of `claim.acquire` in machine-readable form.
///
/// The coordinator has already decided; this only labels that decision for the
/// caller. It performs no write, adds no command, and leaves the legacy code,
/// status, claim rows, fence, epoch and revision exactly as they are.
pub(crate) fn claim_rejection(action: &str, error: &PgError) -> Option<Value> {
    if action != "claim.acquire" {
        return None;
    }
    let (reason, next_action) = match error {
        PgError::ClaimHeld => (
            "ALREADY_CLAIMED",
            "Inspect the active claim with claim.inspect; acquire again only after it is released or has expired.",
        ),
        PgError::StaleFence => (
            "STALE_FENCE",
            "Refresh work.prepare and retry claim.acquire with the current work version; the coordinator fence never moves backwards.",
        ),
        PgError::EpochChanged => (
            "EPOCH_CHANGED",
            "Reconnect to the current coordinator epoch and rebuild the command; a delivery from a previous epoch is never replayable.",
        ),
        PgError::WaitOpen => (
            "WAIT_OPEN",
            "Resolve the open wait on this work before acquiring it.",
        ),
        PgError::PreconditionsChanged => (
            "PRECONDITIONS_CHANGED",
            "Refresh work.prepare; the work version, fence or contract state moved since it was read.",
        ),
        PgError::RecoveryBlocked => (
            "RECOVERY_BLOCKED",
            "Inspect the current claim, handoff and workstream binding before retrying claim.acquire; reassignment needs its explicit recovery path.",
        ),
        _ => return None,
    };
    Some(json!({
        "reason": reason,
        "operation": "claim.acquire",
        "authority": "coordinator",
        "next_action": next_action,
        "recheck": "After inspection or refresh. The rejection mutated nothing; the coordinator remains the only claim authority."
    }))
}

/// Commands whose `LeaseExpired` refusal means that the claim named in their arguments is no
/// longer live. Only for these does [`claim_lease_expired_guidance`] apply. Every other refusal that
/// shares the code keeps its bare body, because the recovery would mislead it: the source
/// publication commands (`delivery.source.write`, `delivery.source.confirm`) answer it for an
/// elapsed publication lease, `claim.release` for a claim that is already released, the delivery
/// workers hold leases of their own, and `execution.report` can answer it only when the claim lapses
/// while a settlement is being recorded, where the report is repeated rather than the claim replaced.
const CLAIM_LEASE_COMMANDS: &[&str] = &[
    "claim.renew",
    "execution.prepare",
    "execution.start",
    "delivery.candidate.select",
];

/// Say how to recover when the claim named by a claim-bound command is no longer live.
///
/// `LeaseExpired` alone gave a member no way to tell that an expired claim cannot be renewed and
/// must be replaced. The transaction has already rolled back, so nothing was written and the
/// request ID is unused. The text is fixed: it carries no claim, session, work, execution, actor or
/// other value from the request and grants no authority. HTTP, the Web entry and MCP add the same
/// fields to the unchanged `code` and `message`, and the delivery workers never read them.
pub(crate) fn claim_lease_expired_guidance(action: &str, error: &PgError) -> Option<Value> {
    if !matches!(error, PgError::LeaseExpired) || !CLAIM_LEASE_COMMANDS.contains(&action) {
        return None;
    }
    Some(json!({
        "reason": "claim_lease_expired",
        "next_step": "This claim is no longer live: its lease expired, or it was released or replaced. It cannot be renewed, and it cannot prepare or start an execution or select a delivery candidate. This refusal changed nothing; do not repeat the request with this claim. Stop any effects you still produce under it, then read the current state with session.inspect (session_version) and work.prepare (runtime.work_version and the guidance for the next step). If an execution of yours is still running or unreported, settle it first as that guidance says. An execution stays bound to the claim it was prepared under: never replay one that already stopped, and close one that was prepared but never started with execution.cancel. Then call claim.acquire with args.session_id, args.expected_session_version and args.expected_work_version set to those current values and args.ttl_seconds from 1 to 3600; an expired claim does not end your session. If claim.acquire is refused with a rejection object, follow its rejection.next_action. Continue only with the new claim's claim_id, fence and lease_version.",
        "action_guidance": {
            "condition": "A command that needs a live claim named a claim that is no longer live.",
            "basis": "The server's own clock and claim records decided. A claim that is not live is never renewed or revived; a new claim carries a new fence, and an execution stays bound to the claim it was prepared under. Nothing was recorded.",
            "action": "Follow next_step: read session.inspect and work.prepare, settle any unfinished execution as their guidance says, call claim.acquire with the current expected_session_version and expected_work_version, then continue with the new claim only. Do not replay an execution that already stopped.",
            "recheck": "Before claim.acquire, because the session version, work version, responsibility, an open wait or an unsettled execution may have changed. This advice grants no authority; claim.acquire is still checked in full."
        }
    }))
}

/// Explain a known synchronous `session.end` rejection without exposing rows.
///
/// The command transaction has already rolled back. These fixed strings name
/// only the blocker class and safe lifecycle order; they contain no claim,
/// execution, wait, actor or peer identifiers and grant no new authority.
pub(crate) fn session_end_rejection(action: &str, error: &PgError) -> Option<Value> {
    if action != "session.end" {
        return None;
    }
    let (reason, when, because, next_action, recheck) = match error {
        PgError::RecoveryBlocked => (
            "UNRESOLVED_EFFECTS",
            "Logical session.end was rejected while an existing close guard and unresolved work effects or recovery coincide.",
            "Nonterminal execution blocks closure; unresolved recovery or reservations take priority over wait or release guidance.",
            "Inspect current execution and recovery state with work.observe.",
            "After inspection, follow only the currently authorized execution.report or operator execution.reconcile path indicated by current facts; once effects are resolved, refresh versions and decide whether an active claim needs claim.release before a new session.end.",
        ),
        PgError::WaitOpen => (
            "WAIT_OPEN",
            "Logical session.end was rejected while this session has an open wait.",
            "The wait must be resolved before claim release and logical session closure.",
            "Resolve the open wait through its existing authorized workflow.",
            "After confirmed wait resolution, refresh current facts and assess all remaining close obligations, including any active claim; submit a new session.end only when no close blocker remains and closure is still intended.",
        ),
        PgError::ClaimHeld => (
            "ACTIVE_CLAIM",
            "Logical session.end was rejected while this session owns an active, release-ready claim.",
            "session.end does not release ownership or bypass claim fence and lease checks.",
            "Call claim.release with the current session, claim, fence and lease versions.",
            "After claim.release succeeds, refresh current facts and confirm no close blocker remains; submit a new session.end only if closure is still intended. Session closure does not complete, approve or integrate work.",
        ),
        _ => return None,
    };
    Some(json!({
        "reason": reason,
        "operation": "session.end",
        "outcome": "known_rejection",
        "action_guidance": {
            "when": when,
            "because": because,
            "action": next_action,
            "recheck_on": recheck
        }
    }))
}

pub async fn serve(path: &FilePath) -> Result<(), String> {
    let web_dist = std::env::var_os("AWR_WEB_DIST").map(std::path::PathBuf::from);
    let managed_sources_dir = std::env::var_os(MANAGED_SOURCES_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    serve_with_options(path, web_dist.as_deref(), managed_sources_dir.as_deref()).await
}

pub async fn serve_with_web_dist(
    path: &FilePath,
    web_dist: Option<&FilePath>,
) -> Result<(), String> {
    let managed_sources_dir = std::env::var_os(MANAGED_SOURCES_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    serve_with_options(path, web_dist, managed_sources_dir.as_deref()).await
}

pub async fn serve_with_options(
    path: &FilePath,
    web_dist: Option<&FilePath>,
    managed_sources_dir: Option<&FilePath>,
) -> Result<(), String> {
    let config = ServiceConfig::read(path)?;
    let workers = crate::config::DeliveryWorkerConfig::from_environment(&config)?;
    let git_workers = crate::config::LocalGitWorkerConfig::from_environment(&config)?;
    let github_workers = crate::config::GitHubWorkerConfig::from_environment(&config)?;
    let github_hooks =
        github_webhook::GitHubWebhookConfig::from_environment(&config, github_workers.as_ref())?;
    let gitlab_hooks_cfg = gitlab_webhook::GitLabWebhookConfig::from_environment(&config)?;
    let gitea_hooks_cfg = gitea_webhook::GiteaWebhookConfig::from_environment(&config)?;
    let url = std::env::var("AWR_TEAM_DATABASE_URL")
        .map_err(|_| "AWR_TEAM_DATABASE_URL is required".to_string())?;
    let delivery = awr_team_pg::DeliverySyncStore::new(url.clone());
    let dedup_store = Arc::new(awr_team_pg::DeliveryReleaseStore::new(url.clone()));
    let store = WorkstreamReadStore::new(url);
    store.check_schema().await.map_err(|error| match error {
        PgError::SchemaIncompatible(_) => {
            "Team schema is incompatible; migrate explicitly as owner".to_string()
        }
        _ => "could not connect to Team database".to_string(),
    })?;
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .map_err(|_| "could not bind Team listener".to_string())?;
    let actual = listener
        .local_addr()
        .map_err(|_| "could not inspect listener".to_string())?;
    // Build all routes before any worker starts. Router/config failures cannot leave workers.
    let hooks = github_webhook::GitHubWebhookRuntime::prepare(
        &config,
        actual,
        github_hooks,
        github_workers.as_ref(),
        |name| std::env::var(name).ok(),
    )?;
    let gitlab_hooks =
        gitlab_webhook::GitLabWebhookRuntime::prepare(&config, actual, gitlab_hooks_cfg, |name| {
            std::env::var(name).ok()
        })?
        .with_durable_dedup(dedup_store.clone());
    let gitea_hooks =
        gitea_webhook::GiteaWebhookRuntime::prepare(&config, actual, gitea_hooks_cfg, |name| {
            std::env::var(name).ok()
        })?
        .with_durable_dedup(dedup_store);
    let event_webhooks = event_outbox::EventWebhooksConfig::from_environment(&config)?;
    let web_session_key = std::env::var(web::WEB_SESSION_KEY_ENV)
        .ok()
        .filter(|value| !value.is_empty());
    let router = router_with_options(
        config.clone(),
        actual,
        store,
        RouterOptions {
            web_dist,
            event_webhooks,
            outbox_options: None,
            web_session_key,
            managed_sources_dir,
        },
        |name| std::env::var(name).ok(),
    )?
    .merge(hooks.router())
    .merge(gitlab_hooks.router())
    .merge(gitea_hooks.router());
    let workers = delivery_workers::DeliveryWorkers::start_with_github(
        &config,
        workers,
        git_workers,
        github_workers,
        delivery,
        |name| std::env::var(name).ok(),
    )
    .await?;
    hooks.connect(&workers.github_monitor());
    println!(
        "{}",
        json!({
            "service": "awr-team-workstream",
            "listen": actual.to_string(),
            "protocol_version": 1,
            "web_dist_enabled": web_dist.is_some(),
            "managed_sources_enabled": managed_sources_dir.is_some()
        })
    );
    serve_router_with_delivery_workers(listener, router, workers, shutdown_signal()).await
}

/// The HTTP listener and its optional workers share one cancellation/drop boundary.
/// Supplying a router does not grant worker authority; `start` has already checked it in PG.
pub async fn serve_router_with_delivery_workers(
    listener: tokio::net::TcpListener,
    router: Router,
    workers: impl Into<delivery_workers::DeliveryWorkers>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    let workers = workers.into();
    let (stop, mut stopping) = tokio::sync::watch::channel(false);
    let http = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            while !*stopping.borrow() {
                if stopping.changed().await.is_err() {
                    break;
                }
            }
        })
        .into_future();
    tokio::pin!(http, shutdown);
    let result = tokio::select! {
        biased;
        result = &mut http => result.map_err(|_| "Team HTTP service stopped with an error".to_string()),
        _ = &mut shutdown => {
            workers.request_stop();
            let _ = stop.send(true);
            tokio::time::timeout(Duration::from_secs(5), &mut http).await
                .map_err(|_| "Team HTTP shutdown exceeded its limit".to_string())
                .and_then(|result| result.map_err(|_| "Team HTTP service stopped with an error".to_string()))
        }
    };
    workers.shutdown().await;
    result
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
#[test]
fn personal_replays_do_not_announce_duplicate_or_superseded_activations() {
    let events = live_events::LiveEventBus::new();
    let mut receiver = events.subscribe();
    let project = ProjectBinding {
        key: "demo".into(),
        tenant_id: "tenant".into(),
        project_id: "project".into(),
    };
    publish_personal_activation(&events, &project, false, "2", "snapshot-a");
    publish_personal_activation(&events, &project, true, "2", "snapshot-a");
    publish_personal_activation(&events, &project, false, "3", "snapshot-b");
    publish_personal_activation(&events, &project, true, "2", "snapshot-a");
    for (revision, snapshot) in [("2", "snapshot-a"), ("3", "snapshot-b")] {
        let event = receiver.try_recv().unwrap();
        assert_eq!(event.op, "source.activated");
        assert_eq!(event.project_revision.as_deref(), Some(revision));
        assert_eq!(event.source_snapshot_id.as_deref(), Some(snapshot));
    }
    assert!(receiver.is_empty());
}

#[cfg(test)]
mod retryable_tests {
    use super::*;

    #[test]
    fn a_digest_binding_refusal_is_audited_as_failed_while_other_errors_stay_unknown() {
        let refusal = PgError::EvidenceResultBinding {
            stage: awr_team_pg::BindingStage::Open,
            reasons: vec!["artifact_digest_differs_from_execution_result"],
            execution_result: "bbbbbbbbbbbb".into(),
            declared: "bbbbbbbbbbbb".into(),
            artifact: "a7778cd982ea".into(),
        };
        assert_eq!(audit_status(&Err(refusal)), "failed");
        assert_eq!(audit_status(&Ok(json!({}))), "succeeded");
        assert_eq!(audit_status(&Err(PgError::Forbidden)), "denied");
        // An error whose effect on stored state is not certain keeps the conservative class.
        assert_eq!(audit_status(&Err(PgError::EvidenceInvalid)), "unknown");
    }

    #[test]
    fn work_switch_and_return_limits_are_definitive_refusals_with_recovery_steps() {
        for (error, step) in [
            (PgError::PriorWorkPending, "work.next"),
            (
                PgError::AdmissionRequired {
                    code: "rework_budget_exceeded",
                    detail: "Budget exhausted.".into(),
                },
                "work.admission",
            ),
            (
                PgError::FindingsBlock {
                    detail: "No current blocker.".into(),
                },
                "review.inspect",
            ),
        ] {
            let result = Err(error);
            assert_eq!(audit_status(&result), "failed");
            let (status, body) = public_error(result.unwrap_err());
            assert_eq!(status, StatusCode::CONFLICT);
            assert!(body["next_step"].as_str().unwrap().contains(step));
            if body["reason"] == "rework_budget_exceeded" {
                let guidance = body["next_step"].as_str().unwrap();
                assert!(guidance.contains("work.rework.resolve"));
                assert!(guidance.contains("authorized human"));
            }
        }
    }

    #[test]
    fn a_retryable_conflict_says_nothing_was_committed_and_how_to_repeat_the_request() {
        let value = retryable_value();
        assert_eq!(value["code"], "Retryable");
        assert!(
            value["message"]
                .as_str()
                .is_some_and(|m| m.contains("nothing was committed"))
        );
        assert!(
            value["next_step"]
                .as_str()
                .is_some_and(|m| m.contains("original request ID"))
        );
    }

    #[test]
    fn domain_errors_are_never_reported_as_retryable() {
        for error in [
            PgError::Forbidden,
            PgError::IdempotencyConflict,
            PgError::PreconditionsChanged,
            PgError::ProjectNotAvailable,
        ] {
            let (status, value) = public_error(error);
            assert_ne!(value["code"], "Retryable");
            assert_ne!(status, StatusCode::SERVICE_UNAVAILABLE);
        }
    }
}
