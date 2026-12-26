//! Explicit caller-managed completion keeps exact workspace settlement and
//! operator reconciliation distinct. Neither upgrades caller evidence to trust.
use super::*;

pub(crate) async fn verify_execution(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    exec: &tokio_postgres::Row,
    artifact_digest: Option<&str>,
) -> PgResult<Value> {
    let workstream_id = command.workstream_id.to_string();
    let ctx = executions::settlement::ReceiptVerifyContext {
        work_id: &command.work_id,
        workstream_id: &workstream_id,
        ownership_version: &command.expected_ownership_version,
        contract_hash: &command.expected_contract_hash,
        coordinator_epoch: &auth.epoch,
        snapshot_id: &auth.snapshot,
    };
    verify_execution_with_context(tx, tenant, project, &ctx, exec, artifact_digest).await
}

pub(crate) async fn verify_execution_with_context(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    ctx: &executions::settlement::ReceiptVerifyContext<'_>,
    exec: &tokio_postgres::Row,
    artifact_digest: Option<&str>,
) -> PgResult<Value> {
    let id: String = exec.get("id");
    let client: String = exec
        .get::<_, Option<String>>("executor_client_id")
        .ok_or(PgError::EvidenceInvalid)?;
    let session: String = exec
        .get::<_, Option<String>>("session_id")
        .ok_or(PgError::EvidenceInvalid)?;
    if exec.get::<_, String>("work_id") != ctx.work_id
        || exec.get::<_, Option<String>>("workstream_id").as_deref() != Some(ctx.workstream_id)
        || exec.get::<_, Option<i64>>("ownership_version") != Some(version(ctx.ownership_version)?)
    {
        return Err(PgError::EvidenceInvalid);
    }
    // Completion and integration check open waits at admission. Waiting for a
    // decision does not invalidate the receipts of an already settled execution.
    let unresolved: bool = tx.query_one(
        "SELECT EXISTS(SELECT 1 FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state NOT IN ('succeeded','failed','cancelled'))
         OR EXISTS(SELECT 1 FROM awr_team.resource_reservations WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state IN ('reserved','unknown'))",
        &[&tenant,&project,&ctx.work_id]).await?.get(0);
    if unresolved {
        return Err(PgError::RecoveryBlocked);
    }
    let row = tx.query_opt(
        "SELECT id,receipt_kind,digest,payload_json::text,reporter_actor_id FROM awr_team.execution_receipts
         WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3
         ORDER BY (CASE WHEN payload_json->>'execution_version' ~ '^[1-9][0-9]{0,17}$'
                        THEN (payload_json->>'execution_version')::bigint
                        ELSE NULL END) DESC NULLS LAST,
                  created_at DESC, id DESC LIMIT 1",
        &[&tenant,&project,&id]).await?.ok_or(PgError::EvidenceInvalid)?;
    let receipt_id: String = row.get(0);
    let payload_text: String = row.get(3);
    let payload: Value =
        serde_json::from_str(&payload_text).map_err(|_| PgError::EvidenceInvalid)?;
    let workspace_settled = exec.get::<_, bool>("workspace_effects_settled");
    let exec_attestation_grant_version: Option<i64> = tx
        .query_one(
            "SELECT attestation_grant_version FROM awr_team.executions
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &id],
        )
        .await?
        .get(0);
    let canonical_positive_version = |value: &Value| -> Option<i64> {
        let text = value.as_str()?;
        executions::settlement::canonical_positive_receipt_version(text)
    };
    if row.get::<_, String>(1) == "caller_asserted" && workspace_settled {
        let receipt_count: i64 = tx
            .query_one(
                "SELECT count(*) FROM awr_team.execution_receipts
                 WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3",
                &[&tenant, &project, &id],
            )
            .await?
            .get(0);
        if receipt_count != 1
            || !payload
                .get("reviewed_receipt_id")
                .is_none_or(Value::is_null)
            || !payload
                .get("previous_receipt_id")
                .is_none_or(Value::is_null)
            || row.get::<_, String>(4) != exec.get::<_, String>("executor_actor_id")
            || awr_team::request_hash(&payload).map_err(|_| PgError::EvidenceInvalid)?
                != row.get::<_, String>(2)
            || canonical_positive_version(&payload["execution_version"])
                .filter(|&v| v >= 2)
                .is_none()
        {
            return Err(PgError::EvidenceInvalid);
        }
        let mut binding = executions::settlement::verify_receipt_with_context(
            tx,
            tenant,
            project,
            ctx,
            exec,
            &payload,
            artifact_digest,
        )
        .await?;
        binding["caller_receipt_id"] = json!(receipt_id);
        binding["executor_client_id"] = json!(client);
        return Ok(binding);
    }
    if workspace_settled
        && (artifact_digest.is_none()
            || exec.get::<_, Option<String>>("result_digest").as_deref() != artifact_digest)
    {
        return Err(PgError::EvidenceInvalid);
    }
    let expected_input = exec.get::<_, Option<String>>("input_digest");
    let expected_result = exec.get::<_, Option<String>>("result_digest");
    let expected_env = exec.get::<_, Option<String>>("environment_digest");
    let expected_paths = exec
        .get::<_, Option<Value>>("observed_paths_json")
        .unwrap_or(Value::Null);
    let cancel_requested: bool = match exec.try_get("cancel_requested") {
        Ok(v) => v,
        Err(_) => tx
            .query_one(
                "SELECT cancel_requested FROM awr_team.executions
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &id],
            )
            .await?
            .get(0),
    };
    let top_version = exec
        .get::<_, i64>("execution_version")
        .checked_sub(1)
        .ok_or(PgError::EvidenceInvalid)?;
    let mut prev_child_kind: Option<String> = None;
    let mut prev_child_version: Option<i64> = None;
    let mut saw_caller_observation_above = false;
    let mut saw_version_gap_above = false;
    let mut cur_kind: String = row.get(1);
    let mut cur_digest: String = row.get(2);
    let mut cur_payload: Value = payload;
    let top_payload = cur_payload.clone();
    let mut seen_ids = std::collections::BTreeSet::from([receipt_id.clone()]);
    let expected_exec_epoch = exec.get::<_, Option<String>>("coordinator_epoch");
    let mut requires_workspace_declaration =
        exec.get::<_, Option<String>>("admission_mode").as_deref() == Some("caller_managed")
            && executions::settlement::policy(exec)
                .map_err(|_| PgError::EvidenceInvalid)?
                .is_some();
    if !requires_workspace_declaration {
        let contract_row = tx
            .query_opt(
                "SELECT c.contract_json::text
                 FROM awr_team.work_contracts c
                 JOIN awr_team.projects p
                   ON p.tenant_id = c.tenant_id AND p.id = c.project_id
                 WHERE c.tenant_id = $1 AND c.project_id = $2
                   AND c.scope_id = 'main' AND c.work_id = $3 AND c.contract_hash = $4
                 ORDER BY (c.snapshot_id = p.active_snapshot_id) DESC, c.snapshot_id DESC
                 LIMIT 1",
                &[&tenant, &project, &ctx.work_id, &ctx.contract_hash],
            )
            .await?;
        if let Some(contract_row) = contract_row {
            let contract_text: String = contract_row.get(0);
            let contract: awr_team::WorkContract =
                serde_json::from_str(&contract_text).map_err(|_| PgError::EvidenceInvalid)?;
            if contract.work_id.as_str() != ctx.work_id
                || contract.hash().map_err(|_| PgError::EvidenceInvalid)? != ctx.contract_hash
            {
                return Err(PgError::EvidenceInvalid);
            }
            if contract.execution_settlement.is_some() {
                requires_workspace_declaration = true;
            }
        } else if exec.get::<_, Option<String>>("admission_mode").as_deref()
            == Some("caller_managed")
        {
            return Err(PgError::EvidenceInvalid);
        }
    }
    let has_settled_shape = |p: &Value| {
        p.get("settlement_policy").is_some()
            || p.get("settlement_scope").is_some()
            || p.get("resource_proof").is_some()
            || p.get("admission_mode").is_some()
            || p.get("admission_lease_version").is_some()
            || p.get("lease_observation").is_some()
            || p.get("claim_id").is_some()
            || p.get("fence").is_some()
            || p.get("execution_id").is_some()
            || p.get("work_id").is_some()
            || p.get("session_version").is_some()
            || p.get("environment_digest").is_some()
            || p.get("input_digest").is_some()
            || p.get("effects_settled")
                .is_some_and(|v| v != &Value::Bool(false))
    };
    let mut cur_reporter: String = row.get(4);
    let (caller_id, caller) = {
        let mut is_top = true;
        loop {
            let cur_version: i64;
            if cur_kind == "reconcile" {
                let link_settled = cur_payload.get("effects_settled").and_then(Value::as_bool);
                let link_stopped_field = cur_payload.get("executor_stopped");
                let link_stopped_valid_when_settled = match link_stopped_field {
                    None => true,
                    Some(Value::Bool(true)) => true,
                    Some(_) => false,
                };
                let link_stopped_valid_when_unsettled = match link_stopped_field {
                    None => true,
                    Some(Value::Bool(_)) => true,
                    Some(_) => false,
                };
                let link_outcome = cur_payload.get("outcome").and_then(Value::as_str);
                let link_settlement_and_outcome_valid = if is_top {
                    link_settled == Some(true)
                        && link_stopped_valid_when_settled
                        && link_outcome == Some("succeeded")
                } else {
                    // Mirror `executions/recovery.rs`: an unsettled reconciliation link
                    // with `scope_violation=false` can only be produced when outcome is
                    // `"unknown"` OR when outcome is `"succeeded"` with explicit
                    // `executor_stopped=false`. A settled reconciliation cannot precede
                    // a `caller_observation` or any version gap.
                    match link_settled {
                        Some(true) => {
                            link_stopped_valid_when_settled
                                && link_outcome == Some("succeeded")
                                && prev_child_kind.as_deref() != Some("caller_observation")
                                && !saw_caller_observation_above
                                && !saw_version_gap_above
                        }
                        Some(false) => match link_outcome {
                            Some("unknown") => link_stopped_valid_when_unsettled,
                            Some("succeeded") => link_stopped_field == Some(&Value::Bool(false)),
                            _ => false,
                        },
                        None => false,
                    }
                };
                let Some(this_version) =
                    canonical_positive_version(&cur_payload["execution_version"])
                        .filter(|&v| v >= 2)
                else {
                    return Err(PgError::EvidenceInvalid);
                };
                let link_version_ok = if is_top {
                    this_version == top_version
                } else {
                    prev_child_version.is_some_and(|cv| {
                        this_version < cv
                            && (if link_settled == Some(true) || !cancel_requested {
                                this_version.checked_add(1) == Some(cv)
                            } else {
                                true
                            })
                    })
                };
                let link_note_ok = cur_payload
                    .get("note")
                    .and_then(Value::as_str)
                    .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'));
                if awr_team::request_hash(&cur_payload).map_err(|_| PgError::EvidenceInvalid)?
                    != cur_digest
                    || !cur_payload
                        .get("previous_receipt_id")
                        .is_none_or(Value::is_null)
                    || !link_note_ok
                    || !link_settlement_and_outcome_valid
                    || !link_version_ok
                    || !reconcile_operator_attributed(
                        tx,
                        tenant,
                        project,
                        ctx.work_id,
                        &cur_reporter,
                        &cur_payload,
                        expected_exec_epoch.as_deref(),
                        exec_attestation_grant_version,
                    )
                    .await?
                    || cur_payload["scope_violation"] != false
                    || cur_payload["input_digest"].as_str() != expected_input.as_deref()
                    || cur_payload["output_digest"].as_str() != expected_result.as_deref()
                    || (workspace_settled
                        && cur_payload["output_digest"].as_str() != artifact_digest)
                    || cur_payload["environment_digest"].as_str() != expected_env.as_deref()
                    || cur_payload["observed_paths"] != expected_paths
                    || cur_payload["contract_hash"] != ctx.contract_hash
                    || cur_payload["workstream_id"] != ctx.workstream_id
                    || cur_payload["ownership_version"] != ctx.ownership_version
                    || cur_payload["coordinator_epoch"] != ctx.coordinator_epoch
                    || cur_payload
                        .get("execution_coordinator_epoch")
                        .and_then(Value::as_str)
                        != expected_exec_epoch.as_deref()
                    || cur_payload["execution_session_id"] != session
                {
                    return Err(PgError::EvidenceInvalid);
                }
                if prev_child_version.is_some_and(|cv| this_version.checked_add(1) != Some(cv)) {
                    saw_version_gap_above = true;
                }
                cur_version = this_version;
            } else if cur_kind == "caller_observation" && !is_top {
                executions::baseline_transition::validate_stored_receipt(&cur_payload)?;
                let Some(this_version) =
                    canonical_positive_version(&cur_payload["execution_version"])
                        .filter(|&v| v >= 2)
                else {
                    return Err(PgError::EvidenceInvalid);
                };
                let obs_version_ok = prev_child_version.is_some_and(|cv| {
                    this_version < cv
                        && (if !cancel_requested {
                            this_version.checked_add(1) == Some(cv)
                        } else {
                            true
                        })
                });
                let obs_note_ok = cur_payload
                    .get("note")
                    .and_then(Value::as_str)
                    .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'));
                if workspace_settled
                    || has_settled_shape(&cur_payload)
                    || !cur_payload
                        .get("previous_receipt_id")
                        .is_none_or(Value::is_null)
                    || cur_reporter != exec.get::<_, String>("executor_actor_id")
                    || awr_team::request_hash(&cur_payload).map_err(|_| PgError::EvidenceInvalid)?
                        != cur_digest
                    || !obs_note_ok
                    || !obs_version_ok
                    || cur_payload["outcome"] != "succeeded"
                    || cur_payload["scope_violation"] != false
                    || cur_payload["output_digest"] != top_payload["output_digest"]
                    || cur_payload["observed_paths"] != top_payload["observed_paths"]
                    || cur_payload["contract_hash"] != top_payload["contract_hash"]
                    || cur_payload["workstream_id"] != top_payload["workstream_id"]
                    || cur_payload["ownership_version"] != top_payload["ownership_version"]
                    || cur_payload["coordinator_epoch"].as_str() != expected_exec_epoch.as_deref()
                    || cur_payload["client_id"] != client
                    || cur_payload["session_id"] != session
                {
                    return Err(PgError::EvidenceInvalid);
                }
                if prev_child_version.is_some_and(|cv| this_version.checked_add(1) != Some(cv)) {
                    saw_version_gap_above = true;
                }
                saw_caller_observation_above = true;
                cur_version = this_version;
                if let Some(ws_decl) = cur_payload.get("workspace_settlement") {
                    if cur_payload.get("effects_settled") != Some(&Value::Bool(false))
                        || cur_payload.get("terminal_reported") != Some(&Value::Bool(true))
                        || cur_payload.get("artifact_verified") != Some(&Value::Bool(false))
                    {
                        return Err(PgError::EvidenceInvalid);
                    }
                    Box::pin(executions::settlement::verify_unsettled_declaration(
                        tx, tenant, project, ctx, exec, ws_decl,
                    ))
                    .await?;
                } else if requires_workspace_declaration
                    || cur_payload
                        .get("terminal_reported")
                        .is_some_and(|v| v != &Value::Bool(true))
                    || cur_payload
                        .get("artifact_verified")
                        .is_some_and(|v| v != &Value::Bool(false))
                {
                    return Err(PgError::EvidenceInvalid);
                }
            } else {
                return Err(PgError::EvidenceInvalid);
            }
            prev_child_kind = Some(cur_kind.clone());
            prev_child_version = Some(cur_version);
            is_top = false;
            let parent_id = cur_payload["reviewed_receipt_id"]
                .as_str()
                .ok_or(PgError::EvidenceInvalid)?
                .to_owned();
            if !seen_ids.insert(parent_id.clone()) {
                return Err(PgError::EvidenceInvalid);
            }
            let parent = tx
                .query_opt(
                    "SELECT receipt_kind,digest,payload_json::text,reporter_actor_id FROM awr_team.execution_receipts
                     WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3 AND id=$4",
                    &[&tenant, &project, &id, &parent_id],
                )
                .await?
                .ok_or(PgError::EvidenceInvalid)?;
            let parent_kind: String = parent.get(0);
            let parent_payload_text: String = parent.get(2);
            let parent_payload: Value =
                serde_json::from_str(&parent_payload_text).map_err(|_| PgError::EvidenceInvalid)?;
            if matches!(parent_kind.as_str(), "reconcile" | "caller_observation") {
                cur_kind = parent_kind;
                cur_digest = parent.get(1);
                cur_reporter = parent.get(3);
                cur_payload = parent_payload;
                continue;
            }
            break (parent_id, (parent, parent_payload));
        }
    };
    let (caller, report) = caller;
    let baseline_transition_provenance =
        executions::baseline_transition::validate_stored_receipt(&report)?;
    let root_workspace_settled = workspace_settled || has_settled_shape(&report);
    let root_version_ok = canonical_positive_version(&report["execution_version"])
        .filter(|&v| v >= 2)
        .zip(prev_child_version)
        .is_some_and(|(rv, cv)| {
            rv < cv
                && (if root_workspace_settled || !cancel_requested {
                    rv.checked_add(1) == Some(cv)
                } else {
                    true
                })
        });
    if root_workspace_settled
        && (prev_child_kind.as_deref() == Some("caller_observation")
            || saw_caller_observation_above
            || saw_version_gap_above)
    {
        return Err(PgError::EvidenceInvalid);
    }
    let root_input_ok = if root_workspace_settled {
        report.get("input_digest").and_then(Value::as_str) == expected_input.as_deref()
    } else {
        report
            .get("input_digest")
            .is_none_or(|v| v.as_str() == expected_input.as_deref())
    };
    let expected_fence = exec.get::<_, i64>("fence");
    let root_fence_ok = if root_workspace_settled {
        report
            .get("fence")
            .and_then(Value::as_str)
            .and_then(|v| v.parse::<i64>().ok())
            == Some(expected_fence)
    } else {
        report
            .get("fence")
            .is_none_or(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()) == Some(expected_fence))
    };
    let root_settlement_ok = !root_workspace_settled
        || (report["effects_settled"] == true && report["terminal_reported"] == true);
    let caller_work_ok = if root_workspace_settled {
        report.get("work_id").and_then(Value::as_str) == Some(ctx.work_id)
            && report.get("execution_id").and_then(Value::as_str) == Some(id.as_str())
    } else {
        report
            .get("work_id")
            .is_none_or(|v| v.as_str() == Some(ctx.work_id))
            && report
                .get("execution_id")
                .is_none_or(|v| v.as_str() == Some(id.as_str()))
    };
    let caller_note_ok = report
        .get("note")
        .and_then(Value::as_str)
        .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'));
    if caller.get::<_, String>(0) != "caller_asserted"
        || caller.get::<_, String>(3) != exec.get::<_, String>("executor_actor_id")
        || !report.get("reviewed_receipt_id").is_none_or(Value::is_null)
        || !report.get("previous_receipt_id").is_none_or(Value::is_null)
        || awr_team::request_hash(&report).map_err(|_| PgError::EvidenceInvalid)?
            != caller.get::<_, String>(1)
        || !caller_work_ok
        || !caller_note_ok
        || !root_version_ok
        || !root_input_ok
        || !root_fence_ok
        || !root_settlement_ok
        || report["outcome"] != "succeeded"
        || report["scope_violation"] != false
        || report["output_digest"] != top_payload["output_digest"]
        || report["observed_paths"] != top_payload["observed_paths"]
        || report["contract_hash"] != top_payload["contract_hash"]
        || report["workstream_id"] != top_payload["workstream_id"]
        || report["ownership_version"] != top_payload["ownership_version"]
        || report["coordinator_epoch"].as_str()
            != exec
                .get::<_, Option<String>>("coordinator_epoch")
                .as_deref()
        || report["client_id"] != client
        || report["session_id"] != session
    {
        return Err(PgError::EvidenceInvalid);
    }
    if root_workspace_settled {
        let root_terminal_version = prev_child_version.ok_or(PgError::EvidenceInvalid)?;
        Box::pin(
            executions::settlement::verify_receipt_at_version_with_context(
                tx,
                tenant,
                project,
                ctx,
                exec,
                &report,
                artifact_digest,
                root_terminal_version,
                workspace_settled,
            ),
        )
        .await?;
    } else if let Some(ws_decl) = report.get("workspace_settlement") {
        if report.get("effects_settled") != Some(&Value::Bool(false))
            || report.get("terminal_reported") != Some(&Value::Bool(true))
            || report.get("artifact_verified") != Some(&Value::Bool(false))
        {
            return Err(PgError::EvidenceInvalid);
        }
        Box::pin(executions::settlement::verify_unsettled_declaration(
            tx, tenant, project, ctx, exec, ws_decl,
        ))
        .await?;
    } else {
        if requires_workspace_declaration
            || report
                .get("terminal_reported")
                .is_some_and(|v| v != &Value::Bool(true))
            || report
                .get("artifact_verified")
                .is_some_and(|v| v != &Value::Bool(false))
        {
            return Err(PgError::EvidenceInvalid);
        }
    }
    let observed_paths: Vec<String> = top_payload
        .get("observed_paths")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .map(|v| v.as_str().map(ToOwned::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(PgError::EvidenceInvalid)?;
    if observed_paths.len() > 128
        || observed_paths
            .iter()
            .any(|p| !executions::canonical_path(p))
    {
        return Err(PgError::EvidenceInvalid);
    }
    let declared_scope: Vec<String> = serde_json::from_value(exec.get("declared_scope_json"))
        .map_err(|_| PgError::EvidenceInvalid)?;
    let scope_contract_row = tx
        .query_opt(
            "SELECT c.contract_json::text
             FROM awr_team.work_contracts c
             JOIN awr_team.projects p
               ON p.tenant_id = c.tenant_id AND p.id = c.project_id
             WHERE c.tenant_id = $1 AND c.project_id = $2
               AND c.scope_id = 'main' AND c.work_id = $3 AND c.contract_hash = $4
             ORDER BY (c.snapshot_id = p.active_snapshot_id) DESC, c.snapshot_id DESC
             LIMIT 1",
            &[&tenant, &project, &ctx.work_id, &ctx.contract_hash],
        )
        .await?;
    let scope_contract = match scope_contract_row {
        Some(row) => {
            let text: String = row.get(0);
            let contract: awr_team::WorkContract =
                serde_json::from_str(&text).map_err(|_| PgError::EvidenceInvalid)?;
            if contract.work_id.as_str() != ctx.work_id
                || contract.hash().map_err(|_| PgError::EvidenceInvalid)? != ctx.contract_hash
            {
                return Err(PgError::EvidenceInvalid);
            }
            Some(contract)
        }
        None => None,
    };
    let scope_exceeded = if let Some(contract) = scope_contract.as_ref() {
        let claim_id: Option<String> = exec.get("claim_id");
        executions::observed_paths_exceed_effective_scope(
            tx,
            tenant,
            project,
            ctx.work_id,
            claim_id.as_deref(),
            contract,
            &declared_scope,
            &observed_paths,
        )
        .await?
    } else {
        !observed_paths.is_empty()
            && observed_paths.iter().any(|p| {
                !declared_scope
                    .iter()
                    .any(|s| executions::canonical_path(s) && crate::graph::path_within_scope(s, p))
            })
    };
    if scope_exceeded {
        return Err(PgError::EvidenceInvalid);
    }
    let all_receipt_rows = tx
        .query(
            "SELECT id,receipt_kind FROM awr_team.execution_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3",
            &[&tenant, &project, &id],
        )
        .await?;
    let mut caller_root_count = 0usize;
    for rrow in all_receipt_rows {
        let rid: String = rrow.get(0);
        let rkind: String = rrow.get(1);
        if rkind == "caller_asserted" {
            caller_root_count += 1;
            if rid != caller_id {
                return Err(PgError::EvidenceInvalid);
            }
        } else if !seen_ids.contains(&rid) {
            return Err(PgError::EvidenceInvalid);
        }
    }
    if caller_root_count != 1 {
        return Err(PgError::EvidenceInvalid);
    }
    let mut binding = json!({"caller_receipt_id":caller_id,"reconcile_receipt_id":receipt_id,
        "executor_client_id":client,"execution_basis":"caller_asserted_reconciled"});
    if let Some(provenance) = baseline_transition_provenance {
        binding["baseline_transition_provenance"] = provenance;
    }
    Ok(binding)
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_operator_attributed(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    expected_work_id: &str,
    reporter_actor_id: &str,
    payload: &Value,
    expected_exec_epoch: Option<&str>,
    exec_attestation_grant_version: Option<i64>,
) -> PgResult<bool> {
    let Some(op_session_id) = payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
    else {
        return Ok(false);
    };
    let Some(op_client_id) = payload
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
    else {
        return Ok(false);
    };
    let Some(op_actor_kind) = payload
        .get("actor_kind")
        .and_then(Value::as_str)
        .filter(|k| matches!(*k, "human" | "system"))
    else {
        return Ok(false);
    };
    let Some(coord_epoch) = payload
        .get("coordinator_epoch")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
    else {
        return Ok(false);
    };
    if payload
        .get("grant_version")
        .and_then(Value::as_str)
        .and_then(executions::settlement::canonical_positive_i64)
        .is_none()
    {
        return Ok(false);
    }
    let admitted_grant_ok = match (
        payload.get("admission_attestation_grant_version"),
        exec_attestation_grant_version,
    ) {
        (None | Some(Value::Null), None) => true,
        (Some(Value::String(s)), Some(av)) => {
            executions::settlement::canonical_positive_i64(s) == Some(av)
        }
        _ => false,
    };
    if !admitted_grant_ok {
        return Ok(false);
    }
    let outcome = payload.get("outcome").and_then(Value::as_str);
    let epoch_review_ok = if expected_exec_epoch == Some(coord_epoch) {
        payload
            .get("previous_epoch_recovery")
            .is_none_or(Value::is_null)
            && payload
                .get("recovery_review_basis")
                .is_none_or(Value::is_null)
    } else {
        payload
            .get("previous_epoch_recovery")
            .and_then(Value::as_object)
            .is_some_and(|obj| {
                obj.len() == 3
                    && obj
                        .get("execution_epoch")
                        .and_then(Value::as_str)
                        .is_some_and(|s| {
                            !s.trim().is_empty()
                                && s.len() <= 128
                                && !s.contains('\0')
                                && expected_exec_epoch == Some(s)
                        })
                    && obj
                        .get("review_reference")
                        .and_then(Value::as_str)
                        .is_some_and(|s| {
                            !s.trim().is_empty()
                                && s.len() <= 2048
                                && !s.chars().any(char::is_control)
                        })
                    && obj
                        .get("executor_stopped")
                        .and_then(Value::as_bool)
                        .is_some_and(|stopped| outcome == Some("unknown") || stopped)
            })
            && payload.get("recovery_review_basis").and_then(Value::as_str)
                == Some("authorized_operator_assertion")
    };
    if !epoch_review_ok {
        return Ok(false);
    }
    let Some(row) = tx
        .query_opt(
            "SELECT s.actor_id, s.client_id, s.work_id, a.kind
             FROM awr_team.sessions s
             JOIN awr_team.actors a
               ON a.tenant_id = s.tenant_id AND a.id = s.actor_id
             WHERE s.tenant_id = $1 AND s.project_id = $2 AND s.id = $3",
            &[&tenant, &project, &op_session_id],
        )
        .await?
    else {
        return Ok(false);
    };
    Ok(row.get::<_, String>(0) == reporter_actor_id
        && row.get::<_, String>(1) == op_client_id
        && row.get::<_, Option<String>>(2).as_deref() == Some(expected_work_id)
        && row.get::<_, String>(3) == op_actor_kind)
}
