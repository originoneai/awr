//! Read the selected outcome and recorded effort of each visible goal task.
//! Neither a finished session nor a checkpoint establishes acceptance.
use super::*;

#[derive(Serialize)]
struct Outcome {
    completion_status: &'static str,
    receipt_id: Option<String>,
    independently_verified: bool,
    personal_verified: bool,
    return_count: i64,
    rework_count: i64,
}

const OUTCOMES_QUERY: &str = "WITH rework AS (
            SELECT r.work_id, r.contract_hash, count(DISTINCT r.id) AS returns,
                   count(DISTINCT e.payload_json->>'round_id') AS acknowledgements
            FROM awr_team.review_rounds r
            LEFT JOIN awr_team.events e ON e.tenant_id=r.tenant_id AND e.project_id=r.project_id
              AND e.work_id=r.work_id AND e.event_type='work.rework' AND e.payload_json->>'round_id'=r.id
            WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.work_id=ANY($4) AND r.state='rejected'
            GROUP BY r.work_id, r.contract_hash
        )
        SELECT c.work_id, r.state, cr.id, cr.independence_kind, cr.policy,
               cr.approved_by_json->'team_independent_acceptance',
               COALESCE(rw.returns,0), COALESCE(rw.acknowledgements,0),
               COALESCE((cr.policy='personal_history_import' AND EXISTS(
                 SELECT 1 FROM awr_team.evidence ev
                 JOIN awr_team.artifacts a
                   ON a.tenant_id=ev.tenant_id AND a.project_id=ev.project_id AND a.id=ev.artifact_id
                 WHERE ev.tenant_id=c.tenant_id AND ev.project_id=c.project_id
                   AND ev.work_id=c.work_id AND ev.contract_hash=c.contract_hash
                   AND ev.status='active' AND ev.revoked_at IS NULL
                   AND ev.created_by='awr-migration-operator'
                   AND ev.payload_json->>'origin'='personal_history_import'
                   AND ev.payload_json->'original_evidence'->>'level' IN ('locally_verified','real_environment_validated','release_candidate','released')
                   AND a.state='finalized' AND ev.digest=a.sha256
               )), FALSE) AS personal_verified_ev
        FROM awr_team.work_contracts c
        LEFT JOIN awr_team.work_runtime r USING(tenant_id,project_id,scope_id,work_id)
        LEFT JOIN awr_team.completion_receipts cr
          ON cr.tenant_id=c.tenant_id AND cr.project_id=c.project_id AND cr.scope_id=c.scope_id
         AND cr.work_id=c.work_id AND cr.contract_hash=c.contract_hash
         AND r.state='completed' AND cr.id=r.selected_completion_id
         AND (
             EXISTS (
                 SELECT 1 FROM awr_team.completion_evidence link
                 JOIN awr_team.evidence ev ON ev.tenant_id=link.tenant_id AND ev.project_id=link.project_id
                   AND ev.id=link.evidence_id
                 WHERE link.tenant_id=cr.tenant_id AND link.project_id=cr.project_id AND link.completion_id=cr.id
                   AND ev.work_id=cr.work_id AND ev.contract_hash=cr.contract_hash AND ev.digest=cr.evidence_bundle_hash
                   AND (cr.evidence_id IS NULL OR cr.evidence_id=ev.id))
             OR (
                 cr.policy='personal_history_import'
                 AND cr.evidence_id IS NOT NULL
                 AND EXISTS (
                     SELECT 1 FROM awr_team.evidence ev
                     JOIN awr_team.artifacts a
                       ON a.tenant_id=ev.tenant_id AND a.project_id=ev.project_id AND a.id=ev.artifact_id
                     WHERE ev.tenant_id=cr.tenant_id AND ev.project_id=cr.project_id
                       AND ev.id=cr.evidence_id
                       AND ev.work_id=cr.work_id AND ev.contract_hash=cr.contract_hash
                       AND ev.digest=cr.evidence_bundle_hash
                       AND ev.status='active' AND ev.revoked_at IS NULL
                       AND ev.created_by='awr-migration-operator'
                       AND ev.payload_json->>'origin'='personal_history_import'
                       AND a.state='finalized' AND ev.digest=a.sha256
                 )
             )
         )
        LEFT JOIN rework rw ON rw.work_id=c.work_id AND rw.contract_hash=c.contract_hash
        WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND c.scope_id='main'
          AND c.work_id=ANY($4)";

async fn outcomes(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work_ids: &[String],
) -> PgResult<BTreeMap<String, Outcome>> {
    if work_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    // A round can be acknowledged repeatedly. Count the round once, and
    // distinguish a return from evidence that its owner acknowledged rework.
    let rows = tx
        .query(OUTCOMES_QUERY, &[&tenant, &project, &snapshot, &work_ids])
        .await?;
    let mut facts = BTreeMap::new();
    for row in rows {
        let receipt: Option<String> = row.get(2);
        let completion_status = if receipt.is_some() {
            "current"
        } else if row.get::<_, Option<String>>(1).as_deref() == Some("completed") {
            "stale"
        } else {
            "not_completed"
        };
        let verified = receipt.is_some()
            && crate::completion_independence::independently_accepted(
                row.get::<_, Option<String>>(3).as_deref(),
                row.get::<_, Option<Value>>(5).and_then(|v| v.as_bool()),
                row.get::<_, Option<String>>(4).as_deref(),
            );
        let personal_verified = receipt.is_some() && row.get::<_, Option<bool>>(8).unwrap_or(false);
        facts.insert(
            row.get(0),
            Outcome {
                completion_status,
                receipt_id: receipt,
                independently_verified: verified,
                personal_verified,
                return_count: row.get(6),
                rework_count: row.get(7),
            },
        );
    }
    Ok(facts)
}

/// The caller passes only authorized goal records, with all of their visible
/// tasks before preview truncation. Batch the union across the current page.
pub(super) async fn attach(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    items: &mut [Value],
    at: i64,
) -> PgResult<()> {
    let work_ids: Vec<_> = items
        .iter()
        .filter_map(|item| item["tasks"].as_array())
        .flatten()
        .filter(|task| task["status"] != "cancelled")
        .filter_map(|task| task["work_id"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let facts = outcomes(tx, tenant, project, &auth.snapshot, &work_ids).await?;
    let mut by_work = BTreeMap::<String, Vec<usage::SessionUsageRow>>::new();
    for session in usage::visible_sessions(tx, tenant, project, auth, &work_ids, at).await? {
        by_work
            .entry(session.work_id.clone())
            .or_default()
            .push(session);
    }
    for goal in items.iter_mut().filter(|item| item["kind"] == "goal") {
        let tasks = goal["tasks"]
            .as_array_mut()
            .ok_or(PgError::SourceDivergence)?;
        let mut effort = usage::UsageRollup::default();
        let mut missing = 0;
        let mut cancelled = 0;
        let mut shared = 0;
        let mut completed = 0;
        let mut verified = 0;
        let mut personal_verified = 0;
        let mut stale = 0;
        let mut returned_tasks = 0;
        let mut rework_tasks = 0;
        let mut returns = 0;
        let mut rework = 0;
        for task in tasks.iter_mut() {
            if task["status"] == "cancelled" {
                cancelled += 1;
                task["outcome"] = json!({"completion_status":"cancelled","receipt_id":null,
                    "independently_verified":false,"personal_verified":false,"return_count":null,"rework_count":null});
                continue;
            }
            let id = task["work_id"].as_str().ok_or(PgError::SourceDivergence)?;
            let fact = facts.get(id).ok_or(PgError::SourceDivergence)?;
            if let Some(sessions) = by_work.get(id) {
                for session in sessions {
                    effort.add(session);
                }
            } else {
                missing += 1;
            }
            shared += usize::from(task["shared"] == true);
            completed += usize::from(fact.receipt_id.is_some());
            verified += usize::from(fact.independently_verified);
            personal_verified +=
                usize::from(fact.personal_verified && !fact.independently_verified);
            stale += usize::from(fact.completion_status == "stale");
            returned_tasks += usize::from(fact.return_count > 0);
            rework_tasks += usize::from(fact.rework_count > 0);
            returns += fact.return_count;
            rework += fact.rework_count;
            task["outcome"] = json!(fact);
        }
        let total = tasks.len();
        let active = total - cancelled;
        goal["progress"] = json!({
            "visible_tasks":total,"active_tasks":active,"cancelled":cancelled,"shared_tasks":shared,
            "completed":completed,"independently_verified":verified,"personal_verified":personal_verified,"open":active-completed,
            "stale_completions":stale,"returned_tasks":returned_tasks,"rework_tasks":rework_tasks,
            "return_count":returns,"rework_count":rework
        });
        let hidden = goal["hidden_task_count"]
            .as_i64()
            .ok_or(PgError::SourceDivergence)?;
        let coverage = |status| usage::overall_coverage_status(status, 0, missing, hidden);
        goal["effort"] = effort.summary_json();
        goal["effort"]["coverage"] = json!({
            "usage_status":coverage(effort.tokens_status()),
            "duration_status":coverage(effort.duration_status()),
            "tasks_without_sessions":missing
        });
        goal["effort"]["additive_across_goals"] = json!(false);
        goal["effort"]["usage_provenance"] = json!("caller_declared_host_session");
        goal["effort"]["duration_basis"] = json!("recorded_session_events");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::OUTCOMES_QUERY;

    #[test]
    fn outcomes_query_coalesces_personal_verified_and_keeps_team_evidence_strict() {
        let normalized = OUTCOMES_QUERY
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(normalized.contains("COALESCE((cr.policy='personal_history_import' AND EXISTS("));
        assert!(normalized.contains(")), FALSE) AS personal_verified_ev"));
        // Team completions still strictly require completion_evidence link rows.
        assert!(normalized.contains("FROM awr_team.completion_evidence link"));
        // Legacy personal_history_import fallback checks cryptographic evidence + artifact sha256 binding.
        assert!(
            normalized
                .contains("cr.policy='personal_history_import' AND cr.evidence_id IS NOT NULL")
        );
        assert!(normalized.contains("AND ev.digest=cr.evidence_bundle_hash"));
        assert!(normalized.contains("AND a.state='finalized' AND ev.digest=a.sha256"));
    }
}
