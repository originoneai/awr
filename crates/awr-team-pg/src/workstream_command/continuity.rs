//! A new conversation or workstream does not settle an assistant's last task.
use super::*;

// Execution provenance survives lease expiry and source changes. For coordination
// alone, count only live claims on the current binding. A recorded wait can park
// that lease, but cannot clear unresolved effects or an unknown reservation.
const UNSETTLED: &str = "
    SELECT e.work_id,e.session_id FROM awr_team.executions e
    WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.scope_id='main'
      AND e.executor_actor_id=$3 AND e.executor_client_id=$4
      AND e.state NOT IN ('succeeded','failed','cancelled')
    UNION ALL
    SELECT c.work_id,c.session_id FROM awr_team.claims c
    JOIN awr_team.sessions s ON (s.tenant_id,s.project_id,s.id)=(c.tenant_id,c.project_id,c.session_id)
    JOIN awr_team.work_runtime r ON (r.tenant_id,r.project_id,r.scope_id,r.work_id)
      =(c.tenant_id,c.project_id,c.scope_id,c.work_id)
    JOIN awr_team.workstream_snapshot_ownership o ON (o.tenant_id,o.project_id,o.scope_id,o.work_id)
      =(c.tenant_id,c.project_id,c.scope_id,c.work_id)
    WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.scope_id='main'
      AND c.actor_id=$3 AND s.actor_id=$3 AND s.client_id=$4
      AND c.coordinator_epoch=$5 AND o.snapshot_id=$6
      AND c.workstream_id=o.workstream_id AND c.ownership_version=o.ownership_version
      AND c.state='active' AND c.expires_at>clock_timestamp() AND c.fence=r.last_fence
      AND r.selected_completion_id IS NULL AND r.state NOT IN ('completed','cancelled','archived')
      AND (r.recovery_blocked OR EXISTS (
        SELECT 1 FROM awr_team.resource_reservations rr
        WHERE rr.tenant_id=c.tenant_id AND rr.project_id=c.project_id
          AND rr.work_id=c.work_id AND rr.state='unknown'
      ))";

const PENDING: &str = "
    SELECT e.work_id,e.session_id FROM awr_team.executions e
    WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.scope_id='main'
      AND e.executor_actor_id=$3 AND e.executor_client_id=$4
      AND e.state NOT IN ('succeeded','failed','cancelled')
    UNION ALL
    SELECT c.work_id,c.session_id FROM awr_team.claims c
    JOIN awr_team.sessions s ON (s.tenant_id,s.project_id,s.id)=(c.tenant_id,c.project_id,c.session_id)
    JOIN awr_team.work_runtime r ON (r.tenant_id,r.project_id,r.scope_id,r.work_id)
      =(c.tenant_id,c.project_id,c.scope_id,c.work_id)
    JOIN awr_team.workstream_snapshot_ownership o ON (o.tenant_id,o.project_id,o.scope_id,o.work_id)
      =(c.tenant_id,c.project_id,c.scope_id,c.work_id)
    WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.scope_id='main'
      AND c.actor_id=$3 AND s.actor_id=$3 AND s.client_id=$4
      AND c.coordinator_epoch=$5 AND o.snapshot_id=$6
      AND c.workstream_id=o.workstream_id AND c.ownership_version=o.ownership_version
      AND c.state='active' AND c.expires_at>clock_timestamp() AND c.fence=r.last_fence
      AND r.selected_completion_id IS NULL AND r.state NOT IN ('completed','cancelled','archived')
      AND (r.recovery_blocked OR NOT EXISTS (
        SELECT 1 FROM awr_team.wait_items w
        WHERE w.tenant_id=c.tenant_id AND w.project_id=c.project_id AND w.work_id=c.work_id
          AND w.session_id=c.session_id AND w.state='open' AND w.created_at>=c.acquired_at
      ) OR EXISTS (
        SELECT 1 FROM awr_team.resource_reservations rr
        WHERE rr.tenant_id=c.tenant_id AND rr.project_id=c.project_id
          AND rr.work_id=c.work_id AND rr.state='unknown'
      ))";

/// Even an explicit `parallel_intent` channel cannot proceed while the caller
/// still owns an unsettled execution, recovery block, or unknown reservation on
/// another work item.
pub(super) async fn require_no_unsettled_effects(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
) -> PgResult<()> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM ({UNSETTLED}) p WHERE p.work_id<>$7)");
    let row = tx
        .query_one(
            &sql,
            &[
                &tenant,
                &project,
                &auth.actor_id,
                &auth.client_id,
                &auth.epoch,
                &auth.snapshot,
                &work,
            ],
        )
        .await?;
    if row.get::<_, bool>(0) {
        return Err(PgError::PriorWorkPending);
    }
    Ok(())
}

/// Execution prepare/start continuity check: permits concurrent execution on a
/// work item whose current live claim was explicitly admitted with a disjoint
/// `parallel_intent`, while still rejecting unsettled effects or unopted switches.
pub(super) async fn require_clear_for_execution(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
) -> PgResult<()> {
    require_no_unsettled_effects(tx, tenant, project, auth, work).await?;
    let live_claim = tx
        .query_opt(
            "SELECT c.id FROM awr_team.claims c
             JOIN awr_team.sessions s
               ON s.tenant_id=c.tenant_id AND s.project_id=c.project_id AND s.id=c.session_id
             JOIN awr_team.work_runtime r
               ON r.tenant_id=c.tenant_id AND r.project_id=c.project_id
              AND r.scope_id=c.scope_id AND r.work_id=c.work_id
             WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.scope_id='main' AND c.work_id=$3
               AND c.actor_id=$4 AND s.client_id=$5 AND c.state='active'
               AND c.expires_at>clock_timestamp() AND c.fence=r.last_fence
             ORDER BY c.fence DESC LIMIT 1",
            &[&tenant, &project, &work, &auth.actor_id, &auth.client_id],
        )
        .await?
        .map(|row| row.get::<_, String>(0));
    if let Some(claim_id) = live_claim {
        if let Some(intent) =
            super::claims::load_claim_parallel_intent(tx, tenant, project, work, &claim_id).await?
        {
            super::claims::require_scope_disjoint_for_work(
                tx,
                tenant,
                project,
                auth,
                work,
                Some(&intent),
            )
            .await?;
            return Ok(());
        }
    }
    require_clear(tx, tenant, project, auth, work).await
}

/// Detect whether this `(actor_id, client_id)` previously released a claim on
/// another unfinished work item without saving any post-claim checkpoint or
/// proposing a handoff. Callers may warn or enforce cleanly without leaking
/// cross-workstream IDs.
pub(super) async fn has_uncheckpointed_released_claim(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
) -> PgResult<bool> {
    let exists: bool = tx
        .query_one(
            "SELECT EXISTS(
                SELECT 1 FROM awr_team.claims c
                JOIN awr_team.sessions s
                  ON s.tenant_id=c.tenant_id AND s.project_id=c.project_id AND s.id=c.session_id
                JOIN awr_team.work_runtime r
                  ON r.tenant_id=c.tenant_id AND r.project_id=c.project_id
                 AND r.scope_id=c.scope_id AND r.work_id=c.work_id
                WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.scope_id='main'
                  AND c.work_id<>$6
                  AND c.actor_id=$3 AND s.actor_id=$3 AND s.client_id=$4
                  AND c.coordinator_epoch=$5
                  AND c.state='released' AND c.fence=r.last_fence
                  AND r.selected_completion_id IS NULL
                  AND r.state NOT IN ('completed','cancelled','archived')
                  AND NOT EXISTS (
                      SELECT 1 FROM awr_team.checkpoints cp
                      WHERE cp.tenant_id=c.tenant_id AND cp.project_id=c.project_id
                        AND cp.session_id=c.session_id AND cp.created_at>=c.acquired_at
                  )
                  AND NOT EXISTS (
                      SELECT 1 FROM awr_team.team_handoffs h
                      WHERE h.tenant_id=c.tenant_id AND h.project_id=c.project_id
                        AND h.work_id=c.work_id
                        AND h.created_at_ms>=(extract(epoch FROM c.acquired_at)*1000)::bigint
                  )
            )",
            &[
                &tenant,
                &project,
                &auth.actor_id,
                &auth.client_id,
                &auth.epoch,
                &work,
            ],
        )
        .await?
        .get(0);
    Ok(exists)
}

/// The project writer lock serializes this check with intake on every stream.
/// The caller may no longer have read access to the prior work. Return no IDs.
pub(super) async fn require_clear(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
) -> PgResult<()> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM ({PENDING}) p WHERE p.work_id<>$7)");
    let row = tx
        .query_one(
            &sql,
            &[
                &tenant,
                &project,
                &auth.actor_id,
                &auth.client_id,
                &auth.epoch,
                &auth.snapshot,
                &work,
            ],
        )
        .await?;
    if row.get::<_, bool>(0) {
        return Err(PgError::PriorWorkPending);
    }
    Ok(())
}

/// Annotate the authorized, bounded resume list in one read. Navigation is
/// advisory. Commands always check the full project again under the writer lock.
pub(crate) async fn mark_pending(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    resume: &mut [Value],
) -> PgResult<()> {
    if resume.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = resume
        .iter()
        .filter_map(|r| r["session_id"].as_str())
        .collect();
    let sql = format!("SELECT DISTINCT p.session_id FROM ({PENDING}) p WHERE p.session_id=ANY($7)");
    let pending = tx
        .query(
            &sql,
            &[
                &tenant,
                &project,
                &auth.actor_id,
                &auth.client_id,
                &auth.epoch,
                &auth.snapshot,
                &ids,
            ],
        )
        .await?;
    for row in resume {
        row["prior_work_pending"] = json!(
            pending
                .iter()
                .any(|p| row["session_id"] == p.get::<_, &str>(0))
        );
    }
    Ok(())
}
