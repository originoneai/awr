//! Page-sized business summaries from the same records used by work.snapshot.
use super::observation::health;
use super::*;
use std::collections::BTreeMap;

const LIST_PAGE_QUERY: &str = concat!("WITH page AS MATERIALIZED (
        SELECT c.work_id,c.title,c.contract_hash,c.tenant_id,c.project_id,c.scope_id,
          o.workstream_id,o.ownership_version,
          CASE WHEN jsonb_typeof(c.contract_json->'acceptance')='array'
            THEN jsonb_array_length(c.contract_json->'acceptance')::bigint
            ELSE 0::bigint END AS acceptance_count,
          c.definition_state,c.deprecation_decision_id,c.superseded_by_work_id
        FROM awr_team.work_contracts c
        JOIN awr_team.workstream_snapshot_ownership o USING(tenant_id,project_id,snapshot_id,scope_id,work_id)
        WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND o.workstream_id=$4
          AND ($9 OR (c.definition_state NOT IN ('archived','cancelled')
            AND NOT EXISTS(SELECT 1 FROM awr_team.work_runtime wr
              WHERE wr.tenant_id=c.tenant_id AND wr.project_id=c.project_id
                AND wr.scope_id=c.scope_id AND wr.work_id=c.work_id
                AND wr.state IN ('archived','cancelled'))))
          AND c.work_id>$5 AND strpos(lower(c.title),lower($6))>0 ORDER BY c.work_id LIMIT $7
        )
        SELECT c.work_id,c.title,c.contract_hash,c.ownership_version,
        r.state,t.owner_person_id,p.display_name,s.id,s.client_info_json,
        s.session_state,s.last_checkpoint_at_unix_ms,
        (extract(epoch FROM statement_timestamp())*1000)::bigint,t.work_id,
        c.acceptance_count,c.definition_state,c.deprecation_decision_id,c.superseded_by_work_id,
        cr.id,cr.policy,cr.independence_kind,cr.approved_by_json->'team_independent_acceptance',
        (extract(epoch FROM cr.accepted_at)*1000)::bigint,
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
        )), FALSE) AS personal_verified_ev,
        NULLIF(executor.display_name, executor.id) AS executor_agent_name,
        COALESCE(executor.id=s.actor_id, FALSE) AS session_matches_executor
        FROM page c
        LEFT JOIN awr_team.work_runtime r USING(tenant_id,project_id,scope_id,work_id)
        LEFT JOIN (", crate::workstream_command::reopen::reopen_boundaries_sql!("$2"), ") boundary ON boundary.work_id=c.work_id
        LEFT JOIN awr_team.completion_receipts cr
          ON cr.tenant_id=c.tenant_id AND cr.project_id=c.project_id
         AND cr.scope_id=c.scope_id AND cr.work_id=c.work_id
         AND cr.contract_hash=c.contract_hash
         AND r.state='completed' AND cr.id=r.selected_completion_id
        LEFT JOIN awr_team.task_responsibilities t
          ON (t.tenant_id,t.project_id,t.work_id)=(c.tenant_id,c.project_id,c.work_id)
        LEFT JOIN awr_team.persons p
          ON (p.tenant_id,p.project_id,p.id)=(t.tenant_id,t.project_id,t.owner_person_id)
        LEFT JOIN awr_team.actors executor
          ON t.executor_kind='agent_run' AND executor.tenant_id=t.tenant_id AND executor.id=t.executor_agent_id
        LEFT JOIN LATERAL (
          SELECT s.id,s.client_info_json,s.state AS session_state,(extract(epoch FROM cp.created_at)*1000)::bigint AS last_checkpoint_at_unix_ms,
            s.actor_id FROM awr_team.sessions s
          LEFT JOIN awr_team.checkpoints cp
            ON (cp.tenant_id,cp.project_id,cp.session_id,cp.id)=(s.tenant_id,s.project_id,s.id,s.latest_checkpoint_id)
            AND (boundary.reopened_at IS NULL OR cp.observed_revision>=boundary.reopened_at)
          WHERE s.tenant_id=c.tenant_id AND s.project_id=c.project_id AND s.scope_id=c.scope_id
            AND s.work_id=c.work_id AND s.workstream_id=c.workstream_id AND s.ownership_version=c.ownership_version
          ORDER BY EXISTS(SELECT 1 FROM awr_team.claims cl
            WHERE (cl.tenant_id,cl.project_id,cl.session_id,cl.work_id,cl.scope_id,cl.workstream_id,cl.ownership_version)
              =(s.tenant_id,s.project_id,s.id,s.work_id,s.scope_id,s.workstream_id,s.ownership_version)
              AND cl.coordinator_epoch=$8 AND cl.state='active' AND cl.expires_at>clock_timestamp()) DESC,
            (s.state='active') DESC,cp.created_at DESC NULLS LAST,s.id DESC LIMIT 1
        ) s ON true
        ORDER BY c.work_id");

/// Metadata linking a retired work item to its governing decision and optional
/// replacement work item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDeprecationRecord {
    pub work_id: String,
    pub snapshot_id: String,
    pub definition_state: String,
    pub deprecation_decision_id: String,
    pub superseded_by_work_id: Option<String>,
}

/// Bind a retired (`archived` or `cancelled`) work item to the governing decision
/// that deprecated it and an optional superseding work item.
pub async fn record_work_deprecation(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    decision_id: &str,
    superseded_by: Option<&str>,
) -> PgResult<WorkDeprecationRecord> {
    if work_id.trim().is_empty() || decision_id.trim().is_empty() {
        return Err(PgError::Protocol(
            "work_id and decision_id must not be empty".into(),
        ));
    }
    if let Some(replacement) = superseded_by {
        if replacement.trim().is_empty() || replacement.trim() == work_id.trim() {
            return Err(PgError::Protocol(
                "superseded_by_work_id must be a distinct non-empty work_id".into(),
            ));
        }
        let exists: bool = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.work_items WHERE tenant_id=$1 AND project_id=$2 AND id=$3)",
                &[&tenant_id, &project_id, &replacement.trim()],
            )
            .await?
            .get(0);
        if !exists {
            return Err(PgError::Protocol(
                "superseded_by_work_id does not exist in this project".into(),
            ));
        }
    }

    let project_row = tx
        .query_opt(
            "SELECT status, active_snapshot_id
             FROM awr_team.projects
             WHERE tenant_id=$1 AND id=$2
             FOR UPDATE",
            &[&tenant_id, &project_id],
        )
        .await?
        .ok_or(PgError::ProjectNotAvailable)?;
    if project_row.get::<_, String>(0) != "active" {
        return Err(PgError::ProjectNotAvailable);
    }
    let snapshot_id: String = project_row
        .get::<_, Option<String>>(1)
        .ok_or(PgError::PreconditionsChanged)?;

    let contract_row = tx
        .query_opt(
            "SELECT c.definition_state, r.state
             FROM awr_team.work_contracts c
             LEFT JOIN awr_team.work_runtime r
               ON r.tenant_id=c.tenant_id AND r.project_id=c.project_id
              AND r.scope_id=c.scope_id AND r.work_id=c.work_id
             WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3
               AND c.scope_id='main' AND c.work_id=$4
             FOR UPDATE OF c",
            &[&tenant_id, &project_id, &snapshot_id, &work_id],
        )
        .await?
        .ok_or_else(|| PgError::Protocol("work contract not found in active snapshot".into()))?;
    let definition_state: String = contract_row.get(0);
    let runtime_state: Option<String> = contract_row.get(1);
    let retired = matches!(definition_state.as_str(), "archived" | "cancelled")
        || matches!(runtime_state.as_deref(), Some("archived" | "cancelled"));
    if !retired {
        return Err(PgError::PreconditionsChanged);
    }

    let normalized_superseded = superseded_by.map(|s| s.trim().to_owned());
    tx.execute(
        "UPDATE awr_team.work_contracts
         SET deprecation_decision_id=$5, superseded_by_work_id=$6
         WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
           AND scope_id='main' AND work_id=$4",
        &[
            &tenant_id,
            &project_id,
            &snapshot_id,
            &work_id,
            &decision_id.trim(),
            &normalized_superseded,
        ],
    )
    .await?;

    crate::tx::emit_event(
        tx,
        tenant_id,
        project_id,
        "system",
        work_id,
        "work.deprecated",
        json!({
            "work_id": work_id,
            "snapshot_id": snapshot_id,
            "definition_state": definition_state,
            "deprecation_decision_id": decision_id.trim(),
            "superseded_by_work_id": normalized_superseded,
        }),
    )
    .await?;

    Ok(WorkDeprecationRecord {
        work_id: work_id.to_owned(),
        snapshot_id,
        definition_state,
        deprecation_decision_id: decision_id.trim().to_owned(),
        superseded_by_work_id: normalized_superseded,
    })
}

fn field(value: Value, at: i64, missing: &str) -> Value {
    if value.is_null() {
        json!({"value":null,"as_of_unix_ms":null,"reason":missing})
    } else {
        json!({"value":value,"as_of_unix_ms":at,"reason":null})
    }
}

// The selected receipt is joined on the current work and contract. Only a
// confirmed closure can let a work-wide report supersede a live claim's report.
fn confirmed_work_report(
    row: &tokio_postgres::Row,
    contract: &str,
    receipt: Option<&str>,
    current: Option<&Value>,
) -> bool {
    let revision: i64 = row.get("observed_revision");
    if receipt.is_none_or(|id| id.trim().is_empty())
        || contract.trim().is_empty()
        || row.get::<_, &str>("contract_hash") != contract
        || row.get::<_, &str>("session_id").trim().is_empty()
        || row.get::<_, &str>("actor_id").trim().is_empty()
        || revision < 0
    {
        return false;
    }
    match current {
        None | Some(Value::Null) => true,
        Some(report) => report["recorded_project_revision"]
            .as_str()
            .and_then(|value| value.parse::<i64>().ok())
            .is_some_and(|previous| (0..=revision).contains(&previous)),
    }
}

pub(super) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    stream: &str,
    q: &WorkstreamQuery,
    binding: &str,
    cursor: &Cursor,
    limit: i64,
) -> PgResult<Value> {
    read_with_history(
        tx, tenant, project, auth, stream, q, binding, cursor, limit, true,
    )
    .await
}

pub(super) async fn read_with_history(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    stream: &str,
    q: &WorkstreamQuery,
    binding: &str,
    cursor: &Cursor,
    limit: i64,
    include_history: bool,
) -> PgResult<Value> {
    let term = q.search.clone().unwrap_or_default();
    let total: i64 = tx.query_one("SELECT count(*) FROM awr_team.work_contracts c
        JOIN awr_team.workstream_snapshot_ownership o USING(tenant_id,project_id,snapshot_id,scope_id,work_id)
        WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND o.workstream_id=$4
          AND ($6 OR (c.definition_state NOT IN ('archived','cancelled')
            AND NOT EXISTS(SELECT 1 FROM awr_team.work_runtime wr
              WHERE wr.tenant_id=c.tenant_id AND wr.project_id=c.project_id
                AND wr.scope_id=c.scope_id AND wr.work_id=c.work_id
                AND wr.state IN ('archived','cancelled'))))
          AND strpos(lower(c.title),lower($5))>0",
        &[&tenant,&project,&auth.snapshot,&stream,&term,&include_history]).await?.get(0);
    // Bound the page before metadata joins, including the look-ahead row.
    // Lateral selection retains the same ownership/session as observation::read_for_prepare.
    let rows = tx
        .query(
            LIST_PAGE_QUERY,
            &[
                &tenant,
                &project,
                &auth.snapshot,
                &stream,
                &cursor.key,
                &term,
                &(limit + 1),
                &auth.epoch,
                &include_history,
            ],
        )
        .await?;
    let bindings: Vec<(String, i64)> = rows
        .iter()
        .take(limit as usize)
        .map(|r| (r.get(0), r.get(3)))
        .collect();
    let work_ids: Vec<String> = bindings.iter().map(|(id, _)| id.clone()).collect();
    let scopes: Vec<_> = rows
        .iter()
        .take(limit as usize)
        .map(|r| health::Scope {
            work_id: r.get(0),
            contract_hash: r.get(2),
            ownership_version: r.get(3),
            session_id: r.get(7),
        })
        .collect();
    let readings = health::read(tx, tenant, project, auth, stream, &scopes).await?;
    let mut historical = retained::owners(tx, tenant, project, &work_ids).await?;
    let mut reports: BTreeMap<String, _> =
        crate::feedback::report_rows(tx, tenant, project, stream, &bindings, None, "progress")
            .await?
            .into_iter()
            .map(|r| (r.get::<_, String>(10), r))
            .collect();
    let mut integrations = crate::DeliverySyncStore::integration_summaries_in_tx(
        tx, tenant, project, auth, &work_ids, None,
    )
    .await?;
    let items: Vec<_> = rows.iter().take(limit as usize).map(|r| {
        let work: String = r.get(0);
        let contract: String = r.get(2);
        let observed: i64 = r.get(11);
        let has_session = r.get::<_,Option<String>>(7).is_some();
        let client = r.get::<_,Option<Value>>(8).unwrap_or(Value::Null);
        let missing = if has_session {crate::feedback::missing(&client,"progress")} else {"no_session"};
        let report_row = reports.remove(&work);
        let waits = report_row
            .as_ref()
            .map(|row| crate::feedback::structured_waits_from_row(row, &contract));
        let reading = readings.get(&work);
        let runtime: Option<&str> = r.get(4);
        let completion_receipt_id: Option<String> = r.get(17);
        let current = reading.and_then(|r| r.current_progress(&contract, observed));
        // Without a live claim the ordinary work history (including stale
        // reports) remains visible. A silent live claim still masks that history.
        let report = report_row.as_ref()
            .filter(|row| current.is_none() || (runtime == Some("completed")
                && confirmed_work_report(row, &contract, completion_receipt_id.as_deref(), current.as_ref())))
            .map(|row| crate::feedback::report_value(row, "progress", &contract, observed))
            .or(current)
            .unwrap_or(Value::Null);
        let reported = report["reported_at_unix_ms"].as_i64().unwrap_or(observed);
        let external_wait = waits
            .as_ref()
            .filter(|w| w["status"] == "provided" && w["contract_matches_current"] == true)
            .and_then(|w| w["items"].as_array())
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["waiting_on"]["kind"] == "external_party")
            })
            .zip(report_row.as_ref())
            .map(|(item, row)| {
                // A wait can come from another session than the selected report.
                let origin = crate::feedback::report_value(row, "progress", &contract, observed);
                json!({
                    "party": item["waiting_on"]["name"],
                    "since_unix_ms": item["since_unix_ms"],
                    "stale": origin["stale"],
                })
            })
            .unwrap_or(Value::Null);
        // Structured waits retain the work-wide report's own timestamp.
        let external_wait_at = waits.as_ref()
            .and_then(|w| w["reported_at_unix_ms"].as_i64())
            .unwrap_or(observed);
        let acceptance_count: i64 = r.get(13);
        let integration = integrations.remove(&work).unwrap_or(Value::Null);
        let owner = r.get::<_,Option<String>>(5).map(|id|
            json!({"person_id":id,"display_name":r.get::<_,Option<String>>(6)})).unwrap_or(Value::Null);
        let outcome = if report.is_null() && integration.is_null() {Value::Null} else {
            json!({"summary":report["summary"],"completed":report["completed"],"integration":integration})
        };
        let reported_blocker = report["blockers"].as_array().and_then(|items|items.first()).cloned();
        let has_reported_blocker = reported_blocker.is_some();
        let blocker = reported_blocker.map(|text|json!({"kind":"reported","text":text}))
            .unwrap_or_else(||if integration["state"]=="rejected" && integration["current_binding"]==true {
                json!({"kind":"integration_rejected"})
            } else {Value::Null});
        let blocker_missing = if report.is_null() {missing} else {"no_reported_blocker"};
        let report_origin = if report.is_null() {Value::Null} else {
            json!({"origin":report["origin"],"contract_matches_current":report["contract_matches_current"],
                "stale":report["stale"],"provenance":report["provenance"]})
        };
        let owner_missing = if r.get::<_,Option<String>>(12).is_some() {"unassigned"} else {"not_recorded"};
        // Liveness rides the bounded page row and uses its session of record.
        // Only active stays active; all terminal states read as ended.
        let session_state = r.get::<_,Option<String>>(9).map(|state|
            if state == "active" {"active"} else {"ended"});
        let checkpoint = r.get::<_,Option<i64>>(10);
        let execution = match session_state {
            Some(state) => field(
                json!({"session_state":state,"last_checkpoint_at_unix_ms":checkpoint,
                    "executor_agent_name":r.get::<_,Option<&str>>("executor_agent_name"),
                    "session_matches_executor":r.get::<_,bool>("session_matches_executor")}),
                observed,
                "no_session",
            ),
            None => field(Value::Null, observed, "no_session"),
        };
        let definition_state: String = r.get(14);
        let deprecation_decision_id: Option<String> = r.get(15);
        let superseded_by_work_id: Option<String> = r.get(16);
        let completion_policy: Option<String> = r.get(18);
        let completion_independence: Option<String> = r.get(19);
        let completion_team_ind: Option<bool> = r
            .get::<_, Option<Value>>(20)
            .and_then(|v| v.as_bool());
        let completion_accepted_at: Option<i64> = r.get(21);
        let personal_verified_ev: bool = r.get::<_, Option<bool>>(22).unwrap_or(false);
        let completion_summary = completion_receipt_id
            .map(|receipt_id| {
                let independently_verified = crate::completion_independence::independently_accepted(
                    completion_independence.as_deref(),
                    completion_team_ind,
                    completion_policy.as_deref(),
                );
                let personal_verified =
                    completion_policy.as_deref() == Some("personal_history_import") && personal_verified_ev;
                json!({
                    "receipt_id": receipt_id,
                    "policy": completion_policy,
                    "independence_kind": completion_independence,
                    "independently_verified": independently_verified,
                    "personal_verified": personal_verified,
                    "accepted_at_unix_ms": completion_accepted_at,
                })
            })
            .unwrap_or(Value::Null);
        let mut entry = json!({"work_id":work,"title":r.get::<_,String>(1),"contract_hash":contract,
            "definition_state":definition_state,
            "execution_health":reading.map(|r|r.signals.summary(observed, &definition_state)),
            "historical_responsibility":historical.remove(&work),
            "summary":{"version":1,
                "owner":field(owner,observed,owner_missing),
                "phase":field(report["phase"].clone(),reported,missing),
                "runtime":field(json!(runtime),observed,"no_runtime"),
                "execution":execution,
                "outcome":field(outcome,if integration.is_null(){reported}else{observed},"no_reported_outcome"),
                "completion":field(completion_summary,observed,"no_completion"),
                "blocker":field(blocker,if has_reported_blocker{reported}else{observed},blocker_missing),
                "next_action":field(report["next_action"].clone(),reported,missing),
                "report":field(report_origin,reported,missing),
                "acceptance_count":field(json!(acceptance_count),observed,"no_contract"),
                "external_wait":field(external_wait,external_wait_at,"none")}});
        if let Some(decision_id) = deprecation_decision_id {
            entry["deprecation_decision_id"] = json!(decision_id);
        }
        if let Some(superseded_by) = superseded_by_work_id {
            entry["superseded_by_work_id"] = json!(superseded_by);
        }
        entry
    }).collect();
    let next = if rows.len() > limit as usize {
        next_cursor(
            binding,
            items.last().unwrap()["work_id"].as_str().unwrap(),
            0,
            -1,
        )
    } else {
        Value::Null
    };
    Ok(json!({"items":items,"total":total,"next_cursor":next}))
}

#[cfg(test)]
mod tests {
    use super::LIST_PAGE_QUERY;

    #[test]
    fn list_page_is_bounded_before_metadata_joins() {
        let normalized = LIST_PAGE_QUERY
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let (page, metadata) = normalized
            .split_once(") SELECT c.work_id")
            .expect("The selected page must be an explicit query boundary");
        assert!(page.starts_with("WITH page AS MATERIALIZED ("));
        assert!(page.contains("c.work_id>$5"));
        assert!(page.contains("strpos(lower(c.title),lower($6))>0"));
        assert!(page.contains("ORDER BY c.work_id LIMIT $7"));
        assert!(page.contains("acceptance_count"));
        assert!(page.contains("c.definition_state"));
        assert!(!page.contains("LEFT JOIN"));
        assert!(metadata.contains("FROM page c"));
        assert!(metadata.contains("LEFT JOIN LATERAL"));
        assert!(!metadata.contains("LIMIT $7"));
    }

    #[test]
    fn execution_liveness_is_batched_and_current_ownership_only() {
        let normalized = LIST_PAGE_QUERY
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        // Liveness rides the one already-bounded page statement. The existing
        // LATERAL must expose the selected session's state and checkpoint time.
        assert!(normalized.contains(
            "SELECT s.id,s.client_info_json,s.state AS session_state,(extract(epoch FROM cp.created_at)*1000)::bigint AS last_checkpoint_at_unix_ms"
        ));
        // Sessions must match the current ownership row exactly; a session
        // left behind by an older ownership version must not count.
        assert!(normalized.contains("s.ownership_version=c.ownership_version"));
        assert!(normalized.contains("s.workstream_id=c.workstream_id"));
        // Preserve the session-of-record ordering shared with observation:
        // live claim, active state, latest checkpoint, then newer session id.
        assert!(normalized.contains("ORDER BY EXISTS(SELECT 1 FROM awr_team.claims cl"));
        assert!(
            normalized.contains(
                "(s.state='active') DESC,cp.created_at DESC NULLS LAST,s.id DESC LIMIT 1"
            )
        );
        // The checkpoint pointer is read for its timestamp only.
        assert!(normalized.contains("s.latest_checkpoint_id"));
    }

    #[test]
    fn personal_verified_ev_coalesces_left_join_null_to_false() {
        let normalized = LIST_PAGE_QUERY
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(normalized.contains("COALESCE((cr.policy='personal_history_import' AND EXISTS("));
        assert!(normalized.contains(")), FALSE) AS personal_verified_ev"));
    }
}
