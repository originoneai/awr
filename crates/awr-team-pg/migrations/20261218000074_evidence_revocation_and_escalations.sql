BEGIN;

-- Additive evidence revocation metadata (schema v74).
-- Evidence rows are never deleted; revoking an evidence item marks its status
-- as 'revoked' monotonically while preserving full immutable history.
ALTER TABLE awr_team.evidence
    ADD COLUMN status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'revoked')),
    ADD COLUMN revoked_at TIMESTAMPTZ,
    ADD COLUMN revoked_by_actor_id TEXT,
    ADD COLUMN revoked_reason TEXT;

ALTER TABLE awr_team.evidence
    ADD CONSTRAINT evidence_revocation_shape CHECK (
        (status = 'active'
            AND revoked_at IS NULL
            AND revoked_by_actor_id IS NULL
            AND revoked_reason IS NULL)
        OR (status = 'revoked'
            AND revoked_at IS NOT NULL
            AND revoked_by_actor_id IS NOT NULL
            AND octet_length(revoked_by_actor_id) BETWEEN 1 AND 128
            AND length(btrim(revoked_by_actor_id)) > 0
            AND revoked_reason IS NOT NULL
            AND octet_length(revoked_reason) BETWEEN 1 AND 2048
            AND length(btrim(revoked_reason)) > 0)
    );

CREATE FUNCTION awr_team.keep_evidence_revocation_monotonic() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.status = 'revoked' AND (
        NEW.status <> 'revoked'
        OR NEW.revoked_at IS DISTINCT FROM OLD.revoked_at
        OR NEW.revoked_by_actor_id IS DISTINCT FROM OLD.revoked_by_actor_id
        OR NEW.revoked_reason IS DISTINCT FROM OLD.revoked_reason
    ) THEN
        RAISE EXCEPTION 'revoked evidence status is immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER keep_evidence_revocation_monotonic
    BEFORE UPDATE ON awr_team.evidence
    FOR EACH ROW EXECUTE FUNCTION awr_team.keep_evidence_revocation_monotonic();

-- Narrow revocation entry point so the app role keeps table-level UPDATE/DELETE
-- revoked on awr_team.evidence while being able to transition a single row from
-- 'active' to 'revoked' strictly within its bound (awr.tenant_id, awr.project_id) scope.
CREATE FUNCTION awr_team.revoke_evidence_row(
    p_tenant_id TEXT,
    p_project_id TEXT,
    p_evidence_id TEXT,
    p_actor_id TEXT,
    p_reason TEXT
) RETURNS TABLE (
    out_work_id TEXT,
    out_bundle_hash TEXT,
    out_status TEXT,
    out_revoked_at TIMESTAMPTZ,
    out_revoked_by_actor_id TEXT,
    out_revoked_reason TEXT,
    out_already_revoked BOOLEAN
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    v_row awr_team.evidence%ROWTYPE;
BEGIN
    IF p_tenant_id IS NULL OR length(btrim(p_tenant_id)) = 0
       OR p_project_id IS NULL OR length(btrim(p_project_id)) = 0
       OR current_setting('awr.tenant_id', true) IS DISTINCT FROM p_tenant_id
       OR current_setting('awr.project_id', true) IS DISTINCT FROM p_project_id THEN
        RAISE EXCEPTION 'evidence revocation scope mismatch' USING ERRCODE = '42501';
    END IF;

    SELECT * INTO v_row
      FROM awr_team.evidence
     WHERE tenant_id = p_tenant_id
       AND project_id = p_project_id
       AND id = p_evidence_id
     FOR UPDATE;

    IF NOT FOUND THEN
        RETURN;
    END IF;

    IF v_row.status = 'revoked' THEN
        RETURN QUERY SELECT
            v_row.work_id,
            v_row.digest,
            v_row.status,
            v_row.revoked_at,
            v_row.revoked_by_actor_id,
            v_row.revoked_reason,
            TRUE;
        RETURN;
    END IF;

    UPDATE awr_team.evidence
       SET status = 'revoked',
           revoked_at = clock_timestamp(),
           revoked_by_actor_id = p_actor_id,
           revoked_reason = p_reason
     WHERE tenant_id = p_tenant_id
       AND project_id = p_project_id
       AND id = p_evidence_id
    RETURNING
        awr_team.evidence.work_id,
        awr_team.evidence.digest,
        awr_team.evidence.status,
        awr_team.evidence.revoked_at,
        awr_team.evidence.revoked_by_actor_id,
        awr_team.evidence.revoked_reason,
        FALSE
    INTO
        out_work_id,
        out_bundle_hash,
        out_status,
        out_revoked_at,
        out_revoked_by_actor_id,
        out_revoked_reason,
        out_already_revoked;

    RETURN NEXT;
END;
$$;

-- Structured rework escalations (schema v74).
-- Reaching the rework cap opens a structured escalation record instead of
-- allowing unbounded rework loops or auto-passing the work.
CREATE TABLE awr_team.rework_escalations (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    escalation_id TEXT NOT NULL CHECK (octet_length(escalation_id) BETWEEN 1 AND 128),
    work_id TEXT NOT NULL CHECK (octet_length(work_id) BETWEEN 1 AND 128),
    governance_binding TEXT NOT NULL DEFAULT '' CHECK (octet_length(governance_binding) <= 256),
    rejected_rounds INT NOT NULL CHECK (rejected_rounds >= 1),
    rework_limit INT NOT NULL CHECK (rework_limit >= 0),
    dispute_summary TEXT NOT NULL CHECK (
        octet_length(dispute_summary) BETWEEN 1 AND 4096 AND length(btrim(dispute_summary)) > 0
    ),
    choices_json JSONB NOT NULL DEFAULT '["reduce_scope", "increase_budget", "pause_or_cancel"]'::jsonb CHECK (
        jsonb_typeof(choices_json) = 'array' AND jsonb_array_length(choices_json) > 0
    ),
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved')),
    chosen_option TEXT CHECK (
        chosen_option IS NULL OR chosen_option IN ('reduce_scope', 'increase_budget', 'pause_or_cancel')
    ),
    decision_note TEXT,
    decided_by_actor_id TEXT,
    decided_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, escalation_id),
    FOREIGN KEY (tenant_id, project_id, work_id)
        REFERENCES awr_team.work_items(tenant_id, project_id, id),
    CHECK (
        (status = 'open'
            AND chosen_option IS NULL
            AND decision_note IS NULL
            AND decided_by_actor_id IS NULL
            AND decided_at IS NULL)
        OR (status = 'resolved'
            AND chosen_option IN ('reduce_scope', 'increase_budget', 'pause_or_cancel')
            AND decision_note IS NOT NULL
            AND octet_length(decision_note) BETWEEN 1 AND 4096
            AND length(btrim(decision_note)) > 0
            AND decided_by_actor_id IS NOT NULL
            AND octet_length(decided_by_actor_id) BETWEEN 1 AND 128
            AND length(btrim(decided_by_actor_id)) > 0
            AND decided_at IS NOT NULL)
    )
);

CREATE INDEX rework_escalations_work_status
    ON awr_team.rework_escalations (tenant_id, project_id, work_id, status);

CREATE UNIQUE INDEX rework_escalations_one_open_per_binding
    ON awr_team.rework_escalations (tenant_id, project_id, work_id, governance_binding)
    WHERE status = 'open';

-- File-level re-review delta scope on review_rounds (schema v74).
ALTER TABLE awr_team.review_rounds
    ADD COLUMN changed_files_json JSONB CHECK (
        changed_files_json IS NULL OR jsonb_typeof(changed_files_json) = 'array'
    );

-- Tenant/project isolation (FORCE so NOSUPERUSER NOBYPASSRLS app cannot bypass).
ALTER TABLE awr_team.rework_escalations ENABLE ROW LEVEL SECURITY;
ALTER TABLE awr_team.rework_escalations FORCE ROW LEVEL SECURITY;
CREATE POLICY rework_escalations_isolation ON awr_team.rework_escalations
    USING (tenant_id = current_setting('awr.tenant_id', true)
       AND project_id = current_setting('awr.project_id', true))
    WITH CHECK (tenant_id = current_setting('awr.tenant_id', true)
       AND project_id = current_setting('awr.project_id', true));

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'awr_app') THEN
        GRANT SELECT, INSERT, UPDATE ON awr_team.rework_escalations TO awr_app;
        GRANT EXECUTE ON FUNCTION awr_team.revoke_evidence_row(TEXT, TEXT, TEXT, TEXT, TEXT) TO awr_app;
    END IF;
END $$;

UPDATE awr_team.schema_state SET version = 74 WHERE component = 'awr_team';
COMMIT;
