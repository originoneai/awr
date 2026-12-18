BEGIN;

-- Operation receipt retention and scoped cross-client attribution (schema v72).
-- Additive columns only; existing rows retain defaults without backfilling
-- synthetic historical events.
ALTER TABLE awr_team.operations
    ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    ADD COLUMN expires_at TIMESTAMPTZ DEFAULT (clock_timestamp() + interval '7 days'),
    ADD COLUMN author_person_id TEXT;

CREATE INDEX operations_expires_at
    ON awr_team.operations (tenant_id, project_id, expires_at);

CREATE INDEX operations_author_person_request
    ON awr_team.operations (tenant_id, project_id, author_person_id, request_id)
    WHERE author_person_id IS NOT NULL;

ALTER TABLE awr_team.planning_command_receipts
    ADD COLUMN expires_at TIMESTAMPTZ DEFAULT (clock_timestamp() + interval '7 days');

ALTER TABLE awr_team.delivery_sync_requests
    ADD COLUMN expires_at TIMESTAMPTZ DEFAULT (clock_timestamp() + interval '7 days');

UPDATE awr_team.schema_state SET version = 72 WHERE component = 'awr_team';
COMMIT;
