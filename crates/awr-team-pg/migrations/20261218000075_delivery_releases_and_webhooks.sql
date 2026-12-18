BEGIN;

-- Five-fact delivery releases, rollback history, and durable webhook deduplication (schema v75).
CREATE TABLE awr_team.delivery_releases (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    release_id TEXT NOT NULL CHECK (
        octet_length(release_id) BETWEEN 1 AND 128 AND length(btrim(release_id)) > 0
    ),
    work_id TEXT NOT NULL CHECK (
        octet_length(work_id) BETWEEN 1 AND 128 AND length(btrim(work_id)) > 0
    ),
    completion_receipt_id TEXT CHECK (
        completion_receipt_id IS NULL
        OR (octet_length(completion_receipt_id) BETWEEN 1 AND 128 AND length(btrim(completion_receipt_id)) > 0)
    ),
    target_environment TEXT NOT NULL CHECK (
        octet_length(target_environment) BETWEEN 1 AND 128 AND length(btrim(target_environment)) > 0
    ),
    recipient TEXT CHECK (
        recipient IS NULL OR (octet_length(recipient) BETWEEN 1 AND 256 AND length(btrim(recipient)) > 0)
    ),
    release_version TEXT NOT NULL CHECK (
        octet_length(release_version) BETWEEN 1 AND 256 AND length(btrim(release_version)) > 0
    ),
    artifact_digest TEXT NOT NULL CHECK (artifact_digest ~ '^[0-9a-f]{64}$'),
    delivery_receipt_ref TEXT NOT NULL CHECK (
        octet_length(delivery_receipt_ref) BETWEEN 1 AND 2048 AND length(btrim(delivery_receipt_ref)) > 0
    ),
    post_release_check_status TEXT NOT NULL CHECK (
        post_release_check_status IN ('passed', 'failed', 'pending', 'not_required', 'unknown')
    ),
    trust_level TEXT NOT NULL CHECK (
        trust_level IN ('adapter_observation', 'operator_recorded')
    ),
    automatically_verified BOOLEAN NOT NULL,
    rollback_of_release_id TEXT CHECK (
        rollback_of_release_id IS NULL
        OR (octet_length(rollback_of_release_id) BETWEEN 1 AND 128 AND rollback_of_release_id <> release_id)
    ),
    is_current_effective BOOLEAN NOT NULL DEFAULT TRUE,
    recorded_by_actor_id TEXT NOT NULL CHECK (
        octet_length(recorded_by_actor_id) BETWEEN 1 AND 128 AND length(btrim(recorded_by_actor_id)) > 0
    ),
    reason TEXT CHECK (reason IS NULL OR octet_length(reason) <= 2048),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, release_id),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES awr_team.projects(tenant_id, id),
    FOREIGN KEY (tenant_id, project_id, work_id)
        REFERENCES awr_team.work_items(tenant_id, project_id, id),
    FOREIGN KEY (tenant_id, project_id, completion_receipt_id)
        REFERENCES awr_team.completion_receipts(tenant_id, project_id, id),
    FOREIGN KEY (tenant_id, project_id, rollback_of_release_id)
        REFERENCES awr_team.delivery_releases(tenant_id, project_id, release_id),
    -- Manual attestation can never masquerade as automatic verification.
    CHECK (NOT (trust_level = 'operator_recorded' AND automatically_verified = TRUE))
);

CREATE UNIQUE INDEX delivery_releases_one_effective_per_env
    ON awr_team.delivery_releases (tenant_id, project_id, work_id, target_environment)
    WHERE is_current_effective = TRUE;

CREATE INDEX delivery_releases_work_history
    ON awr_team.delivery_releases (tenant_id, project_id, work_id, target_environment, created_at ASC, release_id ASC);

CREATE FUNCTION awr_team.keep_delivery_releases_history() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'delivery release history cannot be deleted';
    END IF;
    IF NEW.tenant_id IS DISTINCT FROM OLD.tenant_id
        OR NEW.project_id IS DISTINCT FROM OLD.project_id
        OR NEW.release_id IS DISTINCT FROM OLD.release_id
        OR NEW.work_id IS DISTINCT FROM OLD.work_id
        OR NEW.completion_receipt_id IS DISTINCT FROM OLD.completion_receipt_id
        OR NEW.target_environment IS DISTINCT FROM OLD.target_environment
        OR NEW.recipient IS DISTINCT FROM OLD.recipient
        OR NEW.release_version IS DISTINCT FROM OLD.release_version
        OR NEW.artifact_digest IS DISTINCT FROM OLD.artifact_digest
        OR NEW.delivery_receipt_ref IS DISTINCT FROM OLD.delivery_receipt_ref
        OR NEW.post_release_check_status IS DISTINCT FROM OLD.post_release_check_status
        OR NEW.trust_level IS DISTINCT FROM OLD.trust_level
        OR NEW.automatically_verified IS DISTINCT FROM OLD.automatically_verified
        OR NEW.rollback_of_release_id IS DISTINCT FROM OLD.rollback_of_release_id
        OR NEW.recorded_by_actor_id IS DISTINCT FROM OLD.recorded_by_actor_id
        OR NEW.reason IS DISTINCT FROM OLD.reason
        OR NEW.created_at IS DISTINCT FROM OLD.created_at
        OR NOT (OLD.is_current_effective = TRUE AND NEW.is_current_effective = FALSE)
    THEN
        RAISE EXCEPTION 'delivery release records are immutable except superseding is_current_effective';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER keep_delivery_releases_history
    BEFORE UPDATE OR DELETE ON awr_team.delivery_releases
    FOR EACH ROW EXECUTE FUNCTION awr_team.keep_delivery_releases_history();

-- Durable webhook delivery deduplication. Webhook payloads are never authoritative facts.
CREATE TABLE awr_team.delivery_webhook_receipts (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    provider TEXT NOT NULL CHECK (
        octet_length(provider) BETWEEN 1 AND 64 AND length(btrim(provider)) > 0
    ),
    event_id TEXT NOT NULL CHECK (
        octet_length(event_id) BETWEEN 1 AND 128 AND length(btrim(event_id)) > 0
    ),
    event_kind TEXT NOT NULL CHECK (
        octet_length(event_kind) BETWEEN 1 AND 128 AND length(btrim(event_kind)) > 0
    ),
    delivery_digest TEXT NOT NULL CHECK (delivery_digest ~ '^[0-9a-f]{64}$'),
    authoritative_fact BOOLEAN NOT NULL DEFAULT FALSE CHECK (authoritative_fact = FALSE),
    received_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, provider, event_id),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES awr_team.projects(tenant_id, id)
);

CREATE INDEX delivery_webhook_receipts_received
    ON awr_team.delivery_webhook_receipts (tenant_id, project_id, provider, received_at DESC);

-- Tenant/project isolation (FORCE so NOSUPERUSER NOBYPASSRLS app cannot bypass).
DO $$
DECLARE t TEXT;
BEGIN
    FOREACH t IN ARRAY ARRAY['delivery_releases', 'delivery_webhook_receipts']
    LOOP
        EXECUTE format('ALTER TABLE awr_team.%I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE awr_team.%I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format(
            'CREATE POLICY %I_isolation ON awr_team.%I
             USING (tenant_id = current_setting(''awr.tenant_id'', true)
                AND project_id = current_setting(''awr.project_id'', true))
             WITH CHECK (tenant_id = current_setting(''awr.tenant_id'', true)
                AND project_id = current_setting(''awr.project_id'', true))', t, t);
    END LOOP;
END $$;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'awr_app') THEN
        GRANT SELECT, INSERT, UPDATE ON awr_team.delivery_releases TO awr_app;
        GRANT SELECT, INSERT ON awr_team.delivery_webhook_receipts TO awr_app;
    END IF;
END $$;

UPDATE awr_team.schema_state SET version = 75 WHERE component = 'awr_team';
COMMIT;
