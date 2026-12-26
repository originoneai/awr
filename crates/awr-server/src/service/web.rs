//! Designed Team Web entry (WS-044).
//!
//! Browser clients authenticate by exchanging a bearer for an HttpOnly session
//! cookie on `/v1/web/*`. Classic `/v1/projects/*` and MCP routes continue to
//! reject any `Origin` header. This is not "open CORS + embed bearer in JS":
//! the allowlisted Origin is paired with cookie sessions, logout/revoke, and
//! the same server authorization + idempotent receipts used by CLI/MCP.

use super::{
    AccessOp, ProjectBinding, StateData, access_dispatch_authorized, denied, dispatch_authorized,
    error_response, response,
};
use awr_team_pg::{PgError, ProjectEntryIdentity, StoredWebSession, WebSessionPgStore};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    hkdf, hmac,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

pub const COOKIE_NAME: &str = "awr_web_session";
pub const WEB_GUARD_HEADER: &str = "x-awr-web";
pub const WEB_SESSION_KEY_ENV: &str = "AWR_WEB_SESSION_KEY";
const SESSION_TTL_SECS: u64 = 8 * 60 * 60;
const MAX_SESSIONS: usize = 4096;
const MIN_SESSION_KEY_BYTES: usize = 32;
const MAX_SESSION_KEY_BYTES: usize = 4096;
const CIPHERTEXT_PREFIX: &str = "v1:";

pub(crate) use crate::oauth::BrowserSession as WebSession;

struct HkdfKeyLen(usize);

impl hkdf::KeyType for HkdfKeyLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// AEAD + HMAC key material derived from `AWR_WEB_SESSION_KEY` via HKDF-SHA256.
/// Never stores or logs raw keys or plaintext bearer tokens.
pub(crate) struct WebSessionCipher {
    aead_key: LessSafeKey,
    mac_key: hmac::Key,
}

impl fmt::Debug for WebSessionCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebSessionCipher([REDACTED])")
    }
}

impl WebSessionCipher {
    pub(crate) fn from_key(raw_key: &str) -> Result<Self, String> {
        if raw_key.len() < MIN_SESSION_KEY_BYTES
            || raw_key.len() > MAX_SESSION_KEY_BYTES
            || raw_key.chars().any(char::is_control)
            || raw_key.trim() != raw_key
        {
            return Err(format!(
                "{WEB_SESSION_KEY_ENV} must be {MIN_SESSION_KEY_BYTES}..={MAX_SESSION_KEY_BYTES} non-control characters without leading/trailing whitespace"
            ));
        }
        let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, b"awr-team-web-session-key-v1");
        let prk = salt.extract(raw_key.as_bytes());

        let mut aead_bytes = Zeroizing::new([0u8; 32]);
        prk.expand(&[b"aes-256-gcm-v1"], HkdfKeyLen(32))
            .map_err(|_| "failed to derive web session encryption key".to_string())?
            .fill(aead_bytes.as_mut())
            .map_err(|_| "failed to materialize web session encryption key".to_string())?;
        let unbound = UnboundKey::new(&aead::AES_256_GCM, aead_bytes.as_ref())
            .map_err(|_| "failed to construct web session AEAD key".to_string())?;

        let mut mac_bytes = Zeroizing::new([0u8; 32]);
        prk.expand(&[b"bearer-fingerprint-hmac-sha256-v1"], HkdfKeyLen(32))
            .map_err(|_| "failed to derive web session mac key".to_string())?
            .fill(mac_bytes.as_mut())
            .map_err(|_| "failed to materialize web session mac key".to_string())?;

        Ok(Self {
            aead_key: LessSafeKey::new(unbound),
            mac_key: hmac::Key::new(hmac::HMAC_SHA256, mac_bytes.as_ref()),
        })
    }

    fn session_aad(
        session_id: &str,
        connection_id: &str,
        tenant_id: &str,
        actor_id: &str,
        client_id: &str,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            32 + session_id.len()
                + connection_id.len()
                + tenant_id.len()
                + actor_id.len()
                + client_id.len(),
        );
        out.extend_from_slice(b"awr-web-session-v1:");
        for field in [session_id, connection_id, tenant_id, actor_id, client_id] {
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field.as_bytes());
        }
        out
    }

    pub(crate) fn encrypt_bearer(
        &self,
        session_id: &str,
        connection_id: &str,
        tenant_id: &str,
        actor_id: &str,
        client_id: &str,
        bearer: &str,
    ) -> Result<String, &'static str> {
        if bearer.is_empty() || bearer.len() > 4096 {
            return Err("invalid bearer length");
        }
        let mut nonce_bytes = [0u8; 12];
        getrandom::fill(&mut nonce_bytes).map_err(|_| "randomness unavailable")?;
        let aad = Self::session_aad(session_id, connection_id, tenant_id, actor_id, client_id);
        let mut buf = Zeroizing::new(bearer.as_bytes().to_vec());
        self.aead_key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(&aad),
                &mut *buf,
            )
            .map_err(|_| "failed to encrypt session bearer")?;
        let mut combined = Zeroizing::new(Vec::with_capacity(12 + buf.len()));
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&buf);
        Ok(format!(
            "{CIPHERTEXT_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(combined.as_slice())
        ))
    }

    pub(crate) fn decrypt_bearer(
        &self,
        session_id: &str,
        connection_id: &str,
        tenant_id: &str,
        actor_id: &str,
        client_id: &str,
        ciphertext: &str,
    ) -> Result<Zeroizing<String>, &'static str> {
        let encoded = ciphertext
            .strip_prefix(CIPHERTEXT_PREFIX)
            .ok_or("unsupported session ciphertext version")?;
        let decoded = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(encoded.as_bytes())
                .map_err(|_| "invalid session ciphertext encoding")?,
        );
        if decoded.len() < 12 + aead::AES_256_GCM.tag_len() + 1 {
            return Err("truncated session ciphertext");
        }
        let nonce_bytes: [u8; 12] = decoded[..12]
            .try_into()
            .map_err(|_| "invalid session nonce")?;
        let mut payload = Zeroizing::new(decoded[12..].to_vec());
        let aad = Self::session_aad(session_id, connection_id, tenant_id, actor_id, client_id);
        let plain = self
            .aead_key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(&aad),
                &mut *payload,
            )
            .map_err(|_| "session decryption failed")?;
        if plain.is_empty() || plain.len() > 4096 {
            return Err("invalid decrypted bearer length");
        }
        let text = std::str::from_utf8(plain).map_err(|_| "invalid bearer utf8")?;
        Ok(Zeroizing::new(text.to_owned()))
    }

    pub(crate) fn bearer_fingerprint(&self, bearer: &str) -> String {
        let tag = hmac::sign(&self.mac_key, bearer.as_bytes());
        let mut out = String::with_capacity(8 + tag.as_ref().len() * 2);
        out.push_str("hmac256:");
        for b in tag.as_ref() {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
}

enum WebSessionBackend {
    Memory(std::sync::Mutex<BTreeMap<String, WebSession>>),
    OAuth(Arc<crate::oauth::OAuthStore>),
    Postgres {
        store: WebSessionPgStore,
        cipher: WebSessionCipher,
    },
}

pub struct WebSessionStore {
    backend: WebSessionBackend,
}

impl Default for WebSessionStore {
    fn default() -> Self {
        Self {
            backend: WebSessionBackend::Memory(std::sync::Mutex::new(BTreeMap::new())),
        }
    }
}

impl WebSessionStore {
    pub fn new(shared: Option<Arc<crate::oauth::OAuthStore>>) -> Self {
        match shared {
            Some(store) => Self {
                backend: WebSessionBackend::OAuth(store),
            },
            None => Self::default(),
        }
    }

    /// Persist Team Web browser sessions in PostgreSQL (`awr_team.web_sessions`)
    /// with AEAD-encrypted bearer tokens keyed from `AWR_WEB_SESSION_KEY`.
    pub fn new_postgres(store: WebSessionPgStore, raw_key: &str) -> Result<Self, String> {
        let cipher = WebSessionCipher::from_key(raw_key)?;
        Ok(Self {
            backend: WebSessionBackend::Postgres { store, cipher },
        })
    }

    pub fn is_postgres_backed(&self) -> bool {
        matches!(self.backend, WebSessionBackend::Postgres { .. })
    }

    fn access_local<T>(
        &self,
        persist: bool,
        operation: impl FnOnce(&mut BTreeMap<String, WebSession>) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        match &self.backend {
            WebSessionBackend::OAuth(shared) => shared
                .browser_sessions(persist, |sessions| {
                    operation(sessions).map_err(|_| crate::oauth::OAuthError::Unavailable)
                })
                .map_err(|_| "session store unavailable"),
            WebSessionBackend::Memory(inner) => {
                let mut guard = inner.lock().map_err(|_| "session store unavailable")?;
                operation(&mut guard)
            }
            WebSessionBackend::Postgres { .. } => Err("session store unavailable"),
        }
    }

    pub async fn insert(&self, session: WebSession) -> Result<(), &'static str> {
        if let WebSessionBackend::Postgres { store, cipher } = &self.backend {
            let ciphertext = cipher.encrypt_bearer(
                &session.id,
                &session.connection_id,
                &session.tenant_id,
                &session.actor_id,
                &session.client_id,
                &session.bearer,
            )?;
            let fingerprint = cipher.bearer_fingerprint(&session.bearer);
            let row = StoredWebSession {
                session_id: session.id,
                connection_id: session.connection_id,
                tenant_id: session.tenant_id,
                actor_id: session.actor_id,
                client_id: session.client_id,
                bearer_ciphertext: ciphertext,
                bearer_fingerprint: fingerprint,
                created_at_ms: i64::try_from(session.created_at_ms)
                    .map_err(|_| "invalid session timestamp")?,
                expires_at_ms: i64::try_from(session.expires_at_ms)
                    .map_err(|_| "invalid session timestamp")?,
                last_seen_ms: i64::try_from(session.last_seen_ms)
                    .map_err(|_| "invalid session timestamp")?,
                revoked: session.revoked,
            };
            let now = i64::try_from(now_ms()).map_err(|_| "invalid clock")?;
            return store
                .insert(&row, MAX_SESSIONS as i64, now)
                .await
                .map_err(|_| "too many web sessions");
        }
        self.access_local(true, |guard| {
            if guard.len() >= MAX_SESSIONS {
                let now = now_ms();
                guard.retain(|_, s| !s.revoked && s.expires_at_ms > now);
                if guard.len() >= MAX_SESSIONS {
                    return Err("too many web sessions");
                }
            }
            guard.insert(session.id.clone(), session);
            Ok(())
        })
    }

    pub async fn get_live(&self, id: &str) -> Option<WebSession> {
        if let WebSessionBackend::Postgres { store, cipher } = &self.backend {
            let now = i64::try_from(now_ms()).ok()?;
            let row = store.get_live_and_touch(id, now).await.ok().flatten()?;
            let bearer = cipher
                .decrypt_bearer(
                    &row.session_id,
                    &row.connection_id,
                    &row.tenant_id,
                    &row.actor_id,
                    &row.client_id,
                    &row.bearer_ciphertext,
                )
                .ok()?;
            return Some(WebSession {
                id: row.session_id,
                connection_id: row.connection_id,
                bearer: (*bearer).clone(),
                tenant_id: row.tenant_id,
                actor_id: row.actor_id,
                client_id: row.client_id,
                created_at_ms: u64::try_from(row.created_at_ms).ok()?,
                expires_at_ms: u64::try_from(row.expires_at_ms).ok()?,
                last_seen_ms: u64::try_from(row.last_seen_ms).ok()?,
                revoked: row.revoked,
            });
        }
        self.access_local(false, |guard| {
            let now = now_ms();
            let Some(session) = guard.get_mut(id) else {
                return Ok(None);
            };
            if session.revoked || session.expires_at_ms <= now {
                return Ok(None);
            }
            session.last_seen_ms = now;
            Ok(Some(session.clone()))
        })
        .ok()
        .flatten()
    }

    pub async fn revoke(&self, id: &str) -> Result<bool, &'static str> {
        if let WebSessionBackend::Postgres { store, .. } = &self.backend {
            return store
                .revoke(id)
                .await
                .map_err(|_| "session store unavailable");
        }
        self.access_local(true, |guard| {
            if let Some(session) = guard.get_mut(id) {
                session.revoked = true;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub async fn revoke_bearer_sessions(&self, bearer: &str) -> Result<usize, &'static str> {
        if let WebSessionBackend::Postgres { store, cipher } = &self.backend {
            let fp = cipher.bearer_fingerprint(bearer);
            return store
                .revoke_by_fingerprint(&fp)
                .await
                .map_err(|_| "session store unavailable");
        }
        self.access_local(true, |guard| {
            let mut n = 0;
            for session in guard.values_mut() {
                if session.bearer == bearer && !session.revoked {
                    session.revoked = true;
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    pub(super) fn connections(
        &self,
        allows: impl Fn(&str) -> bool,
    ) -> Result<Vec<Value>, &'static str> {
        self.access_local(false, |sessions| {
            let now = now_ms();
            Ok(sessions.values().filter(|s| s.expires_at_ms > now && allows(&s.bearer))
                .map(|s| json!({"connection_id":s.connection_id,"kind":"browser","created_at_ms":s.created_at_ms,
                    "expires_at_ms":s.expires_at_ms,"last_seen_ms":s.last_seen_ms,"state":if s.revoked {"revoked"} else {"active"},
                    "revocation_scope":"connection"})).collect())
        })
    }

    pub(super) fn revoke_connection(
        &self,
        connection: &str,
        allows: impl Fn(&str) -> bool,
    ) -> Result<bool, &'static str> {
        self.access_local(true, |sessions| {
            let now = now_ms();
            let session = sessions.values_mut().find(|s| {
                s.connection_id == connection && s.expires_at_ms > now && allows(&s.bearer)
            });
            match session {
                Some(session) => {
                    session.revoked = true;
                    Ok(true)
                }
                None => Ok(false),
            }
        })
    }

    /// Project PostgreSQL `StoredWebSession` rows into public connection entries
    /// after decrypting and checking live credential authorization in memory.
    pub(super) fn pg_connections_from_rows(
        &self,
        rows: &[StoredWebSession],
        allows: impl Fn(&str) -> bool,
    ) -> Result<Vec<Value>, &'static str> {
        let WebSessionBackend::Postgres { cipher, .. } = &self.backend else {
            return Err("postgres web sessions not enabled");
        };
        let mut out = Vec::new();
        for row in rows {
            let Ok(bearer) = cipher.decrypt_bearer(
                &row.session_id,
                &row.connection_id,
                &row.tenant_id,
                &row.actor_id,
                &row.client_id,
                &row.bearer_ciphertext,
            ) else {
                continue;
            };
            if allows(bearer.as_str()) {
                out.push(json!({
                    "connection_id": row.connection_id,
                    "kind": "browser",
                    "created_at_ms": row.created_at_ms,
                    "expires_at_ms": row.expires_at_ms,
                    "last_seen_ms": row.last_seen_ms,
                    "state": if row.revoked { "revoked" } else { "active" },
                    "revocation_scope": "connection"
                }));
            }
        }
        Ok(out)
    }

    /// Match a `browser_*` connection reference against PostgreSQL session rows
    /// loaded with `FOR UPDATE`, returning the authoritative `session_id` to revoke
    /// only when decryption succeeds and `allows(&bearer)` approves it.
    pub(super) fn pg_match_revoke_session(
        &self,
        rows: &[StoredWebSession],
        connection: &str,
        allows: impl Fn(&str) -> bool,
    ) -> Result<Option<String>, &'static str> {
        let WebSessionBackend::Postgres { cipher, .. } = &self.backend else {
            return Err("postgres web sessions not enabled");
        };
        for row in rows {
            if row.connection_id != connection {
                continue;
            }
            let Ok(bearer) = cipher.decrypt_bearer(
                &row.session_id,
                &row.connection_id,
                &row.tenant_id,
                &row.actor_id,
                &row.client_id,
                &row.bearer_ciphertext,
            ) else {
                return Ok(None);
            };
            if allows(bearer.as_str()) {
                return Ok(Some(row.session_id.clone()));
            }
        }
        Ok(None)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn new_session_id() -> Result<String, Response> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| {
        response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":"Unavailable","message":"operating-system randomness unavailable"}),
        )
    })?;
    Ok(format!(
        "ws_{}",
        random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ))
}

pub fn router(state: Arc<StateData>) -> Router {
    Router::new()
        .route("/v1/web/login", post(login))
        .route("/v1/web/logout", post(logout))
        .route("/v1/web/auth/providers", get(auth_providers))
        .route("/v1/web/auth/sso/{provider}/start", get(sso_start))
        .route("/v1/web/auth/sso/{provider}/callback", get(sso_callback))
        .route("/v1/web/session", get(session_inspect))
        .route("/v1/web/session/revoke", post(session_revoke))
        .route(
            "/v1/web/projects/{project}/connections/list",
            post(connections_list),
        )
        .route(
            "/v1/web/projects/{project}/connections/revoke",
            post(connections_revoke),
        )
        .route("/v1/web/portfolio/overview", post(portfolio_overview))
        .route(
            "/v1/web/projects",
            get(list_projects).post(web_create_project),
        )
        .route(
            "/v1/web/projects/{project}/delete",
            post(web_delete_project),
        )
        .route(
            "/v1/web/projects/{project}/directory/read",
            post(directory_read),
        )
        .route("/v1/web/projects/{project}/query", post(web_query))
        .route("/v1/web/projects/{project}/events", get(web_events))
        .route(
            "/v1/web/projects/{project}/command",
            post(web_business_write_denied),
        )
        .route(
            "/v1/web/projects/{project}/updates/record",
            post(web_update_record),
        )
        .route(
            "/v1/web/projects/{project}/planning/approve",
            post(web_business_write_denied),
        )
        .route(
            "/v1/web/projects/{project}/planning/reject",
            post(web_business_write_denied),
        )
        .route(
            "/v1/web/projects/{project}/access/inspect",
            post(web_access_inspect),
        )
        .route(
            "/v1/web/projects/{project}/access/preview",
            post(web_access_preview),
        )
        .route(
            "/v1/web/projects/{project}/access/apply",
            post(web_access_apply),
        )
        .route(
            "/v1/web/projects/{project}/access/outcome",
            post(web_access_outcome),
        )
        .route("/v1/web/preflight", axum::routing::any(preflight))
        .merge(
            Router::new()
                .route("/v1/web/projects/import/preview", post(web_import_preview))
                .route("/v1/web/projects/import/apply", post(web_import_apply))
                .route(
                    "/v1/web/projects/{project}/import/sync",
                    post(web_import_sync),
                )
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .with_state(state)
}

fn origin_allowed(state: &StateData, headers: &HeaderMap) -> Option<String> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    if origin.is_empty() || origin == "null" {
        return None;
    }
    if state
        .web_origins
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(origin))
    {
        Some(origin.to_string())
    } else {
        None
    }
}

fn web_host_ok(state: &StateData, headers: &HeaderMap) -> bool {
    headers.get_all(header::HOST).iter().count() == 1
        && headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| {
                state
                    .hosts
                    .iter()
                    .any(|allowed| h.eq_ignore_ascii_case(allowed))
            })
}

fn require_web_entry(state: &StateData, headers: &HeaderMap) -> Result<String, Response> {
    if state.web_origins.is_empty() {
        return Err(response(
            StatusCode::FORBIDDEN,
            json!({"code":"WebEntryDisabled","message":"web entry requires allowed_web_origins"}),
        ));
    }
    if !web_host_ok(state, headers) {
        return Err(denied());
    }
    let Some(origin) = origin_allowed(state, headers) else {
        return Err(response(
            StatusCode::FORBIDDEN,
            json!({"code":"ForbiddenOrigin","message":"origin is not allowlisted for the web entry"}),
        ));
    };
    Ok(origin)
}

fn require_guard(headers: &HeaderMap) -> Result<(), Response> {
    let ok = headers
        .get(WEB_GUARD_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "1");
    if ok {
        Ok(())
    } else {
        Err(response(
            StatusCode::FORBIDDEN,
            json!({"code":"Forbidden","message":"missing web guard header"}),
        ))
    }
}

fn with_cors(mut response: Response, origin: &str) -> Response {
    let headers = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn set_session_cookie(response: &mut Response, session_id: &str, max_age: u64, secure: bool) {
    let secure_flag = if secure { "; Secure" } else { "" };
    let value = format!(
        "{COOKIE_NAME}={session_id}; HttpOnly; Path=/v1/web; SameSite=Strict; Max-Age={max_age}{secure_flag}"
    );
    if let Ok(v) = HeaderValue::from_str(&value) {
        response.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn clear_session_cookie(response: &mut Response, secure: bool) {
    let secure_flag = if secure { "; Secure" } else { "" };
    let value =
        format!("{COOKIE_NAME}=; HttpOnly; Path=/v1/web; SameSite=Strict; Max-Age=0{secure_flag}");
    if let Ok(v) = HeaderValue::from_str(&value) {
        response.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn cookie_session_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix(&format!("{COOKIE_NAME}=")) {
            let id = rest.trim();
            if !id.is_empty()
                && id.len() <= 200
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn secure_cookie(state: &StateData) -> bool {
    !state
        .hosts
        .iter()
        .all(|h| h.starts_with("127.0.0.1") || h.starts_with("localhost") || h.starts_with("[::1]"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginBody {
    bearer: String,
    /// Optional project key. When set, authenticate only against that binding.
    /// When omitted, discover any authorized binding without exposing others.
    #[serde(default)]
    project: Option<String>,
}

async fn login(State(state): State<Arc<StateData>>, headers: HeaderMap, body: Bytes) -> Response {
    let origin = match require_web_entry(&state, &headers) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if let Err(r) = require_guard(&headers) {
        return with_cors(r, &origin);
    }
    let parsed: LoginBody = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(
                response(
                    StatusCode::BAD_REQUEST,
                    json!({"code":"InvalidInput","message":"invalid login body"}),
                ),
                &origin,
            );
        }
    };
    if parsed.bearer.is_empty()
        || parsed.bearer.len() > 512
        || parsed.bearer.chars().any(char::is_control)
    {
        return with_cors(denied(), &origin);
    }
    let authorized = match authorized_project_bindings(
        &state,
        &parsed.bearer,
        parsed.project.as_deref(),
    )
    .await
    {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => return with_cors(denied(), &origin),
        Err(PgError::Forbidden) => return with_cors(denied(), &origin),
        Err(error) => return with_cors(error_response(error), &origin),
    };
    let tenant_id = authorized[0].0.tenant_id.clone();
    if authorized
        .iter()
        .any(|(project, _)| project.tenant_id != tenant_id)
    {
        // A member credential is tenant-scoped. Refuse an ambiguous synthetic
        // credential rather than choosing which tenant a cookie represents.
        return with_cors(denied(), &origin);
    }
    let actor_id = authorized[0].1.actor_id.clone();
    let client_id = authorized[0].1.client_id.clone();
    let project_keys: Vec<String> = authorized.iter().map(|(p, _)| p.key.clone()).collect();
    let session_id = match new_session_id() {
        Ok(id) => id,
        Err(r) => return with_cors(r, &origin),
    };
    let now = now_ms();
    let session = WebSession {
        connection_id: WebSession::reference(&session_id),
        id: session_id.clone(),
        bearer: parsed.bearer,
        tenant_id,
        actor_id,
        client_id,
        created_at_ms: now,
        expires_at_ms: now + SESSION_TTL_SECS * 1000,
        last_seen_ms: now,
        revoked: false,
    };
    if state.web_sessions.insert(session).await.is_err() {
        return with_cors(
            response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"code":"Busy","message":"web session capacity exceeded"}),
            ),
            &origin,
        );
    }
    let mut res = response(
        StatusCode::OK,
        json!({
            "ok": true,
            "protocol": "awr-team-web-entry",
            "protocol_version": 1,
            "session_id": session_id,
            "expires_at_ms": now + SESSION_TTL_SECS * 1000,
            "projects": project_keys,
            "auth": {
                "kind": "http_only_cookie",
                "cookie": COOKIE_NAME,
                "bearer_in_page": false,
                "logout": "/v1/web/logout",
                "revoke": "/v1/web/session/revoke"
            }
        }),
    );
    set_session_cookie(
        &mut res,
        &session_id,
        SESSION_TTL_SECS,
        secure_cookie(&state),
    );
    with_cors(res, &origin)
}

async fn logout(State(state): State<Arc<StateData>>, headers: HeaderMap) -> Response {
    let origin = match require_web_entry(&state, &headers) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if let Err(r) = require_guard(&headers) {
        return with_cors(r, &origin);
    }
    if let Some(id) = cookie_session_id(&headers) {
        let existing = state.web_sessions.get_live(&id).await;
        if state.web_sessions.revoke(&id).await.is_err() {
            return with_cors(super::unavailable(), &origin);
        }
        if let Some(session) = existing {
            if let Some(cred_id) = super::sso::extract_sso_credential_id(&session.bearer) {
                let _ = state
                    .store
                    .sso_credentials()
                    .revoke_sso_credential(&session.tenant_id, cred_id)
                    .await;
            }
        }
    }
    let mut res = response(StatusCode::OK, json!({"ok": true, "logged_out": true}));
    clear_session_cookie(&mut res, secure_cookie(&state));
    with_cors(res, &origin)
}

fn query_params(uri: &axum::http::Uri) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .into_owned()
        .collect()
}

fn redirect_response(location: &str) -> Response {
    let mut res = StatusCode::FOUND.into_response();
    if let Ok(val) = HeaderValue::from_str(location) {
        res.headers_mut().insert(header::LOCATION, val);
    }
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn auth_providers(State(state): State<Arc<StateData>>, headers: HeaderMap) -> Response {
    let origin = match require_web_entry(&state, &headers) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if let Err(r) = require_guard(&headers) {
        return with_cors(r, &origin);
    }
    let providers = state
        .web_sso
        .as_ref()
        .map(super::sso::SsoRuntime::public_providers)
        .unwrap_or_default();
    with_cors(
        response(StatusCode::OK, json!({"ok": true, "providers": providers})),
        &origin,
    )
}

async fn sso_start(
    State(state): State<Arc<StateData>>,
    Path(provider): Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    if !web_host_ok(&state, &headers) {
        return denied();
    }
    let Some(sso) = &state.web_sso else {
        return response(
            StatusCode::NOT_FOUND,
            json!({"code":"SsoDisabled","message":"SSO sign-in is not configured"}),
        );
    };
    let params = query_params(&uri);
    let return_to = params.get("return_to").map(String::as_str);
    match sso.start_flow(&provider, return_to) {
        Ok((auth_url, _state)) => redirect_response(&auth_url),
        Err(err) => redirect_response(&sso.error_redirect_url(err.public_code())),
    }
}

async fn sso_callback(
    State(state): State<Arc<StateData>>,
    Path(provider): Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    if !web_host_ok(&state, &headers) {
        return denied();
    }
    let Some(sso) = &state.web_sso else {
        return response(
            StatusCode::NOT_FOUND,
            json!({"code":"SsoDisabled","message":"SSO sign-in is not configured"}),
        );
    };
    let params = query_params(&uri);
    if params.get("error").is_some_and(|e| !e.is_empty()) {
        return redirect_response(&sso.error_redirect_url("provider_denied"));
    }
    let (Some(code), Some(oauth_state)) = (
        params.get("code").map(String::as_str),
        params.get("state").map(String::as_str),
    ) else {
        return redirect_response(&sso.error_redirect_url("invalid_state"));
    };
    let (mapping, return_to) = match sso.complete_callback(&provider, code, oauth_state).await {
        Ok(v) => v,
        Err(err) => return redirect_response(&sso.error_redirect_url(err.public_code())),
    };
    let (cred_id, bearer) = match super::sso::generate_sso_bearer() {
        Ok(v) => v,
        Err(err) => return redirect_response(&sso.error_redirect_url(err.public_code())),
    };
    let secret_hash = match awr_team_pg::hash_sso_bearer(&bearer) {
        Ok(h) => h,
        Err(_) => return redirect_response(&sso.error_redirect_url("sso_unavailable")),
    };
    let display_name = sso.provider_display_name(&provider).unwrap_or(&provider);
    let registered = match state
        .store
        .sso_credentials()
        .register_human_web_credential(
            &mapping.tenant_id,
            &mapping.actor_id,
            mapping.client_id.as_deref(),
            &cred_id,
            &secret_hash,
            display_name,
            SESSION_TTL_SECS as i64,
        )
        .await
    {
        Ok(r) => r,
        Err(_) => return redirect_response(&sso.error_redirect_url("unmapped_account")),
    };
    let session_id = match new_session_id() {
        Ok(id) => id,
        Err(_) => {
            let _ = state
                .store
                .sso_credentials()
                .revoke_sso_credential(&registered.tenant_id, &registered.credential_id)
                .await;
            return redirect_response(&sso.error_redirect_url("sso_unavailable"));
        }
    };
    let now = now_ms();
    let session = WebSession {
        connection_id: WebSession::reference(&session_id),
        id: session_id.clone(),
        bearer,
        tenant_id: registered.tenant_id.clone(),
        actor_id: registered.actor_id.clone(),
        client_id: registered.client_id.clone(),
        created_at_ms: now,
        expires_at_ms: now + SESSION_TTL_SECS * 1000,
        last_seen_ms: now,
        revoked: false,
    };
    if state.web_sessions.insert(session).await.is_err() {
        let _ = state
            .store
            .sso_credentials()
            .revoke_sso_credential(&registered.tenant_id, &registered.credential_id)
            .await;
        return redirect_response(&sso.error_redirect_url("sso_unavailable"));
    }
    let mut res = redirect_response(&sso.callback_redirect_url(&return_to));
    set_session_cookie(
        &mut res,
        &session_id,
        SESSION_TTL_SECS,
        secure_cookie(&state),
    );
    res
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeBody {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    all_mine: bool,
}

async fn session_revoke(
    State(state): State<Arc<StateData>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let origin = match require_web_entry(&state, &headers) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if let Err(r) = require_guard(&headers) {
        return with_cors(r, &origin);
    }
    let Some(current_id) = cookie_session_id(&headers) else {
        return with_cors(denied(), &origin);
    };
    let Some(current) = state.web_sessions.get_live(&current_id).await else {
        return with_cors(denied(), &origin);
    };
    let parsed: RevokeBody = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(
                response(
                    StatusCode::BAD_REQUEST,
                    json!({"code":"InvalidInput","message":"invalid revoke body"}),
                ),
                &origin,
            );
        }
    };
    let mut revoked = Vec::new();
    if parsed.all_mine {
        let n = match state
            .web_sessions
            .revoke_bearer_sessions(&current.bearer)
            .await
        {
            Ok(n) => n,
            Err(_) => return with_cors(super::unavailable(), &origin),
        };
        revoked.push(json!({"scope":"all_mine","count": n}));
        if let Some(cred_id) = super::sso::extract_sso_credential_id(&current.bearer) {
            let _ = state
                .store
                .sso_credentials()
                .revoke_sso_credential(&current.tenant_id, cred_id)
                .await;
        }
    } else {
        let target = parsed
            .session_id
            .as_deref()
            .unwrap_or(current_id.as_str())
            .to_string();
        if let Some(target_session) = state.web_sessions.get_live(&target).await {
            if target_session.bearer != current.bearer {
                return with_cors(denied(), &origin);
            }
            let ended = match state.web_sessions.revoke(&target).await {
                Ok(ended) => ended,
                Err(_) => return with_cors(super::unavailable(), &origin),
            };
            if ended {
                revoked.push(json!({"session_id": target}));
                if let Some(cred_id) = super::sso::extract_sso_credential_id(&target_session.bearer)
                {
                    let _ = state
                        .store
                        .sso_credentials()
                        .revoke_sso_credential(&target_session.tenant_id, cred_id)
                        .await;
                }
            }
        }
    }
    let clear_self = parsed.all_mine
        || parsed.session_id.as_deref() == Some(current_id.as_str())
        || parsed.session_id.is_none();
    let mut res = response(StatusCode::OK, json!({"ok": true, "revoked": revoked}));
    if clear_self {
        clear_session_cookie(&mut res, secure_cookie(&state));
    }
    with_cors(res, &origin)
}

async fn session_inspect(State(state): State<Arc<StateData>>, headers: HeaderMap) -> Response {
    let origin = match require_web_entry(&state, &headers) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(id) = cookie_session_id(&headers) else {
        return with_cors(
            response(
                StatusCode::UNAUTHORIZED,
                json!({"code":"Unauthenticated","message":"no web session"}),
            ),
            &origin,
        );
    };
    let Some(session) = state.web_sessions.get_live(&id).await else {
        return with_cors(
            response(
                StatusCode::UNAUTHORIZED,
                json!({"code":"SessionExpired","message":"web session expired or revoked"}),
            ),
            &origin,
        );
    };
    let projects = match authorized_project_keys(&state, &session.bearer).await {
        Ok(keys) => keys,
        Err(_) => Vec::<String>::new(),
    };
    with_cors(
        response(
            StatusCode::OK,
            json!({
                "ok": true,
                "session_id": session.id,
                "created_at_ms": session.created_at_ms,
                "expires_at_ms": session.expires_at_ms,
                "last_seen_ms": session.last_seen_ms,
                "projects": projects,
            }),
        ),
        &origin,
    )
}

async fn list_projects(State(state): State<Arc<StateData>>, headers: HeaderMap) -> Response {
    let origin = match require_web_entry(&state, &headers) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(id) = cookie_session_id(&headers) else {
        return with_cors(denied(), &origin);
    };
    let Some(session) = state.web_sessions.get_live(&id).await else {
        return with_cors(
            response(
                StatusCode::UNAUTHORIZED,
                json!({"code":"SessionExpired","message":"web session expired or revoked"}),
            ),
            &origin,
        );
    };
    if !session.tenant_id.is_empty() {
        state
            .projects
            .sync_tenant(&state.store, &session.tenant_id)
            .await;
    }
    let projects = match authorized_project_bindings(&state, &session.bearer, None).await {
        Ok(list) => list
            .into_iter()
            .map(|(p, identity)| {
                let mut entry = json!({
                    "key": p.key,
                    "tenant_id": p.tenant_id,
                    "project_id": p.project_id,
                    "can_manage_project": identity.can_manage_project,
                });
                if let Some(title) = state.projects.title_for(&p.key) {
                    if let Some(obj) = entry.as_object_mut() {
                        obj.insert("title".into(), Value::String(title));
                    }
                }
                entry
            })
            .collect::<Vec<Value>>(),
        Err(PgError::Forbidden) => Vec::new(),
        Err(error) => return with_cors(error_response(error), &origin),
    };
    let can_create_project = if session.tenant_id.is_empty() {
        false
    } else {
        state
            .store
            .project_registry()
            .can_create_project(&session.tenant_id, &session.bearer)
            .await
            .unwrap_or(false)
    };
    with_cors(
        response(
            StatusCode::OK,
            json!({
                "ok": true,
                "projects": projects,
                "view": "my_projects",
                "can_create_project": can_create_project,
            }),
        ),
        &origin,
    )
}

async fn web_create_project(
    State(state): State<Arc<StateData>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    if session.tenant_id.is_empty() {
        return with_cors(denied(), &origin);
    }
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if super::reject_forged_authority_fields(&raw).is_err() {
        return with_cors(denied(), &origin);
    }
    let req: awr_team_pg::CreateProjectRequest = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if req.validate().is_err() {
        return with_cors(error_response(PgError::invalid_command_fields()), &origin);
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(
            response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"})),
            &origin,
        );
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        state
            .store
            .project_registry()
            .create_project_with_source_dir(
                &session.tenant_id,
                &session.bearer,
                &req,
                state.managed_sources_dir.as_deref(),
            ),
    )
    .await;
    let out = match result {
        Ok(Ok(receipt)) => {
            state.projects.insert_registered(&receipt.project);
            response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "project": receipt.project,
                    "workstream_id": receipt.workstream_id,
                    "workstream_key": receipt.workstream_key,
                    "workstream_title": receipt.workstream_title,
                    "snapshot_id": receipt.snapshot_id,
                    "coordinator_epoch": receipt.coordinator_epoch,
                }),
            )
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => super::unavailable(),
    };
    with_cors(out, &origin)
}

async fn web_delete_project(
    State(state): State<Arc<StateData>>,
    Path(project_key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    if session.tenant_id.is_empty() {
        return with_cors(denied(), &origin);
    }
    let Some(project) = state.projects.resolve(&state.store, &project_key).await else {
        return with_cors(denied(), &origin);
    };
    if project.tenant_id != session.tenant_id {
        return with_cors(denied(), &origin);
    }
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if super::reject_forged_authority_fields(&raw).is_err() {
        return with_cors(denied(), &origin);
    }
    let req: awr_team_pg::DeleteProjectRequest = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if req.validate().is_err() {
        return with_cors(error_response(PgError::invalid_command_fields()), &origin);
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(
            response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"})),
            &origin,
        );
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::audited(
            &state,
            &project,
            &session.bearer,
            "project.delete",
            None,
            async {
                let receipt = state
                    .store
                    .project_registry()
                    .delete_project_with_source_dir(
                        &project.tenant_id,
                        &project.project_id,
                        &project.key,
                        &session.bearer,
                        &req,
                        state.managed_sources_dir.as_deref(),
                    )
                    .await?;
                state
                    .projects
                    .remove_project(&project.tenant_id, &project.project_id);
                Ok(json!({
                    "ok": true,
                    "deleted": receipt,
                }))
            },
        ),
    )
    .await;
    let out = match result {
        Ok(Ok(value)) => response(StatusCode::OK, value),
        Ok(Err(error)) => error_response(error),
        Err(_) => super::unavailable(),
    };
    with_cors(out, &origin)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WebImportPreviewRequest {
    protocol_version: u32,
    #[serde(default)]
    folder_hint: Option<String>,
    files: Vec<awr_team_pg::PersonalImportFile>,
}

async fn web_import_preview(
    State(state): State<Arc<StateData>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    if session.tenant_id.is_empty() {
        return with_cors(denied(), &origin);
    }
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if super::reject_forged_authority_fields(&raw).is_err() {
        return with_cors(denied(), &origin);
    }
    let req: WebImportPreviewRequest = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if req.protocol_version != 1 {
        return with_cors(error_response(PgError::invalid_command_fields()), &origin);
    }
    let out =
        match awr_team_pg::parse_personal_import_bundle(&req.files, req.folder_hint.as_deref()) {
            Ok(preview) => response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "preview": preview,
                }),
            ),
            Err(err) => response(
                StatusCode::BAD_REQUEST,
                json!({
                    "code": "ImportParseFailed",
                    "message": err.to_string(),
                }),
            ),
        };
    with_cors(out, &origin)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WebImportApplyRequest {
    protocol_version: u32,
    key: String,
    title: String,
    #[serde(default)]
    workstream_title: Option<String>,
    request_id: String,
    #[serde(default)]
    source_project_key: Option<String>,
    #[serde(default)]
    provenance_sha256: Option<String>,
    #[serde(default)]
    workstreams: Vec<awr_team_pg::BootstrapWorkstreamSpec>,
    #[serde(default)]
    goals: Vec<awr_team_pg::BootstrapGoalSpec>,
    works: Vec<awr_team_pg::BootstrapWorkSpec>,
}

async fn web_import_apply(
    State(state): State<Arc<StateData>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    if session.tenant_id.is_empty() {
        return with_cors(denied(), &origin);
    }
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if super::reject_forged_authority_fields(&raw).is_err() {
        return with_cors(denied(), &origin);
    }
    let req: WebImportApplyRequest = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if req.protocol_version != 1 {
        return with_cors(error_response(PgError::invalid_command_fields()), &origin);
    }
    let create_req = awr_team_pg::CreateProjectRequest {
        protocol_version: 1,
        key: req.key.clone(),
        title: req.title.clone(),
        workstream_key: Some("main".into()),
        workstream_title: req.workstream_title.clone(),
        time_zone: None,
    };
    if create_req.validate().is_err() {
        return with_cors(error_response(PgError::invalid_command_fields()), &origin);
    }
    let bootstrap_req = awr_team_pg::BootstrapProjectRequest {
        protocol_version: 1,
        request_id: req.request_id.clone(),
        workstream_key: Some("main".into()),
        source_project_key: req.source_project_key.clone(),
        provenance_sha256: req.provenance_sha256.clone(),
        workstreams: req.workstreams,
        goals: req.goals,
        works: req.works,
    };
    if let Err(err) = bootstrap_req.validate_strategy_a_dry_run() {
        return with_cors(error_response(err), &origin);
    }

    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(
            response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"})),
            &origin,
        );
    };

    let created = match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        state
            .store
            .project_registry()
            .create_project_with_source_dir(
                &session.tenant_id,
                &session.bearer,
                &create_req,
                state.managed_sources_dir.as_deref(),
            ),
    )
    .await
    {
        Ok(Ok(receipt)) => {
            state.projects.insert_registered(&receipt.project);
            receipt
        }
        Ok(Err(error)) => return with_cors(error_response(error), &origin),
        Err(_) => return with_cors(super::unavailable(), &origin),
    };

    let boot_result = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        state.store.source().bootstrap_initial_ledger(
            &session.tenant_id,
            &created.project.project_id,
            &session.bearer,
            &bootstrap_req,
            state.managed_sources_dir.as_deref(),
        ),
    )
    .await;

    let out = match boot_result {
        Ok(Ok(boot_receipt)) => {
            if let Some(binding) = state
                .projects
                .resolve(&state.store, &created.project.key)
                .await
            {
                state.live_events.publish_with_revision(
                    &binding,
                    "source.activated",
                    None,
                    Some(&boot_receipt.project_revision),
                    Some(&boot_receipt.snapshot_id),
                );
            }
            response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "project": created.project,
                    "workstream_id": created.workstream_id,
                    "workstream_key": created.workstream_key,
                    "workstream_title": created.workstream_title,
                    "bootstrap": boot_receipt,
                }),
            )
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => super::unavailable(),
    };
    with_cors(out, &origin)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WebImportSyncRequest {
    protocol_version: u32,
    request_id: String,
    #[serde(default)]
    workstream_key: Option<String>,
    #[serde(default)]
    source_project_key: Option<String>,
    #[serde(default)]
    provenance_sha256: Option<String>,
    #[serde(default)]
    workstreams: Vec<awr_team_pg::BootstrapWorkstreamSpec>,
    #[serde(default)]
    goals: Vec<awr_team_pg::BootstrapGoalSpec>,
    works: Vec<awr_team_pg::BootstrapWorkSpec>,
}

async fn web_import_sync(
    State(state): State<Arc<StateData>>,
    Path(project_key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    if session.tenant_id.is_empty() {
        return with_cors(denied(), &origin);
    }
    let Some(project) = state.projects.resolve(&state.store, &project_key).await else {
        return with_cors(denied(), &origin);
    };
    if project.tenant_id != session.tenant_id {
        return with_cors(denied(), &origin);
    }
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if super::reject_forged_authority_fields(&raw).is_err() {
        return with_cors(denied(), &origin);
    }
    let req: WebImportSyncRequest = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if req.protocol_version != 1 {
        return with_cors(error_response(PgError::invalid_command_fields()), &origin);
    }
    let sync_req = awr_team_pg::SyncPersonalRequest {
        protocol_version: 1,
        request_id: req.request_id,
        workstream_key: req.workstream_key,
        source_project_key: req.source_project_key,
        provenance_sha256: req.provenance_sha256,
        workstreams: req.workstreams,
        goals: req.goals,
        works: req.works,
    };
    if sync_req.validate().is_err() {
        return with_cors(error_response(PgError::invalid_command_fields()), &origin);
    }

    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(
            response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"})),
            &origin,
        );
    };

    let sync_result = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        super::audited(
            &state,
            &project,
            &session.bearer,
            "project.sync_personal",
            None,
            async {
                let receipt = state
                    .store
                    .source()
                    .sync_personal_ledger(
                        &project.tenant_id,
                        &project.project_id,
                        &session.bearer,
                        &sync_req,
                        state.managed_sources_dir.as_deref(),
                    )
                    .await?;
                state.live_events.publish_with_revision(
                    &project,
                    "source.activated",
                    None,
                    Some(&receipt.project_revision),
                    Some(&receipt.snapshot_id),
                );
                Ok(json!({
                    "ok": true,
                    "project": {
                        "key": project.key,
                        "project_id": project.project_id,
                    },
                    "sync": receipt,
                }))
            },
        ),
    )
    .await;

    let out = match sync_result {
        Ok(Ok(value)) => response(StatusCode::OK, value),
        Ok(Err(error)) => error_response(error),
        Err(_) => super::unavailable(),
    };
    with_cors(out, &origin)
}

async fn preflight(State(state): State<Arc<StateData>>, headers: HeaderMap) -> Response {
    let origin = match require_web_entry(&state, &headers) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    res.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type, x-awr-web"),
    );
    res.headers_mut().insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    with_cors(res, &origin)
}

/// Projects the bearer is currently authorized for (capabilities probe).
/// `only_key` selects one binding; otherwise all configured projects are checked.
/// Unauthorized bindings are omitted — never enumerated to the client.
async fn authorized_project_bindings(
    state: &StateData,
    bearer: &str,
    only_key: Option<&str>,
) -> Result<Vec<(ProjectBinding, ProjectEntryIdentity)>, PgError> {
    let candidates: Vec<ProjectBinding> = if let Some(key) = only_key {
        match state.projects.resolve(&state.store, key).await {
            Some(p) => vec![p],
            None => return Ok(Vec::new()),
        }
    } else {
        for tenant in state.projects.known_tenants() {
            state.projects.sync_tenant(&state.store, tenant).await;
        }
        state.projects.values()
    };
    let mut out = Vec::new();
    let mut last_unready: Option<PgError> = None;
    for project in candidates {
        match state
            .store
            .authorize_project_entry_identity(&project.tenant_id, &project.project_id, bearer)
            .await
        {
            Ok(identity) => out.push((project, identity)),
            Err(PgError::Forbidden) => continue,
            Err(err @ (PgError::Unsupported(_) | PgError::InactiveCandidate))
                if only_key.is_none() =>
            {
                last_unready = Some(err);
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    if out.is_empty() {
        if let Some(err) = last_unready {
            return Err(err);
        }
    }
    Ok(out)
}

async fn authorized_project_keys(state: &StateData, bearer: &str) -> Result<Vec<String>, PgError> {
    Ok(authorized_project_bindings(state, bearer, None)
        .await?
        .into_iter()
        .map(|(p, _)| p.key)
        .collect())
}

async fn require_session(
    state: &StateData,
    headers: &HeaderMap,
) -> Result<(String, WebSession), Response> {
    let origin = require_web_entry(state, headers)?;
    require_guard(headers).map_err(|r| with_cors(r, &origin))?;
    let Some(session_id) = cookie_session_id(headers) else {
        return Err(with_cors(
            response(
                StatusCode::UNAUTHORIZED,
                json!({"code":"Unauthenticated","message":"no web session"}),
            ),
            &origin,
        ));
    };
    let Some(session) = state.web_sessions.get_live(&session_id).await else {
        return Err(with_cors(
            response(
                StatusCode::UNAUTHORIZED,
                json!({"code":"SessionExpired","message":"web session expired or revoked"}),
            ),
            &origin,
        ));
    };
    Ok((origin, session))
}

async fn portfolio_overview(
    State(state): State<Arc<StateData>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    if session.tenant_id.is_empty() {
        return with_cors(denied(), &origin);
    }
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return with_cors(
                response(StatusCode::BAD_REQUEST, json!({"code":"InvalidInput"})),
                &origin,
            );
        }
    };
    if super::reject_forged_authority_fields(&request).is_err() {
        return with_cors(denied(), &origin);
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(
            response(StatusCode::SERVICE_UNAVAILABLE, json!({"code":"Busy"})),
            &origin,
        );
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::portfolio::overview(&state, &session.tenant_id, &session.bearer, request),
    )
    .await;
    let response = match result {
        Ok(Ok(data)) => response(StatusCode::OK, data),
        Ok(Err(error)) => error_response(error),
        Err(_) => super::unavailable(),
    };
    with_cors(response, &origin)
}

async fn web_query(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let result = dispatch_authorized(state, key, &session.bearer, body, false).await;
    with_cors(result, &origin)
}

async fn web_events(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return with_cors(denied(), &origin);
    };
    let project = &project;
    if session.tenant_id.is_empty() || session.tenant_id != project.tenant_id {
        return with_cors(denied(), &origin);
    }
    match state
        .store
        .authorize_project_entry_identity(&project.tenant_id, &project.project_id, &session.bearer)
        .await
    {
        Ok(_) => {}
        Err(PgError::Forbidden) => return with_cors(denied(), &origin),
        Err(error) => return with_cors(error_response(error), &origin),
    }

    let stream = super::live_events::build_project_sse_stream(
        state.web_sessions.clone(),
        state.live_events.clone(),
        session.id,
        project.tenant_id.clone(),
        project.key.clone(),
        super::live_events::DEFAULT_SSE_KEEPALIVE,
    );
    let mut resp = Response::new(axum::body::Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    with_cors(resp, &origin)
}

async fn connections_list(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    connections_dispatch(state, key, headers, body, false).await
}

async fn connections_revoke(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    connections_dispatch(state, key, headers, body, true).await
}

async fn connections_dispatch(
    state: Arc<StateData>,
    key: String,
    headers: HeaderMap,
    body: Bytes,
    revoke: bool,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return with_cors(denied(), &origin);
    };
    let project = &project;
    let request = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return with_cors(
                response(StatusCode::BAD_REQUEST, json!({"code":"InvalidInput"})),
                &origin,
            );
        }
    };
    let action = if revoke {
        "connections.revoke"
    } else {
        "connections.list"
    };
    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(super::unavailable(), &origin);
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::audited(
            &state,
            project,
            &session.bearer,
            action,
            None,
            super::connections::operate(
                &state,
                project,
                &session.bearer,
                request,
                revoke,
                Some(&session.connection_id),
            ),
        ),
    )
    .await
    .unwrap_or_else(|_| {
        Err(PgError::Unsupported(
            "connection result is unconfirmed".into(),
        ))
    });
    let res = match result {
        Ok(data) => response(StatusCode::OK, json!({"ok":true,"data":data})),
        Err(error) => error_response(error),
    };
    with_cors(res, &origin)
}

async fn directory_read(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return with_cors(denied(), &origin);
    };
    let project = &project;
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return with_cors(
                response(StatusCode::BAD_REQUEST, json!({"code":"InvalidInput"})),
                &origin,
            );
        }
    };
    if super::reject_forged_authority_fields(&request).is_err() {
        return with_cors(denied(), &origin);
    }
    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(super::unavailable(), &origin);
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::audited(
            &state,
            project,
            &session.bearer,
            "directory.read",
            None,
            super::directory::operate(
                &state,
                project,
                &session.bearer,
                request,
                super::directory::Operation::Read,
            ),
        ),
    )
    .await;
    let response = match result {
        Ok(Ok(data)) => response(StatusCode::OK, json!({"ok":true,"data":data})),
        Ok(Err(error)) => error_response(error),
        Err(_) => super::unavailable(),
    };
    with_cors(response, &origin)
}

// Old clients may still send a fully authorized cookie and a substituted target.
// An observation session cannot dispatch work or decide an approval. Keep explicit
// refusal endpoints for these clients and leave authenticated Agent commands intact.
async fn web_business_write_denied(
    State(state): State<Arc<StateData>>,
    headers: HeaderMap,
) -> Response {
    match require_session(&state, &headers).await {
        Ok((origin, _)) => with_cors(denied(), &origin),
        Err(response) => response,
    }
}

async fn web_update_record(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(project) = state.projects.resolve(&state.store, &key).await else {
        return with_cors(denied(), &origin);
    };
    let project = &project;
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    if super::reject_forged_authority_fields(&raw).is_err() {
        return with_cors(denied(), &origin);
    }
    let req: awr_team_pg::UpdateRecordRequest = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(_) => {
            return with_cors(error_response(PgError::invalid_command_fields()), &origin);
        }
    };
    let Ok(_permit) = state.permits.try_acquire() else {
        return with_cors(super::unavailable(), &origin);
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::audited(
            &state,
            project,
            &session.bearer,
            "update.record",
            Some(&req.request_id),
            state.commands.record_update(
                &project.tenant_id,
                &project.project_id,
                &session.bearer,
                &req,
            ),
        ),
    )
    .await;
    let out = match result {
        Ok(Ok(value)) => {
            let (project_revision, source_snapshot_id) =
                super::live_events::extract_revision_metadata(&value);
            state.live_events.publish_with_revision(
                project,
                "update.record",
                None,
                project_revision.as_deref(),
                source_snapshot_id.as_deref(),
            );
            response(StatusCode::OK, value)
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => super::unavailable(),
    };
    with_cors(out, &origin)
}

async fn web_access_inspect(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    web_access(state, key, headers, body, AccessOp::Inspect).await
}
async fn web_access_preview(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    web_access(state, key, headers, body, AccessOp::Preview).await
}
async fn web_access_apply(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    web_access(state, key, headers, body, AccessOp::Apply).await
}
async fn web_access_outcome(
    State(state): State<Arc<StateData>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    web_access(state, key, headers, body, AccessOp::Outcome).await
}

async fn web_access(
    state: Arc<StateData>,
    key: String,
    headers: HeaderMap,
    body: Bytes,
    op: AccessOp,
) -> Response {
    let (origin, session) = match require_session(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let result = access_dispatch_authorized(state, key, &session.bearer, body, op).await;
    with_cors(result, &origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_store_expires_and_revokes() {
        let store = WebSessionStore::default();
        let now = now_ms();
        store
            .insert(WebSession {
                connection_id: WebSession::reference("ws_a"),
                id: "ws_a".into(),
                bearer: "tok".into(),
                tenant_id: "reader-tenant".into(),
                actor_id: "alice".into(),
                client_id: "web".into(),
                created_at_ms: now,
                expires_at_ms: now + 60_000,
                last_seen_ms: now,
                revoked: false,
            })
            .await
            .unwrap();
        assert!(store.get_live("ws_a").await.is_some());
        assert!(store.revoke("ws_a").await.unwrap());
        assert!(store.get_live("ws_a").await.is_none());
    }

    #[test]
    fn web_session_cipher_encrypts_with_aad_binding_and_never_exposes_plaintext() {
        assert!(WebSessionCipher::from_key("too-short").is_err());
        assert!(WebSessionCipher::from_key(&format!(" {}\n", "k".repeat(40))).is_err());
        let key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let cipher = WebSessionCipher::from_key(key).unwrap();
        assert_eq!(format!("{cipher:?}"), "WebSessionCipher([REDACTED])");

        let bearer =
            "awr1.reader-a.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let ct1 = cipher
            .encrypt_bearer("ws_1", "browser_1", "tenant-a", "alice", "cli-a", bearer)
            .unwrap();
        let ct2 = cipher
            .encrypt_bearer("ws_1", "browser_1", "tenant-a", "alice", "cli-a", bearer)
            .unwrap();
        assert!(ct1.starts_with("v1:"));
        assert_ne!(ct1, ct2, "fresh random nonce per encryption");
        assert!(!ct1.contains("awr1."));
        assert!(!ct1.contains(bearer));
        assert!(awr_team_pg::is_valid_ciphertext(&ct1));

        let fp = cipher.bearer_fingerprint(bearer);
        assert!(awr_team_pg::is_valid_fingerprint(&fp));
        assert!(!fp.contains("awr1."));
        assert!(!fp.contains(bearer));
        assert_eq!(fp, cipher.bearer_fingerprint(bearer));

        let opened = cipher
            .decrypt_bearer("ws_1", "browser_1", "tenant-a", "alice", "cli-a", &ct1)
            .unwrap();
        assert_eq!(opened.as_str(), bearer);

        // Transplanting ciphertext to another session, tenant, actor, or wrong key fails closed.
        assert!(
            cipher
                .decrypt_bearer("ws_2", "browser_1", "tenant-a", "alice", "cli-a", &ct1)
                .is_err()
        );
        assert!(
            cipher
                .decrypt_bearer("ws_1", "browser_1", "tenant-b", "alice", "cli-a", &ct1)
                .is_err()
        );
        assert!(
            cipher
                .decrypt_bearer("ws_1", "browser_1", "tenant-a", "bob", "cli-a", &ct1)
                .is_err()
        );
        let other_cipher = WebSessionCipher::from_key(
            "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
        )
        .unwrap();
        assert!(
            other_cipher
                .decrypt_bearer("ws_1", "browser_1", "tenant-a", "alice", "cli-a", &ct1)
                .is_err()
        );
    }

    #[test]
    fn cookie_parser_accepts_only_safe_ids() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("awr_web_session=ws_abc123; other=1"),
        );
        assert_eq!(cookie_session_id(&headers).as_deref(), Some("ws_abc123"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("awr_web_session=../evil"),
        );
        assert!(cookie_session_id(&headers).is_none());
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("awr_web_session=bad value"),
        );
        assert!(cookie_session_id(&headers).is_none());
    }

    // A state that never reaches Postgres: the store points at a closed port, so a request that
    // is refused (or rejected as malformed) before the read never needs it.
    async fn portfolio_state(session_tenant: &str) -> Arc<StateData> {
        let store = awr_team_pg::WorkstreamReadStore::new("host=127.0.0.1 port=1 dbname=unused");
        let web_sessions = Arc::new(WebSessionStore::default());
        let now = now_ms();
        web_sessions
            .insert(WebSession {
                connection_id: WebSession::reference("ws_portfolio"),
                id: "ws_portfolio".into(),
                bearer: "synthetic-test-bearer".into(),
                tenant_id: session_tenant.into(),
                actor_id: "alice".into(),
                client_id: "web".into(),
                created_at_ms: now,
                expires_at_ms: now + 60_000,
                last_seen_ms: now,
                revoked: false,
            })
            .await
            .unwrap();
        Arc::new(StateData {
            commands: store.commands(),
            store,
            projects: crate::service::project_registry::ProjectRegistry::from_bindings(vec![]),
            hosts: vec!["awr.test".into()],
            web_origins: vec!["https://observer.test".into()],
            web_sessions,
            oauth: None,
            web_sso: None,
            event_outbox: crate::service::event_outbox::EventOutbox::disabled(),
            live_events: crate::service::live_events::LiveEventBus::new(),
            managed_sources_dir: None,
            permits: Arc::new(tokio::sync::Semaphore::new(1)),
        })
    }

    async fn portfolio_call(state: Arc<StateData>, body: &'static [u8]) -> (StatusCode, Value) {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("awr.test"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://observer.test"),
        );
        headers.insert(WEB_GUARD_HEADER, HeaderValue::from_static("1"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("awr_web_session=ws_portfolio"),
        );
        let response = portfolio_overview(State(state), headers, Bytes::from_static(body)).await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn a_session_without_a_bound_tenant_is_refused_before_the_request_is_read() {
        // Encrypted sessions written before the tenant was stored decode with an empty tenant
        // (`#[serde(default)]`). They must not read a portfolio, and the refusal must not
        // depend on what the request body says.
        let refused = (
            StatusCode::FORBIDDEN,
            json!({"code":"Forbidden","message":"access denied"}),
        );
        assert_eq!(
            portfolio_call(portfolio_state("").await, b"{}").await,
            refused,
            "a legacy session with a valid request"
        );
        assert_eq!(
            portfolio_call(portfolio_state("").await, b"not json").await,
            refused,
            "the refusal comes before the body is parsed"
        );
        // Control: the same session carrying a tenant passes the origin, guard, cookie and tenant
        // checks and only then fails on the malformed body, so the refusal above is the tenant's.
        let (status, body) =
            portfolio_call(portfolio_state("reader-tenant").await, b"not json").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "InvalidInput");
    }

    #[tokio::test]
    async fn web_events_rejects_unauthenticated_and_unknown_or_cross_tenant_project() {
        let state = portfolio_state("tenant-a").await;

        // Missing cookie session -> 401 Unauthenticated.
        let mut unauth_headers = HeaderMap::new();
        unauth_headers.insert(header::HOST, HeaderValue::from_static("awr.test"));
        unauth_headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://observer.test"),
        );
        unauth_headers.insert(WEB_GUARD_HEADER, HeaderValue::from_static("1"));
        let unauth = web_events(State(state.clone()), Path("demo".into()), unauth_headers).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authenticated session for unknown project key -> 403 Forbidden.
        let mut auth_headers = HeaderMap::new();
        auth_headers.insert(header::HOST, HeaderValue::from_static("awr.test"));
        auth_headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://observer.test"),
        );
        auth_headers.insert(WEB_GUARD_HEADER, HeaderValue::from_static("1"));
        auth_headers.insert(
            header::COOKIE,
            HeaderValue::from_static("awr_web_session=ws_portfolio"),
        );
        let unknown = web_events(
            State(state.clone()),
            Path("unknown-proj".into()),
            auth_headers.clone(),
        )
        .await;
        assert_eq!(unknown.status(), StatusCode::FORBIDDEN);

        // Legacy session with empty tenant_id -> 403 Forbidden before touching PG.
        let empty_tenant = portfolio_state("").await;
        let denied_empty = web_events(State(empty_tenant), Path("demo".into()), auth_headers).await;
        assert_eq!(denied_empty.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn web_create_project_rejects_empty_tenant_and_invalid_payloads_before_pg() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("awr.test"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://observer.test"),
        );
        headers.insert(WEB_GUARD_HEADER, HeaderValue::from_static("1"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("awr_web_session=ws_portfolio"),
        );

        let empty_tenant = portfolio_state("").await;
        let denied = web_create_project(
            State(empty_tenant),
            headers.clone(),
            Bytes::from_static(br#"{"protocol_version":1,"key":"payments","title":"Payments"}"#),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        let state = portfolio_state("tenant-a").await;
        let bad_key = web_create_project(
            State(state.clone()),
            headers.clone(),
            Bytes::from_static(br#"{"protocol_version":1,"key":"../bad","title":"Bad"}"#),
        )
        .await;
        assert_eq!(bad_key.status(), StatusCode::BAD_REQUEST);

        let forged = web_create_project(
            State(state),
            headers,
            Bytes::from_static(
                br#"{"protocol_version":1,"key":"ok","title":"Ok","actor_id":"admin"}"#,
            ),
        )
        .await;
        assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn web_import_preview_parses_personal_bundle_and_blocks_forged_or_invalid() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("awr.test"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://observer.test"),
        );
        headers.insert(WEB_GUARD_HEADER, HeaderValue::from_static("1"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("awr_web_session=ws_portfolio"),
        );

        let state = portfolio_state("tenant-a").await;
        let payload = json!({
            "protocol_version": 1,
            "folder_hint": "billing-local",
            "files": [
                {
                    "path": "GOALS.md",
                    "text": "# G-1: Launch Billing\n"
                },
                {
                    "path": "work-ledger.yaml",
                    "text": "work_items:\n  - id: W-1\n    title: Done task\n    status: completed\n    goal: G-1\n  - id: W-2\n    title: Active task\n    status: in_progress\n    goal: G-1\n    depends_on: [W-1]\n"
                }
            ]
        });
        let resp = web_import_preview(
            State(state.clone()),
            headers.clone(),
            Bytes::from(serde_json::to_vec(&payload).unwrap()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["preview"]["suggested_key"], "billing-local");
        assert_eq!(body["preview"]["strategy_a"]["active_works_count"], 1);
        assert_eq!(
            body["preview"]["strategy_a"]["historical_baseline_count"],
            1
        );
        assert_eq!(
            body["preview"]["strategy_a"]["resolved_historical_dependencies"],
            1
        );

        let bad_resp = web_import_preview(
            State(state.clone()),
            headers.clone(),
            Bytes::from_static(
                br#"{"protocol_version":1,"files":[{"path":".env","text":"SECRET=1"}]}"#,
            ),
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        let bad_apply = web_import_apply(
            State(state),
            headers,
            Bytes::from_static(
                br#"{"protocol_version":1,"key":"ok","title":"Ok","request_id":"req-1","works":[]}"#,
            ),
        )
        .await;
        assert_eq!(bad_apply.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn web_sso_routes_enforce_host_and_expose_only_public_provider_metadata() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("awr.test"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://observer.test"),
        );
        headers.insert(WEB_GUARD_HEADER, HeaderValue::from_static("1"));

        // Disabled SSO: providers returns empty list; start/callback return 404.
        let disabled_state = portfolio_state("tenant-a").await;
        let disabled_providers =
            auth_providers(State(disabled_state.clone()), headers.clone()).await;
        assert_eq!(disabled_providers.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(disabled_providers.into_body(), 65536)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["providers"], json!([]));

        let disabled_start = sso_start(
            State(disabled_state),
            Path("github".into()),
            "/v1/web/auth/sso/github/start".parse().unwrap(),
            headers.clone(),
        )
        .await;
        assert_eq!(disabled_start.status(), StatusCode::NOT_FOUND);

        // Configured SSO: providers lists sanitized metadata without secret or client_id.
        let tenants = std::collections::BTreeSet::from(["tenant-a"]);
        let sso = super::super::sso::SsoRuntime::from_config(
            super::super::sso::WebSsoConfig {
                callback_base_url: "https://observer.test".into(),
                providers: vec![super::super::sso::SsoProviderConfig {
                    id: "github".into(),
                    kind: super::super::sso::SsoProviderKind::Github,
                    display_name: "GitHub".into(),
                    client_id: "super-client-id".into(),
                    client_secret_env: "GH_SSO_SECRET".into(),
                    authorization_endpoint: "https://github.com/login/oauth/authorize".into(),
                    token_endpoint: "https://github.com/login/oauth/access_token".into(),
                    userinfo_endpoint: "https://api.github.com/user".into(),
                    github_emails_endpoint: None,
                    scopes: None,
                }],
                identities: vec![],
            },
            &tenants,
            |_| Some("top-secret-value".into()),
        )
        .unwrap();
        let store = awr_team_pg::WorkstreamReadStore::new("host=127.0.0.1 port=1 dbname=unused");
        let enabled_state = Arc::new(StateData {
            commands: store.commands(),
            store,
            projects: crate::service::project_registry::ProjectRegistry::from_bindings(vec![]),
            hosts: vec!["awr.test".into()],
            web_origins: vec!["https://observer.test".into()],
            web_sessions: Arc::new(WebSessionStore::default()),
            oauth: None,
            web_sso: Some(sso),
            event_outbox: crate::service::event_outbox::EventOutbox::disabled(),
            live_events: crate::service::live_events::LiveEventBus::new(),
            managed_sources_dir: None,
            permits: Arc::new(tokio::sync::Semaphore::new(1)),
        });

        let providers_res = auth_providers(State(enabled_state.clone()), headers.clone()).await;
        assert_eq!(providers_res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(providers_res.into_body(), 65536)
            .await
            .unwrap();
        let raw_text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!raw_text.contains("top-secret-value"));
        assert!(!raw_text.contains("super-client-id"));
        let parsed: Value = serde_json::from_str(&raw_text).unwrap();
        assert_eq!(parsed["providers"][0]["id"], "github");
        assert_eq!(parsed["providers"][0]["display_name"], "GitHub");

        // Start redirects to GitHub with PKCE S256 and path-based callback URI.
        let start_res = sso_start(
            State(enabled_state.clone()),
            Path("github".into()),
            "/v1/web/auth/sso/github/start?return_to=%2Fprojects"
                .parse()
                .unwrap(),
            headers.clone(),
        )
        .await;
        assert_eq!(start_res.status(), StatusCode::FOUND);
        let location = start_res
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(location.starts_with("https://github.com/login/oauth/authorize?"));
        assert!(location.contains("code_challenge_method=S256"));
        assert!(location.contains(
            "redirect_uri=https%3A%2F%2Fobserver.test%2Fapi%2Fteam%2Fauth%2Fsso%2Fcallback%2Fgithub"
        ));

        // Unknown provider redirects cleanly with error code.
        let unknown_res = sso_start(
            State(enabled_state.clone()),
            Path("unknown".into()),
            "/v1/web/auth/sso/unknown/start".parse().unwrap(),
            headers.clone(),
        )
        .await;
        assert_eq!(unknown_res.status(), StatusCode::FOUND);
        assert_eq!(
            unknown_res.headers().get(header::LOCATION).unwrap(),
            "https://observer.test/account?sso_error=unknown_provider"
        );

        // Bad host fails closed with 403.
        let mut bad_host = HeaderMap::new();
        bad_host.insert(header::HOST, HeaderValue::from_static("evil.test"));
        let denied_res = sso_start(
            State(enabled_state.clone()),
            Path("github".into()),
            "/v1/web/auth/sso/github/start".parse().unwrap(),
            bad_host,
        )
        .await;
        assert_eq!(denied_res.status(), StatusCode::FORBIDDEN);

        // Callback with provider error or invalid state redirects to /account?sso_error=...
        let err_cb = sso_callback(
            State(enabled_state.clone()),
            Path("github".into()),
            "/v1/web/auth/sso/github/callback?error=access_denied"
                .parse()
                .unwrap(),
            headers.clone(),
        )
        .await;
        assert_eq!(err_cb.status(), StatusCode::FOUND);
        assert_eq!(
            err_cb.headers().get(header::LOCATION).unwrap(),
            "https://observer.test/account?sso_error=provider_denied"
        );

        let bad_state_cb = sso_callback(
            State(enabled_state),
            Path("github".into()),
            "/v1/web/auth/sso/github/callback?code=abc&state=forged"
                .parse()
                .unwrap(),
            headers,
        )
        .await;
        assert_eq!(bad_state_cb.status(), StatusCode::FOUND);
        assert_eq!(
            bad_state_cb.headers().get(header::LOCATION).unwrap(),
            "https://observer.test/account?sso_error=invalid_state"
        );
    }
}
