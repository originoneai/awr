BEGIN;

-- Distinguish follow-up caller observations from the single root caller_asserted
-- report while preserving all attributed observations verbatim (schema v77).
ALTER TABLE awr_team.execution_receipts
    DROP CONSTRAINT IF EXISTS execution_receipts_receipt_kind_check;

ALTER TABLE awr_team.execution_receipts
    ADD CONSTRAINT execution_receipts_receipt_kind_check
    CHECK (receipt_kind IN (
        'caller_asserted',
        'caller_observation',
        'trusted_executor',
        'reconcile'
    ));

UPDATE awr_team.schema_state SET version = 77 WHERE component = 'awr_team';

COMMIT;
