//! Encrypted Team Web browser session persistence in PostgreSQL (schema v71).
//!
//! Plaintext bearer tokens are never accepted or stored here. `awr-server`
//! encrypts bearers with AEAD (AES-256-GCM) bound to session metadata via AAD
//! (`v1:<base64url>`) and computes a keyed HMAC-SHA256 fingerprint
//! (`hmac256:<64-hex>`) before passing rows to this store.

use crate::error::{PgError, PgResult};
use crate::pool::PgPool;
use std::{fmt, sync::Arc};
use tokio_postgres::{Row, Transaction};

const MAX_LIST_LIMIT: i64 = 4096;

#[derive(Clone, PartialEq, Eq)]
pub struct StoredWebSession {
    pub session_id: String,
    pub connection_id: String,
    pub tenant_id: String,
    pub actor_id: String,
    pub client_id: String,
    /// AEAD-encrypted bearer (`v1:<base64url>`). Never plaintext.
    pub bearer_ciphertext: String,
    /// Keyed HMAC-SHA256 digest (`hmac256:<64 lowercase hex>`). Never plaintext.
    pub bearer_fingerprint: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub last_seen_ms: i64,
    pub revoked: bool,
}

impl fmt::Debug for StoredWebSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredWebSession")
            .field("session_id", &self.session_id)
            .field("connection_id", &self.connection_id)
            .field("tenant_id", &self.tenant_id)
            .field("actor_id", &self.actor_id)
            .field("client_id", &self.client_id)
            .field("bearer_ciphertext", &"[REDACTED]")
            .field("bearer_fingerprint", &"[REDACTED]")
            .field("created_at_ms", &self.created_at_ms)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("last_seen_ms", &self.last_seen_ms)
            .field("revoked", &self.revoked)
            .finish()
    }
}

#[derive(Clone)]
pub struct WebSessionPgStore {
    pool: Arc<PgPool>,
}

impl WebSessionPgStore {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            pool: Arc::new(PgPool::new(url)),
        }
    }

    pub fn from_config(config: tokio_postgres::Config) -> Self {
        Self {
            pool: Arc::new(PgPool::from_config(config)),
        }
    }

    pub(crate) fn from_pool(pool: Arc<PgPool>) -> Self {
        Self { pool }
    }

    /// Insert an encrypted web session while enforcing a global live-session
    /// capacity bound (pruning expired/revoked rows if the cap is reached).
    pub async fn insert(
        &self,
        session: &StoredWebSession,
        max_sessions: i64,
        now_ms: i64,
    ) -> PgResult<()> {
        validate_stored_session(session)?;
        if max_sessions <= 0 || now_ms < 0 {
            return Err(PgError::Protocol("invalid web session capacity".into()));
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.web_session_store', 'on', true)",
            &[],
        )
        .await?;
        let live: i64 = tx
            .query_one(
                "SELECT count(*) FROM awr_team.web_sessions
                 WHERE revoked = FALSE AND expires_at_ms > $1",
                &[&now_ms],
            )
            .await?
            .get(0);
        if live >= max_sessions {
            tx.execute(
                "DELETE FROM awr_team.web_sessions
                 WHERE revoked = TRUE OR expires_at_ms <= $1",
                &[&now_ms],
            )
            .await?;
            let remaining: i64 = tx
                .query_one(
                    "SELECT count(*) FROM awr_team.web_sessions
                     WHERE revoked = FALSE AND expires_at_ms > $1",
                    &[&now_ms],
                )
                .await?
                .get(0);
            if remaining >= max_sessions {
                return Err(PgError::Unsupported("too many web sessions".into()));
            }
        }
        tx.execute(
            "INSERT INTO awr_team.web_sessions(
                session_id, connection_id, tenant_id, actor_id, client_id,
                bearer_ciphertext, bearer_fingerprint, created_at_ms,
                expires_at_ms, last_seen_ms, revoked
             )
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
            &[
                &session.session_id,
                &session.connection_id,
                &session.tenant_id,
                &session.actor_id,
                &session.client_id,
                &session.bearer_ciphertext,
                &session.bearer_fingerprint,
                &session.created_at_ms,
                &session.expires_at_ms,
                &session.last_seen_ms,
                &session.revoked,
            ],
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Atomically validate liveness (`!revoked && expires_at_ms > now_ms`),
    /// advance `last_seen_ms`, and return the encrypted session row.
    pub async fn get_live_and_touch(
        &self,
        session_id: &str,
        now_ms: i64,
    ) -> PgResult<Option<StoredWebSession>> {
        if session_id.is_empty() || session_id.len() > 200 || now_ms < 0 {
            return Ok(None);
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.web_session_store', 'on', true)",
            &[],
        )
        .await?;
        let row = tx
            .query_opt(
                "UPDATE awr_team.web_sessions
                 SET last_seen_ms = GREATEST(last_seen_ms, $2)
                 WHERE session_id = $1 AND revoked = FALSE AND expires_at_ms > $2
                 RETURNING session_id, connection_id, tenant_id, actor_id, client_id,
                           bearer_ciphertext, bearer_fingerprint, created_at_ms,
                           expires_at_ms, last_seen_ms, revoked",
                &[&session_id, &now_ms],
            )
            .await?;
        tx.commit().await?;
        Ok(row.map(session_from_row))
    }

    /// Mark one session revoked across all replicas. Idempotent.
    pub async fn revoke(&self, session_id: &str) -> PgResult<bool> {
        if session_id.is_empty() || session_id.len() > 200 {
            return Ok(false);
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.web_session_store', 'on', true)",
            &[],
        )
        .await?;
        let updated = tx
            .execute(
                "UPDATE awr_team.web_sessions
                 SET revoked = TRUE
                 WHERE session_id = $1",
                &[&session_id],
            )
            .await?;
        tx.commit().await?;
        Ok(updated > 0)
    }

    /// Revoke all active sessions sharing a keyed bearer fingerprint.
    pub async fn revoke_by_fingerprint(&self, bearer_fingerprint: &str) -> PgResult<usize> {
        if !is_valid_fingerprint(bearer_fingerprint) {
            return Err(PgError::Protocol("invalid bearer fingerprint".into()));
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.web_session_store', 'on', true)",
            &[],
        )
        .await?;
        let updated = tx
            .execute(
                "UPDATE awr_team.web_sessions
                 SET revoked = TRUE
                 WHERE bearer_fingerprint = $1 AND revoked = FALSE",
                &[&bearer_fingerprint],
            )
            .await?;
        tx.commit().await?;
        Ok(updated as usize)
    }

    /// List unexpired sessions for a single tenant under strict tenant RLS.
    pub async fn list_for_tenant(
        &self,
        tenant_id: &str,
        now_ms: i64,
        limit: i64,
    ) -> PgResult<Vec<StoredWebSession>> {
        if tenant_id.is_empty() || tenant_id.len() > 128 || now_ms < 0 || limit <= 0 {
            return Err(PgError::Protocol("invalid tenant session query".into()));
        }
        let bounded_limit = limit.min(MAX_LIST_LIMIT);
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.tenant_id', $1, true)",
            &[&tenant_id],
        )
        .await?;
        let rows = list_for_tenant_in_tx(&tx, tenant_id, now_ms, bounded_limit).await?;
        tx.commit().await?;
        Ok(rows)
    }
}

pub(crate) async fn list_for_tenant_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    now_ms: i64,
    limit: i64,
) -> PgResult<Vec<StoredWebSession>> {
    let rows = tx
        .query(
            "SELECT session_id, connection_id, tenant_id, actor_id, client_id,
                    bearer_ciphertext, bearer_fingerprint, created_at_ms,
                    expires_at_ms, last_seen_ms, revoked
             FROM awr_team.web_sessions
             WHERE tenant_id = $1 AND expires_at_ms > $2
             ORDER BY connection_id ASC
             LIMIT $3",
            &[&tenant_id, &now_ms, &limit.min(MAX_LIST_LIMIT)],
        )
        .await?;
    Ok(rows.into_iter().map(session_from_row).collect())
}

pub(crate) async fn load_connection_for_update_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    connection_id: &str,
    now_ms: i64,
) -> PgResult<Option<StoredWebSession>> {
    let row = tx
        .query_opt(
            "SELECT session_id, connection_id, tenant_id, actor_id, client_id,
                    bearer_ciphertext, bearer_fingerprint, created_at_ms,
                    expires_at_ms, last_seen_ms, revoked
             FROM awr_team.web_sessions
             WHERE tenant_id = $1 AND connection_id = $2 AND expires_at_ms > $3
             FOR UPDATE",
            &[&tenant_id, &connection_id, &now_ms],
        )
        .await?;
    Ok(row.map(session_from_row))
}

pub(crate) async fn revoke_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    session_id: &str,
) -> PgResult<bool> {
    let updated = tx
        .execute(
            "UPDATE awr_team.web_sessions
             SET revoked = TRUE
             WHERE tenant_id = $1 AND session_id = $2",
            &[&tenant_id, &session_id],
        )
        .await?;
    Ok(updated > 0)
}

fn session_from_row(row: Row) -> StoredWebSession {
    StoredWebSession {
        session_id: row.get(0),
        connection_id: row.get(1),
        tenant_id: row.get(2),
        actor_id: row.get(3),
        client_id: row.get(4),
        bearer_ciphertext: row.get(5),
        bearer_fingerprint: row.get(6),
        created_at_ms: row.get(7),
        expires_at_ms: row.get(8),
        last_seen_ms: row.get(9),
        revoked: row.get(10),
    }
}

pub fn is_valid_ciphertext(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("v1:") else {
        return false;
    };
    (32..=8192).contains(&value.len())
        && !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !value.contains("awr1.")
}

pub fn is_valid_fingerprint(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("hmac256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_stored_session(session: &StoredWebSession) -> PgResult<()> {
    let valid_text = |s: &str, min: usize, max: usize| {
        (min..=max).contains(&s.len()) && !s.chars().any(char::is_control)
    };
    if !valid_text(&session.session_id, 1, 200)
        || !valid_text(&session.connection_id, 1, 128)
        || !valid_text(&session.tenant_id, 1, 128)
        || !valid_text(&session.actor_id, 0, 128)
        || !valid_text(&session.client_id, 0, 128)
        || !is_valid_ciphertext(&session.bearer_ciphertext)
        || !is_valid_fingerprint(&session.bearer_fingerprint)
        || session.created_at_ms < 0
        || session.expires_at_ms <= session.created_at_ms
        || session.last_seen_ms < session.created_at_ms
    {
        return Err(PgError::Protocol("invalid encrypted web session".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session() -> StoredWebSession {
        StoredWebSession {
            session_id: format!("ws_{}", "a".repeat(64)),
            connection_id: format!("browser_{}", "b".repeat(64)),
            tenant_id: "tenant-1".into(),
            actor_id: "alice".into(),
            client_id: "web-1".into(),
            bearer_ciphertext: format!("v1:{}", "A".repeat(64)),
            bearer_fingerprint: format!("hmac256:{}", "0".repeat(64)),
            created_at_ms: 1_000,
            expires_at_ms: 2_000,
            last_seen_ms: 1_000,
            revoked: false,
        }
    }

    #[test]
    fn rejects_plaintext_bearer_and_malformed_ciphertext() {
        let valid = sample_session();
        assert!(validate_stored_session(&valid).is_ok());

        let mut plaintext = valid.clone();
        plaintext.bearer_ciphertext =
            "awr1.reader-a.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
        assert!(validate_stored_session(&plaintext).is_err());

        let mut disguised = valid.clone();
        disguised.bearer_ciphertext = format!("v1:awr1.reader-a.{}", "a".repeat(64));
        assert!(validate_stored_session(&disguised).is_err());

        let mut bad_fp = valid.clone();
        bad_fp.bearer_fingerprint =
            "awr1.reader-a.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
        assert!(validate_stored_session(&bad_fp).is_err());

        let mut bad_exp = valid;
        bad_exp.expires_at_ms = bad_exp.created_at_ms;
        assert!(validate_stored_session(&bad_exp).is_err());
    }

    #[test]
    fn debug_redacts_ciphertext_and_fingerprint() {
        let session = sample_session();
        let rendered = format!("{session:?}");
        assert!(!rendered.contains(&session.bearer_ciphertext));
        assert!(!rendered.contains(&session.bearer_fingerprint));
        assert!(rendered.contains("[REDACTED]"));
    }
}
