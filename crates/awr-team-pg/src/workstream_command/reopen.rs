//! Correct an accepted delivery without rewriting its contract or historical receipt.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub(super) session_id: String,
    pub(super) expected_session_version: String,
    expected_work_version: String,
    expected_completion_id: String,
    reason: String,
}

impl Request {
    pub(super) fn validate(&self) -> PgResult<()> {
        if version(&self.expected_work_version)? == 0
            || !identity(&self.expected_completion_id)
            || self.reason.trim().is_empty()
            || self.reason.len() > 4096
            || self.reason.contains('\0')
        {
            return Err(invalid());
        }
        Ok(())
    }
}

// The batched equivalent of LAST_REOPEN_SQL. A consumer can be in a different
// stream, so match events by project and join the result to authorized work only.
// Checkpoints store the project revision *before* their write. The first one
// after a reopen can therefore have observed_revision == reopened_at.
macro_rules! reopen_boundaries_sql {
    ($projects:literal) => {
        concat!("
    SELECT e.project_id, affected.work_id, max(e.project_revision) AS reopened_at
    FROM awr_team.events e
    CROSS JOIN LATERAL (
        SELECT e.work_id
        UNION ALL
        SELECT item->>'work_id' FROM jsonb_array_elements(e.payload_json->'reopened_consumers') item
    ) affected
    WHERE e.tenant_id=$1 AND e.event_type='delivery.reopen' AND e.project_id=", $projects, "
    GROUP BY e.project_id, affected.work_id")
    };
}
pub(crate) use reopen_boundaries_sql;

pub(crate) const REOPEN_BOUNDARIES_SQL: &str = reopen_boundaries_sql!("$2");

pub(crate) const LAST_REOPEN_SQL: &str = "SELECT max(project_revision) FROM awr_team.events
         WHERE tenant_id=$1 AND project_id=$2 AND event_type='delivery.reopen'
           AND (work_id=$3 OR payload_json->'reopened_consumers' @>
             jsonb_build_array(jsonb_build_object('work_id',$3::text)))";

// Project events outlive the idempotency window. A dependent may have been
// reopened by its provider, in which case the event belongs to the provider.
pub(crate) async fn last_reopen(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<Option<i64>> {
    Ok(tx
        .query_one(LAST_REOPEN_SQL, &[&tenant, &project, &work])
        .await?
        .get(0))
}

pub(crate) async fn require_after_reopen(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    execution: Option<&str>,
    evidence: &str,
    round: Option<&str>,
) -> PgResult<()> {
    let Some(boundary) = last_reopen(tx, tenant, project, work).await? else {
        return Ok(());
    };
    // Manual confirmations without an execution retain their existing policy.
    // If an execution is cited, it must be a new successful execution.

    let valid: bool = tx.query_one(
        "WITH fresh AS (
            SELECT project_revision AS rev,event_type AS kind,payload_json AS body
            FROM awr_team.events WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND project_revision>$4
              AND event_type IN ('execution.prepare','evidence.recorded','review.opened')
         )
         SELECT EXISTS(
            SELECT 1 FROM fresh e
            WHERE e.kind='evidence.recorded' AND e.body->>'evidence_id'=$6
              AND e.body->>'execution_id' IS NOT DISTINCT FROM $5::text
              AND ($5::text IS NULL OR EXISTS (
                  SELECT 1 FROM fresh x JOIN awr_team.executions a
                    ON a.tenant_id=$1 AND a.project_id=$2 AND a.work_id=$3 AND a.id=$5
                  WHERE x.kind='execution.prepare' AND x.body->>'execution_id'=$5
                    AND x.rev<e.rev AND a.scope_id='main' AND a.state='succeeded'))
              AND ($7::text IS NULL OR EXISTS(
                 SELECT 1 FROM fresh r WHERE r.kind='review.opened' AND r.rev>e.rev
                   AND r.body->>'round_id'=$7 AND r.body->>'evidence_id'=$6)))",
        &[&tenant,&project,&work,&boundary,&execution,&evidence,&round],
    ).await?.get(0);
    if !valid {
        return Err(PgError::EvidenceInvalid);
    }
    Ok(())
}

async fn require_settled(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<()> {
    claims::require_resolved_effects(tx, tenant, project, work).await?;
    executions::require_clear_of_selective_blocks(tx, tenant, project, work).await?;
    let pending:bool=tx.query_one(
        "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_integration_intents
              WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state IN ('prepared','leased','dispatched','unknown'))
         OR EXISTS(SELECT 1 FROM awr_team.delivery_source_cursors c JOIN awr_team.delivery_source_publications p
              ON (p.tenant_id,p.project_id,p.id)=(c.tenant_id,c.project_id,c.pending_publication_id)
              WHERE c.tenant_id=$1 AND c.project_id=$2 AND p.work_id=$3)
         OR EXISTS(SELECT 1 FROM awr_team.team_handoffs
              WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND status IN ('proposed','inspected'))
         OR EXISTS(SELECT 1 FROM awr_team.review_rounds
              WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='open')",
        &[&tenant,&project,&work],
    ).await?.get(0);
    if pending {
        return Err(PgError::ResourceConflict);
    }
    Ok(())
}

async fn retire_selection(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<()> {
    require_settled(tx, tenant, project, work).await?;
    // A completed job may still have an unexpired claim. Retire both the
    // lease and the fence so no earlier selection can authorize new effects.
    tx.execute("UPDATE awr_team.claims SET state='revoked',lease_version=lease_version+1
                WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3 AND state='active'",
                &[&tenant,&project,&work]).await?;
    tx.execute(
        "UPDATE awr_team.work_runtime SET last_fence=last_fence+1
                WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
        &[&tenant, &project, &work],
    )
    .await?;
    tx.execute("UPDATE awr_team.pr_deliveries SET state='invalidated',invalidation_reason='delivery_reopened'
                WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'",
                &[&tenant,&project,&work]).await?;
    Ok(())
}

pub(super) async fn apply(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    request: Request,
) -> PgResult<Applied> {
    let work = &command.work_id;
    let row=tx.query_opt(
        "UPDATE awr_team.work_runtime w SET state='unclaimed',selected_completion_id=NULL,work_version=work_version+1
         WHERE w.tenant_id=$1 AND w.project_id=$2 AND w.scope_id='main' AND w.work_id=$3
           AND w.state='completed' AND w.work_version=$4 AND w.selected_completion_id=$5
           AND EXISTS (SELECT 1 FROM awr_team.completion_receipts r
             WHERE (r.tenant_id,r.project_id,r.scope_id,r.work_id,r.id)=(w.tenant_id,w.project_id,w.scope_id,w.work_id,w.selected_completion_id)
               AND r.contract_hash=$6)
         RETURNING work_version",
        &[&tenant,&project,work,&version(&request.expected_work_version)?,&request.expected_completion_id,&command.expected_contract_hash],
    ).await?.ok_or(PgError::PreconditionsChanged)?;
    let next: i64 = row.get(0);
    retire_selection(tx, tenant, project, work).await?;
    let reopened =
        crate::SourceStore::withdraw_selection_in_tx(tx, tenant, project, auth, command).await?;
    Ok(Applied {
        data: json!({"work_id":work, "previous_completion_id":request.expected_completion_id,
            "state":"unclaimed", "work_version":next.to_string(), "reason":request.reason,
            "reopened_consumers":reopened, "history_retained":true, "execution_authorized":false}),
        preceding_events: vec![],
    })
}

// Re-resolve the same grant in the consumer's scope. Never combine two
// separate delegations to withdraw an upstream and edit its consumers.
pub(crate) async fn check_consumer(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    consumer: &str,
    completed: bool,
) -> PgResult<()> {
    let (binding, _) = work_binding(tx, tenant, project, auth, consumer).await?;
    crate::delegation_auth::require_correction_scope(
        tx,
        auth,
        project,
        command.args["session_id"].as_str(),
        consumer,
        binding.workstream_id,
    )
    .await?;
    authorize_command(
        auth,
        binding.workstream_id,
        consumer,
        &command.op,
        CommandAuthPhase::Effect,
    )?;
    let hash: String = tx
        .query_one(
            "SELECT contract_hash FROM awr_team.work_contracts
        WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &auth.snapshot, &consumer],
        )
        .await?
        .get(0);
    checked_command_contract(
        tx,
        auth,
        binding.workstream_id,
        consumer,
        &hash,
        &command.op,
        &command.args,
    )
    .await?;
    if completed {
        retire_selection(tx, tenant, project, consumer).await?;
    } else {
        require_settled(tx, tenant, project, consumer).await?;
    }
    Ok(())
}
