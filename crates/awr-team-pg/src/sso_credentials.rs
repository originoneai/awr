//! Short-lived human web credentials bound to verified external SSO identities (M2-3).
//!
//! Plaintext secrets are never passed into PostgreSQL; `awr-server` generates
//! CSPRNG credentials, hashes them with `awr-team-credential-v1:` SHA-256, and
//! registers only the hash for an already-authorized human actor.

use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::error::{PgError, PgResult};
use crate::pool::PgPool;

pub const SSO_CREDENTIAL_PREFIX: &str = "sso_";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredSsoCredential {
    pub credential_id: String,
    pub tenant_id: String,
    pub actor_id: String,
    pub client_id: String,
}

pub fn hash_sso_bearer(token: &str) -> PgResult<String> {
    if token.is_empty() || token.len() > 199 || token.chars().any(char::is_control) {
        return Err(PgError::Forbidden);
    }
    Ok(format!(
        "sha256:{:x}",
        Sha256::digest(format!("awr-team-credential-v1:{token}"))
    ))
}

pub fn is_valid_sso_credential_id(id: &str) -> bool {
    id.starts_with(SSO_CREDENTIAL_PREFIX)
        && id.len() >= 12
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Clone)]
pub struct SsoCredentialStore {
    pool: Arc<PgPool>,
}

impl SsoCredentialStore {
    pub(crate) fn from_pool(pool: Arc<PgPool>) -> Self {
        Self { pool }
    }

    /// Register a short-lived hashed credential for an existing active human
    /// member whose identity was verified by an OIDC / GitHub SSO provider.
    ///
    /// Fails closed (`PgError::Forbidden`) when:
    /// - the tenant or actor is missing or inactive,
    /// - the actor is not `kind = 'human'` (agents/systems cannot sign in via human SSO),
    /// - no unambiguous active `workstream_grants.client_id` exists for this actor.
    pub async fn register_human_web_credential(
        &self,
        tenant_id: &str,
        actor_id: &str,
        explicit_client_id: Option<&str>,
        credential_id: &str,
        secret_hash: &str,
        provider_display_name: &str,
        ttl_secs: i64,
    ) -> PgResult<RegisteredSsoCredential> {
        if !is_valid_sso_credential_id(credential_id)
            || !secret_hash.starts_with("sha256:")
            || secret_hash.len() != 71
            || ttl_secs <= 0
            || ttl_secs > 86_400
        {
            return Err(PgError::invalid_command_fields());
        }
        let client_name = format!(
            "Web SSO ({})",
            provider_display_name
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(80)
                .collect::<String>()
        );
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.tenant_id', $1, true),
                    set_config('awr.portfolio_read', 'on', true)",
            &[&tenant_id],
        )
        .await?;

        let actor_ok = tx
            .query_opt(
                "SELECT a.id
                 FROM awr_team.actors a
                 JOIN awr_team.tenants t ON t.id = a.tenant_id
                 WHERE a.tenant_id = $1 AND a.id = $2
                   AND t.status = 'active'
                   AND a.status = 'active'
                   AND a.kind = 'human'",
                &[&tenant_id, &actor_id],
            )
            .await?;
        if actor_ok.is_none() {
            return Err(PgError::Forbidden);
        }

        let resolved_client_id = if let Some(explicit) = explicit_client_id {
            let grant = tx
                .query_opt(
                    "SELECT g.client_id
                     FROM awr_team.workstream_grants g
                     JOIN awr_team.projects p
                       ON p.tenant_id = g.tenant_id AND p.id = g.project_id
                     WHERE g.tenant_id = $1 AND g.actor_id = $2 AND g.client_id = $3
                       AND g.active AND p.status = 'active'
                     LIMIT 1",
                    &[&tenant_id, &actor_id, &explicit],
                )
                .await?;
            if grant.is_none() {
                return Err(PgError::Forbidden);
            }
            explicit.to_string()
        } else {
            let rows = tx
                .query(
                    "SELECT DISTINCT g.client_id
                     FROM awr_team.workstream_grants g
                     JOIN awr_team.projects p
                       ON p.tenant_id = g.tenant_id AND p.id = g.project_id
                     WHERE g.tenant_id = $1 AND g.actor_id = $2
                       AND g.active AND p.status = 'active'
                     ORDER BY g.client_id
                     LIMIT 2",
                    &[&tenant_id, &actor_id],
                )
                .await?;
            if rows.len() != 1 {
                return Err(PgError::Forbidden);
            }
            rows[0].get::<_, String>(0)
        };

        tx.execute(
            "INSERT INTO awr_team.credentials(
                 tenant_id, id, actor_id, client_id, secret_hash,
                 expires_at, project_id, client_name
             )
             VALUES(
                 $1, $2, $3, $4, $5,
                 clock_timestamp() + ($6::bigint * interval '1 second'),
                 NULL, $7
             )",
            &[
                &tenant_id,
                &credential_id,
                &actor_id,
                &resolved_client_id,
                &secret_hash,
                &ttl_secs,
                &client_name,
            ],
        )
        .await?;

        tx.commit().await?;
        Ok(RegisteredSsoCredential {
            credential_id: credential_id.to_string(),
            tenant_id: tenant_id.to_string(),
            actor_id: actor_id.to_string(),
            client_id: resolved_client_id,
        })
    }

    /// Best-effort revocation of an SSO-minted web credential on logout/revoke.
    pub async fn revoke_sso_credential(
        &self,
        tenant_id: &str,
        credential_id: &str,
    ) -> PgResult<()> {
        if tenant_id.is_empty() || !is_valid_sso_credential_id(credential_id) {
            return Ok(());
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.tenant_id', $1, true)",
            &[&tenant_id],
        )
        .await?;
        tx.execute(
            "UPDATE awr_team.credentials
             SET revoked_at = clock_timestamp()
             WHERE tenant_id = $1 AND id = $2 AND revoked_at IS NULL",
            &[&tenant_id, &credential_id],
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sso_credential_id_and_hash_shape() {
        assert!(is_valid_sso_credential_id("sso_0123456789abcdef"));
        assert!(!is_valid_sso_credential_id("other_0123456789abcdef"));
        assert!(!is_valid_sso_credential_id("sso_short"));
        assert!(!is_valid_sso_credential_id("sso_bad/id123456"));

        let hash = hash_sso_bearer("awr1.sso_0123456789abcdef.secretvalue").unwrap();
        assert!(hash.starts_with("sha256:"));
        assert_eq!(hash.len(), 71);
        assert!(hash_sso_bearer("").is_err());
    }
}
