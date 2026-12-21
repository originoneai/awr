use super::*;
use awr_team::Action;
use serde_json::json;
use tokio_postgres::Transaction;

pub(super) struct InspectionBinding<'a> {
    pub candidate_digest: &'a str,
    pub snapshot: &'a str,
    pub ownership: i64,
    pub selection_version: i64,
}

/// Authenticated writers hold the project lock. Keep this work's fact heads
/// stable until its pending filesystem effect has a known durable outcome.
/// Lease expiry alone cannot release an unknown effect; other work is independent.
pub(super) async fn require_source_publication_settled(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    set: &DeliveryReadSet,
) -> PgResult<()> {
    let pending: bool = tx.query_one("SELECT EXISTS(SELECT 1 FROM awr_team.delivery_source_cursors c
        JOIN awr_team.delivery_source_publications j ON (j.tenant_id,j.project_id,j.id)=(c.tenant_id,c.project_id,c.pending_publication_id)
        WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.source_snapshot_id=$3 AND j.work_id=$4)",
        &[&tenant,&project,&set.source_snapshot_id,&set.work_id]).await?.get(0);
    if pending {
        return Err(PgError::ResourceConflict);
    }
    Ok(())
}

/// Current selection and historical dispatched intents share the same inbox.
/// Admission stays with the caller; this helper grants no effect capability.
#[allow(clippy::too_many_arguments)]
pub(super) async fn reserve_bound(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &crate::workstream_auth::ReaderAuthority,
    request: &ReserveDeliveryInspection,
    connector: &connectors::Connector,
    binding: InspectionBinding<'_>,
    op: &str,
    request_hash: &str,
) -> PgResult<Value> {
    require_source_publication_settled(tx, tenant, project, &request.read_set).await?;
    let generation = connector
        .generation
        .checked_add(1)
        .ok_or(PgError::PreconditionsChanged)?;
    tx.execute("UPDATE awr_team.delivery_connectors SET inspection_generation=$4 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&tenant,&project,&request.connector_id,&generation]).await?;
    let id = crate::tx::new_id();
    let row = tx.query_one("INSERT INTO awr_team.delivery_inspections(tenant_id,project_id,id,connector_id,connector_version,
        generation,binding_digest,source_snapshot_id,ownership_version,coordinator_epoch,actor_id,client_id,authority_binding,expires_at,selection_version)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,clock_timestamp()+make_interval(secs=>$14::integer),$15) RETURNING expires_at::text",
        &[&tenant,&project,&id,&request.connector_id,&connector.version,&generation,&binding.candidate_digest,&binding.snapshot,
          &binding.ownership,&auth.epoch,&auth.actor_id,&auth.client_id,&auth::authority_binding(auth,&request.read_set)?,&request.lease_seconds,&binding.selection_version]).await?;
    auth::finish(tx,tenant,project,auth,&request.read_set,op,&request.request_id,request_hash,
        json!({"inspection_id":id,"generation":generation.to_string(),"connector_version":connector.version.to_string(),
            "candidate_digest":binding.candidate_digest,"expires_at":row.get::<_,String>(0),"state":"pending"})).await
}

pub(super) async fn selection(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<Option<(DeliveryCandidate, String, String, i64, bool, i64)>> {
    let row = tx.query_opt("SELECT c.body_json::text,s.binding_digest,s.source_snapshot_id,s.ownership_version,
        COALESCE(w.last_fence=s.fence, FALSE)
          AND COALESCE(p.coordinator_epoch='' OR cl.coordinator_epoch=p.coordinator_epoch, FALSE),
        s.selection_version,c.work_id,c.candidate_id,c.candidate_version FROM awr_team.delivery_selections s
        JOIN awr_team.delivery_candidates c USING(tenant_id,project_id,binding_digest)
        JOIN awr_team.work_runtime w ON w.tenant_id=s.tenant_id AND w.project_id=s.project_id AND w.scope_id=s.scope_id AND w.work_id=s.work_id
        JOIN awr_team.projects p ON p.tenant_id=s.tenant_id AND p.id=s.project_id
        LEFT JOIN awr_team.claims cl ON cl.tenant_id=s.tenant_id AND cl.project_id=s.project_id AND cl.id=s.claim_id
        WHERE s.tenant_id=$1 AND s.project_id=$2 AND s.scope_id='main' AND s.work_id=$3",
        &[&tenant,&project,&work]).await?;
    row.map(|r| {
        let body_text: String = r.get(0);
        let binding_digest: String = r.get(1);
        let cand_work: String = r.get(6);
        let cand_id: String = r.get(7);
        let cand_ver: String = r.get(8);
        let candidate = inbox::validate_candidate_row(
            &cand_work,
            &cand_id,
            &cand_ver,
            &binding_digest,
            &body_text,
        )?;
        if cand_work != work {
            return Err(PgError::SourceDivergence);
        }
        Ok((
            candidate,
            binding_digest,
            r.get(2),
            r.get(3),
            r.get::<_, Option<bool>>(4).unwrap_or(false),
            r.get(5),
        ))
    })
    .transpose()
}

/// Fresh scheduling metadata is outside the immutable original domain receipt.
/// It is not a publish permit; ingest independently rechecks the lease and binding.
async fn with_inspection_lease(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    mut result: Value,
) -> PgResult<Value> {
    let id = result["data"]["inspection_id"].as_str().ok_or(invalid())?;
    let live: bool = tx
        .query_one(
            "SELECT expires_at>clock_timestamp() FROM awr_team.delivery_inspections
        WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &id],
        )
        .await?
        .get(0);
    result["inspection_lease"] = json!({"state_basis":"at_read","live":live});
    Ok(result)
}

impl DeliverySyncStore {
    pub async fn select_candidate(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: SelectDeliveryCandidate,
    ) -> PgResult<Value> {
        bounded(&request)?;
        request
            .candidate
            .binding
            .validate()
            .map_err(|_| invalid())?;
        let manifest_digest = request.candidate.manifest.digest().map_err(|_| invalid())?;
        if manifest_digest != request.candidate.binding.manifest_digest {
            return Err(PgError::manifest_digest_mismatch());
        }
        if let Some(value) = &request.expected_selected_digest {
            digest(value)?;
        }
        let set = &request.read_set;
        auth::bind_candidate(tenant, project, set, &request.candidate.binding)?;
        let candidate_digest = request.candidate.binding.digest().map_err(|_| invalid())?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliverySubmitAndRequestReview,
            Some(&request.session_id),
        )
        .await?;
        let op = "delivery.candidate.select";
        let (hash, replayed) = auth::replay(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &request,
        )
        .await?;
        if let Some(result) = replayed {
            tx.commit().await?;
            return Ok(result);
        }
        auth::require_executor(&tx, tenant, project, &auth, &request).await?;
        let contract_text: String = tx
            .query_one(
                "SELECT contract_json::text
            FROM awr_team.work_contracts WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
                &[&tenant, &project, &auth.snapshot, &set.work_id],
            )
            .await?
            .get(0);
        let contract_val: Value =
            serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
        let checks: Vec<String> = serde_json::from_value(
            contract_val
                .get("verification_requirements")
                .cloned()
                .ok_or(PgError::SourceDivergence)?,
        )
        .map_err(|_| PgError::SourceDivergence)?;
        if checks.iter().collect::<std::collections::BTreeSet<_>>()
            != request.candidate.binding.required_checks.iter().collect()
        {
            return Err(PgError::BindingInvalid);
        }
        let current = selection(&tx, tenant, project, &set.work_id).await?;
        if current.as_ref().map(|s| &s.1) != request.expected_selected_digest.as_ref() {
            return Err(PgError::PreconditionsChanged);
        }
        let selection_version = current
            .as_ref()
            .map(|s| s.5)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(PgError::PreconditionsChanged)?;
        let binding = &request.candidate.binding;
        let existing_versions = tx
            .query(
                "SELECT binding_digest,work_id,candidate_id,candidate_version,body_json::text
                 FROM awr_team.delivery_candidates
                 WHERE tenant_id=$1 AND project_id=$2
                   AND (
                       (work_id=$3 AND candidate_id=$4 AND candidate_version=$5)
                       OR (
                           body_json->'binding'->>'work_id'=$3
                           AND body_json->'binding'->>'candidate_id'=$4
                           AND body_json->'binding'->>'candidate_version'=$5
                       )
                   )",
                &[
                    &tenant,
                    &project,
                    &set.work_id,
                    &binding.candidate_id.as_str(),
                    &binding.candidate_version,
                ],
            )
            .await?;
        for row in existing_versions {
            let row_digest: String = row.get(0);
            let row_work: String = row.get(1);
            let row_cid: String = row.get(2);
            let row_cver: String = row.get(3);
            let row_body: String = row.get(4);
            let _ = inbox::validate_candidate_row(
                &row_work,
                &row_cid,
                &row_cver,
                &row_digest,
                &row_body,
            )?;
            if row_digest != candidate_digest {
                return Err(PgError::IdempotencyConflict);
            }
        }
        if let Some(existing) = tx
            .query_opt(
                "SELECT work_id,candidate_id,candidate_version,body_json::text FROM awr_team.delivery_candidates
                 WHERE tenant_id=$1 AND project_id=$2 AND binding_digest=$3",
                &[&tenant, &project, &candidate_digest],
            )
            .await?
        {
            let row_work: String = existing.get(0);
            let row_cid: String = existing.get(1);
            let row_cver: String = existing.get(2);
            let existing_text: String = existing.get(3);
            let stored = inbox::validate_candidate_row(
                &row_work,
                &row_cid,
                &row_cver,
                &candidate_digest,
                &existing_text,
            )?;
            if row_work != set.work_id || stored != request.candidate {
                return Err(PgError::SourceDivergence);
            }
        } else {
            tx.execute("INSERT INTO awr_team.delivery_candidates(tenant_id,project_id,binding_digest,work_id,candidate_id,candidate_version,body_json)
                VALUES($1,$2,$3,$4,$5,$6,$7)",
                &[&tenant,&project,&candidate_digest,&set.work_id,&binding.candidate_id.as_str(),&binding.candidate_version,&json!(request.candidate)]).await?;
        }
        tx.execute("INSERT INTO awr_team.delivery_selections(tenant_id,project_id,scope_id,work_id,binding_digest,source_snapshot_id,
            ownership_version,actor_id,client_id,claim_id,fence,selection_version) VALUES($1,$2,'main',$3,$4,$5,$6,$7,$8,$9,$10,$11)
            ON CONFLICT(tenant_id,project_id,scope_id,work_id) DO UPDATE SET binding_digest=EXCLUDED.binding_digest,
            source_snapshot_id=EXCLUDED.source_snapshot_id,ownership_version=EXCLUDED.ownership_version,
            actor_id=EXCLUDED.actor_id,client_id=EXCLUDED.client_id,claim_id=EXCLUDED.claim_id,fence=EXCLUDED.fence,selection_version=EXCLUDED.selection_version",
            &[&tenant,&project,&set.work_id,&candidate_digest,&auth.snapshot,&version(&set.ownership_version)?,
              &auth.actor_id,&auth.client_id,&request.claim_id,&version(&request.fence)?,&selection_version]).await?;
        let result = auth::finish(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &hash,
            json!({"candidate_digest":candidate_digest,"candidate_id":binding.candidate_id,
                "candidate_version":binding.candidate_version,"selection_version":selection_version.to_string(),"state":"selected"}),
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Service-assigned generation orders reconciliation; provider timestamps do not.
    pub async fn reserve_inspection(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: ReserveDeliveryInspection,
    ) -> PgResult<Value> {
        bounded(&request)?;
        digest(&request.candidate_digest)?;
        if !(5..=300).contains(&request.lease_seconds) {
            return Err(invalid());
        }
        let set = &request.read_set;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliverySubmitAndRequestReview,
            None,
        )
        .await?;
        let connector =
            connectors::load(&tx, tenant, project, &auth, set, &request.connector_id).await?;
        if connector.version != version(&request.connector_version)? {
            return Err(PgError::PreconditionsChanged);
        }
        let op = "delivery.inspection.reserve";
        let (hash, replayed) = auth::replay(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &request,
        )
        .await?;
        if let Some(result) = replayed {
            let result = with_inspection_lease(&tx, tenant, project, result).await?;
            tx.commit().await?;
            return Ok(result);
        }
        let (candidate, selected, snapshot, ownership, fence_current, selection_version) =
            selection(&tx, tenant, project, &set.work_id)
                .await?
                .ok_or(PgError::InactiveCandidate)?;
        auth::bind_candidate(tenant, project, set, &candidate.binding)?;
        if selected != request.candidate_digest
            || snapshot != auth.snapshot
            || ownership != version(&set.ownership_version)?
            || !fence_current
            || candidate.binding.target.resource != connector.resource
            || candidate
                .binding
                .source_revision
                .as_ref()
                .is_some_and(|r| r.resource != connector.resource)
        {
            return Err(PgError::PreconditionsChanged);
        }
        let result = reserve_bound(
            &tx,
            tenant,
            project,
            &auth,
            &request,
            &connector,
            InspectionBinding {
                candidate_digest: &selected,
                snapshot: &auth.snapshot,
                ownership,
                selection_version,
            },
            op,
            &hash,
        )
        .await?;
        let result = with_inspection_lease(&tx, tenant, project, result).await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Bounded current and historical descriptions. This read grants no execution or acceptance.
    pub async fn inspect(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        work: &str,
    ) -> PgResult<Value> {
        identity(work)?;
        // A write to the project between this read's snapshot and its locks makes PostgreSQL
        // roll the read back (serialization failure). It changes nothing, so it runs again.
        crate::retry_rolled_back(|| self.inspect_once(tenant, project, bearer, work)).await
    }

    async fn inspect_once(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        work: &str,
    ) -> PgResult<Value> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .start()
            .await?;
        let mut auth = crate::workstream_auth::authenticate(&tx, tenant, project, bearer).await?;
        crate::delegation_auth::resolve_agent_delegation(
            &tx,
            &mut auth,
            project,
            Some(work),
            None,
            Some(Action::WorkRead),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
        )
        .await?;
        let result = Self::inspect_in_tx(&tx, tenant, project, &auth, work).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn describe_submission_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &crate::workstream_auth::ReaderAuthority,
        work: &str,
    ) -> PgResult<Value> {
        let (binding, ownership) =
            crate::workstream_read::work_binding(tx, tenant, project, auth, work).await?;
        crate::workstream_auth::authorize_domain_action(
            auth,
            Action::WorkRead,
            Some(binding.workstream_id),
            Some(work),
        )?;
        let row = tx
            .query_one(
                "SELECT contract_hash, contract_json::text
            FROM awr_team.work_contracts WHERE tenant_id=$1 AND project_id=$2
            AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
                &[&tenant, &project, &auth.snapshot, &work],
            )
            .await?;
        let contract: String = row.get(0);
        let contract_text: String = row.get(1);
        let parsed_contract = serde_json::from_str::<awr_team::WorkContract>(&contract_text).ok();
        let contract_body_valid = parsed_contract.as_ref().is_some_and(|c| {
            c.work_id.as_str() == work && c.hash().ok().as_deref() == Some(contract.as_str())
        });
        let checks: Value = parsed_contract
            .as_ref()
            .map(|c| json!(c.verification_requirements))
            .unwrap_or_else(|| json!([]));
        let selected = selection(tx, tenant, project, work).await?;
        let current = contract_body_valid
            && selected
                .as_ref()
                .is_some_and(|(candidate, _, snapshot, owner, fence, _)| {
                    *snapshot == auth.snapshot
                        && *owner == ownership
                        && *fence
                        && candidate.binding.contract_hash == contract
                });
        let (connectors, truncated) = submission_connectors(
            tx,
            tenant,
            project,
            work,
            binding.workstream_id,
            &auth.epoch,
        )
        .await?;
        // Input discovery reads no artifact bytes, evidence, review rounds or fact history.
        super::submission_contract::describe(json!({
            "work_id":work,"workstream_id":binding.workstream_id,
            "source_snapshot_id":auth.snapshot,"coordinator_epoch":auth.epoch,
            "project_revision":auth.revision.to_string(),"selected_current":current,
            "selection_version":selected.as_ref().map(|s|s.5.to_string()),
            "candidate":selected.map(|s|s.0),"connectors":connectors,"connectors_truncated":truncated,
            "submission":{"candidate_context":super::submission_contract::context(
                tenant,project,binding.workstream_id,work,&contract,checks)}}))
    }

    pub(crate) async fn inspect_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &crate::workstream_auth::ReaderAuthority,
        work: &str,
    ) -> PgResult<Value> {
        let (binding, ownership) =
            crate::workstream_read::work_binding(tx, tenant, project, auth, work).await?;
        crate::workstream_auth::authorize_domain_action(
            auth,
            Action::WorkRead,
            Some(binding.workstream_id),
            Some(work),
        )?;
        let selected = selection(tx, tenant, project, work).await?;
        let contract_row = tx.query_one("SELECT contract_hash, contract_json::text FROM awr_team.work_contracts
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant,&project,&auth.snapshot,&work]).await?;
        let current_contract: String = contract_row.get(0);
        let current_contract_text: String = contract_row.get(1);
        let parsed_contract =
            serde_json::from_str::<awr_team::WorkContract>(&current_contract_text).ok();
        let contract_body_valid = parsed_contract.as_ref().is_some_and(|c| {
            c.work_id.as_str() == work
                && c.hash().ok().as_deref() == Some(current_contract.as_str())
        });
        // A delivered work keeps the delivery it recorded under an earlier snapshot while its
        // contract is unchanged; a work in flight needs the current snapshot.
        let selected_snapshot = selected.as_ref().map(|s| s.2.clone());
        let snapshot_current = match &selected_snapshot {
            Some(recorded) => {
                super::completion::carried_across_snapshots(
                    tx,
                    tenant,
                    project,
                    work,
                    recorded,
                    &auth.snapshot,
                )
                .await?
            }
            None => false,
        };
        let selected_current = contract_body_valid
            && snapshot_current
            && selected.as_ref().is_some_and(|(c, _, _, o, f, _)| {
                *o == ownership && *f && c.binding.contract_hash == current_contract
            });
        let mut facts = Vec::new();
        let rows = tx.query("SELECT f.envelope_json::text,f.id,i.receipt_json::text,x.binding_digest,x.source_snapshot_id,
            x.ownership_version,x.coordinator_epoch,
            c.version=x.connector_version AND c.enabled AND c.coordinator_epoch=x.coordinator_epoch AND c.work_id=$3 AND c.workstream_id=$4,
            x.selection_version,
            i.state,c.fact_source,f.slot,h.slot,h.generation,x.generation,
            i.id,i.connector_id,x.id,x.connector_id,h.connector_id,
            i.event_id,i.input_digest
            FROM awr_team.delivery_fact_heads h JOIN awr_team.delivery_facts f ON f.tenant_id=h.tenant_id AND f.project_id=h.project_id AND f.id=h.fact_id
            JOIN awr_team.delivery_inbox i ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
            JOIN awr_team.delivery_inspections x ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
            JOIN awr_team.delivery_connectors c ON c.tenant_id=h.tenant_id AND c.project_id=h.project_id AND c.id=h.connector_id
            WHERE h.tenant_id=$1 AND h.project_id=$2 AND h.work_id=$3 ORDER BY h.connector_id,h.slot LIMIT 33",
            &[&tenant,&project,&work,&binding.workstream_id.to_string()]).await?;
        let facts_truncated = rows.len() > 32;
        for row in rows.into_iter().take(32) {
            let env_text: String = row.get(0);
            let fact_id: String = row.get(1);
            let receipt_text: String = row.get(2);
            let receipt = serde_json::from_str::<Value>(&receipt_text)
                .unwrap_or_else(|_| json!({"invalid_receipt":true}));
            let insp_digest: String = row.get(3);
            let insp_snapshot: String = row.get(4);
            let insp_ownership: i64 = row.get(5);
            let insp_epoch: String = row.get(6);
            let connector_current: bool = row.get(7);
            let insp_sel_ver: i64 = row.get(8);
            let inbox_state: String = row.get(9);
            let connector_fact_source: String = row.get(10);
            let fact_slot: String = row.get(11);
            let head_slot: String = row.get(12);
            let head_generation: i64 = row.get(13);
            let insp_generation: i64 = row.get(14);
            let inbox_id: String = row.get(15);
            let inbox_conn: String = row.get(16);
            let insp_id: String = row.get(17);
            let insp_conn: String = row.get(18);
            let head_conn: String = row.get(19);
            let inbox_event_id: String = row.get(20);
            let inbox_input_digest: String = row.get(21);
            match serde_json::from_str::<DeliveryEnvelope>(&env_text) {
                Ok(envelope) => {
                    let fact_binding_valid =
                        inbox::validate_inbox_fact(&inbox::InboxFactValidation {
                            inbox_id: &inbox_id,
                            inbox_connector_id: &inbox_conn,
                            inbox_event_id: &inbox_event_id,
                            inbox_input_digest: &inbox_input_digest,
                            inbox_state: &inbox_state,
                            inspection_id: &insp_id,
                            inspection_connector_id: &insp_conn,
                            inspection_generation: insp_generation,
                            inspection_binding_digest: &insp_digest,
                            inspection_selection_version: insp_sel_ver,
                            inspection_source_snapshot_id: &insp_snapshot,
                            receipt_text: &receipt_text,
                            fact_id: &fact_id,
                            fact_slot: &fact_slot,
                            envelope: &envelope,
                            expected_fact_source: Some(&connector_fact_source),
                            head_connector_id: Some(&head_conn),
                            head_slot: Some(&head_slot),
                            head_generation: Some(head_generation),
                            require_applied: true,
                            allow_string_recorded_at: false,
                        }) && inbox::validate_inbox_receipt_batch_in_tx(
                            tx,
                            tenant,
                            project,
                            &inbox_id,
                            work,
                            &receipt_text,
                        )
                        .await?;
                    let envelope_valid = envelope.validate().is_ok()
                        && fact_binding_valid
                        && selected
                            .as_ref()
                            .is_none_or(|s| envelope.record.validate_against(&s.0.binding).is_ok());
                    let is_current = envelope_valid
                        && selected_current
                        && selected.as_ref().is_some_and(|s| s.1 == insp_digest)
                        && Some(insp_snapshot) == selected_snapshot
                        && insp_ownership == ownership
                        && insp_epoch == auth.epoch
                        && connector_current
                        && selected.as_ref().is_some_and(|s| s.5 == insp_sel_ver);
                    facts.push(json!({"fact_id":fact_id,"current":is_current,
                        "observation":inbox::summary(&envelope),"receipt":receipt}));
                }
                Err(_) => {
                    facts.push(json!({"fact_id":fact_id,"current":false,
                        "observation":{"invalid_envelope":true},"receipt":receipt}));
                }
            }
        }
        let rows = tx.query("SELECT i.receipt_json::text FROM awr_team.delivery_inbox i JOIN awr_team.delivery_connectors c
            ON c.tenant_id=i.tenant_id AND c.project_id=i.project_id AND c.id=i.connector_id
            WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.work_id=$3 ORDER BY i.recorded_at DESC,i.id DESC LIMIT 33",
            &[&tenant,&project,&work]).await?;
        let history_truncated = rows.len() > 32;
        let history: Vec<Value> = rows
            .into_iter()
            .take(32)
            .map(|r| {
                let text: String = r.get(0);
                serde_json::from_str::<Value>(&text)
                    .unwrap_or_else(|_| json!({"invalid_receipt":true}))
            })
            .collect();
        // Work-scoped descriptions let supervisors obtain integration preconditions.
        // They reveal no credential or principal and grant no worker capability.
        let (connectors, connectors_truncated) = submission_connectors(
            tx,
            tenant,
            project,
            work,
            binding.workstream_id,
            &auth.epoch,
        )
        .await?;
        let evidence = tx
            .query_opt(
                "SELECT id FROM awr_team.evidence
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND contract_hash=$4
              AND status='active' AND revoked_at IS NULL
            ORDER BY created_at DESC,id DESC LIMIT 1",
                &[&tenant, &project, &work, &current_contract],
            )
            .await?
            .map(|r| r.get::<_, String>(0));
        let submission = super::review_submission::inspect(
            tx,
            tenant,
            project,
            auth,
            work,
            evidence.as_deref(),
            None,
            false,
        )
        .await?;
        let mut result = json!({"work_id":work,"workstream_id":binding.workstream_id,"source_snapshot_id":auth.snapshot,
            "coordinator_epoch":auth.epoch,"project_revision":auth.revision.to_string(),"selected_current":selected_current,
            "selection_version":selected.as_ref().map(|s|s.5.to_string()),"candidate":selected.map(|s|s.0),"facts":facts,"history":history,
            "facts_truncated":facts_truncated,"history_truncated":history_truncated,
            "connectors":connectors,"connectors_truncated":connectors_truncated,
            "submission":submission,
            "acceptance_ready":false,"execution_authorized":false,"source_synchronized":false});
        result["submission"]["describe_query"] = json!({"protocol_version":1,
            "op":"delivery.submission.describe","work_id":work});
        route_missing_candidate_guidance(&mut result);
        if result["submission"]["delivery_required"] == true {
            let checks: Value = parsed_contract
                .as_ref()
                .map(|c| json!(c.verification_requirements))
                .unwrap_or_else(|| json!([]));
            result["submission"]["candidate_context"] = super::submission_contract::context(
                tenant,
                project,
                binding.workstream_id,
                work,
                &current_contract,
                checks,
            );
        }
        if serde_json::to_vec(&result).map_err(|_| invalid())?.len() > 262144 {
            return Err(PgError::ResponseTooLarge);
        }
        Ok(result)
    }
}

fn route_missing_candidate_guidance(result: &mut Value) {
    if result["submission"]["delivery_required"] == true
        && result["candidate"].is_null()
        && result["submission"]["reason"] == "candidate_missing"
    {
        result["submission"]["guidance"]["action"]["op"] = json!("delivery.submission.describe");
    }
}

async fn submission_connectors(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    workstream: Id,
    epoch: &str,
) -> PgResult<(Vec<Value>, bool)> {
    let rows = tx
        .query(
            "SELECT id,version,provider,resource,fact_source,enabled,coordinator_epoch
        FROM awr_team.delivery_connectors WHERE tenant_id=$1 AND project_id=$2
        AND work_id=$3 AND workstream_id=$4 ORDER BY id LIMIT 33",
            &[&tenant, &project, &work, &workstream.to_string()],
        )
        .await?;
    let truncated = rows.len() > 32;
    let connectors = rows.into_iter().take(32).map(|r| json!({
        "connector_id":r.get::<_,String>(0),"connector_version":r.get::<_,i64>(1).to_string(),
        "provider":r.get::<_,String>(2),"resource":r.get::<_,String>(3),
        "fact_source":r.get::<_,String>(4),"enabled":r.get::<_,bool>(5),
        "current_epoch":r.get::<_,String>(6)==epoch
    })).collect();
    Ok((connectors, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inspection(delivery_required: bool, candidate: Value, reason: &str) -> Value {
        json!({
            "candidate":candidate,
            "submission":{
                "delivery_required":delivery_required,
                "reason":reason,
                "guidance":{"action":{"op":"delivery.neutral.inspect","work_id":"work-a"}}
            }
        })
    }

    #[test]
    fn missing_required_candidate_routes_to_submission_description_for_the_same_work() {
        let mut result = inspection(true, Value::Null, "candidate_missing");
        route_missing_candidate_guidance(&mut result);
        assert_eq!(
            result["submission"]["guidance"]["action"],
            json!({"op":"delivery.submission.describe","work_id":"work-a"})
        );
    }

    #[test]
    fn normal_and_existing_candidate_guidance_stays_unchanged() {
        for mut result in [
            inspection(false, Value::Null, "candidate_missing"),
            inspection(true, json!({"binding":"candidate-a"}), "evidence_missing"),
        ] {
            route_missing_candidate_guidance(&mut result);
            assert_eq!(
                result["submission"]["guidance"]["action"]["op"],
                "delivery.neutral.inspect"
            );
        }
    }
}
