BEGIN;

-- Durable high-signal webhook outbox (schema v71).
-- Events survive awr-server restarts and multi-replica dispatch uses
-- FOR UPDATE SKIP LOCKED with bounded leases and exponential retry backoff.
CREATE TABLE awr_team.webhook_outbox (
    event_id TEXT PRIMARY KEY CHECK (octet_length(event_id) BETWEEN 1 AND 256),
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    project_key TEXT NOT NULL CHECK (octet_length(project_key) BETWEEN 1 AND 128),
    subscriber_id TEXT NOT NULL CHECK (octet_length(subscriber_id) BETWEEN 1 AND 128),
    event_kind TEXT NOT NULL CHECK (octet_length(event_kind) BETWEEN 1 AND 128),
    payload_json TEXT NOT NULL CHECK (octet_length(payload_json) BETWEEN 2 AND 131072),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'delivered', 'dead_letter')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at_ms BIGINT NOT NULL CHECK (next_attempt_at_ms >= 0),
    lease_until_ms BIGINT CHECK (lease_until_ms IS NULL OR lease_until_ms >= 0),
    last_error TEXT CHECK (last_error IS NULL OR octet_length(last_error) <= 1024),
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0),
    delivered_at_ms BIGINT CHECK (delivered_at_ms IS NULL OR delivered_at_ms >= 0)
);
CREATE INDEX webhook_outbox_due
    ON awr_team.webhook_outbox (status, next_attempt_at_ms, created_at_ms);
CREATE INDEX webhook_outbox_tenant_project
    ON awr_team.webhook_outbox (tenant_id, project_id, created_at_ms);

ALTER TABLE awr_team.webhook_outbox ENABLE ROW LEVEL SECURITY;
ALTER TABLE awr_team.webhook_outbox FORCE ROW LEVEL SECURITY;
CREATE POLICY webhook_outbox_isolation ON awr_team.webhook_outbox
    USING (
        (tenant_id = current_setting('awr.tenant_id', true)
         AND project_id = current_setting('awr.project_id', true))
        OR current_setting('awr.webhook_dispatch', true) = 'on'
    )
    WITH CHECK (
        (tenant_id = current_setting('awr.tenant_id', true)
         AND project_id = current_setting('awr.project_id', true))
        OR current_setting('awr.webhook_dispatch', true) = 'on'
    );

-- Encrypted Team Web browser sessions (schema v71).
-- Plaintext bearer tokens are never persisted; bearer_ciphertext stores AEAD
-- (AES-256-GCM) ciphertext bound to session metadata via AAD, and
-- bearer_fingerprint stores a keyed HMAC-SHA256 digest for revocation lookup.
CREATE TABLE awr_team.web_sessions (
    session_id TEXT PRIMARY KEY CHECK (octet_length(session_id) BETWEEN 1 AND 200),
    connection_id TEXT NOT NULL CHECK (octet_length(connection_id) BETWEEN 1 AND 128),
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    actor_id TEXT NOT NULL DEFAULT '' CHECK (octet_length(actor_id) <= 128),
    client_id TEXT NOT NULL DEFAULT '' CHECK (octet_length(client_id) <= 128),
    bearer_ciphertext TEXT NOT NULL CHECK (
        octet_length(bearer_ciphertext) BETWEEN 32 AND 8192
        AND bearer_ciphertext ~ '^v1:[A-Za-z0-9_-]+$'
        AND position('awr1.' IN bearer_ciphertext) = 0
    ),
    bearer_fingerprint TEXT NOT NULL CHECK (
        bearer_fingerprint ~ '^hmac256:[0-9a-f]{64}$'
    ),
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0),
    expires_at_ms BIGINT NOT NULL CHECK (expires_at_ms > created_at_ms),
    last_seen_ms BIGINT NOT NULL CHECK (last_seen_ms >= created_at_ms),
    revoked BOOLEAN NOT NULL DEFAULT FALSE
);
CREATE UNIQUE INDEX web_sessions_connection_id
    ON awr_team.web_sessions (connection_id);
CREATE INDEX web_sessions_tenant_expires
    ON awr_team.web_sessions (tenant_id, expires_at_ms)
    WHERE NOT revoked;
CREATE INDEX web_sessions_bearer_fingerprint
    ON awr_team.web_sessions (bearer_fingerprint)
    WHERE NOT revoked;

ALTER TABLE awr_team.web_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE awr_team.web_sessions FORCE ROW LEVEL SECURITY;
CREATE POLICY web_sessions_isolation ON awr_team.web_sessions
    USING (
        tenant_id = current_setting('awr.tenant_id', true)
        OR current_setting('awr.web_session_store', true) = 'on'
    )
    WITH CHECK (
        tenant_id = current_setting('awr.tenant_id', true)
        OR current_setting('awr.web_session_store', true) = 'on'
    );

UPDATE awr_team.schema_state SET version = 71 WHERE component = 'awr_team';
COMMIT;
