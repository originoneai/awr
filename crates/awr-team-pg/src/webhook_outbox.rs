//! Durable PostgreSQL store for high-signal Team outbound webhook deliveries (schema v71).
//!
//! Enqueue runs under strict `(tenant_id, project_id)` RLS scope. The server's
//! background dispatcher claims due rows across configured subscribers using
//! `FOR UPDATE SKIP LOCKED` with a bounded lease and transaction-local
//! `awr.webhook_dispatch = 'on'`.

use crate::error::{PgError, PgResult};
use crate::pool::PgPool;
use crate::tx::bind_workstream_scope;
use std::sync::Arc;
use tokio_postgres::Row;

const MAX_CLAIM_BATCH: i64 = 256;
const MAX_LIST_LIMIT: i64 = 256;
const MAX_ERROR_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewWebhookOutboxEvent {
    pub event_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub project_key: String,
    pub subscriber_id: String,
    pub event_kind: String,
    pub payload_json: String,
    pub created_at_ms: i64,
    pub next_attempt_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedWebhookEvent {
    pub event_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub project_key: String,
    pub subscriber_id: String,
    pub event_kind: String,
    pub payload_json: String,
    pub attempts: i32,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookOutboxRecord {
    pub event_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub project_key: String,
    pub subscriber_id: String,
    pub event_kind: String,
    pub payload_json: String,
    pub status: String,
    pub attempts: i32,
    pub next_attempt_at_ms: i64,
    pub lease_until_ms: Option<i64>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub delivered_at_ms: Option<i64>,
}

#[derive(Clone)]
pub struct WebhookOutboxStore {
    pool: Arc<PgPool>,
}

impl WebhookOutboxStore {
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

    /// Persist matching outbound webhook deliveries durably before returning.
    /// Duplicate `event_id` entries are ignored idempotently.
    pub async fn enqueue_webhook_events(
        &self,
        events: &[NewWebhookOutboxEvent],
    ) -> PgResult<usize> {
        if events.is_empty() {
            return Ok(0);
        }
        for event in events {
            validate_new_event(event)?;
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut inserted = 0usize;
        for event in events {
            bind_workstream_scope(&tx, &event.tenant_id, &event.project_id).await?;
            let count = tx
                .execute(
                    "INSERT INTO awr_team.webhook_outbox(
                        event_id, tenant_id, project_id, project_key, subscriber_id,
                        event_kind, payload_json, status, attempts, next_attempt_at_ms,
                        lease_until_ms, last_error, created_at_ms, delivered_at_ms
                     )
                     VALUES ($1,$2,$3,$4,$5,$6,$7,'pending',0,$8,NULL,NULL,$9,NULL)
                     ON CONFLICT (event_id) DO NOTHING",
                    &[
                        &event.event_id,
                        &event.tenant_id,
                        &event.project_id,
                        &event.project_key,
                        &event.subscriber_id,
                        &event.event_kind,
                        &event.payload_json,
                        &event.next_attempt_at_ms,
                        &event.created_at_ms,
                    ],
                )
                .await?;
            inserted += count as usize;
        }
        tx.commit().await?;
        Ok(inserted)
    }

    /// Claim up to `limit` due pending events whose lease is absent or expired,
    /// using `FOR UPDATE SKIP LOCKED` so concurrent replicas never double-claim
    /// the same row simultaneously.
    pub async fn claim_due_webhook_events(
        &self,
        subscriber_ids: Option<&[String]>,
        now_ms: i64,
        lease_ms: i64,
        limit: i64,
    ) -> PgResult<Vec<ClaimedWebhookEvent>> {
        if now_ms < 0 || lease_ms <= 0 || limit <= 0 {
            return Err(PgError::Protocol(
                "invalid webhook outbox claim bounds".into(),
            ));
        }
        if subscriber_ids.is_some_and(|ids| ids.is_empty()) {
            return Ok(Vec::new());
        }
        let lease_until_ms = now_ms
            .checked_add(lease_ms)
            .ok_or_else(|| PgError::Protocol("webhook outbox lease overflow".into()))?;
        let bounded_limit = limit.min(MAX_CLAIM_BATCH);
        let subscriber_filter: Option<Vec<String>> = subscriber_ids.map(|ids| ids.to_vec());

        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute("SELECT set_config('awr.webhook_dispatch', 'on', true)", &[])
            .await?;
        let rows = tx
            .query(
                "WITH due AS (
                     SELECT event_id
                     FROM awr_team.webhook_outbox
                     WHERE status = 'pending'
                       AND next_attempt_at_ms <= $1
                       AND (lease_until_ms IS NULL OR lease_until_ms <= $1)
                       AND ($4::text[] IS NULL OR subscriber_id = ANY($4))
                     ORDER BY next_attempt_at_ms ASC, created_at_ms ASC, event_id ASC
                     LIMIT $2
                     FOR UPDATE SKIP LOCKED
                 )
                 UPDATE awr_team.webhook_outbox o
                 SET lease_until_ms = $3
                 FROM due
                 WHERE o.event_id = due.event_id
                 RETURNING
                     o.event_id, o.tenant_id, o.project_id, o.project_key,
                     o.subscriber_id, o.event_kind, o.payload_json,
                     o.attempts, o.created_at_ms",
                &[&now_ms, &bounded_limit, &lease_until_ms, &subscriber_filter],
            )
            .await?;
        tx.commit().await?;

        Ok(rows
            .into_iter()
            .map(|row| ClaimedWebhookEvent {
                event_id: row.get(0),
                tenant_id: row.get(1),
                project_id: row.get(2),
                project_key: row.get(3),
                subscriber_id: row.get(4),
                event_kind: row.get(5),
                payload_json: row.get(6),
                attempts: row.get(7),
                created_at_ms: row.get(8),
            })
            .collect())
    }

    /// Mark a pending event delivered and clear its lease.
    pub async fn mark_webhook_delivered(
        &self,
        event_id: &str,
        delivered_at_ms: i64,
    ) -> PgResult<bool> {
        if event_id.is_empty() || event_id.len() > 256 || delivered_at_ms < 0 {
            return Err(PgError::Protocol("invalid webhook delivery receipt".into()));
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute("SELECT set_config('awr.webhook_dispatch', 'on', true)", &[])
            .await?;
        let updated = tx
            .execute(
                "UPDATE awr_team.webhook_outbox
                 SET status = 'delivered',
                     attempts = attempts + 1,
                     lease_until_ms = NULL,
                     last_error = NULL,
                     delivered_at_ms = $2
                 WHERE event_id = $1 AND status = 'pending'",
                &[&event_id, &delivered_at_ms],
            )
            .await?;
        tx.commit().await?;
        Ok(updated > 0)
    }

    /// Record a failed delivery attempt, either scheduling the next retry or
    /// transitioning the row to `dead_letter` once `attempts + 1 >= max_attempts`.
    pub async fn mark_webhook_retry_or_dead_letter(
        &self,
        event_id: &str,
        error_message: &str,
        next_attempt_at_ms: i64,
        max_attempts: i32,
    ) -> PgResult<Option<String>> {
        if event_id.is_empty() || event_id.len() > 256 || next_attempt_at_ms < 0 || max_attempts < 1
        {
            return Err(PgError::Protocol("invalid webhook retry update".into()));
        }
        let sanitized = sanitize_error_message(error_message);
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute("SELECT set_config('awr.webhook_dispatch', 'on', true)", &[])
            .await?;
        let row = tx
            .query_opt(
                "UPDATE awr_team.webhook_outbox
                 SET attempts = attempts + 1,
                     status = CASE WHEN attempts + 1 >= $4 THEN 'dead_letter' ELSE 'pending' END,
                     next_attempt_at_ms = CASE WHEN attempts + 1 >= $4 THEN next_attempt_at_ms ELSE $3 END,
                     lease_until_ms = NULL,
                     last_error = $2
                 WHERE event_id = $1 AND status = 'pending'
                 RETURNING status",
                &[&event_id, &sanitized, &next_attempt_at_ms, &max_attempts],
            )
            .await?;
        tx.commit().await?;
        Ok(row.map(|r| r.get(0)))
    }

    /// Inspect a single outbox row under strict `(tenant_id, project_id)` RLS.
    pub async fn get_event(
        &self,
        tenant_id: &str,
        project_id: &str,
        event_id: &str,
    ) -> PgResult<Option<WebhookOutboxRecord>> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT event_id, tenant_id, project_id, project_key, subscriber_id,
                        event_kind, payload_json, status, attempts, next_attempt_at_ms,
                        lease_until_ms, last_error, created_at_ms, delivered_at_ms
                 FROM awr_team.webhook_outbox
                 WHERE tenant_id = $1 AND project_id = $2 AND event_id = $3",
                &[&tenant_id, &project_id, &event_id],
            )
            .await?;
        tx.commit().await?;
        Ok(row.map(record_from_row))
    }

    /// List outbox rows for a single project under strict `(tenant_id, project_id)` RLS.
    pub async fn list_project_events(
        &self,
        tenant_id: &str,
        project_id: &str,
        status: Option<&str>,
        limit: i64,
    ) -> PgResult<Vec<WebhookOutboxRecord>> {
        if limit <= 0 {
            return Err(PgError::Protocol(
                "invalid webhook outbox list limit".into(),
            ));
        }
        if let Some(status) = status
            && !matches!(status, "pending" | "delivered" | "dead_letter")
        {
            return Err(PgError::Protocol("invalid webhook outbox status".into()));
        }
        let bounded_limit = limit.min(MAX_LIST_LIMIT);
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let rows = tx
            .query(
                "SELECT event_id, tenant_id, project_id, project_key, subscriber_id,
                        event_kind, payload_json, status, attempts, next_attempt_at_ms,
                        lease_until_ms, last_error, created_at_ms, delivered_at_ms
                 FROM awr_team.webhook_outbox
                 WHERE tenant_id = $1 AND project_id = $2
                   AND ($3::text IS NULL OR status = $3)
                 ORDER BY created_at_ms DESC, event_id DESC
                 LIMIT $4",
                &[&tenant_id, &project_id, &status, &bounded_limit],
            )
            .await?;
        tx.commit().await?;
        Ok(rows.into_iter().map(record_from_row).collect())
    }
}

fn record_from_row(row: Row) -> WebhookOutboxRecord {
    WebhookOutboxRecord {
        event_id: row.get(0),
        tenant_id: row.get(1),
        project_id: row.get(2),
        project_key: row.get(3),
        subscriber_id: row.get(4),
        event_kind: row.get(5),
        payload_json: row.get(6),
        status: row.get(7),
        attempts: row.get(8),
        next_attempt_at_ms: row.get(9),
        lease_until_ms: row.get(10),
        last_error: row.get(11),
        created_at_ms: row.get(12),
        delivered_at_ms: row.get(13),
    }
}

fn validate_new_event(event: &NewWebhookOutboxEvent) -> PgResult<()> {
    let valid_short =
        |s: &str, max: usize| !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control);
    if !valid_short(&event.event_id, 256)
        || !valid_short(&event.tenant_id, 128)
        || !valid_short(&event.project_id, 128)
        || !valid_short(&event.project_key, 128)
        || !valid_short(&event.subscriber_id, 128)
        || !valid_short(&event.event_kind, 128)
        || !(2..=131072).contains(&event.payload_json.len())
        || event.created_at_ms < 0
        || event.next_attempt_at_ms < 0
    {
        return Err(PgError::Protocol("invalid webhook outbox event".into()));
    }
    Ok(())
}

pub(crate) fn sanitize_error_message(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "delivery failed".into();
    }
    let mut end = 0;
    for (idx, ch) in trimmed.char_indices() {
        let next = idx + ch.len_utf8();
        if next > MAX_ERROR_BYTES {
            break;
        }
        end = next;
    }
    trimmed[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_error_strips_controls_and_bounds_utf8() {
        assert_eq!(sanitize_error_message("   \n\t "), "delivery failed");
        assert_eq!(
            sanitize_error_message("http status 503\r\nretry-after"),
            "http status 503  retry-after"
        );
        let wide = "错误".repeat(200);
        let bounded = sanitize_error_message(&wide);
        assert!(bounded.len() <= MAX_ERROR_BYTES);
        assert!(bounded.chars().all(|c| c == '错' || c == '误'));
    }

    #[test]
    fn validate_new_event_rejects_empty_and_oversized_fields() {
        let valid = NewWebhookOutboxEvent {
            event_id: "evt-1".into(),
            tenant_id: "t1".into(),
            project_id: "p1".into(),
            project_key: "awr".into(),
            subscriber_id: "tellme".into(),
            event_kind: "review.opened".into(),
            payload_json: "{\"ok\":true}".into(),
            created_at_ms: 1000,
            next_attempt_at_ms: 1000,
        };
        assert!(validate_new_event(&valid).is_ok());

        let mut bad_id = valid.clone();
        bad_id.event_id = "".into();
        assert!(validate_new_event(&bad_id).is_err());

        let mut bad_ts = valid.clone();
        bad_ts.next_attempt_at_ms = -1;
        assert!(validate_new_event(&bad_ts).is_err());

        let mut bad_payload = valid;
        bad_payload.payload_json = "x".into();
        assert!(validate_new_event(&bad_payload).is_err());
    }
}
