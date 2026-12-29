//! Reopen current selections while retaining verified, explicitly fixed inputs.
use super::*;
use crate::{WorkstreamCommand, workstream_auth::ReaderAuthority};
use awr_core::DeliveryVersionPolicy;
use awr_team::DependencyAcceptanceMode;
use serde_json::json;
use std::collections::VecDeque;

async fn record_selective_invalidation_event(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    provider_work_id: &str,
    change_kind: &str,
    reason: &str,
    reevaluate: &BTreeSet<String>,
    leave_valid: &BTreeSet<String>,
    unaffected: &BTreeSet<String>,
    extra: Value,
) -> PgResult<()> {
    crate::tx::bind_workstream_scope(tx, tenant, project).await?;
    let reevaluate_vec: Vec<String> = reevaluate.iter().cloned().collect();
    let leave_valid_vec: Vec<String> = leave_valid.iter().cloned().collect();
    let unaffected_vec: Vec<String> = unaffected.iter().cloned().collect();
    let mut body = json!({
        "provider_work_id": provider_work_id,
        "change": change_kind,
        "reason": reason,
        "reevaluate": reevaluate_vec,
        "leave_valid": leave_valid_vec,
        "unaffected_work_ids": unaffected_vec,
    });
    if let (Some(body_obj), Some(extra_obj)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in extra_obj {
            body_obj.insert(k.clone(), v.clone());
        }
    }
    let event_id = crate::tx::new_id();
    tx.execute(
        "INSERT INTO awr_team.selective_invalidation_events(
            tenant_id, project_id, id, provider_work_id, change_kind,
            reevaluate_json, leave_valid_json, unaffected_json, created_at_ms, body_json)
         VALUES ($1,$2,$3,$4,$5,$6::jsonb,$7::jsonb,$8::jsonb,
            (extract(epoch FROM clock_timestamp())*1000)::bigint,$9::jsonb)",
        &[
            &tenant,
            &project,
            &event_id,
            &provider_work_id,
            &change_kind,
            &json!(reevaluate_vec),
            &json!(leave_valid_vec),
            &json!(unaffected_vec),
            &body,
        ],
    )
    .await?;
    Ok(())
}

pub(super) async fn apply(
    projection: &SourceProjection,
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
) -> PgResult<Vec<Value>> {
    // The source activation already holds the project barrier. Its new
    // projection is installed, but the active snapshot has not switched yet.
    let previous_hashes: BTreeMap<String, String> = tx
        .query(
            "SELECT c.work_id, c.contract_hash
             FROM awr_team.work_contracts c
             JOIN awr_team.projects p
               ON p.tenant_id=c.tenant_id AND p.id=c.project_id
              AND p.active_snapshot_id=c.snapshot_id
             WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.scope_id='main'",
            &[&tenant, &project],
        )
        .await?
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let rows = tx
        .query(
            "SELECT r.id,r.work_id,r.contract_hash FROM awr_team.completion_receipts r
        JOIN awr_team.work_runtime w ON w.tenant_id=r.tenant_id AND w.project_id=r.project_id
          AND w.scope_id=r.scope_id AND w.work_id=r.work_id AND w.selected_completion_id=r.id
        WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.scope_id='main' AND w.state='completed'",
            &[&tenant, &project],
        )
        .await?;
    let selected: BTreeMap<String, (String, String)> = rows
        .into_iter()
        .map(|r| (r.get(1), (r.get(0), r.get(2))))
        .collect();
    let contracts: BTreeMap<_, _> = projection
        .contracts
        .iter()
        .map(|c| (c.work_id.as_str(), c))
        .collect();
    let mut stale = BTreeSet::new();
    for (work, (receipt, hash)) in &selected {
        if projection.hashes.get(work) != Some(hash) {
            stale.insert(receipt.clone());
        }
    }
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut link_edges: Vec<(String, String, String, String)> = Vec::new();
    let links = tx
        .query(
            "SELECT d.completion_id,d.predecessor_work_id,d.predecessor_completion_id,
            w.work_id,p.state,p.selected_completion_id
        FROM awr_team.completion_dependencies d
        JOIN awr_team.work_runtime w ON w.tenant_id=d.tenant_id AND w.project_id=d.project_id
          AND w.scope_id='main' AND w.state='completed' AND w.selected_completion_id=d.completion_id
        LEFT JOIN awr_team.work_runtime p ON p.tenant_id=d.tenant_id AND p.project_id=d.project_id
          AND p.scope_id='main' AND p.work_id=d.predecessor_work_id
        WHERE d.tenant_id=$1 AND d.project_id=$2",
            &[&tenant, &project],
        )
        .await?;
    for row in links {
        let receipt: String = row.get(0);
        let upstream: String = row.get(1);
        let original: String = row.get(2);
        let consumer: String = row.get(3);
        link_edges.push((
            receipt.clone(),
            upstream.clone(),
            original.clone(),
            consumer.clone(),
        ));
        let fixed = contracts.get(consumer.as_str()).and_then(|c| {
            match c.dependency_acceptance.get(&upstream) {
                Some(DependencyAcceptanceMode::CrossWorkstream(policy))
                    if policy.version_policy == DeliveryVersionPolicy::FixedDelivery =>
                {
                    Some(*policy)
                }
                _ => None,
            }
        });
        if let Some(policy) = fixed {
            let actual = crate::cross_workstream_adoption::adopted_receipt(
                tx, tenant, project, snapshot, &consumer, &upstream, policy,
            )
            .await?;
            if actual.as_deref() != Some(original.as_str()) {
                stale.insert(receipt);
            }
            // Only actual verified history cuts the current-selection chain.
            // The consumer's own changed hash is still an independent seed.
            continue;
        }
        if row.get::<_, Option<String>>(4).as_deref() != Some("completed")
            || row.get::<_, Option<String>>(5).as_deref() != Some(original.as_str())
        {
            stale.insert(receipt.clone());
        }
        dependents.entry(original).or_default().push(receipt);
    }
    // Visit each propagation edge once, without repeatedly walking a long
    // chain or invalidating the whole project. History is never deleted.
    let mut pending: VecDeque<_> = stale.iter().cloned().collect();
    while let Some(receipt) = pending.pop_front() {
        for consumer in dependents.get(&receipt).into_iter().flatten() {
            if stale.insert(consumer.clone()) {
                pending.push_back(consumer.clone());
            }
        }
    }
    let mut result = Vec::new();
    let mut reopened_works = BTreeSet::new();
    for (work, (receipt, _)) in &selected {
        if !stale.contains(receipt) {
            continue;
        }
        let version: i64 = tx.query_one("UPDATE awr_team.work_runtime SET state='unclaimed',selected_completion_id=NULL,work_version=work_version+1
            WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
              AND state='completed' AND selected_completion_id=$4 RETURNING work_version",
            &[&tenant,&project,work,receipt]).await?.get(0);
        reopened_works.insert(work.clone());
        result.push(
            serde_json::json!({"work_id":work,"previous_completion_id":receipt,
            "work_version":version.to_string(),"reason":"contract_or_predecessor_changed"}),
        );
    }

    // Record selective_invalidation_events audit trail for every changed provider
    // that has downstream consumers (distinguishing affected vs preserved fixed consumers
    // and unaffected independent workstreams).
    if !previous_hashes.is_empty() {
        let mut downstream_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for contract in &projection.contracts {
            for dep in &contract.required_dependencies {
                downstream_map
                    .entry(dep.clone())
                    .or_default()
                    .insert(contract.work_id.as_str().to_string());
            }
        }
        for (_, upstream, _, consumer) in &link_edges {
            downstream_map
                .entry(upstream.clone())
                .or_default()
                .insert(consumer.clone());
        }
        let adopted_edges = tx
            .query(
                "SELECT DISTINCT provider_work_id, consumer_work_id
                 FROM awr_team.workstream_artifact_adoptions
                 WHERE tenant_id=$1 AND project_id=$2 AND selected",
                &[&tenant, &project],
            )
            .await?;
        for row in adopted_edges {
            downstream_map
                .entry(row.get(0))
                .or_default()
                .insert(row.get(1));
        }

        let mut candidate_providers: BTreeSet<String> = BTreeSet::new();
        for (work, new_hash) in &projection.hashes {
            if previous_hashes
                .get(work)
                .is_some_and(|old_hash| old_hash != new_hash)
                || reopened_works.contains(work)
            {
                candidate_providers.insert(work.clone());
            }
        }
        for (_, upstream, _, consumer) in &link_edges {
            if reopened_works.contains(consumer) {
                candidate_providers.insert(upstream.clone());
            }
        }

        for provider in candidate_providers {
            let Some(direct_consumers) = downstream_map.get(&provider) else {
                continue;
            };
            if direct_consumers.is_empty() {
                continue;
            }
            let provider_contract_changed = previous_hashes
                .get(&provider)
                .is_some_and(|old_hash| projection.hashes.get(&provider) != Some(old_hash));
            let mut reevaluate = BTreeSet::new();
            let mut leave_valid = BTreeSet::new();
            for consumer in direct_consumers {
                let consumer_contract_changed = previous_hashes
                    .get(consumer)
                    .is_some_and(|old_hash| projection.hashes.get(consumer) != Some(old_hash));
                let fixed_policy = contracts.get(consumer.as_str()).and_then(|c| {
                    match c.dependency_acceptance.get(&provider) {
                        Some(DependencyAcceptanceMode::CrossWorkstream(policy))
                            if policy.version_policy == DeliveryVersionPolicy::FixedDelivery =>
                        {
                            Some(*policy)
                        }
                        _ => None,
                    }
                });
                let preserved = if let Some(policy) = fixed_policy {
                    !reopened_works.contains(consumer)
                        && !consumer_contract_changed
                        && crate::cross_workstream_adoption::adopted_receipt(
                            tx, tenant, project, snapshot, consumer, &provider, policy,
                        )
                        .await?
                        .is_some()
                } else {
                    !provider_contract_changed
                        && !reopened_works.contains(consumer)
                        && !consumer_contract_changed
                };
                if preserved {
                    leave_valid.insert(consumer.clone());
                } else {
                    reevaluate.insert(consumer.clone());
                }
            }

            if reevaluate.is_empty() && !provider_contract_changed {
                continue;
            }

            // Include transitively reopened downstream works reachable from reevaluate.
            let mut queue: VecDeque<String> = reevaluate.iter().cloned().collect();
            while let Some(node) = queue.pop_front() {
                for next_consumer in downstream_map.get(&node).into_iter().flatten() {
                    if leave_valid.contains(next_consumer) || next_consumer == &provider {
                        continue;
                    }
                    if reopened_works.contains(next_consumer)
                        && reevaluate.insert(next_consumer.clone())
                    {
                        queue.push_back(next_consumer.clone());
                    }
                }
            }

            // Mark existing dependency_bindings invalid for reevaluate consumers only.
            if !reevaluate.is_empty() {
                let reeval_vec: Vec<String> = reevaluate.iter().cloned().collect();
                tx.execute(
                    "UPDATE awr_team.dependency_bindings
                     SET valid=false
                     WHERE tenant_id=$1 AND project_id=$2
                       AND downstream_work_id=ANY($3) AND upstream_work_id=$4 AND valid=true",
                    &[&tenant, &project, &reeval_vec, &provider],
                )
                .await?;
            }

            let unaffected: BTreeSet<String> = projection
                .hashes
                .keys()
                .filter(|w| {
                    w.as_str() != provider.as_str()
                        && !reevaluate.contains(*w)
                        && !leave_valid.contains(*w)
                })
                .cloned()
                .collect();
            let (change_kind, reason) = if provider_contract_changed {
                ("new_version_or_progress", "upstream_contract_changed")
            } else {
                (
                    "current_selection_changed",
                    "contract_or_predecessor_changed",
                )
            };
            let provider_reopened: Vec<&Value> = result
                .iter()
                .filter(|item| {
                    item["work_id"]
                        .as_str()
                        .is_some_and(|w| reevaluate.contains(w))
                })
                .collect();
            record_selective_invalidation_event(
                tx,
                tenant,
                project,
                &provider,
                change_kind,
                reason,
                &reevaluate,
                &leave_valid,
                &unaffected,
                json!({
                    "snapshot_id": snapshot,
                    "reopened": provider_reopened,
                }),
            )
            .await?;
        }
    }

    Ok(result)
}

enum SelectionChange<'a> {
    Selected(&'a str),
    Withdrawn(&'a ReaderAuthority, &'a WorkstreamCommand),
}

/// Propagate a same-contract upstream completion selection change to downstream consumers.
///
/// - `DeliveryVersionPolicy::CurrentContract` consumers bound to an older upstream receipt
///   have their completed `work_runtime` reopened (`state = 'unclaimed', selected_completion_id = NULL`),
///   existing `dependency_bindings` marked invalid, and a `selective_invalidation_events` audit
///   row recorded with `reason = "upstream_selection_changed"`.
/// - `DeliveryVersionPolicy::FixedDelivery` consumers stay valid and untouched as long as
///   their pinned export remains `'active'` and artifact bytes verify.
/// - Independent workstreams with no dependency edge to `provider_work_id` are never touched.
async fn propagate_selection(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    provider_work_id: &str,
    change: SelectionChange<'_>,
) -> PgResult<Vec<Value>> {
    let new_completion_id = match change {
        SelectionChange::Selected(id) => Some(id),
        SelectionChange::Withdrawn(_, _) => None,
    };
    crate::tx::bind_workstream_scope(tx, tenant, project).await?;
    let snapshot: Option<String> = tx
        .query_opt(
            "SELECT active_snapshot_id FROM awr_team.projects
             WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &project],
        )
        .await?
        .and_then(|r| r.get(0));
    let Some(snapshot) = snapshot else {
        return Ok(Vec::new());
    };

    let contract_rows = tx
        .query(
            "SELECT work_id, contract_json
             FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main'",
            &[&tenant, &project, &snapshot],
        )
        .await?;
    let mut contracts: BTreeMap<String, WorkContract> = BTreeMap::new();
    for row in contract_rows {
        let work_id: String = row.get(0);
        let contract: WorkContract =
            serde_json::from_value(row.get(1)).map_err(|_| PgError::SourceDivergence)?;
        contracts.insert(work_id, contract);
    }

    // Collect all direct consumers from active snapshot edges, selected adoptions,
    // and completion dependencies.
    let mut direct_consumers = BTreeSet::new();
    for (work_id, contract) in &contracts {
        if contract
            .required_dependencies
            .iter()
            .any(|dep| dep == provider_work_id)
        {
            direct_consumers.insert(work_id.clone());
        }
    }

    let adoption_rows = tx
        .query(
            "SELECT a.consumer_work_id, e.receipt_id, e.status
             FROM awr_team.workstream_artifact_adoptions a
             JOIN awr_team.workstream_artifact_exports e
               ON e.tenant_id=a.tenant_id AND e.project_id=a.project_id AND e.id=a.export_id
             WHERE a.tenant_id=$1 AND a.project_id=$2
               AND a.provider_work_id=$3 AND a.selected",
            &[&tenant, &project, &provider_work_id],
        )
        .await?;
    let mut adopted_receipt_by_consumer: BTreeMap<String, (String, String)> = BTreeMap::new();
    for row in adoption_rows {
        let consumer: String = row.get(0);
        direct_consumers.insert(consumer.clone());
        adopted_receipt_by_consumer.insert(consumer, (row.get(1), row.get(2)));
    }

    let completed_rows = tx
        .query(
            "SELECT work_id, selected_completion_id
             FROM awr_team.work_runtime
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main'
               AND state='completed' AND selected_completion_id IS NOT NULL",
            &[&tenant, &project],
        )
        .await?;
    let selected_completed: BTreeMap<String, String> = completed_rows
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();

    let dep_rows = tx
        .query(
            "SELECT d.completion_id, d.predecessor_work_id, d.predecessor_completion_id, w.work_id
             FROM awr_team.completion_dependencies d
             JOIN awr_team.work_runtime w
               ON w.tenant_id=d.tenant_id AND w.project_id=d.project_id
              AND w.scope_id='main' AND w.state='completed'
              AND w.selected_completion_id=d.completion_id
             WHERE d.tenant_id=$1 AND d.project_id=$2",
            &[&tenant, &project],
        )
        .await?;

    let mut completed_dep_receipt: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for row in &dep_rows {
        let completion_id: String = row.get(0);
        let predecessor_work: String = row.get(1);
        let predecessor_receipt: String = row.get(2);
        let consumer_work: String = row.get(3);
        if predecessor_work == provider_work_id {
            direct_consumers.insert(consumer_work.clone());
            completed_dep_receipt.insert(consumer_work, (completion_id, predecessor_receipt));
        }
    }

    let mut reevaluate = BTreeSet::new();
    let mut leave_valid = BTreeSet::new();
    let mut stale_receipts = BTreeSet::new();

    for consumer in &direct_consumers {
        let fixed_policy = contracts.get(consumer).and_then(|c| {
            match c.dependency_acceptance.get(provider_work_id) {
                Some(DependencyAcceptanceMode::CrossWorkstream(policy))
                    if policy.version_policy == DeliveryVersionPolicy::FixedDelivery =>
                {
                    Some(*policy)
                }
                _ => None,
            }
        });
        if let Some(policy) = fixed_policy {
            let verified = crate::cross_workstream_adoption::adopted_receipt(
                tx,
                tenant,
                project,
                &snapshot,
                consumer,
                provider_work_id,
                policy,
            )
            .await?;
            let matches_completed = match completed_dep_receipt.get(consumer) {
                Some((_, prev_pred)) => verified.as_deref() == Some(prev_pred.as_str()),
                None => verified.is_some(),
            };
            if verified.is_some() && matches_completed {
                leave_valid.insert(consumer.clone());
            } else {
                reevaluate.insert(consumer.clone());
                if let Some((completion_id, _)) = completed_dep_receipt.get(consumer) {
                    stale_receipts.insert(completion_id.clone());
                }
            }
            continue;
        }

        // CurrentContract (or same-stream): invalidated whenever the adopted or completed
        // predecessor receipt differs from new_completion_id.
        let adoption_is_current =
            adopted_receipt_by_consumer
                .get(consumer)
                .is_some_and(|(rcpt, status)| {
                    status == "active" && Some(rcpt.as_str()) == new_completion_id
                });
        let completion_is_older = completed_dep_receipt
            .get(consumer)
            .is_some_and(|(_, prev_pred)| Some(prev_pred.as_str()) != new_completion_id);
        let has_older_adoption =
            adopted_receipt_by_consumer
                .get(consumer)
                .is_some_and(|(rcpt, status)| {
                    status != "active" || Some(rcpt.as_str()) != new_completion_id
                });
        if completion_is_older || has_older_adoption || !adoption_is_current {
            reevaluate.insert(consumer.clone());
            if let Some((completion_id, prev_pred)) = completed_dep_receipt.get(consumer)
                && Some(prev_pred.as_str()) != new_completion_id
            {
                stale_receipts.insert(completion_id.clone());
            }
        } else {
            leave_valid.insert(consumer.clone());
        }
    }

    // Follow only receipts reached from this provider. A missing fixed export
    // on an unrelated branch is not evidence that this change invalidated it.
    for row in &dep_rows {
        let predecessor_work: String = row.get(1);
        if predecessor_work != provider_work_id {
            dependents.entry(row.get(2)).or_default().push(row);
        }
    }

    let mut pending: VecDeque<String> = stale_receipts.iter().cloned().collect();
    while let Some(stale_rcpt) = pending.pop_front() {
        for edge in dependents.get(&stale_rcpt).into_iter().flatten() {
            let downstream_rcpt: String = edge.get(0);
            if stale_receipts.contains(&downstream_rcpt) {
                continue;
            }
            let predecessor: &str = edge.get(1);
            let consumer: &str = edge.get(3);
            if let Some(DependencyAcceptanceMode::CrossWorkstream(policy)) = contracts
                .get(consumer)
                .and_then(|contract| contract.dependency_acceptance.get(predecessor))
                && policy.version_policy == DeliveryVersionPolicy::FixedDelivery
            {
                let actual = crate::cross_workstream_adoption::adopted_receipt(
                    tx,
                    tenant,
                    project,
                    &snapshot,
                    consumer,
                    predecessor,
                    *policy,
                )
                .await?;
                if actual.as_deref() == Some(stale_rcpt.as_str()) {
                    continue;
                }
            }
            stale_receipts.insert(downstream_rcpt.clone());
            pending.push_back(downstream_rcpt);
        }
    }

    if let SelectionChange::Withdrawn(auth, command) = change {
        // Check the actual write set before marking any dependency invalid.
        // A consumer may already have a binding but no completed work yet.
        let mut targets: BTreeSet<_> = selected_completed
            .iter()
            .filter(|(_, receipt)| stale_receipts.contains(*receipt))
            .map(|(work, _)| work.clone())
            .collect();
        let edges: Vec<_> = reevaluate.iter().cloned().collect();
        for row in tx
            .query(
                "SELECT downstream_work_id FROM awr_team.dependency_bindings
             WHERE tenant_id=$1 AND project_id=$2 AND upstream_work_id=$3
               AND downstream_work_id=ANY($4) AND valid",
                &[&tenant, &project, &provider_work_id, &edges],
            )
            .await?
        {
            targets.insert(row.get(0));
        }
        for work in targets {
            let completed = selected_completed
                .get(&work)
                .is_some_and(|id| stale_receipts.contains(id));
            crate::workstream_command::reopen::check_consumer(
                tx, tenant, project, auth, command, &work, completed,
            )
            .await?;
        }
    }

    let mut reopened = Vec::new();
    for (work_id, prev_receipt) in &selected_completed {
        if !stale_receipts.contains(prev_receipt) {
            continue;
        }
        let work_version: i64 = tx
            .query_one(
                "UPDATE awr_team.work_runtime
                 SET state='unclaimed', selected_completion_id=NULL, work_version=work_version+1
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
                   AND state='completed' AND selected_completion_id=$4
                 RETURNING work_version",
                &[&tenant, &project, work_id, prev_receipt],
            )
            .await?
            .get(0);
        reevaluate.insert(work_id.clone());
        leave_valid.remove(work_id);
        reopened.push(json!({
            "work_id": work_id,
            "previous_completion_id": prev_receipt,
            "work_version": work_version.to_string(),
            "reason": "upstream_selection_changed",
            "provider_work_id": provider_work_id,
            "new_completion_id": new_completion_id,
        }));
    }

    // Mark existing dependency_bindings invalid for reevaluate consumers only.
    if !reevaluate.is_empty() {
        let reeval_vec: Vec<String> = reevaluate.iter().cloned().collect();
        tx.execute(
            "UPDATE awr_team.dependency_bindings
             SET valid=false
             WHERE tenant_id=$1 AND project_id=$2
               AND downstream_work_id=ANY($3) AND upstream_work_id=$4 AND valid=true",
            &[&tenant, &project, &reeval_vec, &provider_work_id],
        )
        .await?;
    }

    let unaffected: BTreeSet<String> = contracts
        .keys()
        .filter(|w| {
            w.as_str() != provider_work_id && !reevaluate.contains(*w) && !leave_valid.contains(*w)
        })
        .cloned()
        .collect();

    record_selective_invalidation_event(
        tx,
        tenant,
        project,
        provider_work_id,
        "current_selection_changed",
        "upstream_selection_changed",
        &reevaluate,
        &leave_valid,
        &unaffected,
        json!({
            "new_completion_id": new_completion_id,
            "reopened": reopened,
        }),
    )
    .await?;

    Ok(reopened)
}

impl crate::SourceStore {
    pub(crate) async fn withdraw_selection_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        command: &WorkstreamCommand,
    ) -> PgResult<Vec<Value>> {
        propagate_selection(
            tx,
            tenant,
            project,
            &command.work_id,
            SelectionChange::Withdrawn(auth, command),
        )
        .await
    }

    /// Transactional hook for same-contract upstream completion selection changes
    /// (callable directly from completion finalization and PG integration tests).
    pub async fn apply_upstream_selection_change_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        provider_work_id: &str,
        new_completion_id: &str,
    ) -> PgResult<Vec<Value>> {
        propagate_selection(
            tx,
            tenant,
            project,
            provider_work_id,
            SelectionChange::Selected(new_completion_id),
        )
        .await
    }

    /// Acquire the project coordination lock and selectively propagate an upstream
    /// same-contract completion selection change across downstream consumers.
    pub async fn apply_upstream_selection_change(
        &self,
        tenant: &str,
        project: &str,
        provider_work_id: &str,
        new_completion_id: &str,
    ) -> PgResult<Vec<Value>> {
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;
        tx.query_one(
            "SELECT id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
            &[&tenant, &project],
        )
        .await?;
        let result = propagate_selection(
            &tx,
            tenant,
            project,
            provider_work_id,
            SelectionChange::Selected(new_completion_id),
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }
}
