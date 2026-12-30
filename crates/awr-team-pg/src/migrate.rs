use crate::error::{PgError, PgResult};
use tokio_postgres::Client;

pub const EXPECTED_SCHEMA_VERSION: i32 = 78;
const MIGRATIONS: &[(&str, i32)] = &[
    (include_str!("../migrations/20260917000001_init.sql"), 1),
    (
        include_str!("../migrations/20260918000002_session_wait.sql"),
        2,
    ),
    (
        include_str!("../migrations/20260918000003_graph_resources.sql"),
        3,
    ),
    (
        include_str!("../migrations/20260918000004_execution_protocol.sql"),
        4,
    ),
    (
        include_str!("../migrations/20260918000005_review_completion.sql"),
        5,
    ),
    (
        include_str!("../migrations/20260918000006_import_restore.sql"),
        6,
    ),
    (
        include_str!("../migrations/20260919000007_completion_integrity.sql"),
        7,
    ),
    (
        include_str!("../migrations/20260920000008_execution_result_binding.sql"),
        8,
    ),
    (
        include_str!("../migrations/20260920000009_import_integrity.sql"),
        9,
    ),
    (
        include_str!("../migrations/20260921000010_workstreams.sql"),
        10,
    ),
    (
        include_str!("../migrations/20260921000011_workstream_claims.sql"),
        11,
    ),
    (
        include_str!("../migrations/20260921000012_workstream_executions.sql"),
        12,
    ),
    (
        include_str!("../migrations/20260921000013_workstream_execution_authority.sql"),
        13,
    ),
    (
        include_str!("../migrations/20260921000014_operator_access.sql"),
        14,
    ),
    (
        include_str!("../migrations/20260922000015_history_migrations.sql"),
        15,
    ),
    (
        include_str!("../migrations/20260922000016_backup_operations.sql"),
        16,
    ),
    (
        include_str!("../migrations/20260922000017_operator_quarantines.sql"),
        17,
    ),
    (
        include_str!("../migrations/20260922000018_execution_attributions.sql"),
        18,
    ),
    (
        include_str!("../migrations/20260922000019_responsibility.sql"),
        19,
    ),
    (
        include_str!("../migrations/20260922000020_project_admin_access.sql"),
        20,
    ),
    (
        include_str!("../migrations/20260922000021_planning_drafts.sql"),
        21,
    ),
    (
        include_str!("../migrations/20260922000022_execution_resource_bounds.sql"),
        22,
    ),
    (
        include_str!("../migrations/20260922000023_agent_authorization.sql"),
        23,
    ),
    (
        include_str!("../migrations/20260922000024_team_handoff.sql"),
        24,
    ),
    (
        include_str!("../migrations/20260923000025_review_person_independence.sql"),
        25,
    ),
    (
        include_str!("../migrations/20260923000026_delivery_deps.sql"),
        26,
    ),
    (
        include_str!("../migrations/20260923000027_selective_invalidation.sql"),
        27,
    ),
    (
        include_str!("../migrations/20260923000028_planning_writeback.sql"),
        28,
    ),
    (
        include_str!("../migrations/20260923000029_planning_mcp_ops.sql"),
        29,
    ),
    (
        include_str!("../migrations/20260923000030_pr_delivery_review.sql"),
        30,
    ),
    (
        include_str!("../migrations/20260923000031_ops_audit.sql"),
        31,
    ),
    (
        include_str!("../migrations/20260925000032_project_credentials.sql"),
        32,
    ),
    (
        include_str!("../migrations/20260925000033_request_audit.sql"),
        33,
    ),
    (
        include_str!("../migrations/20260926000034_session_feedback.sql"),
        34,
    ),
    (
        include_str!("../migrations/20260926000035_agent_review.sql"),
        35,
    ),
    (
        include_str!("../migrations/20260926000036_agent_completion.sql"),
        36,
    ),
    (
        include_str!("../migrations/20261005000037_member_identity.sql"),
        37,
    ),
    (
        include_str!("../migrations/20261005000038_business_roles.sql"),
        38,
    ),
    (
        include_str!("../migrations/20261005000039_assignment_grant.sql"),
        39,
    ),
    (
        include_str!("../migrations/20261005000040_responsibility_request_hash.sql"),
        40,
    ),
    (
        include_str!("../migrations/20261005000041_execution_settlement.sql"),
        41,
    ),
    (
        include_str!("../migrations/20261005000042_execution_recovery_cause.sql"),
        42,
    ),
    (
        include_str!("../migrations/20261006000043_delivery_sync.sql"),
        43,
    ),
    (
        include_str!("../migrations/20261006000044_delivery_source_publisher.sql"),
        44,
    ),
    (
        include_str!("../migrations/20261006000045_delivery_sync_pump.sql"),
        45,
    ),
    (
        include_str!("../migrations/20261006000046_delivery_integration.sql"),
        46,
    ),
    (
        include_str!("../migrations/20261007000047_simulated_member_review.sql"),
        47,
    ),
    (
        include_str!("../migrations/20261007000048_simulated_member_completion.sql"),
        48,
    ),
    (
        include_str!("../migrations/20261007000049_acceptance_source_sync.sql"),
        49,
    ),
    (
        include_str!("../migrations/20261008000050_delivery_credential_requests.sql"),
        50,
    ),
    (
        include_str!("../migrations/20261008000051_workstream_artifact_exports.sql"),
        51,
    ),
    (
        include_str!("../migrations/20261008000052_workstream_artifact_adoptions.sql"),
        52,
    ),
    (
        include_str!("../migrations/20261008000053_planning_writeback_intent.sql"),
        53,
    ),
    (
        include_str!("../migrations/20261009000054_late_workspace_reports.sql"),
        54,
    ),
    (
        include_str!("../migrations/20261010000055_delivery_source_locator.sql"),
        55,
    ),
    (
        include_str!("../migrations/20261030000056_work_governance.sql"),
        56,
    ),
    (
        include_str!("../migrations/20261030000057_review_governance_binding.sql"),
        57,
    ),
    (
        include_str!("../migrations/20261030000058_review_findings.sql"),
        58,
    ),
    (
        include_str!("../migrations/20261103000059_task_definition_cancelled.sql"),
        59,
    ),
    (
        include_str!("../migrations/20261108000060_delivery_route_templates.sql"),
        60,
    ),
    (
        include_str!("../migrations/20261115000061_ordinary_decisions.sql"),
        61,
    ),
    (
        include_str!("../migrations/20261115000062_project_directory.sql"),
        62,
    ),
    (
        include_str!("../migrations/20261115000063_planning_rejections.sql"),
        63,
    ),
    (
        include_str!("../migrations/20261115000064_project_period_updates.sql"),
        64,
    ),
    (
        include_str!("../migrations/20261119000065_project_update_fact_snapshots.sql"),
        65,
    ),
    (
        include_str!("../migrations/20261119000066_portfolio_read_policies.sql"),
        66,
    ),
    (include_str!("../migrations/20261122000067_lessons.sql"), 67),
    (
        include_str!("../migrations/20261122000068_credential_client_name.sql"),
        68,
    ),
    (
        include_str!("../migrations/20261123000070_review_requested_reviewer.sql"),
        70,
    ),
    (
        include_str!("../migrations/20261206000071_durable_outbox_web_sessions.sql"),
        71,
    ),
    (
        include_str!("../migrations/20261218000072_operation_receipt_retention.sql"),
        72,
    ),
    (
        include_str!("../migrations/20261218000073_freezes_batches_and_history.sql"),
        73,
    ),
    (
        include_str!("../migrations/20261218000074_evidence_revocation_and_escalations.sql"),
        74,
    ),
    (
        include_str!("../migrations/20261218000075_delivery_releases_and_webhooks.sql"),
        75,
    ),
    (
        include_str!("../migrations/20261218000076_lesson_engagements_and_staleness.sql"),
        76,
    ),
    (
        include_str!("../migrations/20261221000077_caller_followup_receipts.sql"),
        77,
    ),
    (
        include_str!("../migrations/20261230000078_planning_member_policy.sql"),
        78,
    ),
];

pub async fn migrate(client: &Client) -> PgResult<()> {
    let current = schema_version(client).await?;
    if let Some(version) = current {
        if version > EXPECTED_SCHEMA_VERSION {
            return Err(PgError::SchemaIncompatible(format!(
                "schema version {version}, expected {EXPECTED_SCHEMA_VERSION}"
            )));
        }
        if version == EXPECTED_SCHEMA_VERSION {
            return Ok(());
        }
    }
    for (sql, version) in MIGRATIONS {
        if current.unwrap_or(0) >= *version {
            continue;
        }
        client.batch_execute(sql).await?;
    }
    check_schema(client).await
}

async fn schema_version(client: &Client) -> PgResult<Option<i32>> {
    match client
        .query_opt(
            "SELECT version FROM awr_team.schema_state WHERE component='awr_team'",
            &[],
        )
        .await
    {
        Ok(Some(row)) => Ok(Some(row.get(0))),
        Ok(None) => Ok(None),
        // Only an absent schema/table means "not initialized". Other read
        // errors (for example revoked SELECT) must surface as themselves,
        // not be misreported as a missing database (CR #36 P2-1).
        Err(error) => {
            if error
                .as_db_error()
                .map(|db| *db.code() == tokio_postgres::error::SqlState::UNDEFINED_TABLE)
                .unwrap_or(false)
            {
                Ok(None)
            } else {
                Err(PgError::Db(error))
            }
        }
    }
}

pub async fn check_schema(client: &Client) -> PgResult<()> {
    match schema_version(client).await? {
        Some(version) if version == EXPECTED_SCHEMA_VERSION => Ok(()),
        Some(version) => Err(PgError::SchemaIncompatible(format!(
            "schema version {version}, expected {EXPECTED_SCHEMA_VERSION}"
        ))),
        None => Err(PgError::SchemaIncompatible(
            "schema_state missing; refuse to treat an empty or half-migrated database as ready"
                .into(),
        )),
    }
}
