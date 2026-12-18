BEGIN;

-- Lesson staleness, confirmation, revocation metadata, and rule-publication link (schema v76).
ALTER TABLE awr_team.lessons
    ADD COLUMN confirmed_at TIMESTAMPTZ,
    ADD COLUMN recheck_required BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN recheck_reason TEXT CHECK (
        recheck_reason IS NULL
        OR (octet_length(recheck_reason) BETWEEN 1 AND 2048 AND length(btrim(recheck_reason)) > 0)
    ),
    ADD COLUMN paused_at TIMESTAMPTZ,
    ADD COLUMN revocation_reason TEXT CHECK (
        revocation_reason IS NULL
        OR (octet_length(revocation_reason) BETWEEN 1 AND 2048 AND length(btrim(revocation_reason)) > 0)
    ),
    ADD COLUMN promoted_rule_ref TEXT CHECK (
        promoted_rule_ref IS NULL
        OR (octet_length(promoted_rule_ref) BETWEEN 1 AND 256 AND length(btrim(promoted_rule_ref)) > 0)
    );

CREATE INDEX lessons_active_confirmed
    ON awr_team.lessons (
        tenant_id,
        project_id,
        stage,
        status,
        recheck_required,
        confirmed_at DESC NULLS LAST,
        id ASC
    );

-- PPD-031/032 four-stage lesson usage and outcome attribution.
-- Deduplicated per (work_id, lesson_id, lesson_version) while retaining prior disposition history.
CREATE TABLE awr_team.lesson_engagements (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    work_id TEXT NOT NULL CHECK (octet_length(work_id) BETWEEN 1 AND 128),
    lesson_id TEXT NOT NULL CHECK (octet_length(lesson_id) BETWEEN 1 AND 128),
    lesson_version BIGINT NOT NULL CHECK (lesson_version > 0),
    offer_token_digest TEXT CHECK (
        offer_token_digest IS NULL OR offer_token_digest ~ '^[0-9a-f]{64}$'
    ),
    delivered_at TIMESTAMPTZ,
    delivered_by_actor_id TEXT CHECK (
        delivered_by_actor_id IS NULL
        OR (octet_length(delivered_by_actor_id) BETWEEN 1 AND 128 AND length(btrim(delivered_by_actor_id)) > 0)
    ),
    disposition TEXT NOT NULL CHECK (
        disposition IN ('delivered', 'adopted', 'adjusted', 'not_applicable')
    ),
    action_ref TEXT CHECK (
        action_ref IS NULL
        OR (octet_length(action_ref) BETWEEN 1 AND 256 AND length(btrim(action_ref)) > 0)
    ),
    note TEXT CHECK (
        note IS NULL
        OR (octet_length(note) BETWEEN 1 AND 2048 AND length(btrim(note)) > 0)
    ),
    revision_history_json JSONB NOT NULL DEFAULT '[]'::jsonb CHECK (
        jsonb_typeof(revision_history_json) = 'array'
    ),
    outcome_status TEXT NOT NULL DEFAULT 'pending' CHECK (
        outcome_status IN ('pending', 'completed', 'reworked', 'failed', 'not_adopted')
    ),
    outcome_ref TEXT CHECK (
        outcome_ref IS NULL
        OR (octet_length(outcome_ref) BETWEEN 1 AND 256 AND length(btrim(outcome_ref)) > 0)
    ),
    outcome_version TEXT CHECK (
        outcome_version IS NULL
        OR (octet_length(outcome_version) BETWEEN 1 AND 256 AND length(btrim(outcome_version)) > 0)
    ),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, work_id, lesson_id, lesson_version),
    FOREIGN KEY (tenant_id, project_id, work_id)
        REFERENCES awr_team.work_items(tenant_id, project_id, id),
    FOREIGN KEY (tenant_id, project_id, lesson_id)
        REFERENCES awr_team.lessons(tenant_id, project_id, id)
);

CREATE INDEX lesson_engagements_lesson
    ON awr_team.lesson_engagements (tenant_id, project_id, lesson_id, lesson_version);

CREATE INDEX lesson_engagements_work
    ON awr_team.lesson_engagements (tenant_id, project_id, work_id, disposition);

-- Pilot-gated cross-project redacted lesson exports.
-- Redacted payloads strictly exclude work/session/author identifiers, raw code, chats, and customer names.
CREATE TABLE awr_team.lesson_cross_project_exports (
    export_id TEXT NOT NULL CHECK (
        octet_length(export_id) BETWEEN 1 AND 128 AND length(btrim(export_id)) > 0
    ),
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    source_project_id TEXT NOT NULL CHECK (octet_length(source_project_id) BETWEEN 1 AND 128),
    target_project_id TEXT NOT NULL CHECK (
        octet_length(target_project_id) BETWEEN 1 AND 128
        AND target_project_id <> source_project_id
    ),
    grant_id TEXT NOT NULL CHECK (
        octet_length(grant_id) BETWEEN 1 AND 128 AND length(btrim(grant_id)) > 0
    ),
    source_lesson_version BIGINT NOT NULL CHECK (source_lesson_version > 0),
    redacted_content_json JSONB NOT NULL CHECK (
        jsonb_typeof(redacted_content_json) = 'object'
    ),
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    revocation_reason TEXT CHECK (
        revocation_reason IS NULL
        OR (octet_length(revocation_reason) BETWEEN 1 AND 2048 AND length(btrim(revocation_reason)) > 0)
    ),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, export_id),
    FOREIGN KEY (tenant_id, source_project_id)
        REFERENCES awr_team.projects(tenant_id, id),
    FOREIGN KEY (tenant_id, target_project_id)
        REFERENCES awr_team.projects(tenant_id, id),
    CHECK (revoked_at IS NOT NULL OR revocation_reason IS NULL)
);

CREATE INDEX lesson_cross_project_exports_target
    ON awr_team.lesson_cross_project_exports (tenant_id, target_project_id, grant_id, expires_at);

CREATE INDEX lesson_cross_project_exports_source
    ON awr_team.lesson_cross_project_exports (tenant_id, source_project_id, export_id);

-- Tenant/project isolation (FORCE so NOSUPERUSER NOBYPASSRLS app cannot bypass).
ALTER TABLE awr_team.lesson_engagements ENABLE ROW LEVEL SECURITY;
ALTER TABLE awr_team.lesson_engagements FORCE ROW LEVEL SECURITY;
CREATE POLICY lesson_engagements_isolation ON awr_team.lesson_engagements
    USING (
        tenant_id = current_setting('awr.tenant_id', true)
        AND project_id = current_setting('awr.project_id', true)
    )
    WITH CHECK (
        tenant_id = current_setting('awr.tenant_id', true)
        AND project_id = current_setting('awr.project_id', true)
    );

ALTER TABLE awr_team.lesson_cross_project_exports ENABLE ROW LEVEL SECURITY;
ALTER TABLE awr_team.lesson_cross_project_exports FORCE ROW LEVEL SECURITY;
CREATE POLICY lesson_cross_project_exports_isolation ON awr_team.lesson_cross_project_exports
    USING (
        tenant_id = current_setting('awr.tenant_id', true)
        AND (
            source_project_id = current_setting('awr.project_id', true)
            OR target_project_id = current_setting('awr.project_id', true)
        )
    )
    WITH CHECK (
        tenant_id = current_setting('awr.tenant_id', true)
        AND source_project_id = current_setting('awr.project_id', true)
    );

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'awr_app') THEN
        GRANT SELECT, INSERT, UPDATE ON awr_team.lesson_engagements TO awr_app;
        GRANT SELECT, INSERT, UPDATE ON awr_team.lesson_cross_project_exports TO awr_app;
    END IF;
END $$;

UPDATE awr_team.schema_state SET version = 76 WHERE component = 'awr_team';
COMMIT;
