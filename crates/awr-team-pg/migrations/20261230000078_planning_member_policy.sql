BEGIN;

-- Preserve the initial request separately from permissions that can only
-- tighten on later edits. Legacy candidates still carry the original policy.
ALTER TABLE awr_team.planning_candidates
    ADD COLUMN requested_allow_self_approve_ordinary BOOLEAN;

-- Bind each new revision to its editor at the time of the change. Historical
-- rows retain their original account evidence without inventing a member.
ALTER TABLE awr_team.planning_candidate_history
    ADD COLUMN editor_person_id TEXT,
    ADD COLUMN edit_request_id TEXT;

UPDATE awr_team.schema_state SET version = 78 WHERE component = 'awr_team';

COMMIT;
