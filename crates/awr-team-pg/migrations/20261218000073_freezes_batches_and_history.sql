BEGIN;

-- Scoped write freezes (schema v73).
-- Freezes block write mutations at project, workstream, work, or resource scope
-- while keeping read-only inspection and evidence preservation available.
-- Unfreezing requires an explicit verification receipt matching release_condition.
CREATE TABLE awr_team.write_freezes (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    freeze_id TEXT NOT NULL CHECK (octet_length(freeze_id) BETWEEN 1 AND 128),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('project', 'workstream', 'work', 'resource')),
    target_id TEXT NOT NULL CHECK (octet_length(target_id) BETWEEN 1 AND 512 AND length(btrim(target_id)) > 0),
    trigger_kind TEXT NOT NULL CHECK (
        trigger_kind IN ('unknown_external_effect', 'authority_change', 'contract_violation', 'manual')
    ),
    reason TEXT NOT NULL CHECK (octet_length(reason) BETWEEN 1 AND 2048 AND length(btrim(reason)) > 0),
    release_condition TEXT NOT NULL CHECK (
        octet_length(release_condition) BETWEEN 1 AND 2048 AND length(btrim(release_condition)) > 0
    ),
    frozen_by_actor_id TEXT NOT NULL CHECK (
        octet_length(frozen_by_actor_id) BETWEEN 1 AND 128 AND length(btrim(frozen_by_actor_id)) > 0
    ),
    frozen_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'unfrozen')),
    unfrozen_at TIMESTAMPTZ,
    unfrozen_by_actor_id TEXT,
    verification_receipt_json JSONB CHECK (
        verification_receipt_json IS NULL OR jsonb_typeof(verification_receipt_json) = 'object'
    ),
    version BIGINT NOT NULL DEFAULT 1 CHECK (version >= 1),
    PRIMARY KEY (tenant_id, project_id, freeze_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES awr_team.projects(tenant_id, id),
    CHECK (
        (status = 'active'
            AND unfrozen_at IS NULL
            AND unfrozen_by_actor_id IS NULL
            AND verification_receipt_json IS NULL)
        OR (status = 'unfrozen'
            AND unfrozen_at IS NOT NULL
            AND unfrozen_by_actor_id IS NOT NULL
            AND length(btrim(unfrozen_by_actor_id)) > 0
            AND verification_receipt_json IS NOT NULL)
    )
);
CREATE INDEX write_freezes_active_scope
    ON awr_team.write_freezes (tenant_id, project_id, status, scope_kind, target_id);

-- Homogeneous batch sharding manifests, single-writer shards, and deterministic
-- aggregation receipts (schema v73).
CREATE TABLE awr_team.batch_manifests (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    batch_id TEXT NOT NULL CHECK (octet_length(batch_id) BETWEEN 1 AND 128),
    parent_work_id TEXT NOT NULL CHECK (octet_length(parent_work_id) BETWEEN 1 AND 128),
    input_keys_json JSONB NOT NULL CHECK (
        jsonb_typeof(input_keys_json) = 'array' AND jsonb_array_length(input_keys_json) > 0
    ),
    input_manifest_digest TEXT NOT NULL CHECK (input_manifest_digest ~ '^[0-9a-f]{64}$'),
    shard_boundaries_json JSONB NOT NULL CHECK (
        jsonb_typeof(shard_boundaries_json) = 'array' AND jsonb_array_length(shard_boundaries_json) > 0
    ),
    concurrency_cap INT NOT NULL CHECK (concurrency_cap >= 1),
    stop_condition_json JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (
        jsonb_typeof(stop_condition_json) = 'object'
    ),
    state TEXT NOT NULL DEFAULT 'open' CHECK (
        state IN ('open', 'aggregating', 'verified', 'failed', 'frozen')
    ),
    manifest_version BIGINT NOT NULL DEFAULT 1 CHECK (manifest_version >= 1),
    created_by_actor_id TEXT NOT NULL CHECK (
        octet_length(created_by_actor_id) BETWEEN 1 AND 128 AND length(btrim(created_by_actor_id)) > 0
    ),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, batch_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES awr_team.projects(tenant_id, id)
);
CREATE INDEX batch_manifests_parent_work
    ON awr_team.batch_manifests (tenant_id, project_id, parent_work_id, state);

CREATE TABLE awr_team.batch_shards (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    batch_id TEXT NOT NULL CHECK (octet_length(batch_id) BETWEEN 1 AND 128),
    shard_id TEXT NOT NULL CHECK (octet_length(shard_id) BETWEEN 1 AND 128),
    shard_index INT NOT NULL CHECK (shard_index >= 0),
    input_keys_json JSONB NOT NULL CHECK (
        jsonb_typeof(input_keys_json) = 'array' AND jsonb_array_length(input_keys_json) > 0
    ),
    shard_input_digest TEXT NOT NULL CHECK (shard_input_digest ~ '^[0-9a-f]{64}$'),
    writer_generation BIGINT NOT NULL DEFAULT 0 CHECK (writer_generation >= 0),
    active_actor_id TEXT,
    active_client_id TEXT,
    active_session_id TEXT,
    state TEXT NOT NULL DEFAULT 'pending' CHECK (
        state IN ('pending', 'claimed', 'succeeded', 'failed', 'unknown')
    ),
    output_digest TEXT,
    output_keys_json JSONB CHECK (
        output_keys_json IS NULL OR jsonb_typeof(output_keys_json) = 'array'
    ),
    result_generation BIGINT CHECK (result_generation IS NULL OR result_generation >= 1),
    failure_reason TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, batch_id, shard_id),
    UNIQUE (tenant_id, project_id, batch_id, shard_index),
    FOREIGN KEY (tenant_id, project_id, batch_id)
        REFERENCES awr_team.batch_manifests(tenant_id, project_id, batch_id)
);
CREATE INDEX batch_shards_batch_state
    ON awr_team.batch_shards (tenant_id, project_id, batch_id, state, shard_index);

CREATE TABLE awr_team.batch_aggregations (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    aggregation_id TEXT NOT NULL CHECK (octet_length(aggregation_id) BETWEEN 1 AND 128),
    batch_id TEXT NOT NULL CHECK (octet_length(batch_id) BETWEEN 1 AND 128),
    manifest_digest_verified BOOLEAN NOT NULL,
    observed_input_digest TEXT NOT NULL CHECK (octet_length(observed_input_digest) BETWEEN 1 AND 128),
    omitted_keys_json JSONB NOT NULL CHECK (jsonb_typeof(omitted_keys_json) = 'array'),
    duplicate_keys_json JSONB NOT NULL CHECK (jsonb_typeof(duplicate_keys_json) = 'array'),
    stale_generation_rejections_json JSONB NOT NULL CHECK (
        jsonb_typeof(stale_generation_rejections_json) = 'array'
    ),
    passed BOOLEAN NOT NULL,
    receipt_digest TEXT NOT NULL CHECK (receipt_digest ~ '^[0-9a-f]{64}$'),
    verified_by_actor_id TEXT NOT NULL CHECK (
        octet_length(verified_by_actor_id) BETWEEN 1 AND 128 AND length(btrim(verified_by_actor_id)) > 0
    ),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, aggregation_id),
    FOREIGN KEY (tenant_id, project_id, batch_id)
        REFERENCES awr_team.batch_manifests(tenant_id, project_id, batch_id)
);
CREATE INDEX batch_aggregations_batch
    ON awr_team.batch_aggregations (tenant_id, project_id, batch_id, created_at DESC, aggregation_id DESC);

CREATE FUNCTION awr_team.keep_batch_aggregations() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'batch aggregation receipts are immutable';
END;
$$;
CREATE TRIGGER keep_batch_aggregations BEFORE UPDATE OR DELETE ON awr_team.batch_aggregations
    FOR EACH ROW EXECUTE FUNCTION awr_team.keep_batch_aggregations();

-- Additive decision-linked deprecation metadata on work contracts.
ALTER TABLE awr_team.work_contracts
    ADD COLUMN deprecation_decision_id TEXT,
    ADD COLUMN superseded_by_work_id TEXT;

-- Tenant/project isolation (FORCE so NOSUPERUSER NOBYPASSRLS app cannot bypass).
DO $$
DECLARE t TEXT;
BEGIN
    FOREACH t IN ARRAY ARRAY['write_freezes', 'batch_manifests', 'batch_shards', 'batch_aggregations']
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
        GRANT SELECT, INSERT, UPDATE ON awr_team.write_freezes TO awr_app;
        GRANT SELECT, INSERT, UPDATE ON awr_team.batch_manifests TO awr_app;
        GRANT SELECT, INSERT, UPDATE ON awr_team.batch_shards TO awr_app;
        GRANT SELECT, INSERT ON awr_team.batch_aggregations TO awr_app;
    END IF;
END $$;

UPDATE awr_team.schema_state SET version = 73 WHERE component = 'awr_team';
COMMIT;
