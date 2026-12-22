//! Source admission derives impact and settlement from persisted project facts.
//! The caller's affected/stopped lists never authorize an execution transition.
use super::*;
use awr_core::DeliveryVersionPolicy;
use awr_team::DependencyAcceptanceMode;
use serde_json::json;
use std::collections::VecDeque;
use tokio_postgres::Row;

pub(super) async fn derive(
    candidate: &SourceProjection,
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    previous: Option<&str>,
) -> PgResult<BTreeSet<String>> {
    derive_inner(candidate, tx, tenant, project, previous, true).await
}

pub(super) async fn dependency_influence(
    candidate: &SourceProjection,
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    previous: Option<&str>,
) -> PgResult<BTreeSet<String>> {
    derive_inner(candidate, tx, tenant, project, previous, false).await
}

async fn derive_inner(
    candidate: &SourceProjection,
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    previous: Option<&str>,
    preserve_fixed: bool,
) -> PgResult<BTreeSet<String>> {
    let Some(snapshot) = previous else {
        require_known_effects(
            tx,
            tenant,
            project,
            &candidate.hashes.keys().cloned().collect::<Vec<_>>(),
            candidate.bundle.is_some(),
        )
        .await?;
        return Ok(candidate.hashes.keys().cloned().collect());
    };
    let previous_row = tx
        .query_opt(
            "SELECT id, source_ref_json FROM awr_team.source_snapshots WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &snapshot],
        )
        .await?
        .ok_or(PgError::SourceDivergence)?;
    let previous_source_ref: Value = previous_row.get(1);
    let catalog: Option<WorkstreamCatalog> = tx
        .query_opt(
            "SELECT catalog_json FROM awr_team.workstream_catalogs WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
            &[&tenant, &project, &snapshot],
        )
        .await?
        .map(|row| serde_json::from_value(row.get(0)).map_err(|_| PgError::SourceDivergence))
        .transpose()?;
    if let Some(catalog) = &catalog {
        catalog.validate()?;
        if catalog.project_id != project {
            return Err(PgError::SourceDivergence);
        }
    }
    let rows = tx.query(
        "SELECT c.work_id,c.contract_hash,c.contract_json::text,o.workstream_id,o.ownership_version,
                current.workstream_id AS current_stream,current.ownership_version AS current_ownership,c.definition_state
         FROM awr_team.work_contracts c
         LEFT JOIN awr_team.workstream_snapshot_ownership o
           ON o.tenant_id=c.tenant_id AND o.project_id=c.project_id AND o.snapshot_id=c.snapshot_id
          AND o.scope_id=c.scope_id AND o.work_id=c.work_id
         LEFT JOIN awr_team.workstream_ownership current
           ON current.tenant_id=c.tenant_id AND current.project_id=c.project_id AND current.work_id=c.work_id
         WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND c.scope_id='main'",
        &[&tenant,&project,&snapshot],
    ).await?;
    if rows.is_empty() {
        let is_bootstrap = matches!(
            previous_source_ref.get("kind").and_then(Value::as_str),
            Some("dynamic_project_bootstrap" | "server_directory_bootstrap")
        );
        if !is_bootstrap {
            return Err(PgError::SourceDivergence);
        }
        let added: Vec<String> = candidate.hashes.keys().cloned().collect();
        require_known_effects(tx, tenant, project, &added, candidate.bundle.is_some()).await?;
        return Ok(candidate.hashes.keys().cloned().collect());
    }
    let mut contracts = BTreeMap::new();
    let mut affected = BTreeSet::new();
    let mut old_edges = Vec::new();
    for row in rows {
        let work: String = row.get(0);
        let hash: String = row.get(1);
        let contract_text: String = row.get(2);
        let contract: WorkContract =
            serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
        if contract.work_id.as_str() != work
            || contract.hash().map_err(|_| PgError::SourceDivergence)? != hash
        {
            return Err(PgError::SourceDivergence);
        }
        if let Some(old) = &catalog {
            let owner: String = row
                .get::<_, Option<String>>(3)
                .ok_or(PgError::SourceDivergence)?;
            let version: i64 = row
                .get::<_, Option<i64>>(4)
                .ok_or(PgError::SourceDivergence)?;
            if row.get::<_, Option<String>>("current_stream").as_deref() != Some(&owner)
                || row.get::<_, Option<i64>>("current_ownership") != Some(version)
            {
                return Err(PgError::SourceDivergence);
            }
            let id = owner.parse().map_err(|_| PgError::SourceDivergence)?;
            let stream = old.get(id)?;
            if candidate
                .bundle
                .as_ref()
                .and_then(|b| b.catalog.get(id).ok())
                != Some(stream)
            {
                affected.insert(work.clone());
            }
        } else if candidate.bundle.is_some() {
            // First explicit ownership is a real context change, not attribution
            // of a historical legacy executor to today's catalog.
            affected.insert(work.clone());
        }
        if candidate
            .definitions
            .as_ref()
            .and_then(|d| d.works.get(&work))
            .is_some_and(|d| {
                d.definition_state.as_str() != row.get::<_, String>("definition_state")
            })
        {
            affected.insert(work.clone());
        }
        if candidate.hashes.get(&work) != Some(&hash) {
            affected.insert(work.clone());
        }
        for upstream in &contract.required_dependencies {
            old_edges.push(DependencyEdge {
                from: work.clone(),
                to: upstream.clone(),
                relation: "requires".into(),
                required: true,
            });
        }
        contracts.insert(work, contract);
    }
    if catalog.is_some() {
        validate_required_graph(&contracts.keys().cloned().collect::<Vec<_>>(), &old_edges)?;
    }
    require_known_effects(
        tx,
        tenant,
        project,
        &contracts.keys().cloned().collect::<Vec<_>>(),
        catalog.is_some() || candidate.bundle.is_some(),
    )
    .await?;
    affected.extend(
        candidate
            .hashes
            .keys()
            .filter(|w| !contracts.contains_key(*w))
            .cloned(),
    );
    let mut downstream: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in old_edges.iter().chain(candidate.edges.iter()) {
        downstream
            .entry(edge.to.clone())
            .or_default()
            .insert(edge.from.clone());
    }
    let next: BTreeMap<_, _> = candidate
        .contracts
        .iter()
        .map(|c| (c.work_id.as_str(), c))
        .collect();
    let mut pending: VecDeque<_> = affected.iter().cloned().collect();
    while let Some(upstream) = pending.pop_front() {
        for consumer in downstream.get(&upstream).into_iter().flatten() {
            if affected.contains(consumer) {
                continue;
            }
            // The consumer's own changed contract/catalog is an independent
            // seed. Only unchanged, currently verified fixed adoption cuts a
            // provider-version propagation edge in either graph.
            let fixed = next.get(consumer.as_str()).and_then(|c| {
                match c.dependency_acceptance.get(&upstream) {
                    Some(DependencyAcceptanceMode::CrossWorkstream(policy))
                        if policy.version_policy == DeliveryVersionPolicy::FixedDelivery =>
                    {
                        Some(*policy)
                    }
                    _ => None,
                }
            });
            let preserved = if let Some(policy) = fixed.filter(|_| preserve_fixed) {
                crate::cross_workstream_adoption::adopted_receipt(
                    tx, tenant, project, snapshot, consumer, &upstream, policy,
                )
                .await?
                .is_some()
            } else {
                false
            };
            if !preserved && affected.insert(consumer.clone()) {
                pending.push_back(consumer.clone());
            }
        }
    }
    Ok(affected)
}

async fn require_known_effects(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    known: &[String],
    scoped: bool,
) -> PgResult<()> {
    let blocked: bool = tx.query_one(
        "SELECT EXISTS(SELECT 1 FROM awr_team.executions e
            LEFT JOIN awr_team.workstream_ownership o ON o.tenant_id=e.tenant_id AND o.project_id=e.project_id AND o.work_id=e.work_id
            WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.state NOT IN ('succeeded','failed','cancelled')
              AND (NOT e.work_id=ANY($3) OR ($4 AND (e.scope_id<>'main' OR e.workstream_id IS NULL
                OR e.workstream_id IS DISTINCT FROM o.workstream_id OR e.ownership_version IS DISTINCT FROM o.ownership_version))))
          OR EXISTS(SELECT 1 FROM awr_team.work_runtime
            WHERE tenant_id=$1 AND project_id=$2 AND recovery_blocked AND NOT work_id=ANY($3))
          OR EXISTS(SELECT 1 FROM awr_team.resource_reservations
            WHERE tenant_id=$1 AND project_id=$2 AND state IN ('reserved','unknown') AND NOT work_id=ANY($3))
          OR EXISTS(SELECT 1 FROM awr_team.delivery_integration_intents i
            LEFT JOIN awr_team.workstream_ownership o ON o.tenant_id=i.tenant_id AND o.project_id=i.project_id AND o.work_id=i.work_id
            WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.state IN ('prepared','leased','dispatched','unknown')
              AND (NOT i.work_id=ANY($3) OR ($4 AND i.request_json->'prepare'->'read_set'->>'workstream_id' IS DISTINCT FROM o.workstream_id)))",
        &[&tenant,&project,&known,&scoped],
    ).await?.get(0);
    if blocked {
        return Err(PgError::RecoveryBlocked);
    }
    Ok(())
}

pub(super) async fn require_settled(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    affected: &BTreeSet<String>,
) -> PgResult<()> {
    let ids: Vec<_> = affected.iter().cloned().collect();
    let blocked: bool = tx.query_one(
        "SELECT EXISTS(SELECT 1 FROM awr_team.work_runtime
            WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=ANY($3) AND recovery_blocked)
          OR EXISTS(SELECT 1 FROM awr_team.resource_reservations
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=ANY($3) AND state IN ('reserved','unknown'))
          OR EXISTS(SELECT 1 FROM awr_team.outbox o JOIN awr_team.executions e
            ON e.tenant_id=o.tenant_id AND e.project_id=o.project_id AND e.id=o.aggregate_id
            WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=ANY($3) AND o.state IN ('pending','sending'))
          OR EXISTS(SELECT 1 FROM awr_team.delivery_integration_intents
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=ANY($3) AND state IN ('prepared','leased','dispatched','unknown'))
          OR EXISTS(SELECT 1 FROM awr_team.delivery_integration_target_guards g
            JOIN awr_team.delivery_integration_intents i ON i.tenant_id=g.tenant_id AND i.project_id=g.project_id AND i.id=g.intent_id
            WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.work_id=ANY($3))",
        &[&tenant,&project,&ids],
    ).await?.get(0);
    if blocked {
        return Err(PgError::RecoveryBlocked);
    }
    let executions = tx.query(
        "SELECT e.*,
            EXISTS(SELECT 1 FROM awr_team.outbox o WHERE o.tenant_id=e.tenant_id AND o.project_id=e.project_id AND o.aggregate_id=e.id) AS exposed_outbox,
            EXISTS(SELECT 1 FROM awr_team.execution_receipts r WHERE r.tenant_id=e.tenant_id AND r.project_id=e.project_id AND r.execution_id=e.id) AS exposed_receipt
         FROM awr_team.executions e WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=ANY($3)",
        &[&tenant,&project,&ids],
    ).await?;
    for run in executions {
        let state: String = run.get("state");
        if matches!(state.as_str(), "prepared" | "cancelled")
            && !run.get::<_, bool>("exposed_outbox")
            && !run.get::<_, bool>("exposed_receipt")
            && !run.get::<_, bool>("terminal_reported")
        {
            continue;
        }
        if !matches!(state.as_str(), "succeeded" | "failed" | "cancelled") {
            return Err(PgError::RecoveryBlocked);
        }
        let receipt = tx.query_opt(
            "SELECT id,receipt_kind,digest,payload_json::text,reporter_actor_id FROM awr_team.execution_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3
             ORDER BY (CASE WHEN payload_json->>'execution_version' ~ '^[1-9][0-9]{0,17}$'
                            THEN (payload_json->>'execution_version')::bigint
                            ELSE NULL END) DESC NULLS LAST,
                      created_at DESC, id DESC LIMIT 1",
            &[&tenant,&project,&run.get::<_,String>("id")],
        ).await?.ok_or(PgError::RecoveryBlocked)?;
        let top_id: String = receipt.get(0);
        let kind: String = receipt.get(1);
        let hash: String = receipt.get(2);
        let payload_text: String = receipt.get(3);
        let top_reporter: String = receipt.get(4);
        let payload: Value =
            serde_json::from_str(&payload_text).map_err(|_| PgError::RecoveryBlocked)?;
        let retained_session_version: Option<i64> = match run.get::<_, Option<String>>("session_id")
        {
            Some(ref sid) => tx
                .query_opt(
                    "SELECT session_version FROM awr_team.sessions
                         WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant, &project, sid],
                )
                .await?
                .map(|r| r.get(0)),
            None => None,
        };
        let retained_lease_version: Option<i64> = match run.get::<_, Option<String>>("claim_id") {
            Some(ref cid) => tx
                .query_opt(
                    "SELECT lease_version FROM awr_team.claims
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant, &project, cid],
                )
                .await?
                .map(|r| r.get(0)),
            None => None,
        };
        let counters = RetainedCounters {
            session_version: retained_session_version,
            lease_version: retained_lease_version,
        };
        let exec_contract = load_execution_contract(tx, tenant, project, &run).await?;
        if awr_team::request_hash(&payload).map_err(|_| PgError::EvidenceInvalid)? != hash
            || !bound_terminal_receipt(&run, &payload, &kind, &counters)
        {
            return Err(PgError::RecoveryBlocked);
        }
        if receipt_scope_exceeds_admission(
            tx,
            tenant,
            project,
            &run,
            exec_contract.as_ref(),
            &payload,
        )
        .await?
            && payload.get("scope_violation") != Some(&Value::Bool(true))
        {
            return Err(PgError::RecoveryBlocked);
        }
        if kind == "caller_asserted" {
            let run_id: String = run.get("id");
            let total_receipts: i64 = tx
                .query_one(
                    "SELECT count(*) FROM awr_team.execution_receipts
                     WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3",
                    &[&tenant, &project, &run_id],
                )
                .await?
                .get(0);
            if top_reporter != run.get::<_, String>("executor_actor_id")
                || total_receipts != 1
                || !payload
                    .get("reviewed_receipt_id")
                    .is_none_or(Value::is_null)
                || !payload
                    .get("previous_receipt_id")
                    .is_none_or(Value::is_null)
                || !crate::workstream_command::executions::settlement::verify_lease_observation_for_policy(
                    tx, &run, &payload,
                )
                .await?
                || !Box::pin(workspace_resources_match(
                    tx, tenant, project, &run, &payload,
                ))
                .await?
            {
                return Err(PgError::RecoveryBlocked);
            }
        } else {
            if !recovery_receipt_attributed(
                tx,
                tenant,
                project,
                &run,
                &kind,
                &top_reporter,
                &payload,
                true,
            )
            .await?
            {
                return Err(PgError::RecoveryBlocked);
            }
            let run_id: String = run.get("id");
            let run_settled: bool = run.get("workspace_effects_settled");
            if run_settled
                || run
                    .get::<_, Option<Value>>("settlement_policy_json")
                    .is_some()
            {
                if !Box::pin(contract_settlement_policy_matches(
                    tx, tenant, project, &run,
                ))
                .await?
                {
                    return Err(PgError::RecoveryBlocked);
                }
            } else if run.get::<_, Option<String>>("admission_mode").as_deref()
                == Some("caller_managed")
            {
                let work_id: String = run.get("work_id");
                let contract_hash: String = run.get("contract_hash");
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
                        &[&tenant, &project, &work_id, &contract_hash],
                    )
                    .await?;
                let Some(contract_row) = contract_row else {
                    return Err(PgError::RecoveryBlocked);
                };
                let contract_text: String = contract_row.get(0);
                let Ok(contract) = serde_json::from_str::<awr_team::WorkContract>(&contract_text)
                else {
                    return Err(PgError::RecoveryBlocked);
                };
                if contract.work_id.as_str() != work_id
                    || contract.hash().ok().as_deref() != Some(contract_hash.as_str())
                    || contract.execution_settlement.is_some()
                {
                    return Err(PgError::RecoveryBlocked);
                }
            }
            // Load all receipts for this execution once and follow every
            // declared `reviewed_receipt_id` link down the full chain without
            // an arbitrary depth cap, checking parent existence, cycles,
            // digests, strictly descending canonical versions, intermediate
            // reconciliation facts, and single-root caller validity.
            let all_receipt_rows = tx
                .query(
                    "SELECT id,receipt_kind,digest,payload_json::text,reporter_actor_id
                     FROM awr_team.execution_receipts
                     WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$3",
                    &[&tenant, &project, &run_id],
                )
                .await?;
            let mut receipts_by_id =
                std::collections::HashMap::with_capacity(all_receipt_rows.len());
            let mut caller_ids = Vec::new();
            let mut caller_observation_ids = Vec::new();
            for rrow in all_receipt_rows {
                let rid: String = rrow.get(0);
                let rkind: String = rrow.get(1);
                let rdigest: String = rrow.get(2);
                let rtext: String = rrow.get(3);
                let rreporter: String = rrow.get(4);
                if rkind == "caller_asserted" {
                    caller_ids.push(rid.clone());
                } else if rkind == "caller_observation" {
                    caller_observation_ids.push(rid.clone());
                }
                receipts_by_id.insert(rid, (rkind, rdigest, rtext, rreporter));
            }
            let cancel_requested: bool = run.get("cancel_requested");
            let mut seen_ids = BTreeSet::from([top_id.clone()]);
            let mut cur_kind = kind;
            let mut cur_payload = payload;
            let mut cur_version = positive_decimal(&cur_payload["execution_version"])
                .filter(|&v| v >= 2)
                .ok_or(PgError::RecoveryBlocked)?;
            let top_version = cur_version;
            let mut seen_versions = BTreeSet::from([top_version]);
            let mut seen_versions_by_id = std::collections::HashMap::from([(top_id, top_version)]);
            let mut above_payloads = vec![cur_payload.clone()];
            let mut saw_caller_observation_above = false;
            let mut saw_version_gap_above = false;
            let mut predecessor_spans = Vec::new();
            let mut required_reviewed_ids: Vec<(i64, String)> = Vec::new();
            let mut reached_caller_id: Option<String> = None;
            let mut terminated_at_reconcile_version: Option<i64> = None;
            loop {
                let parent_id = if cur_kind == "trusted_executor" {
                    match cur_payload.get("previous_receipt_id") {
                        Some(Value::String(pid))
                            if !pid.trim().is_empty() && seen_ids.insert(pid.clone()) =>
                        {
                            match cur_payload.get("reviewed_receipt_id") {
                                None | Some(Value::Null) => {}
                                Some(Value::String(rid)) if !rid.trim().is_empty() => {
                                    required_reviewed_ids.push((cur_version, rid.clone()));
                                }
                                _ => return Err(PgError::RecoveryBlocked),
                            }
                            pid.clone()
                        }
                        Some(Value::Null) | None => match cur_payload.get("reviewed_receipt_id") {
                            None | Some(Value::Null) => break,
                            Some(Value::String(pid))
                                if !pid.trim().is_empty() && seen_ids.insert(pid.clone()) =>
                            {
                                pid.clone()
                            }
                            _ => return Err(PgError::RecoveryBlocked),
                        },
                        _ => return Err(PgError::RecoveryBlocked),
                    }
                } else {
                    if !cur_payload
                        .get("previous_receipt_id")
                        .is_none_or(Value::is_null)
                    {
                        return Err(PgError::RecoveryBlocked);
                    }
                    match cur_payload.get("reviewed_receipt_id") {
                        None | Some(Value::Null) => {
                            if cur_kind == "reconcile" {
                                terminated_at_reconcile_version = Some(cur_version);
                            }
                            break;
                        }
                        Some(Value::String(pid))
                            if !pid.trim().is_empty() && seen_ids.insert(pid.clone()) =>
                        {
                            pid.clone()
                        }
                        _ => return Err(PgError::RecoveryBlocked),
                    }
                };
                let Some((parent_kind, parent_digest, parent_text, parent_reporter)) =
                    receipts_by_id.get(&parent_id)
                else {
                    return Err(PgError::RecoveryBlocked);
                };
                let parent_payload: Value =
                    serde_json::from_str(parent_text).map_err(|_| PgError::RecoveryBlocked)?;
                if awr_team::request_hash(&parent_payload).ok().as_deref()
                    != Some(parent_digest.as_str())
                {
                    return Err(PgError::RecoveryBlocked);
                }
                let parent_version = positive_decimal(&parent_payload["execution_version"])
                    .filter(|&v| v >= 2 && v < cur_version)
                    .ok_or(PgError::RecoveryBlocked)?;
                if parent_version.checked_add(1) != Some(cur_version) {
                    if !cancel_requested {
                        return Err(PgError::RecoveryBlocked);
                    }
                    saw_version_gap_above = true;
                }
                if !seen_versions.insert(parent_version) {
                    return Err(PgError::RecoveryBlocked);
                }
                seen_versions_by_id.insert(parent_id.clone(), parent_version);
                if parent_version + 1 < cur_version {
                    predecessor_spans.push((parent_version, cur_version));
                }
                match parent_kind.as_str() {
                    "reconcile" | "trusted_executor" => {
                        if !validate_intermediate_recovery_receipt(
                            &run,
                            &parent_payload,
                            parent_kind,
                        ) || !recovery_receipt_attributed(
                            tx,
                            tenant,
                            project,
                            &run,
                            parent_kind,
                            parent_reporter,
                            &parent_payload,
                            false,
                        )
                        .await?
                        {
                            return Err(PgError::RecoveryBlocked);
                        }
                        let parent_exceeded = receipt_scope_exceeds_admission(
                            tx,
                            tenant,
                            project,
                            &run,
                            exec_contract.as_ref(),
                            &parent_payload,
                        )
                        .await?;
                        if (parent_exceeded
                            && parent_payload.get("scope_violation") != Some(&Value::Bool(true)))
                            || (parent_kind == "trusted_executor"
                                && !parent_exceeded
                                && parent_payload.get("scope_violation")
                                    == Some(&Value::Bool(true)))
                        {
                            return Err(PgError::RecoveryBlocked);
                        }
                        if parent_payload.get("effects_settled") == Some(&Value::Bool(true))
                            && (cur_kind == "caller_observation"
                                || saw_caller_observation_above
                                || saw_version_gap_above
                                || parent_version.checked_add(1) != Some(cur_version)
                                || !above_payloads.iter().all(|desc| {
                                    settled_parent_agrees_with_child(&parent_payload, desc)
                                }))
                        {
                            return Err(PgError::RecoveryBlocked);
                        }
                        above_payloads.push(parent_payload.clone());
                        cur_kind = parent_kind.clone();
                        cur_payload = parent_payload;
                        cur_version = parent_version;
                    }
                    "caller_observation" => {
                        if validate_caller_receipt_for_activation(
                            &run,
                            &parent_payload,
                            parent_reporter,
                            true,
                            &counters,
                        ) != Some(false)
                        {
                            return Err(PgError::RecoveryBlocked);
                        }
                        if receipt_scope_exceeds_admission(
                            tx,
                            tenant,
                            project,
                            &run,
                            exec_contract.as_ref(),
                            &parent_payload,
                        )
                        .await?
                            && parent_payload.get("scope_violation") != Some(&Value::Bool(true))
                        {
                            return Err(PgError::RecoveryBlocked);
                        }
                        saw_caller_observation_above = true;
                        above_payloads.push(parent_payload.clone());
                        cur_kind = parent_kind.clone();
                        cur_payload = parent_payload;
                        cur_version = parent_version;
                    }
                    "caller_asserted" => {
                        let Some(caller_settled) = validate_caller_receipt_for_activation(
                            &run,
                            &parent_payload,
                            parent_reporter,
                            false,
                            &counters,
                        ) else {
                            return Err(PgError::RecoveryBlocked);
                        };
                        if receipt_scope_exceeds_admission(
                            tx,
                            tenant,
                            project,
                            &run,
                            exec_contract.as_ref(),
                            &parent_payload,
                        )
                        .await?
                            && parent_payload.get("scope_violation") != Some(&Value::Bool(true))
                        {
                            return Err(PgError::RecoveryBlocked);
                        }
                        if caller_settled
                            && (cur_kind == "caller_observation"
                                || saw_caller_observation_above
                                || saw_version_gap_above
                                || parent_version.checked_add(1) != Some(cur_version)
                                || !above_payloads.iter().all(|desc| {
                                    settled_parent_agrees_with_child(&parent_payload, desc)
                                })
                                || !crate::workstream_command::executions::settlement::verify_lease_observation_for_policy(
                                    tx,
                                    &run,
                                    &parent_payload,
                                )
                                .await?
                                || !Box::pin(workspace_resources_match(
                                    tx,
                                    tenant,
                                    project,
                                    &run,
                                    &parent_payload,
                                ))
                                .await?)
                        {
                            return Err(PgError::RecoveryBlocked);
                        }
                        reached_caller_id = Some(parent_id);
                        break;
                    }
                    _ => return Err(PgError::RecoveryBlocked),
                }
            }
            if !caller_observation_ids
                .iter()
                .all(|id| seen_ids.contains(id))
            {
                return Err(PgError::RecoveryBlocked);
            }
            let mut all_versions_by_id = seen_versions_by_id.clone();
            let mut unvisited_rows: Vec<(&str, &str, Value, i64)> = Vec::new();
            for (rid, (rkind, rdigest, rtext, rreporter)) in &receipts_by_id {
                if seen_ids.contains(rid) {
                    continue;
                }
                if !matches!(rkind.as_str(), "reconcile" | "trusted_executor") {
                    return Err(PgError::RecoveryBlocked);
                }
                let Ok(rpayload) = serde_json::from_str::<Value>(rtext) else {
                    return Err(PgError::RecoveryBlocked);
                };
                if awr_team::request_hash(&rpayload).ok().as_deref() != Some(rdigest.as_str()) {
                    return Err(PgError::RecoveryBlocked);
                }
                // A settled recovery receipt can never be bypassed or skipped by a later link.
                if rpayload.get("effects_settled") != Some(&Value::Bool(false)) {
                    return Err(PgError::RecoveryBlocked);
                }
                let Some(rv) = positive_decimal(&rpayload["execution_version"]).filter(|&v| v >= 2)
                else {
                    return Err(PgError::RecoveryBlocked);
                };
                if rv >= top_version
                    || !seen_versions.insert(rv)
                    || predecessor_spans.iter().any(|&(lo, hi)| lo < rv && rv < hi)
                    || terminated_at_reconcile_version.is_some_and(|tv| rv < tv)
                    || !validate_intermediate_recovery_receipt(&run, &rpayload, rkind)
                    || !recovery_receipt_attributed(
                        tx, tenant, project, &run, rkind, rreporter, &rpayload, false,
                    )
                    .await?
                {
                    return Err(PgError::RecoveryBlocked);
                }
                let unvisited_exceeded = receipt_scope_exceeds_admission(
                    tx,
                    tenant,
                    project,
                    &run,
                    exec_contract.as_ref(),
                    &rpayload,
                )
                .await?;
                if (unvisited_exceeded
                    && rpayload.get("scope_violation") != Some(&Value::Bool(true)))
                    || (rkind == "trusted_executor"
                        && !unvisited_exceeded
                        && rpayload.get("scope_violation") == Some(&Value::Bool(true)))
                {
                    return Err(PgError::RecoveryBlocked);
                }
                all_versions_by_id.insert(rid.clone(), rv);
                unvisited_rows.push((rid.as_str(), rkind.as_str(), rpayload, rv));
            }
            if !required_reviewed_ids
                .iter()
                .all(|(link_v, rid)| all_versions_by_id.get(rid).is_some_and(|&rv| rv < *link_v))
            {
                return Err(PgError::RecoveryBlocked);
            }
            for (rid, rkind, rpayload, rv) in &unvisited_rows {
                if *rkind == "reconcile" {
                    if !rpayload
                        .get("previous_receipt_id")
                        .is_none_or(Value::is_null)
                    {
                        return Err(PgError::RecoveryBlocked);
                    }
                    match rpayload.get("reviewed_receipt_id") {
                        None | Some(Value::Null) => {
                            if seen_versions.range(..*rv).next().is_some() {
                                return Err(PgError::RecoveryBlocked);
                            }
                        }
                        Some(Value::String(ref_id))
                            if !ref_id.trim().is_empty() && ref_id.as_str() != *rid =>
                        {
                            let Some(&ref_v) = all_versions_by_id.get(ref_id.as_str()) else {
                                return Err(PgError::RecoveryBlocked);
                            };
                            if ref_v >= *rv
                                || (ref_v.checked_add(1) != Some(*rv) && !cancel_requested)
                                || seen_versions.range((ref_v + 1)..*rv).next().is_some()
                            {
                                return Err(PgError::RecoveryBlocked);
                            }
                        }
                        _ => return Err(PgError::RecoveryBlocked),
                    }
                } else {
                    let has_explicit_predecessor = match rpayload.get("previous_receipt_id") {
                        None | Some(Value::Null) => false,
                        Some(Value::String(prev_id))
                            if !prev_id.trim().is_empty() && prev_id.as_str() != *rid =>
                        {
                            let Some(&prev_v) = all_versions_by_id.get(prev_id.as_str()) else {
                                return Err(PgError::RecoveryBlocked);
                            };
                            if prev_v >= *rv
                                || (prev_v.checked_add(1) != Some(*rv) && !cancel_requested)
                                || seen_versions.range((prev_v + 1)..*rv).next().is_some()
                            {
                                return Err(PgError::RecoveryBlocked);
                            }
                            true
                        }
                        _ => return Err(PgError::RecoveryBlocked),
                    };
                    match rpayload.get("reviewed_receipt_id") {
                        None | Some(Value::Null) => {}
                        Some(Value::String(ref_id))
                            if !ref_id.trim().is_empty() && ref_id.as_str() != *rid =>
                        {
                            let Some(&ref_v) = all_versions_by_id.get(ref_id.as_str()) else {
                                return Err(PgError::RecoveryBlocked);
                            };
                            if ref_v >= *rv
                                || (!has_explicit_predecessor
                                    && ((ref_v.checked_add(1) != Some(*rv) && !cancel_requested)
                                        || seen_versions.range((ref_v + 1)..*rv).next().is_some()))
                            {
                                return Err(PgError::RecoveryBlocked);
                            }
                        }
                        _ => return Err(PgError::RecoveryBlocked),
                    }
                }
            }
            match &reached_caller_id {
                Some(root_id) => {
                    if caller_ids.len() != 1 || caller_ids[0] != *root_id {
                        return Err(PgError::RecoveryBlocked);
                    }
                }
                None => {
                    if run_settled || !caller_ids.is_empty() {
                        return Err(PgError::RecoveryBlocked);
                    }
                }
            }
        }
    }
    Ok(())
}

struct RetainedCounters {
    session_version: Option<i64>,
    lease_version: Option<i64>,
}

async fn load_execution_contract(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
) -> PgResult<Option<awr_team::WorkContract>> {
    let work_id: String = run.get("work_id");
    let contract_hash: String = run.get("contract_hash");
    let row = tx
        .query_opt(
            "SELECT c.contract_json::text
             FROM awr_team.work_contracts c
             JOIN awr_team.projects p
               ON p.tenant_id = c.tenant_id AND p.id = c.project_id
             WHERE c.tenant_id = $1 AND c.project_id = $2
               AND c.scope_id = 'main' AND c.work_id = $3 AND c.contract_hash = $4
             ORDER BY (c.snapshot_id = p.active_snapshot_id) DESC, c.snapshot_id DESC
             LIMIT 1",
            &[&tenant, &project, &work_id, &contract_hash],
        )
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let text: String = row.get(0);
    let Ok(contract) = serde_json::from_str::<awr_team::WorkContract>(&text) else {
        return Err(PgError::RecoveryBlocked);
    };
    if contract.work_id.as_str() != work_id
        || contract.hash().ok().as_deref() != Some(contract_hash.as_str())
    {
        return Err(PgError::RecoveryBlocked);
    }
    Ok(Some(contract))
}

async fn receipt_scope_exceeds_admission(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
    contract: Option<&awr_team::WorkContract>,
    payload: &Value,
) -> PgResult<bool> {
    let observed: Vec<String> = payload
        .get("observed_paths")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .map(|v| v.as_str().map(ToOwned::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(PgError::RecoveryBlocked)?;
    if observed.is_empty() {
        return Ok(false);
    }
    let declared: Vec<String> = serde_json::from_value(run.get("declared_scope_json"))
        .map_err(|_| PgError::RecoveryBlocked)?;
    if let Some(contract) = contract {
        let work_id: String = run.get("work_id");
        let claim_id: Option<String> = run.get("claim_id");
        return crate::workstream_command::executions::observed_paths_exceed_effective_scope(
            tx,
            tenant,
            project,
            &work_id,
            claim_id.as_deref(),
            contract,
            &declared,
            &observed,
        )
        .await;
    }
    let within_declared = |path: &str| {
        declared.iter().any(|s| {
            crate::workstream_command::executions::canonical_path(s)
                && crate::graph::path_within_scope(s, path)
        })
    };
    Ok(observed.iter().any(|p| !within_declared(p)))
}

fn is_hex_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_observed_paths(value: Option<&Value>) -> bool {
    let Some(paths) = value.and_then(Value::as_array) else {
        return false;
    };
    paths.len() <= 128
        && paths.iter().all(|p| {
            p.as_str()
                .is_some_and(crate::workstream_command::executions::canonical_path)
        })
}

fn normalized_optional_output(payload: &Value) -> Option<&str> {
    match payload.get("output_digest") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => Some("\0invalid"),
    }
}

fn settled_parent_agrees_with_child(parent: &Value, child: &Value) -> bool {
    let outcome_ok = if child.get("effects_settled") == Some(&Value::Bool(true)) {
        parent.get("outcome") == child.get("outcome")
    } else {
        parent.get("outcome") == child.get("outcome")
            || child.get("outcome").and_then(Value::as_str) == Some("unknown")
    };
    outcome_ok
        && normalized_optional_output(parent) == normalized_optional_output(child)
        && parent.get("environment_digest") == child.get("environment_digest")
        && parent.get("observed_paths") == child.get("observed_paths")
}

async fn recovery_receipt_attributed(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
    kind: &str,
    reporter_actor_id: &str,
    payload: &Value,
    is_top: bool,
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
    let Some(grant_ver) = payload
        .get("grant_version")
        .and_then(Value::as_str)
        .and_then(crate::workstream_command::executions::settlement::canonical_positive_i64)
    else {
        return Ok(false);
    };
    let exec_epoch = run.get::<_, Option<String>>("coordinator_epoch");
    let admitted_grant = run.get::<_, Option<i64>>("attestation_grant_version");
    let admitted_grant_ok = match (
        payload.get("admission_attestation_grant_version"),
        admitted_grant,
    ) {
        (None | Some(Value::Null), None) => true,
        (Some(Value::String(s)), Some(av)) => {
            crate::workstream_command::executions::settlement::canonical_positive_i64(s) == Some(av)
        }
        _ => false,
    };
    if !admitted_grant_ok {
        return Ok(false);
    }
    match kind {
        "reconcile" => {
            let outcome = payload.get("outcome").and_then(Value::as_str);
            let epoch_review_ok = if exec_epoch.as_deref() == Some(coord_epoch) {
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
                                        && exec_epoch.as_deref() == Some(s)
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
        }
        "trusted_executor" => {
            // Preserve compatibility with the existing synthetic intermediate
            // relabeling check in `codex_r24_consistency.rs:722-731`, where a
            // non-attested run's operator reconciliation is relabeled to an
            // unsettled out-of-scope `trusted_executor` row. Every real
            // attestation (and every top `trusted_executor` settlement) binds
            // strictly to the original system executor's actor, client, and
            // session.
            let legacy_r24_synthetic_intermediate = !is_top
                && admitted_grant.is_none()
                && payload
                    .get("admission_attestation_grant_version")
                    .is_none_or(Value::is_null)
                && payload.get("effects_settled") == Some(&Value::Bool(false))
                && payload.get("scope_violation") == Some(&Value::Bool(true));
            if exec_epoch.as_deref() != Some(coord_epoch)
                || !payload
                    .get("previous_epoch_recovery")
                    .is_none_or(Value::is_null)
                || !payload
                    .get("recovery_review_basis")
                    .is_none_or(Value::is_null)
            {
                return Ok(false);
            }
            if !legacy_r24_synthetic_intermediate
                && (admitted_grant != Some(grant_ver)
                    || op_actor_kind != "system"
                    || reporter_actor_id != run.get::<_, String>("executor_actor_id")
                    || run
                        .get::<_, Option<String>>("executor_client_id")
                        .as_deref()
                        != Some(op_client_id)
                    || run.get::<_, Option<String>>("session_id").as_deref() != Some(op_session_id))
            {
                return Ok(false);
            }
        }
        _ => return Ok(false),
    }
    let expected_work_id: String = run.get("work_id");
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
        && row.get::<_, Option<String>>(2).as_deref() == Some(expected_work_id.as_str())
        && row.get::<_, String>(3) == op_actor_kind)
}

fn validate_intermediate_recovery_receipt(run: &Row, payload: &Value, kind: &str) -> bool {
    let Some(outcome) = payload.get("outcome").and_then(Value::as_str) else {
        return false;
    };
    if !matches!(outcome, "succeeded" | "failed" | "cancelled" | "unknown") {
        return false;
    }
    let output_ok = match payload.get("output_digest") {
        None | Some(Value::Null) => outcome != "succeeded",
        Some(Value::String(s)) => is_hex_digest(s),
        _ => false,
    };
    let Some(scope_violation) = payload.get("scope_violation").and_then(Value::as_bool) else {
        return false;
    };
    let executor_stopped = match payload.get("executor_stopped") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        _ => return false,
    };
    let Some(effects_settled) = payload.get("effects_settled").and_then(Value::as_bool) else {
        return false;
    };
    if kind == "reconcile" && scope_violation && outcome == "succeeded" {
        return false;
    }
    let expected_settled = outcome != "unknown"
        && executor_stopped != Some(false)
        && (kind == "reconcile" || !scope_violation);
    output_ok
        && valid_observed_paths(payload.get("observed_paths"))
        && effects_settled == expected_settled
        && required_digest_matches(run, payload, "input_digest")
        && payload
            .get("environment_digest")
            .and_then(Value::as_str)
            .is_some_and(is_hex_digest)
        && required_string_matches(run, payload, "execution_session_id", "session_id")
        && required_string_matches(
            run,
            payload,
            "execution_coordinator_epoch",
            "coordinator_epoch",
        )
        && payload["contract_hash"] == run.get::<_, String>("contract_hash")
        && required_string_matches(run, payload, "workstream_id", "workstream_id")
        && positive_decimal(&payload["ownership_version"])
            .zip(run.get::<_, Option<i64>>("ownership_version"))
            .is_some_and(|(declared, stored)| declared == stored)
        && payload["note"]
            .as_str()
            .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'))
}

/// Returns `Some(true)` for a valid settled caller root, `Some(false)` for a
/// valid unsettled caller report or follow-up observation, or `None` if invalid.
fn validate_caller_receipt_for_activation(
    run: &Row,
    cpayload: &Value,
    creporter: &str,
    is_followup: bool,
    counters: &RetainedCounters,
) -> Option<bool> {
    if creporter != run.get::<_, String>("executor_actor_id") {
        return None;
    }
    let parent_link_ok = if is_followup {
        cpayload
            .get("reviewed_receipt_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    } else {
        cpayload
            .get("reviewed_receipt_id")
            .is_none_or(Value::is_null)
    };
    if !parent_link_ok
        || !cpayload
            .get("previous_receipt_id")
            .is_none_or(Value::is_null)
    {
        return None;
    }
    let outcome = cpayload.get("outcome").and_then(Value::as_str)?;
    if !matches!(outcome, "succeeded" | "failed" | "cancelled" | "unknown") {
        return None;
    }
    let output_ok = match cpayload.get("output_digest") {
        None | Some(Value::Null) => outcome != "succeeded",
        Some(Value::String(s)) => is_hex_digest(s),
        _ => false,
    };
    let run_id: String = run.get("id");
    let work_id: String = run.get("work_id");
    if !output_ok
        || crate::workstream_command::executions::baseline_transition::validate_stored_receipt(
            cpayload,
        )
        .is_err()
        || !valid_observed_paths(cpayload.get("observed_paths"))
        || !positive_decimal(&cpayload["execution_version"]).is_some_and(|v| v >= 2)
        || cpayload["contract_hash"] != run.get::<_, String>("contract_hash")
        || !required_string_matches(run, cpayload, "session_id", "session_id")
        || !required_string_matches(run, cpayload, "client_id", "executor_client_id")
        || !required_string_matches(run, cpayload, "workstream_id", "workstream_id")
        || positive_decimal(&cpayload["ownership_version"])
            .zip(run.get::<_, Option<i64>>("ownership_version"))
            .is_none_or(|(declared, stored)| declared != stored)
        || !required_string_matches(run, cpayload, "coordinator_epoch", "coordinator_epoch")
        || !cpayload["note"]
            .as_str()
            .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'))
        || !cpayload
            .get("scope_violation")
            .is_some_and(Value::is_boolean)
        || !cpayload
            .get("work_id")
            .is_none_or(|v| v.as_str() == Some(work_id.as_str()))
        || !cpayload
            .get("execution_id")
            .is_none_or(|v| v.as_str() == Some(run_id.as_str()))
    {
        return None;
    }
    let stored_policy = run.get::<_, Option<Value>>("settlement_policy_json");
    let expected_ws_id = stored_policy
        .as_ref()
        .and_then(|p| p.get("workspace_id"))
        .cloned();
    let run_settled: bool = run.get("workspace_effects_settled");
    let caller_managed =
        run.get::<_, Option<String>>("admission_mode").as_deref() == Some("caller_managed");
    let caller_settled_shape = run_settled
        || cpayload.get("effects_settled") == Some(&Value::Bool(true))
        || cpayload.get("settlement_policy").is_some()
        || cpayload.get("settlement_scope").is_some()
        || cpayload.get("resource_proof").is_some()
        || cpayload.get("admission_mode").is_some()
        || cpayload.get("admission_lease_version").is_some()
        || cpayload.get("lease_observation").is_some()
        || cpayload.get("claim_id").is_some()
        || cpayload.get("fence").is_some()
        || cpayload.get("session_version").is_some()
        || cpayload.get("environment_digest").is_some()
        || cpayload.get("input_digest").is_some();
    if is_followup {
        if caller_settled_shape {
            return None;
        }
    } else if caller_settled_shape {
        if !caller_managed
            || stored_policy.is_none()
            || cpayload.get("settlement_policy") != stored_policy.as_ref()
            || cpayload["admission_mode"] != "caller_managed"
            || cpayload["settlement_scope"] != "admitted_workspace_paths"
            || cpayload["effects_settled"] != true
            || cpayload["terminal_reported"] != true
            || cpayload["artifact_verified"] != false
            || cpayload["scope_violation"] != false
            || outcome == "unknown"
            || cpayload["execution_id"] != run_id
            || cpayload["work_id"] != work_id
            || positive_decimal(&cpayload["session_version"])
                .zip(counters.session_version)
                .is_none_or(|(declared, retained)| declared > retained)
            || !required_string_matches(run, cpayload, "claim_id", "claim_id")
            || positive_decimal(&cpayload["fence"]) != Some(run.get::<_, i64>("fence"))
            || positive_decimal(&cpayload["admission_lease_version"])
                .zip(run.get::<_, Option<i64>>("admission_lease_version"))
                .is_none_or(|(declared, stored)| declared != stored)
            || !required_digest_matches(run, cpayload, "input_digest")
            || !cpayload
                .get("environment_digest")
                .and_then(Value::as_str)
                .is_some_and(is_hex_digest)
        {
            return None;
        }
        let ws_decl = cpayload.get("workspace_settlement")?;
        let valid_settled = ws_decl.get("workspace_id") == expected_ws_id.as_ref()
            && ws_decl.get("executor_stopped") == Some(&Value::Bool(true))
            && ws_decl.get("no_external_effects") == Some(&Value::Bool(true))
            && required_string_matches(run, ws_decl, "claim_id", "claim_id")
            && positive_decimal(&ws_decl["expected_fence"]) == Some(run.get::<_, i64>("fence"))
            && required_digest_matches(run, ws_decl, "input_digest")
            && ws_decl.get("environment_digest") == cpayload.get("environment_digest")
            && positive_decimal(&ws_decl["expected_lease_version"])
                .zip(run.get::<_, Option<i64>>("admission_lease_version"))
                .zip(counters.lease_version)
                .is_some_and(|((declared, admitted), retained)| {
                    declared >= admitted && declared <= retained
                });
        return valid_settled.then_some(true);
    }
    let expected_terminal_reported = outcome != "unknown";
    if let Some(ws_decl) = cpayload.get("workspace_settlement") {
        let valid_unsettled = cpayload.get("effects_settled") == Some(&Value::Bool(false))
            && cpayload.get("artifact_verified") == Some(&Value::Bool(false))
            && cpayload.get("terminal_reported") == Some(&Value::Bool(expected_terminal_reported))
            && crate::workstream_command::executions::settlement::validate_unsettled_declaration_shape(
                run,
                outcome,
                ws_decl,
                counters.lease_version,
            );
        return valid_unsettled.then_some(false);
    }
    if !cpayload
        .get("effects_settled")
        .is_none_or(|v| v == &Value::Bool(false))
        || !cpayload
            .get("artifact_verified")
            .is_none_or(|v| v == &Value::Bool(false))
        || !cpayload
            .get("terminal_reported")
            .is_none_or(|v| v == &Value::Bool(expected_terminal_reported))
    {
        return None;
    }
    if caller_managed && stored_policy.is_some() {
        // `outcome=unknown` is explicitly permitted without a workspace declaration
        // and may be settled by a subsequent verified reconciliation chain.
        (outcome == "unknown").then_some(false)
    } else {
        Some(false)
    }
}

fn positive_decimal(value: &Value) -> Option<i64> {
    let text = value.as_str()?;
    if text.is_empty()
        || text.len() > 18
        || text.starts_with('0')
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    text.parse::<i64>().ok().filter(|&n| n > 0)
}

fn required_string_matches(run: &Row, payload: &Value, key: &str, column: &str) -> bool {
    payload[key].as_str().is_some_and(|text| {
        !text.trim().is_empty()
            && !text.contains('\0')
            && run.get::<_, Option<String>>(column).as_deref() == Some(text)
    })
}

fn required_digest_matches(run: &Row, payload: &Value, key: &str) -> bool {
    payload[key].as_str().is_some_and(|text| {
        is_hex_digest(text) && run.get::<_, Option<String>>(key).as_deref() == Some(text)
    })
}

fn bound_terminal_receipt(
    run: &Row,
    payload: &Value,
    kind: &str,
    counters: &RetainedCounters,
) -> bool {
    let version = positive_decimal(&payload["execution_version"]).filter(|&v| v >= 2);
    let Some(outcome) = payload.get("outcome").and_then(Value::as_str) else {
        return false;
    };
    let stored_result = run.get::<_, Option<String>>("result_digest");
    let output_ok = match payload.get("output_digest") {
        None | Some(Value::Null) => stored_result.is_none() && outcome != "succeeded",
        Some(Value::String(s)) => is_hex_digest(s) && stored_result.as_deref() == Some(s.as_str()),
        _ => false,
    };
    if version.and_then(|v| v.checked_add(1)) != Some(run.get::<_, i64>("execution_version"))
        || outcome != run.get::<_, String>("state")
        || payload["effects_settled"] != true
        || !run.get::<_, bool>("terminal_reported")
        || payload["contract_hash"] != run.get::<_, String>("contract_hash")
        || !required_digest_matches(run, payload, "input_digest")
        || !required_digest_matches(run, payload, "environment_digest")
        || !output_ok
        || !valid_observed_paths(payload.get("observed_paths"))
        || Some(&payload["observed_paths"])
            != run.get::<_, Option<Value>>("observed_paths_json").as_ref()
        || !required_string_matches(run, payload, "workstream_id", "workstream_id")
        || positive_decimal(&payload["ownership_version"])
            .zip(run.get::<_, Option<i64>>("ownership_version"))
            .is_none_or(|(declared, stored)| declared != stored)
    {
        return false;
    }
    match kind {
        "caller_asserted" => {
            crate::workstream_command::executions::baseline_transition::validate_stored_receipt(
                payload,
            )
            .is_ok()
                && version.is_some_and(|v| v >= 2)
                && run.get::<_, bool>("workspace_effects_settled")
                && run.get::<_, Option<String>>("admission_mode").as_deref()
                    == Some("caller_managed")
                && payload["admission_mode"] == "caller_managed"
                && payload["settlement_scope"] == "admitted_workspace_paths"
                && payload["terminal_reported"] == true
                && payload["artifact_verified"] == false
                && positive_decimal(&payload["session_version"])
                    .zip(counters.session_version)
                    .is_some_and(|(declared, retained)| declared <= retained)
                && payload["note"]
                    .as_str()
                    .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'))
                && payload["execution_id"] == run.get::<_, String>("id")
                && payload["work_id"] == run.get::<_, String>("work_id")
                && required_string_matches(run, payload, "session_id", "session_id")
                && required_string_matches(run, payload, "client_id", "executor_client_id")
                && required_string_matches(run, payload, "claim_id", "claim_id")
                && positive_decimal(&payload["fence"]) == Some(run.get::<_, i64>("fence"))
                && positive_decimal(&payload["admission_lease_version"])
                    .zip(run.get::<_, Option<i64>>("admission_lease_version"))
                    .is_some_and(|(declared, stored)| declared == stored)
                && Some(&payload["settlement_policy"])
                    == run
                        .get::<_, Option<Value>>("settlement_policy_json")
                        .as_ref()
                && required_string_matches(run, payload, "coordinator_epoch", "coordinator_epoch")
                && payload["workspace_settlement"]["executor_stopped"] == true
                && payload["workspace_settlement"]["no_external_effects"] == true
                && payload["workspace_settlement"]["workspace_id"]
                    == payload["settlement_policy"]["workspace_id"]
                && payload["workspace_settlement"]["claim_id"] == payload["claim_id"]
                && payload["workspace_settlement"]["expected_fence"] == payload["fence"]
                && payload["workspace_settlement"]["input_digest"] == payload["input_digest"]
                && payload["workspace_settlement"]["environment_digest"]
                    == payload["environment_digest"]
                && positive_decimal(&payload["workspace_settlement"]["expected_lease_version"])
                    .zip(run.get::<_, Option<i64>>("admission_lease_version"))
                    .zip(counters.lease_version)
                    .is_some_and(|((declared, admitted), retained)| {
                        declared >= admitted && declared <= retained
                    })
                && payload["scope_violation"] == false
        }
        "trusted_executor" | "reconcile" => {
            let Some(scope_violation) = payload.get("scope_violation").and_then(Value::as_bool)
            else {
                return false;
            };
            let executor_stopped = match payload.get("executor_stopped") {
                None => None,
                Some(Value::Bool(b)) => Some(*b),
                _ => return false,
            };
            if kind == "reconcile" && scope_violation && outcome == "succeeded" {
                return false;
            }
            if kind == "trusted_executor" && scope_violation {
                return false;
            }
            // Preserve the established privileged recovery assertion's scope.
            // It is not independent observation of an external process.
            executor_stopped != Some(false)
                && required_string_matches(run, payload, "execution_session_id", "session_id")
                && required_string_matches(
                    run,
                    payload,
                    "execution_coordinator_epoch",
                    "coordinator_epoch",
                )
                && payload["note"]
                    .as_str()
                    .is_some_and(|n| !n.trim().is_empty() && n.len() <= 4096 && !n.contains('\0'))
        }
        _ => false,
    }
}

async fn contract_settlement_policy_matches(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
) -> PgResult<bool> {
    let Some(policy_val) = run.get::<_, Option<Value>>("settlement_policy_json") else {
        return Ok(false);
    };
    let Ok(stored_policy) =
        serde_json::from_value::<awr_team::ExecutionSettlementPolicy>(policy_val)
    else {
        return Ok(false);
    };
    if stored_policy.validate().is_err() {
        return Ok(false);
    }
    let work_id: String = run.get("work_id");
    let contract_hash: String = run.get("contract_hash");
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
            &[&tenant, &project, &work_id, &contract_hash],
        )
        .await?;
    let Some(contract_row) = contract_row else {
        return Ok(false);
    };
    let contract_text: String = contract_row.get(0);
    let Ok(contract) = serde_json::from_str::<awr_team::WorkContract>(&contract_text) else {
        return Ok(false);
    };
    Ok(contract.work_id.as_str() == work_id
        && contract.hash().ok().as_deref() == Some(contract_hash.as_str())
        && contract.execution_settlement.as_ref() == Some(&stored_policy))
}

async fn workspace_resources_match(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
    payload: &Value,
) -> PgResult<bool> {
    if !Box::pin(contract_settlement_policy_matches(tx, tenant, project, run)).await? {
        return Ok(false);
    }
    let rows = tx.query(
        "SELECT id,resource_kind,canonical_key,worktree_id,fence,lease_generation,state FROM awr_team.resource_reservations
         WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND execution_id=$4 ORDER BY id",
        &[&tenant,&project,&run.get::<_,String>("work_id"),&run.get::<_,String>("id")],
    ).await?;
    let proofs: Vec<Value> = rows.iter().map(|r| json!({
        "reservation_id":r.get::<_,String>(0),"kind":r.get::<_,String>(1),"key":r.get::<_,String>(2),
        "workspace_id":r.get::<_,String>(3),"fence":r.get::<_,i64>(4).to_string(),
        "admission_lease_version":r.get::<_,i64>(5).to_string(),
    })).collect();
    let declared: Vec<String> = serde_json::from_value(run.get("declared_scope_json"))
        .map_err(|_| PgError::SourceDivergence)?;
    let paths: BTreeSet<_> = declared
        .iter()
        .map(|p| crate::graph::normalize_resource_key("dir", p))
        .collect::<PgResult<_>>()?;
    Ok(!paths.is_empty()
        && paths.len() == declared.len()
        && rows.len() == paths.len()
        && rows.iter().all(|r| {
            r.get::<_, String>(6) == "released"
                && r.get::<_, String>(1) == "dir"
                && paths.contains(&r.get::<_, String>(2))
                && payload["settlement_policy"]["workspace_id"] == r.get::<_, String>(3)
                && r.get::<_, i64>(4) == run.get::<_, i64>("fence")
                && Some(r.get::<_, i64>(5)) == run.get::<_, Option<i64>>("admission_lease_version")
        })
        && payload["resource_proof"] == json!(proofs))
}

pub(super) async fn invalidate(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    affected: &BTreeSet<String>,
) -> PgResult<Value> {
    let ids: Vec<_> = affected.iter().cloned().collect();
    // Admission, dispatch, adoption and revocation hold the same project lock.
    // No exposed effect or reservation was accepted by require_settled.
    let invalidated = tx.query(
        "UPDATE awr_team.executions e SET state='cancelled',cancel_requested=true,execution_version=execution_version+1
         WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.scope_id='main' AND e.work_id=ANY($3) AND e.state='prepared'
           AND NOT EXISTS(SELECT 1 FROM awr_team.outbox o WHERE o.tenant_id=e.tenant_id AND o.project_id=e.project_id AND o.aggregate_id=e.id)
           AND NOT EXISTS(SELECT 1 FROM awr_team.execution_receipts r WHERE r.tenant_id=e.tenant_id AND r.project_id=e.project_id AND r.execution_id=e.id)
         RETURNING id,work_id,execution_version",
        &[&tenant,&project,&ids],
    ).await?;
    tx.execute(
        "UPDATE awr_team.work_runtime SET work_version=work_version+1
         WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=ANY($3) AND state <> 'completed'",
        &[&tenant,&project,&ids],
    ).await?;
    let rounds = tx.execute(
        "UPDATE awr_team.review_rounds SET state='invalidated'
         WHERE tenant_id=$1 AND project_id=$2 AND work_id=ANY($3) AND state IN ('open','approved')
           AND NOT EXISTS(SELECT 1 FROM awr_team.completion_receipts accepted
             WHERE accepted.tenant_id=$1 AND accepted.project_id=$2 AND accepted.work_id=awr_team.review_rounds.work_id
               AND accepted.approved_by_json->>'review_round_id'=awr_team.review_rounds.id)",
        &[&tenant,&project,&ids],
    ).await?;
    Ok(
        json!({"basis":"server_projected_contract_graph_and_persisted_settlement_v1",
        "affected_work_ids":ids,"invalidated_preparations":invalidated.iter().map(|r| json!({
            "execution_id":r.get::<_,String>(0),"work_id":r.get::<_,String>(1),"execution_version":r.get::<_,i64>(2).to_string()
        })).collect::<Vec<_>>(),"invalidated_unaccepted_review_rounds":rounds,
        "claims_released":false,"external_stop_observed":false,"accepted_history_retained":true}),
    )
}
