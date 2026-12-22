//! Explicit operator-issued authority, resolved under the command's auth locks.
//! Reconciliation settles effects; it does not approve work or upgrade its policy.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Facts {
    outcome: String,
    input_digest: String,
    output_digest: Option<String>,
    environment_digest: String,
    observed_paths: Vec<String>,
    note: String,
    executor_stopped: Option<bool>,
}
impl Facts {
    fn validate(&self) -> PgResult<()> {
        if !matches!(
            self.outcome.as_str(),
            "succeeded" | "failed" | "cancelled" | "unknown"
        ) || !digest(&self.input_digest)
            || !digest(&self.environment_digest)
            || self.output_digest.as_ref().is_some_and(|s| !digest(s))
            || (self.outcome == "succeeded" && self.output_digest.is_none())
            || self.observed_paths.len() > 128
            || self.observed_paths.iter().any(|p| !canonical_path(p))
            || self.note.trim().is_empty()
            || self.note.len() > 4096
            || self.note.contains('\0')
        {
            return Err(invalid());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attest {
    session_id: String,
    expected_session_version: String,
    execution_id: String,
    expected_execution_version: String,
    reviewed_receipt_id: Option<String>,
    facts: Facts,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reconcile {
    session_id: String,
    expected_session_version: String,
    execution_id: String,
    expected_execution_version: String,
    expected_work_version: String,
    reviewed_receipt_id: Option<String>,
    clear_recovery_block: bool,
    previous_epoch_recovery: Option<PreviousEpochRecovery>,
    facts: Facts,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreviousEpochRecovery {
    execution_epoch: String,
    executor_stopped: bool,
    review_reference: String,
}
pub(crate) enum Action {
    Attest(Attest),
    Reconcile(Reconcile),
}
impl Action {
    pub(super) fn parse(op: &str, args: Value) -> PgResult<Self> {
        let a = match op {
            "execution.attest" => {
                Self::Attest(serde_json::from_value(args).map_err(|_| invalid())?)
            }
            "execution.reconcile" => {
                Self::Reconcile(serde_json::from_value(args).map_err(|_| invalid())?)
            }
            _ => return Err(invalid()),
        };
        let (id, v, facts) = a.execution();
        if !identity(id) || super::settlement::canonical_positive_receipt_version(v).is_none() {
            return Err(invalid());
        }
        facts.validate()?;
        if let Self::Attest(a) = &a {
            if a.reviewed_receipt_id.as_ref().is_some_and(|s| !identity(s)) {
                return Err(invalid());
            }
        }
        if let Self::Reconcile(r) = &a {
            if version(&r.expected_work_version)? == 0
                || r.reviewed_receipt_id.as_ref().is_some_and(|s| !identity(s))
                || (r.clear_recovery_block && r.facts.outcome == "unknown")
            {
                return Err(invalid());
            }
            if let Some(review) = &r.previous_epoch_recovery {
                if !identity(&review.execution_epoch)
                    || review.review_reference.trim().is_empty()
                    || review.review_reference.len() > 2048
                    || review.review_reference.chars().any(char::is_control)
                    || (r.facts.outcome != "unknown" && !review.executor_stopped)
                {
                    return Err(invalid());
                }
            }
        }
        Ok(a)
    }
    pub(super) fn session(&self) -> (&str, &str) {
        match self {
            Self::Attest(a) => (&a.session_id, &a.expected_session_version),
            Self::Reconcile(a) => (&a.session_id, &a.expected_session_version),
        }
    }
    fn execution(&self) -> (&str, &str, &Facts) {
        match self {
            Self::Attest(a) => (&a.execution_id, &a.expected_execution_version, &a.facts),
            Self::Reconcile(a) => (&a.execution_id, &a.expected_execution_version, &a.facts),
        }
    }
}

pub(super) async fn latest_receipt(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    execution: &str,
) -> PgResult<Option<Value>> {
    let Some(r) = tx
        .query_opt(
            "SELECT id,receipt_kind,digest,payload_json::text FROM awr_team.execution_receipts
        WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3
        ORDER BY (CASE WHEN jsonb_typeof(payload_json->'execution_version') = 'string'
                        AND payload_json->>'execution_version' ~ '^[1-9][0-9]{0,17}$'
                       THEN (payload_json->>'execution_version')::bigint
                       ELSE NULL END) DESC NULLS LAST,
                 created_at DESC, id DESC LIMIT 1",
            &[&tenant, &project, &execution],
        )
        .await?
    else {
        return Ok(None);
    };
    let payload_text: String = r.get(3);
    let payload: Value =
        serde_json::from_str(&payload_text).map_err(|_| PgError::SourceDivergence)?;
    Ok(Some(json!({
        "receipt_id": r.get::<_, String>(0),
        "receipt_kind": r.get::<_, String>(1),
        "digest": r.get::<_, String>(2),
        "payload": payload,
    })))
}

async fn validate_retained_receipts_for_recovery(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    execution_id: &str,
    current_version: i64,
    allow_extra_caller_prev_link: bool,
    attested_review_id: Option<&str>,
) -> PgResult<()> {
    let rows = tx
        .query(
            "SELECT id, receipt_kind, digest, payload_json::text
             FROM awr_team.execution_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3",
            &[&tenant, &project, &execution_id],
        )
        .await?;
    let mut parsed: Vec<(String, String, Value, i64)> = Vec::with_capacity(rows.len());
    let mut versions_by_id = std::collections::HashMap::with_capacity(rows.len());
    let mut all_versions = std::collections::BTreeSet::new();
    for row in rows {
        let rid: String = row.get(0);
        let rkind: String = row.get(1);
        let rdigest: String = row.get(2);
        let rtext: String = row.get(3);
        let rpayload: Value =
            serde_json::from_str(&rtext).map_err(|_| PgError::PreconditionsChanged)?;
        let check_digest = !(allow_extra_caller_prev_link && rkind == "caller_asserted");
        if !rpayload.is_object()
            || (check_digest
                && awr_team::request_hash(&rpayload).ok().as_deref() != Some(rdigest.as_str()))
        {
            return Err(PgError::PreconditionsChanged);
        }
        let Some(rv) = rpayload
            .get("execution_version")
            .and_then(Value::as_str)
            .and_then(super::settlement::canonical_positive_receipt_version)
            .filter(|&v| v >= 2 && v < current_version)
        else {
            return Err(PgError::PreconditionsChanged);
        };
        if !all_versions.insert(rv) {
            return Err(PgError::PreconditionsChanged);
        }
        let extra_prev_disallowed = rkind != "trusted_executor"
            && !(allow_extra_caller_prev_link && rkind == "caller_observation");
        if extra_prev_disallowed
            && !rpayload
                .get("previous_receipt_id")
                .is_none_or(Value::is_null)
        {
            return Err(PgError::PreconditionsChanged);
        }
        if matches!(rkind.as_str(), "reconcile" | "trusted_executor") {
            let stop_ok = match rpayload.get("executor_stopped") {
                None => true,
                Some(Value::Bool(false)) => {
                    rpayload.get("effects_settled") != Some(&Value::Bool(true))
                }
                Some(Value::Bool(true)) => true,
                Some(_) => false,
            };
            if !stop_ok {
                return Err(PgError::PreconditionsChanged);
            }
        }
        versions_by_id.insert(rid.clone(), rv);
        parsed.push((rid, rkind, rpayload, rv));
    }
    let valid_immediate_parent = |parent_id: &str, rid: &str, rv: i64| -> bool {
        if parent_id.trim().is_empty() || parent_id == rid {
            return false;
        }
        let Some(&pv) = versions_by_id.get(parent_id) else {
            return false;
        };
        pv < rv && all_versions.range((pv + 1)..rv).next().is_none()
    };
    for (rid, rkind, rpayload, rv) in &parsed {
        match rkind.as_str() {
            "caller_asserted" => {
                if !rpayload
                    .get("reviewed_receipt_id")
                    .is_none_or(Value::is_null)
                {
                    return Err(PgError::PreconditionsChanged);
                }
            }
            "caller_observation" => {
                let Some(pid) = rpayload.get("reviewed_receipt_id").and_then(Value::as_str) else {
                    return Err(PgError::PreconditionsChanged);
                };
                if !valid_immediate_parent(pid, rid, *rv) {
                    return Err(PgError::PreconditionsChanged);
                }
            }
            "reconcile" => match rpayload.get("reviewed_receipt_id") {
                None | Some(Value::Null) => {
                    if all_versions.range(..*rv).next().is_some() {
                        return Err(PgError::PreconditionsChanged);
                    }
                }
                Some(Value::String(pid)) => {
                    if !valid_immediate_parent(pid, rid, *rv) {
                        return Err(PgError::PreconditionsChanged);
                    }
                }
                _ => return Err(PgError::PreconditionsChanged),
            },
            "trusted_executor" => {
                let has_explicit_predecessor = match rpayload.get("previous_receipt_id") {
                    None | Some(Value::Null) => false,
                    Some(Value::String(pid)) => {
                        if !valid_immediate_parent(pid, rid, *rv) {
                            return Err(PgError::PreconditionsChanged);
                        }
                        true
                    }
                    _ => return Err(PgError::PreconditionsChanged),
                };
                match rpayload.get("reviewed_receipt_id") {
                    None | Some(Value::Null) => {}
                    Some(Value::String(ref_id)) => {
                        if has_explicit_predecessor {
                            if ref_id.trim().is_empty()
                                || ref_id == rid
                                || !versions_by_id
                                    .get(ref_id.as_str())
                                    .is_some_and(|&ref_v| ref_v < *rv)
                            {
                                return Err(PgError::PreconditionsChanged);
                            }
                        } else if !valid_immediate_parent(ref_id, rid, *rv) {
                            return Err(PgError::PreconditionsChanged);
                        }
                    }
                    _ => return Err(PgError::PreconditionsChanged),
                }
            }
            _ => return Err(PgError::PreconditionsChanged),
        }
    }
    if let Some(reviewed_id) = attested_review_id
        && !versions_by_id.contains_key(reviewed_id)
    {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn apply(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    ownership: i64,
    contract: &awr_team::WorkContract,
    action: Action,
) -> PgResult<Value> {
    let access = auth
        .execution_access
        .get(&command.workstream_id)
        .copied()
        .unwrap_or_default();
    let reconcile = matches!(action, Action::Reconcile(_));
    if if reconcile {
        !access.reconcile
    } else {
        !access.attest
    } {
        return Err(PgError::Forbidden);
    }
    let (id, expected_version, facts) = action.execution();
    let r = load(tx, tenant, project, id).await?;
    if !reconcile && !recovery_cause::grant_matches(&r, auth, &command.workstream_id) {
        return Err(PgError::Forbidden);
    }
    require_binding(
        &r,
        &command.work_id,
        &command.workstream_id.to_string(),
        ownership,
    )?;
    if !reconcile
        && (r.get::<_, String>("executor_actor_id") != auth.actor_id
            || r.get::<_, Option<String>>("executor_client_id").as_deref() != Some(&auth.client_id)
            || r.get::<_, Option<String>>("session_id").as_deref() != Some(action.session().0))
    {
        return Err(PgError::Forbidden);
    }
    let execution_epoch: Option<String> = r.get("coordinator_epoch");
    let epoch_review = match &action {
        Action::Reconcile(a) => a.previous_epoch_recovery.as_ref(),
        _ => None,
    };
    if execution_epoch.as_deref() != Some(&auth.epoch) {
        // Only a currently authorized recovery operator can explicitly review an
        // attributed old epoch. Missing legacy attribution is never inferred.
        if !reconcile
            || execution_epoch
                .as_deref()
                .is_none_or(|old| epoch_review.is_none_or(|review| review.execution_epoch != old))
        {
            return Err(PgError::EpochChanged);
        }
    } else if epoch_review.is_some() {
        // A stale recovery plan cannot silently become an ordinary settlement.
        return Err(PgError::PreconditionsChanged);
    }
    let ev: i64 = r.get("execution_version");
    if ev != version(expected_version)?
        || ev == i64::MAX
        || r.get::<_, Option<String>>("input_digest").as_deref() != Some(&facts.input_digest)
    {
        return Err(PgError::PreconditionsChanged);
    }
    let current: String = r.get("state");
    let terminal = matches!(current.as_str(), "succeeded" | "failed" | "cancelled");
    if !matches!(current.as_str(), "running" | "unknown") && !(reconcile && terminal) {
        return Err(PgError::PreconditionsChanged);
    }
    if terminal
        && (current != facts.outcome
            || r.get::<_, Option<String>>("result_digest") != facts.output_digest
            || r.get::<_, Option<String>>("environment_digest").as_deref()
                != Some(&facts.environment_digest)
            || r.get::<_, Option<Value>>("observed_paths_json")
                != Some(json!(facts.observed_paths)))
    {
        return Err(PgError::PreconditionsChanged);
    }
    // Once any settled receipt exists on this execution (even if an operator
    // subsequently recorded an unsettled stop-not-confirmed review with the
    // same facts, as exercised by `codex_r24_consistency.rs:140-150,2125`),
    // the original terminal outcome, output digest, environment digest, and
    // observed paths remain permanently immutable across all later recovery
    // confirmations. Check every retained settled receipt so an inconsistent
    // later settlement cannot be cleared by matching only the earliest row.
    let prior_settled_rows = tx
        .query(
            "SELECT payload_json->>'outcome',
                    payload_json->>'output_digest',
                    payload_json->>'environment_digest',
                    payload_json->'observed_paths'
             FROM awr_team.execution_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3
               AND payload_json->'effects_settled' = 'true'::jsonb",
            &[&tenant, &project, &id],
        )
        .await?;
    let mut expected_prior_outcome: Option<String> = None;
    for prior_settled in prior_settled_rows {
        let prior_outcome: Option<String> = prior_settled.get(0);
        let prior_output: Option<String> = prior_settled.get(1);
        let prior_env: Option<String> = prior_settled.get(2);
        let prior_paths: Option<Value> = prior_settled.get(3);
        let Some(po) =
            prior_outcome.filter(|o| matches!(o.as_str(), "succeeded" | "failed" | "cancelled"))
        else {
            return Err(PgError::PreconditionsChanged);
        };
        if let Some(ref first_po) = expected_prior_outcome {
            if first_po != &po {
                return Err(PgError::PreconditionsChanged);
            }
        } else {
            expected_prior_outcome = Some(po.clone());
        }
        let outcome_ok = po == facts.outcome || (!terminal && facts.outcome == "unknown");
        if !outcome_ok
            || prior_output != facts.output_digest
            || prior_env.as_deref() != Some(facts.environment_digest.as_str())
            || prior_paths != Some(json!(facts.observed_paths))
        {
            return Err(PgError::PreconditionsChanged);
        }
    }
    let mut clear = false;
    if let Action::Reconcile(a) = &action {
        let w = tx
            .query_one(
                "SELECT work_version FROM awr_team.work_runtime
            WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3 FOR UPDATE",
                &[&tenant, &project, &command.work_id],
            )
            .await?;
        let latest = latest_receipt(tx, tenant, project, id).await?;
        let latest_id = latest.as_ref().and_then(|r| r["receipt_id"].as_str());
        if w.get::<_, i64>(0) != version(&a.expected_work_version)?
            || latest_id != a.reviewed_receipt_id.as_deref()
        {
            return Err(PgError::PreconditionsChanged);
        }
        validate_retained_receipts_for_recovery(tx, tenant, project, id, ev, false, None).await?;
        clear = a.clear_recovery_block;
    } else if let Action::Attest(a) = &action {
        validate_retained_receipts_for_recovery(
            tx,
            tenant,
            project,
            id,
            ev,
            true,
            a.reviewed_receipt_id.as_deref(),
        )
        .await?;
    }
    let paths: Vec<String> = serde_json::from_value(r.get("declared_scope_json"))
        .map_err(|_| PgError::SourceDivergence)?;
    let claim_id: Option<String> = r.get("claim_id");
    let exceeded = observed_paths_exceed_effective_scope(
        tx,
        tenant,
        project,
        &command.work_id,
        claim_id.as_deref(),
        contract,
        &paths,
        &facts.observed_paths,
    )
    .await?;
    // A runner reporting effects outside its declared scope needs operator review.
    // A reconciler may settle a failed/cancelled attempt, never certify such a success.
    if reconcile && exceeded && facts.outcome == "succeeded" {
        return Err(PgError::ScopeExceeded);
    }
    // Absence preserves the legacy privileged settlement contract. An explicit
    // observation that the executor is still running cannot release resources.
    let settled = facts.outcome != "unknown"
        && facts.executor_stopped != Some(false)
        && (reconcile || !exceeded);
    let latest = latest_receipt(tx, tenant, project, id).await?;
    let controlled_clear = if let Action::Attest(a) = &action {
        settled
            && facts.executor_stopped == Some(true)
            && a.reviewed_receipt_id.is_some()
            && a.reviewed_receipt_id.as_deref()
                == latest.as_ref().and_then(|v| v["receipt_id"].as_str())
            && recovery_cause::available(
                tx,
                tenant,
                project,
                auth,
                &command.workstream_id,
                &command.expected_contract_hash,
                &r,
                latest.as_ref(),
            )
            .await?
    } else {
        false
    };
    let next = if settled {
        facts.outcome.as_str()
    } else {
        if ev >= super::settlement::MAX_RECEIPT_VERSION {
            return Err(PgError::PreconditionsChanged);
        }
        "unknown"
    };
    let stale_fence_recovery =
        !reconcile && r.get::<_, i64>("fence") != r.get::<_, i64>("work_last_fence");
    let kind = if reconcile {
        "reconcile"
    } else {
        "trusted_executor"
    };
    let receipt_id = crate::tx::new_id();
    let mut payload = json!({"outcome":facts.outcome,"input_digest":facts.input_digest,"output_digest":facts.output_digest,
        "environment_digest":facts.environment_digest,"observed_paths":facts.observed_paths,"note":facts.note,
        "scope_violation":exceeded,"effects_settled":settled,"client_id":auth.client_id,"actor_kind":auth.actor_kind,
        "session_id":action.session().0,"execution_session_id":r.get::<_,Option<String>>("session_id"),
        "execution_version":expected_version,"workstream_id":command.workstream_id,"ownership_version":ownership.to_string(),
        "contract_hash":r.get::<_,String>("contract_hash"),"coordinator_epoch":auth.epoch,
        "execution_coordinator_epoch":execution_epoch,"previous_epoch_recovery":epoch_review,
        "recovery_review_basis":if epoch_review.is_some() {Some("authorized_operator_assertion")} else {None},
        "grant_version":auth.grant_versions[&command.workstream_id].to_string(),
        "admission_attestation_grant_version":r.get::<_,Option<i64>>("attestation_grant_version").map(|v|v.to_string()),
        "reviewed_receipt_id":match &action { Action::Reconcile(a)=>a.reviewed_receipt_id.as_deref(), Action::Attest(a)=>a.reviewed_receipt_id.as_deref() }});
    if let Action::Attest(a) = &action
        && let Some(prev_id) = latest.as_ref().and_then(|v| v["receipt_id"].as_str())
        && a.reviewed_receipt_id.as_deref() != Some(prev_id)
    {
        payload["previous_receipt_id"] = json!(prev_id);
    }
    if let Some(stopped) = facts.executor_stopped {
        payload["executor_stopped"] = json!(stopped);
    }
    if stale_fence_recovery {
        payload["stale_fence_recovery"] = json!(true);
    }
    if controlled_clear {
        payload["recovery_clear_basis"] = json!("controlled_run_report_receipt");
    }
    let hash = awr_team::request_hash(&payload).map_err(|_| invalid())?;
    tx.execute("INSERT INTO awr_team.execution_receipts(tenant_id,project_id,id,execution_id,reporter_actor_id,receipt_kind,digest,payload_json)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8)", &[&tenant,&project,&receipt_id,&id,&auth.actor_id,&kind,&hash,&payload]).await?;
    let reason = if settled {
        None
    } else if facts.executor_stopped == Some(false) {
        Some("executor_not_stopped")
    } else if exceeded {
        Some("scope_violation_requires_reconciliation")
    } else {
        Some("executor_effects_unknown")
    };
    tx.execute("UPDATE awr_team.executions SET state=$4,result_digest=$5,environment_digest=$6,observed_paths_json=$7,
        unknown_reason=$8,execution_version=execution_version+1,terminal_reported=terminal_reported OR $9,
        workspace_effects_settled=CASE WHEN $10 THEN workspace_effects_settled ELSE FALSE END
        WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&tenant,&project,&id,&next,&facts.output_digest,&facts.environment_digest,&json!(facts.observed_paths),&reason,&(facts.outcome!="unknown"),&settled]).await?;
    let resource_state = if settled { "released" } else { "unknown" };
    let affected = tx.execute("UPDATE awr_team.resource_reservations SET state=$5
        WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND execution_id=$4 AND state IN ('reserved','unknown')",
        &[&tenant,&project,&command.work_id,&id,&resource_state]).await?;
    // Never release legacy/unbound or another attempt's reservations. A partial
    // settlement is committed while the remaining work-wide barrier stays put.
    let remaining: bool = tx.query_one("SELECT
        EXISTS(SELECT 1 FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
            AND id<>$4 AND state NOT IN ('succeeded','failed','cancelled')) OR
        EXISTS(SELECT 1 FROM awr_team.resource_reservations WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
            AND state IN ('reserved','unknown'))", &[&tenant,&project,&command.work_id,&id]).await?.get(0);
    if !settled || remaining {
        tx.execute(
            "UPDATE awr_team.work_runtime SET recovery_blocked=true
            WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &command.work_id],
        )
        .await?;
    } else if clear || controlled_clear {
        tx.execute(
            "UPDATE awr_team.work_runtime SET recovery_blocked=false
            WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &command.work_id],
        )
        .await?;
    }
    let blocked: bool = tx
        .query_one(
            "SELECT recovery_blocked FROM awr_team.work_runtime
        WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &command.work_id],
        )
        .await?
        .get(0);
    let wv = advance_work(tx, tenant, project, &command.work_id).await?;
    let mut response = json!({"execution_id":id,"execution_version":(ev+1).to_string(),"work_version":wv.to_string(),
        "receipt_id":receipt_id,"receipt_kind":kind,"state":next,"effects_settled":settled,"scope_violation":exceeded,
        "resources_released":if settled {affected} else {0},"recovery_blocked":blocked,
        "terminal_reported":r.get::<_,bool>("terminal_reported") || facts.outcome!="unknown",
        "artifact_verified":false,"controlled_recovery_cleared":controlled_clear && !blocked,
        "recovery_clear_requested":clear,"unresolved_work_effects":remaining,"work_completed":false,
        "execution_coordinator_epoch":execution_epoch,"reporting_coordinator_epoch":auth.epoch,
        "previous_epoch_reconciled":epoch_review.is_some(),
        "next_action":if blocked {"Inspect remaining effects and recovery responsibility; do not restart or complete work."}
            else {"Refresh work context and the live lease before another operation; settlement is not work acceptance."}});
    if stale_fence_recovery {
        response["stale_fence_recovery"] = json!(true);
    }
    Ok(response)
}
