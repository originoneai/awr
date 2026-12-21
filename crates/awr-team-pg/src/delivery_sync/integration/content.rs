//! Resolve proof from the actual observation batch, never a caller argument or head.
use super::*;

pub(super) struct ConfirmationBinding<'a> {
    pub inbox_id: &'a str,
    pub original_connector_version: i64,
    pub observed_connector_version: i64,
    pub observation: &'a IntegrationObservation,
}

async fn contract_allows_operator_integration(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
) -> PgResult<bool> {
    let row = tx
        .query_opt(
            "SELECT c.contract_json::text, c.contract_hash
             FROM awr_team.work_contracts c
             JOIN awr_team.projects p
               ON p.tenant_id = c.tenant_id AND p.id = c.project_id
              AND p.active_snapshot_id = c.snapshot_id
             WHERE c.tenant_id = $1 AND c.project_id = $2
               AND c.scope_id = 'main' AND c.work_id = $3",
            &[&tenant, &project, &work_id],
        )
        .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let contract_text: String = row.get(0);
    let contract_hash: String = row.get(1);
    let contract: awr_team::WorkContract =
        serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
    if contract.work_id.as_str() != work_id
        || contract.hash().map_err(|_| PgError::SourceDivergence)? != contract_hash
    {
        return Err(PgError::SourceDivergence);
    }
    Ok(eligibility::contract_allows_operator_recorded_integration(
        &contract,
    ))
}

pub(super) async fn resolve(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    binding: ConfirmationBinding<'_>,
) -> PgResult<Value> {
    let observation = binding.observation;
    if observation.outcome != IntegrationOutcome::Applied {
        return Ok(Value::Null);
    }
    if observation.provenance.source == FactSource::OperatorRecorded {
        if !contract_allows_operator_integration(
            tx,
            tenant,
            project,
            observation.binding.work_id.as_str(),
        )
        .await?
        {
            return Err(PgError::Forbidden);
        }
        let result = observation
            .result_revision
            .as_ref()
            .ok_or(PgError::EvidenceInvalid)?;
        result.validate().map_err(|_| PgError::EvidenceInvalid)?;
        if observation.contains_manifest_digest.as_deref()
            != Some(observation.binding.manifest_digest.as_str())
        {
            return Err(PgError::EvidenceInvalid);
        }
        return Ok(json!({
            "basis": "operator_recorded",
            "fact_id": null,
            "trust_level": "operator_recorded",
            "automatically_verified": false
        }));
    }
    let source = observation
        .binding
        .source_revision
        .as_ref()
        .ok_or(PgError::EvidenceInvalid)?;
    let result = observation
        .result_revision
        .as_ref()
        .ok_or(PgError::EvidenceInvalid)?;
    if !matches!(
        source.format,
        RevisionFormat::GitSha1 | RevisionFormat::GitSha256
    ) {
        return Err(PgError::EvidenceInvalid);
    }
    // Exact immutable Git object identity preserves the ordinary legacy flow.
    if source == result {
        return Ok(json!({"basis":"exact_revision","fact_id":null}));
    }
    if binding.original_connector_version != binding.observed_connector_version {
        return Err(PgError::EvidenceInvalid);
    }
    let rows = tx
        .query(
            "SELECT f.id,f.envelope_json::text,f.slot,
                    i.connector_id,i.state,i.receipt_json::text,
                    x.id,x.connector_id,x.generation,x.binding_digest,
                    x.selection_version,x.source_snapshot_id,i.event_id,i.input_digest
             FROM awr_team.delivery_facts f
             JOIN awr_team.delivery_inbox i
               ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
             JOIN awr_team.delivery_inspections x
               ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
             WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.inbox_id=$3
               AND f.envelope_json->'record'->>'kind'='integration_content_proof'
             ORDER BY f.id LIMIT 33",
            &[&tenant, &project, &binding.inbox_id],
        )
        .await?;
    if rows.len() > 32 {
        return Err(PgError::EvidenceInvalid);
    }
    let mut matched = None;
    for row in rows {
        let fact_id: String = row.get(0);
        let env_text: String = row.get(1);
        let fact_slot: String = row.get(2);
        let inbox_conn: String = row.get(3);
        let inbox_state: String = row.get(4);
        let receipt_text: String = row.get(5);
        let insp_id: String = row.get(6);
        let insp_conn: String = row.get(7);
        let insp_gen: i64 = row.get(8);
        let insp_digest: String = row.get(9);
        let insp_sel_ver: i64 = row.get(10);
        let insp_snap: String = row.get(11);
        let inbox_event_id: String = row.get(12);
        let inbox_input_digest: String = row.get(13);
        let envelope: DeliveryEnvelope =
            serde_json::from_str(&env_text).map_err(|_| PgError::EvidenceInvalid)?;
        envelope.validate().map_err(|_| PgError::EvidenceInvalid)?;
        if inbox::canonical_slot(&envelope.record).map_err(|_| PgError::EvidenceInvalid)?
            != fact_slot
        {
            return Err(PgError::EvidenceInvalid);
        }
        let DeliveryRecord::IntegrationContentProof(proof) = &envelope.record else {
            return Err(PgError::EvidenceInvalid);
        };
        if proof.observation_reference != observation.external_reference {
            continue;
        }
        if !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
            inbox_id: binding.inbox_id,
            inbox_connector_id: &inbox_conn,
            inbox_event_id: &inbox_event_id,
            inbox_input_digest: &inbox_input_digest,
            inbox_state: &inbox_state,
            inspection_id: &insp_id,
            inspection_connector_id: &insp_conn,
            inspection_generation: insp_gen,
            inspection_binding_digest: &insp_digest,
            inspection_selection_version: insp_sel_ver,
            inspection_source_snapshot_id: &insp_snap,
            receipt_text: &receipt_text,
            fact_id: &fact_id,
            fact_slot: &fact_slot,
            envelope: &envelope,
            expected_fact_source: None,
            head_connector_id: None,
            head_slot: None,
            head_generation: None,
            require_applied: false,
            allow_string_recorded_at: false,
        }) {
            return Err(PgError::EvidenceInvalid);
        }
        if matched.is_some()
            || !proof
                .proves_observation(observation)
                .map_err(|_| PgError::EvidenceInvalid)?
        {
            return Err(PgError::EvidenceInvalid);
        }
        let summary = match &proof.witness {
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                result_snapshot,
                expected_merged_tree,
                base_revision,
                target_parent_revision,
                patch_equivalence_digest,
                target_checks_verified,
                ..
            } => {
                if result_snapshot != expected_merged_tree
                    || (!observation.binding.required_checks.is_empty() && !*target_checks_verified)
                {
                    return Err(PgError::EvidenceInvalid);
                }
                json!({
                    "basis": proof.witness.kind(),
                    "fact_id": fact_id,
                    "base_revision": base_revision,
                    "target_parent_revision": target_parent_revision,
                    "patch_equivalence_digest": patch_equivalence_digest,
                    "target_checks_verified": target_checks_verified,
                    "trust_level": "adapter_observation",
                    "automatically_verified": true
                })
            }
            _ => json!({"basis": proof.witness.kind(), "fact_id": fact_id}),
        };
        matched = Some(summary);
    }
    matched.ok_or(PgError::EvidenceInvalid)
}

/// Reuse only a current, mapped adapter's inclusion proof for this exact selection.
/// Historical integration confirmations alone do not describe today's target.
pub(in crate::delivery_sync) async fn current_target_contains(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    set: &DeliveryReadSet,
    candidate: &DeliveryCandidate,
    selection: i64,
) -> PgResult<bool> {
    let rows = tx.query("SELECT f.envelope_json::text,i.id,x.connector_version,
            f.id,f.slot,h.slot,h.connector_id,h.generation,
            i.connector_id,i.state,i.receipt_json::text,
            x.id,x.connector_id,x.generation,x.binding_digest,
            x.selection_version,x.source_snapshot_id,c.fact_source,
            i.event_id,i.input_digest
        FROM awr_team.delivery_fact_heads h
        JOIN awr_team.delivery_facts f ON (f.tenant_id,f.project_id,f.id)=(h.tenant_id,h.project_id,h.fact_id)
        JOIN awr_team.delivery_inbox i ON (i.tenant_id,i.project_id,i.id)=(f.tenant_id,f.project_id,f.inbox_id)
        JOIN awr_team.delivery_inspections x ON (x.tenant_id,x.project_id,x.id)=(i.tenant_id,i.project_id,i.inspection_id)
        JOIN awr_team.delivery_connectors c ON (c.tenant_id,c.project_id,c.id)=(h.tenant_id,h.project_id,h.connector_id)
        WHERE h.tenant_id=$1 AND h.project_id=$2 AND h.work_id=$3 AND f.slot=h.slot AND h.generation=x.generation
          AND i.connector_id=h.connector_id AND x.connector_id=i.connector_id AND i.state='applied'
          AND x.binding_digest=$4 AND x.source_snapshot_id=$5 AND x.ownership_version=$6
          AND x.selection_version=$7 AND x.coordinator_epoch=$8 AND c.enabled
          AND c.work_id=h.work_id AND c.workstream_id=$9
          AND c.version=x.connector_version AND c.coordinator_epoch=x.coordinator_epoch
          AND c.fact_source IN ('adapter_observation','operator_recorded')
          AND f.envelope_json#>>'{record,kind}'='integration_observation'
        ORDER BY h.connector_id,h.slot LIMIT 33",
        &[&tenant,&project,&set.work_id,&candidate.binding.digest().map_err(|_| PgError::BindingInvalid)?,
            &set.source_snapshot_id,&version(&set.ownership_version)?,&selection,&set.coordinator_epoch,
            &set.workstream_id.to_string()]).await?;
    if rows.len() > 32 {
        return Err(PgError::ResponseTooLarge);
    }
    for row in rows {
        let env_text: String = row.get(0);
        let inbox: String = row.get(1);
        let connector_version: i64 = row.get(2);
        let fact_id: String = row.get(3);
        let fact_slot: String = row.get(4);
        let head_slot: String = row.get(5);
        let head_conn: String = row.get(6);
        let head_gen: i64 = row.get(7);
        let inbox_conn: String = row.get(8);
        let inbox_state: String = row.get(9);
        let receipt_text: String = row.get(10);
        let insp_id: String = row.get(11);
        let insp_conn: String = row.get(12);
        let insp_gen: i64 = row.get(13);
        let insp_digest: String = row.get(14);
        let insp_sel_ver: i64 = row.get(15);
        let insp_snap: String = row.get(16);
        let conn_fact_source: String = row.get(17);
        let inbox_event_id: String = row.get(18);
        let inbox_input_digest: String = row.get(19);
        let envelope: DeliveryEnvelope =
            serde_json::from_str(&env_text).map_err(|_| PgError::SourceDivergence)?;
        envelope.validate().map_err(|_| PgError::EvidenceInvalid)?;
        envelope
            .record
            .validate_against(&candidate.binding)
            .map_err(|_| PgError::BindingInvalid)?;
        if !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
            inbox_id: &inbox,
            inbox_connector_id: &inbox_conn,
            inbox_event_id: &inbox_event_id,
            inbox_input_digest: &inbox_input_digest,
            inbox_state: &inbox_state,
            inspection_id: &insp_id,
            inspection_connector_id: &insp_conn,
            inspection_generation: insp_gen,
            inspection_binding_digest: &insp_digest,
            inspection_selection_version: insp_sel_ver,
            inspection_source_snapshot_id: &insp_snap,
            receipt_text: &receipt_text,
            fact_id: &fact_id,
            fact_slot: &fact_slot,
            envelope: &envelope,
            expected_fact_source: Some(&conn_fact_source),
            head_connector_id: Some(&head_conn),
            head_slot: Some(&head_slot),
            head_generation: Some(head_gen),
            require_applied: true,
            allow_string_recorded_at: false,
        }) || !inbox::validate_inbox_receipt_batch_in_tx(
            tx,
            tenant,
            project,
            &inbox,
            &set.work_id,
            &receipt_text,
        )
        .await?
        {
            continue;
        }
        let DeliveryRecord::IntegrationObservation(observation) = envelope.record else {
            return Err(PgError::SourceDivergence);
        };
        if !matches!(
            observation.provenance.source,
            FactSource::AdapterObservation | FactSource::OperatorRecorded
        ) || observation.outcome != IntegrationOutcome::Applied
        {
            continue;
        }
        match resolve(
            tx,
            tenant,
            project,
            ConfirmationBinding {
                inbox_id: &inbox,
                original_connector_version: connector_version,
                observed_connector_version: connector_version,
                observation: &observation,
            },
        )
        .await
        {
            Ok(proof) if !proof.is_null() => return Ok(true),
            Ok(_) | Err(PgError::EvidenceInvalid) | Err(PgError::Forbidden) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Read the original batch for an already-authorized intent inspection. This
/// preserves historical descriptions without revalidating a terminal receipt.
pub(super) async fn details(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    inbox: &str,
    reference: &str,
) -> PgResult<Value> {
    let rows = tx
        .query(
            "SELECT id,envelope_json::text FROM awr_team.delivery_facts
         WHERE tenant_id=$1 AND project_id=$2 AND inbox_id=$3
           AND envelope_json->'record'->>'kind'='integration_content_proof'
           AND envelope_json->'record'->'data'->>'observation_reference'=$4
         ORDER BY id LIMIT 2",
            &[&tenant, &project, &inbox, &reference],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let env_text: String = r.get(1);
        let env_val: Value = serde_json::from_str(&env_text)
            .unwrap_or_else(|_| json!({"unparseable_json": true, "raw_envelope_text": env_text}));
        out.push(json!({"fact_id": r.get::<_, String>(0), "envelope": env_val}));
    }
    Ok(json!(out))
}
