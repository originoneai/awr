//! A controlled runner may clear only its precisely attributed report barrier.
//! Aggregate, historical and subsequently overwritten barriers stay operator-only.
use super::*;

pub(super) fn grant_matches(run: &Row, auth: &ReaderAuthority, stream: &Id) -> bool {
    run.get::<_, Option<i64>>("attestation_grant_version")
        .zip(auth.grant_versions.get(stream))
        .is_some_and(|(admitted, current)| admitted == *current)
}

fn controlled(run: &Row, auth: &ReaderAuthority, stream: &Id, contract: &str) -> bool {
    run.get::<_, Option<String>>("admission_mode").as_deref() == Some("reference_write_v1")
        && auth.execution_access.get(stream).is_some_and(|a| a.attest)
        && grant_matches(run, auth, stream)
        && run.get::<_, String>("executor_actor_id") == auth.actor_id
        && run
            .get::<_, Option<String>>("executor_client_id")
            .as_deref()
            == Some(&auth.client_id)
        && run.get::<_, Option<String>>("coordinator_epoch").as_deref() == Some(&auth.epoch)
        && run.get::<_, String>("contract_hash") == contract
        && run.get::<_, i64>("work_last_fence") == run.get::<_, i64>("fence")
}

async fn exact_resources(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
) -> PgResult<bool> {
    let declared: Vec<String> = serde_json::from_value(run.get("declared_scope_json"))
        .map_err(|_| PgError::SourceDivergence)?;
    let Ok(paths) = settlement::normalized_scope(&declared) else {
        return Ok(false);
    };
    let Some(generation) = run.get::<_, Option<i64>>("admission_lease_version") else {
        return Ok(false);
    };
    let rows = tx
        .query(
            "SELECT execution_id,resource_kind,canonical_key,worktree_id,lease_generation,fence
        FROM awr_team.resource_reservations WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
          AND state IN ('reserved','unknown') ORDER BY id",
            &[&tenant, &project, &run.get::<_, String>("work_id")],
        )
        .await?;
    let mut seen = std::collections::BTreeSet::new();
    Ok(rows.len() == paths.len()
        && rows.iter().all(|r| {
            let key: String = r.get(2);
            r.get::<_, Option<String>>(0).as_deref() == Some(run.get::<_, String>("id").as_str())
                && r.get::<_, String>(1) == "dir"
                && paths.contains(&key)
                && seen.insert(key)
                && r.get::<_, String>(3).is_empty()
                && r.get::<_, i64>(4) == generation
                && r.get::<_, i64>(5) == run.get::<_, i64>("fence")
        }))
}

async fn unexposed(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    run: &Row,
) -> PgResult<bool> {
    Ok(tx.query_one("SELECT
        NOT EXISTS(SELECT 1 FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
          AND id<>$4 AND state NOT IN ('succeeded','failed','cancelled'))
        AND NOT EXISTS(SELECT 1 FROM awr_team.outbox o JOIN awr_team.executions e
          ON e.tenant_id=o.tenant_id AND e.project_id=o.project_id AND e.id=o.aggregate_id
          WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=$3)
        AND EXISTS(SELECT 1 FROM awr_team.work_contracts c JOIN awr_team.work_scopes s
          ON s.tenant_id=c.tenant_id AND s.project_id=c.project_id AND s.id=c.scope_id
          WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.work_id=$3 AND c.snapshot_id=$5
            AND c.scope_id='main' AND c.definition_state='enabled' AND s.status='active')",
        &[&tenant,&project,&run.get::<_,String>("work_id"),&run.get::<_,String>("id"),&auth.snapshot]).await?.get(0))
}

pub(super) async fn available(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    stream: &Id,
    contract: &str,
    run: &Row,
    latest: Option<&Value>,
) -> PgResult<bool> {
    let Some(latest) = latest else {
        return Ok(false);
    };
    let Some(latest_id) = latest["receipt_id"].as_str() else {
        return Ok(false);
    };
    let run_id: String = run.get("id");
    let work_id: String = run.get("work_id");
    let claim_id: Option<String> = run.get("claim_id");
    if !controlled(run, auth, stream, contract)
        || run.get::<_, String>("state") != "unknown"
        || run.get::<_, bool>("workspace_effects_settled")
        || !run.get::<_, bool>("recovery_blocked")
        || run
            .get::<_, Option<String>>("recovery_execution_id")
            .as_deref()
            != Some(run_id.as_str())
        || run
            .get::<_, Option<String>>("recovery_receipt_id")
            .as_deref()
            != Some(latest_id)
    {
        return Ok(false);
    }
    let Ok(declared_scope) = serde_json::from_value::<Vec<String>>(run.get("declared_scope_json"))
    else {
        return Ok(false);
    };
    let Some(contract_row) = tx
        .query_opt(
            "SELECT c.contract_json::text
             FROM awr_team.work_contracts c
             JOIN awr_team.projects p
               ON p.tenant_id = c.tenant_id AND p.id = c.project_id
             WHERE c.tenant_id = $1 AND c.project_id = $2
               AND c.scope_id = 'main' AND c.work_id = $3 AND c.contract_hash = $4
             ORDER BY (c.snapshot_id = p.active_snapshot_id) DESC, c.snapshot_id DESC
             LIMIT 1",
            &[&tenant, &project, &work_id, &contract],
        )
        .await?
    else {
        return Ok(false);
    };
    let contract_text: String = contract_row.get(0);
    let Ok(work_contract) = serde_json::from_str::<awr_team::WorkContract>(&contract_text) else {
        return Ok(false);
    };
    if work_contract.work_id.as_str() != work_id
        || work_contract.hash().ok().as_deref() != Some(contract)
    {
        return Ok(false);
    }
    let all_rows = tx
        .query(
            "SELECT id,receipt_kind,digest,payload_json::text,reporter_actor_id
             FROM awr_team.execution_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3",
            &[&tenant, &project, &run_id],
        )
        .await?;
    let mut by_id = std::collections::HashMap::with_capacity(all_rows.len());
    for row in all_rows {
        let rid: String = row.get(0);
        let rkind: String = row.get(1);
        let rdigest: String = row.get(2);
        let rtext: String = row.get(3);
        let rreporter: String = row.get(4);
        by_id.insert(rid, (rkind, rdigest, rtext, rreporter));
    }
    let expected_session = run
        .get::<_, Option<String>>("session_id")
        .unwrap_or_default();
    let expected_ownership = run.get::<_, Option<i64>>("ownership_version");
    let cancel_requested: bool = run.get("cancel_requested");
    let run_exec_version: i64 = run.get("execution_version");
    let mut is_top = true;
    let mut prev_child_version: Option<i64> = None;
    let mut seen = std::collections::BTreeSet::new();
    let mut cur_id = latest_id.to_owned();
    let has_forbidden_settled_fields = |p: &Value| {
        p.get("effects_settled")
            .is_some_and(|v| v != &Value::Bool(false))
            || p.get("artifact_verified")
                .is_some_and(|v| v != &Value::Bool(false))
            || p.get("settlement_policy").is_some()
            || p.get("settlement_scope").is_some()
            || p.get("resource_proof").is_some()
            || p.get("admission_mode").is_some()
            || p.get("admission_lease_version").is_some()
            || p.get("lease_observation").is_some()
            || p.get("claim_id").is_some()
            || p.get("fence").is_some()
            || p.get("session_version").is_some()
            || p.get("environment_digest").is_some()
            || p.get("input_digest").is_some()
            || p.get("work_id").is_some()
            || p.get("execution_id").is_some()
            || p.get("workspace_settlement").is_some()
            || p.get("previous_receipt_id").is_some_and(|v| !v.is_null())
    };
    loop {
        if !seen.insert(cur_id.clone()) {
            return Ok(false);
        }
        let Some((kind, digest_str, payload_text, reporter)) = by_id.get(&cur_id) else {
            return Ok(false);
        };
        let Ok(payload) = serde_json::from_str::<Value>(payload_text) else {
            return Ok(false);
        };
        let Some(this_v) = payload["execution_version"]
            .as_str()
            .and_then(settlement::canonical_positive_receipt_version)
            .filter(|&v| v >= 2)
        else {
            return Ok(false);
        };
        let version_ok = if is_top {
            if cancel_requested {
                this_v < run_exec_version
            } else {
                this_v.checked_add(1) == Some(run_exec_version)
            }
        } else {
            prev_child_version.is_some_and(|cv| {
                this_v < cv && (cancel_requested || this_v.checked_add(1) == Some(cv))
            })
        };
        let Some(outcome) = payload.get("outcome").and_then(Value::as_str) else {
            return Ok(false);
        };
        let output_ok = match payload.get("output_digest") {
            None | Some(Value::Null) => outcome != "succeeded",
            Some(Value::String(s)) => digest(s),
            _ => false,
        };
        let note_ok = payload
            .get("note")
            .and_then(Value::as_str)
            .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'));
        let Some(observed_paths) = payload
            .get("observed_paths")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
        else {
            return Ok(false);
        };
        if reporter != &auth.actor_id
            || !matches!(kind.as_str(), "caller_asserted" | "caller_observation")
            || awr_team::request_hash(&payload).ok().as_deref() != Some(digest_str.as_str())
            || !version_ok
            || !matches!(outcome, "succeeded" | "failed" | "cancelled" | "unknown")
            || !payload
                .get("terminal_reported")
                .is_none_or(|v| v == &Value::Bool(outcome != "unknown"))
            || !output_ok
            || !note_ok
            || baseline_transition::validate_stored_receipt(&payload).is_err()
            || has_forbidden_settled_fields(&payload)
            || observed_paths.len() > 128
            || observed_paths.iter().any(|p| !canonical_path(p))
            || payload["scope_violation"] != false
            || payload["client_id"] != auth.client_id
            || payload["session_id"] != expected_session
            || payload["coordinator_epoch"] != auth.epoch
            || payload["contract_hash"] != contract
            || payload["workstream_id"] != stream.to_string()
            || payload["ownership_version"]
                .as_str()
                .and_then(settlement::canonical_positive_receipt_version)
                != expected_ownership
            || observed_paths_exceed_effective_scope(
                tx,
                tenant,
                project,
                &work_id,
                claim_id.as_deref(),
                &work_contract,
                &declared_scope,
                &observed_paths,
            )
            .await?
        {
            return Ok(false);
        }
        if kind == "caller_asserted" {
            if !payload
                .get("reviewed_receipt_id")
                .is_none_or(Value::is_null)
            {
                return Ok(false);
            }
            break;
        }
        let Some(parent_id) = payload
            .get("reviewed_receipt_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(false);
        };
        is_top = false;
        prev_child_version = Some(this_v);
        cur_id = parent_id.to_owned();
    }
    if seen.len() != by_id.len() {
        return Ok(false);
    }
    Ok(exact_resources(tx, tenant, project, run).await?
        && unexposed(tx, tenant, project, auth, run).await?)
}

pub(super) async fn may_attribute(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    stream: &Id,
    contract: &str,
    run: &Row,
    exceeded: bool,
) -> PgResult<bool> {
    if exceeded || !run.get::<_, bool>("lease_live") || !controlled(run, auth, stream, contract) {
        return Ok(false);
    }
    if run.get::<_, bool>("recovery_blocked") {
        let latest =
            recovery::latest_receipt(tx, tenant, project, &run.get::<_, String>("id")).await?;
        return available(
            tx,
            tenant,
            project,
            auth,
            stream,
            contract,
            run,
            latest.as_ref(),
        )
        .await;
    }
    Ok(exact_resources(tx, tenant, project, run).await?
        && unexposed(tx, tenant, project, auth, run).await?)
}

pub(super) async fn attribute(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
    receipt: &str,
) -> PgResult<()> {
    let changed = tx.execute("UPDATE awr_team.work_runtime SET recovery_execution_id=$4,recovery_receipt_id=$5
        WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3 AND recovery_blocked",
        &[&tenant,&project,&run.get::<_,String>("work_id"),&run.get::<_,String>("id"),&receipt]).await?;
    if changed != 1 {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(())
}
