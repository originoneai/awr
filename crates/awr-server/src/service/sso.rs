//! Official human SSO web sign-in (OIDC & GitHub OAuth 2.0 + PKCE S256) for Team Web (M2-3).
//!
//! Security boundaries:
//! - Provider client secrets are loaded strictly from environment variables (`client_secret_env`),
//!   never stored in `service.toml` or returned to browsers.
//! - Every login initiates a CSPRNG `state`, `nonce`, and PKCE S256 `code_verifier` with a 5-minute
//!   TTL and single-use atomic consumption (anti-CSRF and anti-replay).
//! - External identities map fail-closed to registered human actors via explicit `identities` rules;
//!   email matching requires provider-verified `email_verified == true`.
//! - Plaintext bearers never touch browser JS; sessions issue `HttpOnly` cookies backed by
//!   `WebSessionStore` (AEAD-encrypted in PostgreSQL when `AWR_WEB_SESSION_KEY` is configured).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

const MAX_PENDING_FLOWS: usize = 1024;
const PENDING_TTL: Duration = Duration::from_secs(300);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_IDP_RESPONSE_BYTES: u64 = 256 * 1024;
const DEFAULT_GITHUB_EMAILS_ENDPOINT: &str = "https://api.github.com/user/emails";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SsoProviderKind {
    Oidc,
    Github,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSsoConfig {
    /// Public Observer/Web base URL used to build callback & post-login redirect URLs.
    pub callback_base_url: String,
    #[serde(default)]
    pub providers: Vec<SsoProviderConfig>,
    #[serde(default)]
    pub identities: Vec<SsoIdentityMapping>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SsoProviderConfig {
    pub id: String,
    pub kind: SsoProviderKind,
    pub display_name: String,
    pub client_id: String,
    pub client_secret_env: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    #[serde(default)]
    pub github_emails_endpoint: Option<String>,
    #[serde(default)]
    pub scopes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SsoIdentityMapping {
    pub provider: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    pub tenant_id: String,
    pub actor_id: String,
    #[serde(default)]
    pub client_id: Option<String>,
}

#[derive(Clone)]
struct ResolvedProvider {
    id: String,
    kind: SsoProviderKind,
    display_name: String,
    client_id: String,
    client_secret: String,
    authorization_endpoint: Url,
    token_endpoint: Url,
    userinfo_endpoint: Url,
    github_emails_endpoint: Option<Url>,
    scopes: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicSsoProvider {
    pub id: String,
    pub kind: SsoProviderKind,
    pub display_name: String,
    pub start_path: String,
}

#[derive(Clone)]
struct PendingSsoAuth {
    provider_id: String,
    pkce_verifier: String,
    return_to: String,
    expires_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedExternalIdentity {
    pub subject: String,
    pub verified_email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SsoError {
    UnknownProvider,
    InvalidState,
    ExchangeFailed,
    UnmappedIdentity,
    Internal,
}

impl SsoError {
    pub fn public_code(&self) -> &'static str {
        match self {
            Self::UnknownProvider => "unknown_provider",
            Self::InvalidState => "invalid_state",
            Self::ExchangeFailed => "exchange_failed",
            Self::UnmappedIdentity => "unmapped_account",
            Self::Internal => "sso_unavailable",
        }
    }
}

#[derive(Clone)]
pub(crate) struct SsoRuntime {
    callback_base_url: String,
    providers: Arc<BTreeMap<String, ResolvedProvider>>,
    identities: Arc<Vec<SsoIdentityMapping>>,
    pending: Arc<Mutex<BTreeMap<String, PendingSsoAuth>>>,
}

impl WebSsoConfig {
    pub fn validate(&self, known_tenants: &BTreeSet<&str>) -> Result<(), String> {
        let base = parse_endpoint_url(&self.callback_base_url, "callback_base_url")?;
        if base.query().is_some() || base.fragment().is_some() {
            return Err("web_sso.callback_base_url must not contain query or fragment".into());
        }
        if self.providers.is_empty() || self.providers.len() > 16 {
            return Err("web_sso.providers must contain 1..=16 providers".into());
        }
        let mut provider_ids = BTreeSet::new();
        for p in &self.providers {
            if !is_valid_provider_id(&p.id) || !provider_ids.insert(p.id.as_str()) {
                return Err("invalid or duplicate web_sso provider id".into());
            }
            if p.display_name.trim().is_empty()
                || p.display_name.len() > 80
                || p.display_name.chars().any(char::is_control)
            {
                return Err("invalid web_sso provider display_name".into());
            }
            if p.client_id.trim().is_empty()
                || p.client_id.len() > 256
                || p.client_id.chars().any(char::is_control)
            {
                return Err("invalid web_sso provider client_id".into());
            }
            if !is_valid_env_name(&p.client_secret_env) {
                return Err("invalid web_sso client_secret_env name".into());
            }
            parse_endpoint_url(&p.authorization_endpoint, "authorization_endpoint")?;
            parse_endpoint_url(&p.token_endpoint, "token_endpoint")?;
            parse_endpoint_url(&p.userinfo_endpoint, "userinfo_endpoint")?;
            if let Some(ep) = &p.github_emails_endpoint {
                parse_endpoint_url(ep, "github_emails_endpoint")?;
            }
        }
        for id in &self.identities {
            if !provider_ids.contains(id.provider.as_str()) {
                return Err("web_sso identity references unknown provider".into());
            }
            if id
                .subject
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
                && id.email.as_deref().map(str::trim).unwrap_or("").is_empty()
            {
                return Err("web_sso identity must specify subject or email".into());
            }
            if !known_tenants.is_empty() && !known_tenants.contains(id.tenant_id.as_str()) {
                return Err("web_sso identity references unknown tenant_id".into());
            }
            if id.actor_id.trim().is_empty() || id.actor_id.len() > 128 {
                return Err("invalid web_sso identity actor_id".into());
            }
        }
        Ok(())
    }
}

impl SsoRuntime {
    pub(crate) fn from_config<F>(
        config: WebSsoConfig,
        known_tenants: &BTreeSet<&str>,
        get_env: F,
    ) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        config.validate(known_tenants)?;
        let mut providers = BTreeMap::new();
        for p in config.providers {
            let secret = get_env(&p.client_secret_env)
                .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
                .ok_or_else(|| {
                    format!(
                        "missing or invalid environment variable {} for web_sso provider {}",
                        p.client_secret_env, p.id
                    )
                })?;
            let default_scopes = match p.kind {
                SsoProviderKind::Oidc => "openid email profile",
                SsoProviderKind::Github => "read:user user:email",
            };
            let github_emails_endpoint = match p.kind {
                SsoProviderKind::Github => Some(parse_endpoint_url(
                    p.github_emails_endpoint
                        .as_deref()
                        .unwrap_or(DEFAULT_GITHUB_EMAILS_ENDPOINT),
                    "github_emails_endpoint",
                )?),
                SsoProviderKind::Oidc => None,
            };
            providers.insert(
                p.id.clone(),
                ResolvedProvider {
                    id: p.id,
                    kind: p.kind,
                    display_name: p.display_name.trim().to_string(),
                    client_id: p.client_id.trim().to_string(),
                    client_secret: secret,
                    authorization_endpoint: parse_endpoint_url(
                        &p.authorization_endpoint,
                        "authorization_endpoint",
                    )?,
                    token_endpoint: parse_endpoint_url(&p.token_endpoint, "token_endpoint")?,
                    userinfo_endpoint: parse_endpoint_url(
                        &p.userinfo_endpoint,
                        "userinfo_endpoint",
                    )?,
                    github_emails_endpoint,
                    scopes: p
                        .scopes
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(default_scopes)
                        .to_string(),
                },
            );
        }
        Ok(Self {
            callback_base_url: config.callback_base_url.trim_end_matches('/').to_string(),
            providers: Arc::new(providers),
            identities: Arc::new(config.identities),
            pending: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }

    pub(crate) fn public_providers(&self) -> Vec<PublicSsoProvider> {
        self.providers
            .values()
            .map(|p| PublicSsoProvider {
                id: p.id.clone(),
                kind: p.kind,
                display_name: p.display_name.clone(),
                start_path: format!("/api/team/auth/sso/start?provider={}", p.id),
            })
            .collect()
    }

    pub(crate) fn provider_display_name(&self, provider_id: &str) -> Option<&str> {
        self.providers
            .get(provider_id)
            .map(|p| p.display_name.as_str())
    }

    pub(crate) fn callback_redirect_url(&self, path: &str) -> String {
        let safe = sanitize_return_to(Some(path));
        format!("{}{}", self.callback_base_url, safe)
    }

    pub(crate) fn error_redirect_url(&self, code: &str) -> String {
        format!("{}/account?sso_error={code}", self.callback_base_url)
    }

    fn redirect_uri_for(&self, provider_id: &str) -> String {
        format!(
            "{}/api/team/auth/sso/callback/{provider_id}",
            self.callback_base_url
        )
    }

    /// Initiate an OAuth 2.0 / OIDC authorization code flow with PKCE S256 and CSPRNG state.
    pub(crate) fn start_flow(
        &self,
        provider_id: &str,
        return_to: Option<&str>,
    ) -> Result<(String, String), SsoError> {
        let provider = self
            .providers
            .get(provider_id)
            .ok_or(SsoError::UnknownProvider)?;
        let state = random_urlsafe(24).map_err(|_| SsoError::Internal)?;
        let pkce_verifier = random_urlsafe(32).map_err(|_| SsoError::Internal)?;
        let pkce_challenge = pkce_s256_challenge(&pkce_verifier);
        let nonce = random_urlsafe(20).map_err(|_| SsoError::Internal)?;
        let safe_return = sanitize_return_to(return_to);
        let now = Instant::now();

        {
            let mut map = self.pending.lock().map_err(|_| SsoError::Internal)?;
            map.retain(|_, flow| flow.expires_at > now);
            if map.len() >= MAX_PENDING_FLOWS {
                return Err(SsoError::Internal);
            }
            map.insert(
                state.clone(),
                PendingSsoAuth {
                    provider_id: provider.id.clone(),
                    pkce_verifier,
                    return_to: safe_return,
                    expires_at: now + PENDING_TTL,
                },
            );
        }

        let mut auth_url = provider.authorization_endpoint.clone();
        {
            let mut pairs = auth_url.query_pairs_mut();
            pairs.append_pair("response_type", "code");
            pairs.append_pair("client_id", &provider.client_id);
            pairs.append_pair("redirect_uri", &self.redirect_uri_for(&provider.id));
            pairs.append_pair("scope", &provider.scopes);
            pairs.append_pair("state", &state);
            pairs.append_pair("code_challenge", &pkce_challenge);
            pairs.append_pair("code_challenge_method", "S256");
            if provider.kind == SsoProviderKind::Oidc {
                pairs.append_pair("nonce", &nonce);
            }
        }
        Ok((auth_url.to_string(), state))
    }

    /// Consume pending state once, exchange authorization code with PKCE verifier,
    /// fetch verified provider identity, and fail-closed map to a Team actor.
    pub(crate) async fn complete_callback(
        &self,
        provider_id: &str,
        code: &str,
        state: &str,
    ) -> Result<(SsoIdentityMapping, String), SsoError> {
        if code.is_empty() || code.len() > 2048 || state.is_empty() || state.len() > 256 {
            return Err(SsoError::InvalidState);
        }
        let provider = self
            .providers
            .get(provider_id)
            .ok_or(SsoError::UnknownProvider)?
            .clone();

        // Atomic single-use consume prevents replay and CSRF attacks.
        let pending = {
            let mut map = self.pending.lock().map_err(|_| SsoError::Internal)?;
            map.remove(state)
        };
        let Some(pending) = pending else {
            return Err(SsoError::InvalidState);
        };
        if pending.provider_id != provider.id || pending.expires_at <= Instant::now() {
            return Err(SsoError::InvalidState);
        }

        let redirect_uri = self.redirect_uri_for(&provider.id);
        let code_owned = code.to_string();
        let verifier_owned = pending.pkce_verifier.clone();
        let verified = tokio::task::spawn_blocking(move || {
            exchange_and_fetch_identity(&provider, &code_owned, &verifier_owned, &redirect_uri)
        })
        .await
        .map_err(|_| SsoError::Internal)??;

        let mapped = self.resolve_mapping(provider_id, &verified)?;
        Ok((mapped, pending.return_to))
    }

    fn resolve_mapping(
        &self,
        provider_id: &str,
        verified: &VerifiedExternalIdentity,
    ) -> Result<SsoIdentityMapping, SsoError> {
        let mut matches: Vec<&SsoIdentityMapping> = Vec::new();
        for mapping in self.identities.iter() {
            if mapping.provider != provider_id {
                continue;
            }
            let subject_match = mapping
                .subject
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|s| s == verified.subject);
            let email_match = mapping
                .email
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .is_some_and(|expected| {
                    verified
                        .verified_email
                        .as_deref()
                        .is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
                });
            if subject_match || email_match {
                matches.push(mapping);
            }
        }
        if matches.len() != 1 {
            return Err(SsoError::UnmappedIdentity);
        }
        Ok(matches[0].clone())
    }
}

pub(crate) fn generate_sso_bearer() -> Result<(String, String), SsoError> {
    let mut id_bytes = [0u8; 12];
    let mut secret_bytes = [0u8; 32];
    getrandom::fill(&mut id_bytes).map_err(|_| SsoError::Internal)?;
    getrandom::fill(&mut secret_bytes).map_err(|_| SsoError::Internal)?;
    let cred_id = format!(
        "{}{}",
        awr_team_pg::SSO_CREDENTIAL_PREFIX,
        hex_lower(&id_bytes)
    );
    let bearer = format!("awr1.{cred_id}.{}", hex_lower(&secret_bytes));
    Ok((cred_id, bearer))
}

pub(crate) fn extract_sso_credential_id(bearer: &str) -> Option<&str> {
    let rest = bearer.strip_prefix("awr1.")?;
    let (cred_id, _) = rest.split_once('.')?;
    awr_team_pg::is_valid_sso_credential_id(cred_id).then_some(cred_id)
}

pub(crate) fn sanitize_return_to(raw: Option<&str>) -> String {
    let Some(candidate) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "/workbench".into();
    };
    if !candidate.starts_with('/')
        || candidate.starts_with("//")
        || candidate.contains('\\')
        || candidate.len() > 256
        || candidate.chars().any(char::is_control)
    {
        return "/workbench".into();
    }
    candidate.to_string()
}

pub(crate) fn pkce_s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_urlsafe(bytes_len: usize) -> Result<String, ()> {
    let mut buf = vec![0u8; bytes_len];
    getrandom::fill(&mut buf).map_err(|_| ())?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn parse_endpoint_url(raw: &str, label: &str) -> Result<Url, String> {
    let parsed = Url::parse(raw.trim()).map_err(|_| format!("invalid web_sso {label} URL"))?;
    let host = parsed.host_str().unwrap_or_default();
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    if parsed.scheme() == "https" || (parsed.scheme() == "http" && is_loopback) {
        Ok(parsed)
    } else {
        Err(format!(
            "web_sso {label} must use https (http allowed only on loopback)"
        ))
    }
}

fn exchange_and_fetch_identity(
    provider: &ResolvedProvider,
    code: &str,
    pkce_verifier: &str,
    redirect_uri: &str,
) -> Result<VerifiedExternalIdentity, SsoError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();

    let form_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", code)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("client_id", &provider.client_id)
        .append_pair("client_secret", &provider.client_secret)
        .append_pair("code_verifier", pkce_verifier)
        .finish();

    let token_res = agent
        .post(provider.token_endpoint.as_str())
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("User-Agent", "awr-server-sso/1")
        .send(form_body.as_bytes())
        .map_err(|_| SsoError::ExchangeFailed)?;
    if token_res.status().as_u16() != 200 {
        return Err(SsoError::ExchangeFailed);
    }
    let token_bytes = token_res
        .into_body()
        .with_config()
        .limit(MAX_IDP_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|_| SsoError::ExchangeFailed)?;
    let token_json: Value =
        serde_json::from_slice(&token_bytes).map_err(|_| SsoError::ExchangeFailed)?;
    let access_token = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        .ok_or(SsoError::ExchangeFailed)?;

    let userinfo_res = agent
        .get(provider.userinfo_endpoint.as_str())
        .header("Authorization", &format!("Bearer {access_token}"))
        .header("Accept", "application/json")
        .header("User-Agent", "awr-server-sso/1")
        .call()
        .map_err(|_| SsoError::ExchangeFailed)?;
    if userinfo_res.status().as_u16() != 200 {
        return Err(SsoError::ExchangeFailed);
    }
    let userinfo_bytes = userinfo_res
        .into_body()
        .with_config()
        .limit(MAX_IDP_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|_| SsoError::ExchangeFailed)?;
    let userinfo: Value =
        serde_json::from_slice(&userinfo_bytes).map_err(|_| SsoError::ExchangeFailed)?;

    match provider.kind {
        SsoProviderKind::Oidc => {
            let subject = userinfo
                .get("sub")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or(SsoError::ExchangeFailed)?
                .to_string();
            let email_verified = userinfo
                .get("email_verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let verified_email = if email_verified {
                userinfo
                    .get("email")
                    .and_then(Value::as_str)
                    .map(|e| e.trim().to_ascii_lowercase())
                    .filter(|e| !e.is_empty())
            } else {
                None
            };
            Ok(VerifiedExternalIdentity {
                subject,
                verified_email,
            })
        }
        SsoProviderKind::Github => {
            let subject = match userinfo.get("id") {
                Some(Value::Number(n)) => n.to_string(),
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                _ => return Err(SsoError::ExchangeFailed),
            };
            let mut verified_email = None;
            if let Some(emails_url) = &provider.github_emails_endpoint {
                if let Ok(emails_res) = agent
                    .get(emails_url.as_str())
                    .header("Authorization", &format!("Bearer {access_token}"))
                    .header("Accept", "application/json")
                    .header("User-Agent", "awr-server-sso/1")
                    .call()
                {
                    if emails_res.status().as_u16() == 200 {
                        if let Ok(bytes) = emails_res
                            .into_body()
                            .with_config()
                            .limit(MAX_IDP_RESPONSE_BYTES)
                            .read_to_vec()
                        {
                            if let Ok(Value::Array(entries)) = serde_json::from_slice(&bytes) {
                                let primary = entries.iter().find(|e| {
                                    e.get("verified") == Some(&json!(true))
                                        && e.get("primary") == Some(&json!(true))
                                });
                                let fallback = entries
                                    .iter()
                                    .find(|e| e.get("verified") == Some(&json!(true)));
                                verified_email = primary
                                    .or(fallback)
                                    .and_then(|e| e.get("email"))
                                    .and_then(Value::as_str)
                                    .map(|e| e.trim().to_ascii_lowercase())
                                    .filter(|e| !e.is_empty());
                            }
                        }
                    }
                }
            }
            Ok(VerifiedExternalIdentity {
                subject,
                verified_email,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::extract::State as AxumState;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    #[derive(Clone)]
    struct MockIdpState {
        expected_code: String,
        expected_challenge: Arc<Mutex<Option<String>>>,
        userinfo: Value,
        github_emails: Value,
    }

    async fn mock_token(
        AxumState(state): AxumState<MockIdpState>,
        body: String,
    ) -> impl IntoResponse {
        let params: BTreeMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        if params.get("code").map(String::as_str) != Some(state.expected_code.as_str()) {
            return (
                StatusCode::BAD_REQUEST,
                json!({"error":"invalid_grant"}).to_string(),
            );
        }
        if let Some(expected_challenge) = state.expected_challenge.lock().unwrap().clone() {
            let Some(verifier) = params.get("code_verifier") else {
                return (
                    StatusCode::BAD_REQUEST,
                    json!({"error":"missing_pkce"}).to_string(),
                );
            };
            if pkce_s256_challenge(verifier) != expected_challenge {
                return (
                    StatusCode::BAD_REQUEST,
                    json!({"error":"pkce_mismatch"}).to_string(),
                );
            }
        }
        (
            StatusCode::OK,
            json!({"access_token":"mock-idp-access-token","token_type":"Bearer"}).to_string(),
        )
    }

    async fn mock_userinfo(AxumState(state): AxumState<MockIdpState>) -> impl IntoResponse {
        (StatusCode::OK, state.userinfo.to_string())
    }

    async fn mock_github_emails(AxumState(state): AxumState<MockIdpState>) -> impl IntoResponse {
        (StatusCode::OK, state.github_emails.to_string())
    }

    async fn start_mock_idp(state: MockIdpState) -> String {
        let app = Router::new()
            .route("/token", post(mock_token))
            .route("/userinfo", get(mock_userinfo))
            .route("/user/emails", get(mock_github_emails))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[test]
    fn sanitizes_open_redirect_return_to_paths() {
        assert_eq!(sanitize_return_to(None), "/workbench");
        assert_eq!(
            sanitize_return_to(Some("/projects?detail=risk")),
            "/projects?detail=risk"
        );
        assert_eq!(
            sanitize_return_to(Some("https://evil.example")),
            "/workbench"
        );
        assert_eq!(
            sanitize_return_to(Some("//evil.example/steal")),
            "/workbench"
        );
        assert_eq!(sanitize_return_to(Some("/\\evil")), "/workbench");
    }

    #[tokio::test]
    async fn oidc_pkce_flow_verifies_challenge_rejects_replay_and_unverified_email() {
        let expected_challenge = Arc::new(Mutex::new(None));
        let base = start_mock_idp(MockIdpState {
            expected_code: "good-code".into(),
            expected_challenge: expected_challenge.clone(),
            userinfo: json!({
                "sub": "oidc-sub-42",
                "email": "alice@example.com",
                "email_verified": true
            }),
            github_emails: json!([]),
        })
        .await;

        let config = WebSsoConfig {
            callback_base_url: "http://127.0.0.1:7390".into(),
            providers: vec![SsoProviderConfig {
                id: "okta".into(),
                kind: SsoProviderKind::Oidc,
                display_name: "Company SSO".into(),
                client_id: "awr-web".into(),
                client_secret_env: "TEST_OIDC_SECRET".into(),
                authorization_endpoint: format!("{base}/authorize"),
                token_endpoint: format!("{base}/token"),
                userinfo_endpoint: format!("{base}/userinfo"),
                github_emails_endpoint: None,
                scopes: None,
            }],
            identities: vec![SsoIdentityMapping {
                provider: "okta".into(),
                subject: None,
                email: Some("ALICE@EXAMPLE.COM".into()),
                tenant_id: "tenant-a".into(),
                actor_id: "alice".into(),
                client_id: Some("alice-web".into()),
            }],
        };
        let tenants = BTreeSet::from(["tenant-a"]);
        let runtime =
            SsoRuntime::from_config(config, &tenants, |_| Some("secret-123".into())).unwrap();

        let (auth_url, state) = runtime.start_flow("okta", Some("/projects")).unwrap();
        let parsed = Url::parse(&auth_url).unwrap();
        let challenge = parsed
            .query_pairs()
            .find(|(k, _)| k == "code_challenge")
            .map(|(_, v)| v.to_string())
            .unwrap();
        *expected_challenge.lock().unwrap() = Some(challenge);

        // Wrong state fails closed.
        assert_eq!(
            runtime
                .complete_callback("okta", "good-code", "wrong-state")
                .await
                .unwrap_err(),
            SsoError::InvalidState
        );

        // Happy path succeeds with PKCE verification and case-insensitive verified email match.
        let (mapping, return_to) = runtime
            .complete_callback("okta", "good-code", &state)
            .await
            .unwrap();
        assert_eq!(mapping.actor_id, "alice");
        assert_eq!(mapping.client_id.as_deref(), Some("alice-web"));
        assert_eq!(return_to, "/projects");

        // Replaying the consumed state fails closed immediately.
        assert_eq!(
            runtime
                .complete_callback("okta", "good-code", &state)
                .await
                .unwrap_err(),
            SsoError::InvalidState
        );
    }

    #[tokio::test]
    async fn oidc_rejects_unverified_email_and_github_verifies_primary_email() {
        // 1) Unverified OIDC email must NEVER match an email-based identity mapping.
        let base_unverified = start_mock_idp(MockIdpState {
            expected_code: "c1".into(),
            expected_challenge: Arc::new(Mutex::new(None)),
            userinfo: json!({
                "sub": "unmapped-sub",
                "email": "alice@example.com",
                "email_verified": false
            }),
            github_emails: json!([]),
        })
        .await;
        let tenants = BTreeSet::from(["tenant-a"]);
        let rt_unverified = SsoRuntime::from_config(
            WebSsoConfig {
                callback_base_url: "http://127.0.0.1:7390".into(),
                providers: vec![SsoProviderConfig {
                    id: "idp".into(),
                    kind: SsoProviderKind::Oidc,
                    display_name: "IDP".into(),
                    client_id: "cid".into(),
                    client_secret_env: "SECRET".into(),
                    authorization_endpoint: format!("{base_unverified}/authorize"),
                    token_endpoint: format!("{base_unverified}/token"),
                    userinfo_endpoint: format!("{base_unverified}/userinfo"),
                    github_emails_endpoint: None,
                    scopes: None,
                }],
                identities: vec![SsoIdentityMapping {
                    provider: "idp".into(),
                    subject: None,
                    email: Some("alice@example.com".into()),
                    tenant_id: "tenant-a".into(),
                    actor_id: "alice".into(),
                    client_id: None,
                }],
            },
            &tenants,
            |_| Some("sec".into()),
        )
        .unwrap();
        let (_, st1) = rt_unverified.start_flow("idp", None).unwrap();
        assert_eq!(
            rt_unverified
                .complete_callback("idp", "c1", &st1)
                .await
                .unwrap_err(),
            SsoError::UnmappedIdentity
        );

        // 2) GitHub provider matches verified primary email cleanly.
        let base_gh = start_mock_idp(MockIdpState {
            expected_code: "gh-code".into(),
            expected_challenge: Arc::new(Mutex::new(None)),
            userinfo: json!({ "id": 998877, "login": "bob" }),
            github_emails: json!([
                { "email": "unverified@example.com", "verified": false, "primary": false },
                { "email": "bob@example.com", "verified": true, "primary": true }
            ]),
        })
        .await;
        let rt_gh = SsoRuntime::from_config(
            WebSsoConfig {
                callback_base_url: "http://127.0.0.1:7390".into(),
                providers: vec![SsoProviderConfig {
                    id: "github".into(),
                    kind: SsoProviderKind::Github,
                    display_name: "GitHub".into(),
                    client_id: "gh-cid".into(),
                    client_secret_env: "GH_SECRET".into(),
                    authorization_endpoint: format!("{base_gh}/authorize"),
                    token_endpoint: format!("{base_gh}/token"),
                    userinfo_endpoint: format!("{base_gh}/userinfo"),
                    github_emails_endpoint: Some(format!("{base_gh}/user/emails")),
                    scopes: None,
                }],
                identities: vec![SsoIdentityMapping {
                    provider: "github".into(),
                    subject: None,
                    email: Some("bob@example.com".into()),
                    tenant_id: "tenant-a".into(),
                    actor_id: "bob".into(),
                    client_id: None,
                }],
            },
            &tenants,
            |_| Some("gh-sec".into()),
        )
        .unwrap();
        let (_, st2) = rt_gh.start_flow("github", Some("/account")).unwrap();
        let (mapped, ret) = rt_gh
            .complete_callback("github", "gh-code", &st2)
            .await
            .unwrap();
        assert_eq!(mapped.actor_id, "bob");
        assert_eq!(ret, "/account");
    }
}
