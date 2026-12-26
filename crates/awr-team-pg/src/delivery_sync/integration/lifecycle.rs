//! Durable target ownership survives lost replies and service reconstruction.
use super::*;

struct Intent {
    id: String,
    prepare: PrepareDeliveryIntegration,
    request: IntegrationRequest,
    eligibility_digest: String,
    issuer: CredentialReference,
    issuer_binding: String,
    state: String,
    dispatched: bool,
    lease_id: Option<String>,
    lease_actor: Option<String>,
    lease_client: Option<String>,
    lease_binding: Option<String>,
    lease_live: bool,
    dispatch_receipt: Option<Value>,
}

// Common auth decides permission. Pin the exact admitted delegation and parent
// records too; unchanged effective actions do not preserve queued approval.
async fn authority_binding(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
) -> PgResult<String> {
    let mut chain = Vec::new();
    let mut id = auth.delegation_id.clone();
    while let Some(current) = id {
        if chain.len() >= 32 {
            return Err(PgError::Forbidden);
        }
        let row = tx
            .query_opt(
                "SELECT body_json,status,revoked_at_ms FROM awr_team.agent_authorizations
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR SHARE",
                &[&tenant, &project, &current],
            )
            .await?
            .ok_or(PgError::Forbidden)?;
        let body: Value = row.get(0);
        let grant: awr_core::AgentAuthorization =
            serde_json::from_value(body.clone()).map_err(|_| PgError::Forbidden)?;
        id = grant.parent_authorization_id;
        chain.push(json!({"id":current,"body":body,"status":row.get::<_,String>(1),"revoked_at_ms":row.get::<_,Option<i64>>(2)}));
    }
    hash(&json!({"authority":auth::authority_binding(auth,set)?,"delegation_chain":chain}))
}

async fn worker_binding(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
    bearer: &str,
) -> PgResult<String> {
    hash(
        &json!({"authority":authority_binding(tx,tenant,project,auth,set).await?,
        "credential":crate::workstream_auth::workstream_credential_hash(bearer)?}),
    )
}

async fn load(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    id: &str,
    work: &str,
) -> PgResult<Intent> {
    identity(id)?;
    let row = tx.query_opt(
        "SELECT request_json::text,eligibility_digest,issuer_credential_id,issuer_secret_hash,issuer_authority_binding,
                state,lease_id,lease_actor_id,lease_client_id,lease_authority_binding,
                COALESCE(lease_expires_at>clock_timestamp(),false),dispatch_receipt_json::text,
                eligibility_json::text,connector_id,dispatched_at IS NOT NULL,
                confirmation_fact_id,confirmation_current
         FROM awr_team.delivery_integration_intents WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND work_id=$4 FOR UPDATE",
        &[&tenant,&project,&id,&work],
    ).await?.ok_or(PgError::Forbidden)?;
    let req_text: String = row.get(0);
    let value: Value = serde_json::from_str(&req_text).map_err(|_| PgError::SourceDivergence)?;
    let prepare: PrepareDeliveryIntegration =
        serde_json::from_value(value["prepare"].clone()).map_err(|_| PgError::SourceDivergence)?;
    let request: IntegrationRequest =
        serde_json::from_value(value["request"].clone()).map_err(|_| PgError::SourceDivergence)?;
    let eligibility_digest: String = row.get(1);
    let state: String = row.get(5);
    let lease_id: Option<String> = row.get(6);
    let eligibility_text: String = row.get(12);
    let connector_id: String = row.get(13);
    let dispatched: bool = row.get(14);
    let confirmation_fact_id: Option<String> = row.get(15);
    let confirmation_current: Option<bool> = row.get(16);
    let eligibility_json: Value =
        serde_json::from_str(&eligibility_text).map_err(|_| PgError::SourceDivergence)?;
    let dispatch_receipt = match row.get::<_, Option<String>>(11) {
        Some(text) => {
            Some(serde_json::from_str::<Value>(&text).map_err(|_| PgError::SourceDivergence)?)
        }
        None => None,
    };
    if !recovery::validate_intent_records(
        id,
        work,
        &connector_id,
        &state,
        dispatched,
        lease_id.as_deref(),
        confirmation_fact_id.as_deref(),
        confirmation_current,
        &prepare,
        &request,
        &eligibility_json,
        &eligibility_digest,
        dispatch_receipt.as_ref(),
    ) || !Box::pin(recovery::validate_intent_db_invariants_in_tx(
        tx,
        tenant,
        project,
        id,
        work,
        &connector_id,
        &state,
        dispatched,
        dispatch_receipt.as_ref(),
        confirmation_fact_id.as_deref(),
        &prepare,
        &request,
        &eligibility_json,
    ))
    .await?
    {
        return Err(PgError::SourceDivergence);
    }
    Ok(Intent {
        id: id.to_owned(),
        prepare,
        request,
        eligibility_digest,
        issuer: CredentialReference {
            credential_id: row.get(2),
            secret_hash: row.get(3),
        },
        issuer_binding: row.get(4),
        state,
        dispatched,
        lease_id,
        lease_actor: row.get(7),
        lease_client: row.get(8),
        lease_binding: row.get(9),
        lease_live: row.get(10),
        dispatch_receipt,
    })
}

async fn revalidate(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    intent: &Intent,
) -> PgResult<Option<Eligibility>> {
    let set = &intent.prepare.read_set;
    let issuer = auth::admit_reference(
        tx,
        tenant,
        project,
        &intent.issuer,
        set,
        Action::DeliveryFinalize,
        None,
    )
    .await?;
    if authority_binding(tx, tenant, project, &issuer, set).await? != intent.issuer_binding {
        return Err(PgError::Forbidden);
    }
    let Some(eligibility) = Box::pin(eligibility::resolve(
        tx,
        tenant,
        project,
        &issuer,
        &intent.prepare,
        crate::BindingStage::Revalidate,
    ))
    .await?
    else {
        return Ok(None);
    };
    if hash(&eligibility.binding)? != intent.eligibility_digest {
        return Err(PgError::PreconditionsChanged);
    }
    let expected_request = IntegrationRequest {
        binding: eligibility.candidate.binding.clone(),
        request_id: awr_team::RequestId::new(&intent.id).map_err(|_| PgError::SourceDivergence)?,
        operation: intent.prepare.operation.clone(),
        review_round_id: intent.prepare.review_round_id.clone(),
        review_decision_id: intent.prepare.review_decision_id.clone(),
        verified_checks: eligibility.checks.clone(),
    };
    if expected_request != intent.request {
        return Err(PgError::SourceDivergence);
    }
    Ok(Some(eligibility))
}

async fn worker(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
    intent: &Intent,
) -> PgResult<()> {
    if auth.actor_kind != "system" {
        return Err(PgError::Forbidden);
    }
    let connector =
        connectors::load(tx, tenant, project, auth, set, &intent.prepare.connector_id).await?;
    if connector.source != FactSource::AdapterObservation
        || connector.version != version(&intent.prepare.connector_version)?
    {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(())
}

async fn check_intent_freeze_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
    intent: &Intent,
    extra_scope_paths: &[String],
) -> PgResult<()> {
    let (mut scope_paths, mut logical_resources) =
        load_contract_resources_in_tx(tx, tenant, project, &auth.snapshot, &set.work_id).await?;
    if intent.prepare.read_set.source_snapshot_id != auth.snapshot {
        let (orig_scopes, orig_logical) = load_contract_resources_in_tx(
            tx,
            tenant,
            project,
            &intent.prepare.read_set.source_snapshot_id,
            &set.work_id,
        )
        .await?;
        scope_paths.extend(orig_scopes);
        logical_resources.extend(orig_logical);
    }
    scope_paths.extend(extra_scope_paths.iter().cloned());
    scope_paths.extend(
        load_candidate_manifest_paths_in_tx(
            tx,
            tenant,
            project,
            &set.work_id,
            &intent.prepare.candidate_digest,
        )
        .await?,
    );
    let target_resource = Some(intent.request.binding.target.resource.as_str());
    check_integration_freeze_in_tx(
        tx,
        tenant,
        project,
        auth,
        set.workstream_id,
        &set.work_id,
        &scope_paths,
        &logical_resources,
        target_resource,
    )
    .await?;
    if intent.prepare.read_set.workstream_id != set.workstream_id {
        check_integration_freeze_in_tx(
            tx,
            tenant,
            project,
            auth,
            intent.prepare.read_set.workstream_id,
            &set.work_id,
            &scope_paths,
            &logical_resources,
            target_resource,
        )
        .await?;
    }
    Ok(())
}

async fn require_owns_target_guard(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    id: &str,
    target: &awr_team::delivery::DeliveryTarget,
) -> PgResult<()> {
    let owned: bool = tx
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_integration_target_guards
             WHERE tenant_id=$1 AND project_id=$2 AND intent_id=$3
               AND resource=$4 AND reference IS NOT DISTINCT FROM $5)",
            &[&tenant, &project, &id, &target.resource, &target.reference],
        )
        .await?
        .get(0);
    if !owned {
        return Err(PgError::SourceDivergence);
    }
    Ok(())
}

async fn release_guard(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    id: &str,
    target: &awr_team::delivery::DeliveryTarget,
) -> PgResult<()> {
    if tx
        .execute(
            "DELETE FROM awr_team.delivery_integration_target_guards
             WHERE tenant_id=$1 AND project_id=$2 AND intent_id=$3
               AND resource=$4 AND reference IS NOT DISTINCT FROM $5",
            &[&tenant, &project, &id, &target.resource, &target.reference],
        )
        .await?
        != 1
    {
        return Err(PgError::SourceDivergence);
    }
    Ok(())
}

impl DeliverySyncStore {
    /// Read-only startup admission for a mapped observation worker. An optional
    /// finalizer check grants no intent, lease, receipt or dispatch capability.
    pub async fn check_worker_access(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        set: &DeliveryReadSet,
        connector_id: &str,
        integration_enabled: bool,
    ) -> PgResult<Value> {
        identity(connector_id)?;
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
        if auth.actor_kind != "system" {
            return Err(PgError::Forbidden);
        }
        let connector = connectors::load(&tx, tenant, project, &auth, set, connector_id).await?;
        if connector.source != FactSource::AdapterObservation {
            return Err(PgError::Forbidden);
        }
        if integration_enabled {
            auth::admit(
                &tx,
                tenant,
                project,
                bearer,
                set,
                Action::DeliveryFinalize,
                None,
            )
            .await?;
        }
        let result = json!({"read_only":true,"state_basis":"at_read",
            "connector_id":connector_id,"connector_version":connector.version.to_string(),
            "resource":connector.resource,"execution_authorized":false});
        tx.commit().await?;
        Ok(result)
    }

    /// Prepare one exact approved candidate. This reserves a target, not an effect.
    pub async fn prepare_integration(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: PrepareDeliveryIntegration,
    ) -> PgResult<Value> {
        bounded(&request)?;
        for id in [
            &request.connector_id,
            &request.evidence_id,
            &request.review_round_id,
            &request.review_decision_id,
        ] {
            identity(id)?;
        }
        digest(&request.candidate_digest)?;
        version(&request.selection_version)?;
        version(&request.connector_version)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let set = &request.read_set;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        let op = "delivery.integration.prepare";
        let (request_hash, replay) = auth::replay(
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
        if let Some(receipt) = replay {
            tx.commit().await?;
            return Ok(receipt);
        }
        let (contract_scopes, contract_logical) =
            load_contract_resources_in_tx(&tx, tenant, project, &auth.snapshot, &set.work_id)
                .await?;
        check_integration_freeze_in_tx(
            &tx,
            tenant,
            project,
            &auth,
            set.workstream_id,
            &set.work_id,
            &contract_scopes,
            &contract_logical,
            None,
        )
        .await?;
        let eligibility = Box::pin(eligibility::resolve(
            &tx,
            tenant,
            project,
            &auth,
            &request,
            crate::BindingStage::Prepare,
        ))
        .await?
        .ok_or(PgError::EvidenceInvalid)?;
        let mut prepare_resources = eligibility.scope_paths.clone();
        prepare_resources.extend(candidate_manifest_paths(&eligibility.candidate));
        check_integration_freeze_in_tx(
            &tx,
            tenant,
            project,
            &auth,
            set.workstream_id,
            &set.work_id,
            &prepare_resources,
            &contract_logical,
            Some(eligibility.candidate.binding.target.resource.as_str()),
        )
        .await?;
        let id = crate::tx::new_id();
        let neutral = IntegrationRequest {
            binding: eligibility.candidate.binding.clone(),
            request_id: awr_team::RequestId::new(&id).map_err(|_| invalid())?,
            operation: request.operation.clone(),
            review_round_id: request.review_round_id.clone(),
            review_decision_id: request.review_decision_id.clone(),
            verified_checks: eligibility.checks,
        };
        DeliveryRecord::IntegrationRequest(neutral.clone())
            .validate()
            .map_err(|_| invalid())?;
        let eligibility_digest = hash(&eligibility.binding)?;
        let reference = credential_reference(bearer)?;
        tx.execute("INSERT INTO awr_team.delivery_integration_intents(tenant_id,project_id,id,work_id,connector_id,
            request_json,eligibility_json,eligibility_digest,issuer_credential_id,issuer_secret_hash,issuer_authority_binding,state)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'prepared')",
            &[&tenant,&project,&id,&set.work_id,&request.connector_id,&json!({"prepare":request,"request":neutral}),
              &eligibility.binding,&eligibility_digest,&reference.credential_id,&reference.secret_hash,&authority_binding(&tx,tenant,project,&auth,set).await?]).await?;
        if !Box::pin(recovery::validate_pinned_verification_facts_in_tx(
            &tx,
            tenant,
            project,
            &id,
            &set.work_id,
            &request.connector_id,
            &request,
            &neutral,
            &eligibility.binding,
        ))
        .await?
        {
            return Err(PgError::SourceDivergence);
        }
        let target = &eligibility.candidate.binding.target;
        if tx.execute("INSERT INTO awr_team.delivery_integration_target_guards(tenant_id,resource,reference,project_id,intent_id)
            VALUES($1,$2,$3,$4,$5) ON CONFLICT(tenant_id,resource,reference) DO NOTHING",
            &[&tenant,&target.resource,&target.reference,&project,&id]).await? != 1 {
            return Err(PgError::RecoveryBlocked);
        }
        let receipt = auth::finish(&tx,tenant,project,&auth,set,op,&request.request_id,&request_hash,
            json!({"integration_id":id,"state":"prepared","candidate_digest":request.candidate_digest,
                "eligibility_digest":eligibility_digest,"integration_request":neutral})).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Only an independent configured system principal leases the durable intent.
    pub async fn lease_integration(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: LeaseDeliveryIntegration,
    ) -> PgResult<Value> {
        bounded(&request)?;
        if !(5..=300).contains(&request.lease_seconds) {
            return Err(invalid());
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let set = &request.read_set;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        let op = "delivery.integration.lease";
        let (request_hash, replay) = auth::replay(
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
        if let Some(receipt) = replay {
            tx.commit().await?;
            return Ok(receipt);
        }
        let intent = load(&tx, tenant, project, &request.integration_id, &set.work_id).await?;
        worker(&tx, tenant, project, &auth, set, &intent).await?;
        if !matches!(intent.state.as_str(), "prepared" | "leased") {
            return Err(PgError::RecoveryBlocked);
        }
        if intent.dispatched || intent.dispatch_receipt.is_some() {
            return Err(PgError::SourceDivergence);
        }
        require_owns_target_guard(
            &tx,
            tenant,
            project,
            &request.integration_id,
            &intent.request.binding.target,
        )
        .await?;
        if intent.state == "leased" && intent.lease_live {
            return Err(PgError::ClaimHeld);
        }
        check_intent_freeze_in_tx(&tx, tenant, project, &auth, set, &intent, &[]).await?;
        let eligibility = revalidate(&tx, tenant, project, &intent)
            .await?
            .ok_or(PgError::EvidenceInvalid)?;
        let lease_id = crate::tx::new_id();
        let row = tx.query_opt("UPDATE awr_team.delivery_integration_intents SET state='leased',lease_id=$4,
            lease_actor_id=$5,lease_client_id=$6,lease_authority_binding=$7,lease_expires_at=clock_timestamp()+make_interval(secs=>$8::integer)
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3
              AND state IN ('prepared','leased') AND dispatched_at IS NULL AND dispatch_receipt_json IS NULL
              AND confirmation_fact_id IS NULL AND confirmation_current IS NULL
            RETURNING lease_expires_at::text",
            &[&tenant,&project,&request.integration_id,&lease_id,&auth.actor_id,&auth.client_id,&worker_binding(&tx,tenant,project,&auth,set,bearer).await?,&request.lease_seconds]).await?
            .ok_or(PgError::SourceDivergence)?;
        let receipt = auth::finish(&tx,tenant,project,&auth,set,op,&request.request_id,&request_hash,
            json!({"integration_id":request.integration_id,"state":"leased","lease_id":lease_id,"expires_at":row.get::<_,String>(0),"scope_paths":eligibility.scope_paths})).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Persist dispatch before returning its sole in-memory effect capability.
    pub async fn dispatch_integration(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: DispatchDeliveryIntegration,
    ) -> PgResult<DeliveryIntegrationDispatch> {
        bounded(&request)?;
        identity(&request.lease_id)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let set = &request.read_set;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        let op = "delivery.integration.dispatch";
        let (request_hash, replay) = auth::replay(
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
        if let Some(receipt) = replay {
            // Verify the stored historical dispatch journal receipt is complete
            // and backed by its durable dispatch event before returning a replay
            // (preserving historical replay with `permit: None` even if the
            // intent row itself was later altered or reverted).
            if !recovery::validate_dispatch_journal_receipt_self(&receipt, &request)
                || !recovery::validate_dispatch_event_in_tx(
                    &tx,
                    tenant,
                    project,
                    &set.work_id,
                    &set.workstream_id.to_string(),
                    &auth.actor_id,
                    &receipt,
                )
                .await?
            {
                return Err(PgError::SourceDivergence);
            }
            tx.commit().await?;
            return Ok(DeliveryIntegrationDispatch {
                receipt,
                permit: None,
            });
        }
        let intent = load(&tx, tenant, project, &request.integration_id, &set.work_id).await?;
        worker(&tx, tenant, project, &auth, set, &intent).await?;
        if intent.lease_id.as_deref() != Some(request.lease_id.as_str()) {
            return Err(PgError::StaleFence);
        }
        if intent.lease_actor.as_deref() != Some(auth.actor_id.as_str())
            || intent.lease_client.as_deref() != Some(auth.client_id.as_str())
        {
            return Err(PgError::Forbidden);
        }
        if matches!(
            intent.state.as_str(),
            "dispatched" | "unknown" | "confirmed"
        ) {
            let receipt = intent.dispatch_receipt.ok_or(PgError::SourceDivergence)?;
            tx.commit().await?;
            return Ok(DeliveryIntegrationDispatch {
                receipt,
                permit: None,
            });
        }
        if intent.state != "leased" {
            return Err(PgError::RecoveryBlocked);
        }
        if intent.dispatched || intent.dispatch_receipt.is_some() {
            return Err(PgError::SourceDivergence);
        }
        require_owns_target_guard(
            &tx,
            tenant,
            project,
            &request.integration_id,
            &intent.request.binding.target,
        )
        .await?;
        if !intent.lease_live {
            return Err(PgError::LeaseExpired);
        }
        if intent.lease_binding.as_deref()
            != Some(
                worker_binding(&tx, tenant, project, &auth, set, bearer)
                    .await?
                    .as_str(),
            )
        {
            return Err(PgError::Forbidden);
        }
        check_intent_freeze_in_tx(&tx, tenant, project, &auth, set, &intent, &[]).await?;
        let eligibility = revalidate(&tx, tenant, project, &intent)
            .await?
            .ok_or(PgError::EvidenceInvalid)?;
        let receipt = auth::finish(&tx,tenant,project,&auth,set,op,&request.request_id,&request_hash,
            json!({"integration_id":request.integration_id,"state":"dispatched","lease_id":request.lease_id,
                "candidate_digest":intent.prepare.candidate_digest,"eligibility_digest":intent.eligibility_digest,
                "integration_request":intent.request})).await?;
        // Time can advance while resolving artifacts or persisting the receipt.
        // Reuse live auth at the dispatch boundary, then atomically check the
        // lease deadline. Any failure rolls back the receipt and audit too.
        let live_worker = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        let live_issuer = auth::admit_reference(
            &tx,
            tenant,
            project,
            &intent.issuer,
            &intent.prepare.read_set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        if worker_binding(&tx, tenant, project, &live_worker, set, bearer)
            .await?
            .as_str()
            != intent.lease_binding.as_deref().ok_or(PgError::Forbidden)?
            || authority_binding(&tx, tenant, project, &live_issuer, &intent.prepare.read_set)
                .await?
                != intent.issuer_binding
        {
            return Err(PgError::Forbidden);
        }
        if tx.execute("UPDATE awr_team.delivery_integration_intents SET state='dispatched',dispatched_at=clock_timestamp(),dispatch_receipt_json=$4
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND state='leased' AND dispatched_at IS NULL AND dispatch_receipt_json IS NULL
              AND confirmation_fact_id IS NULL AND confirmation_current IS NULL AND lease_id=$5 AND lease_expires_at>clock_timestamp()",
            &[&tenant,&project,&request.integration_id,&receipt,&request.lease_id]).await? != 1 {
            return Err(PgError::LeaseExpired);
        }
        let permit = DeliveryIntegrationPermit {
            candidate: eligibility.candidate,
            request: intent.request,
            read_set: intent.prepare.read_set,
            connector_id: intent.prepare.connector_id,
            connector_version: intent.prepare.connector_version,
            eligibility_digest: intent.eligibility_digest,
            scope_paths: eligibility.scope_paths,
        };
        tx.commit().await?;
        Ok(DeliveryIntegrationDispatch {
            receipt,
            permit: Some(permit),
        })
    }

    /// Recheck a sealed first-dispatch permit after adapter preflight, immediately
    /// before launching its command. Descriptions and replays cannot call this.
    pub async fn recheck_integration(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        permit: &DeliveryIntegrationPermit,
    ) -> PgResult<()> {
        let set = &permit.read_set;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        let id = permit.request.request_id.as_str();
        let intent = load(&tx, tenant, project, id, &set.work_id).await?;
        worker(&tx, tenant, project, &auth, set, &intent).await?;
        if intent.state != "dispatched"
            || intent.request != permit.request
            || json!(intent.prepare.read_set) != json!(permit.read_set)
            || intent.prepare.connector_id != permit.connector_id
            || intent.prepare.connector_version != permit.connector_version
            || intent.eligibility_digest != permit.eligibility_digest
        {
            return Err(PgError::PreconditionsChanged);
        }
        if intent.lease_actor.as_deref() != Some(auth.actor_id.as_str())
            || intent.lease_client.as_deref() != Some(auth.client_id.as_str())
            || intent.lease_binding.as_deref()
                != Some(
                    worker_binding(&tx, tenant, project, &auth, set, bearer)
                        .await?
                        .as_str(),
                )
        {
            return Err(PgError::Forbidden);
        }
        check_intent_freeze_in_tx(
            &tx,
            tenant,
            project,
            &auth,
            set,
            &intent,
            permit.scope_paths(),
        )
        .await?;
        let eligible = revalidate(&tx, tenant, project, &intent)
            .await?
            .ok_or(PgError::EvidenceInvalid)?;
        if eligible.candidate != permit.candidate || eligible.scope_paths != permit.scope_paths {
            return Err(PgError::PreconditionsChanged);
        }
        // Resolving bytes can consume time. Authentication and the durable lease
        // deadline must still hold at the last admission boundary.
        auth::admit_reference(
            &tx,
            tenant,
            project,
            &intent.issuer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        require_owns_target_guard(&tx, tenant, project, id, &intent.request.binding.target).await?;
        let live: bool = tx.query_one("SELECT lease_expires_at>clock_timestamp() FROM awr_team.delivery_integration_intents
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND state='dispatched'", &[&tenant,&project,&id]).await?.get(0);
        if !live {
            return Err(PgError::LeaseExpired);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Subscribe to real-time write-freeze signals covering this integration
    /// permit before `recheck_integration` and the external Git write execute.
    /// The returned guard cancels the callback immediately when a matching
    /// freeze commits in this process or via PostgreSQL `LISTEN/NOTIFY`.
    pub async fn watch_integration_freeze(
        &self,
        tenant: &str,
        project: &str,
        permit: &DeliveryIntegrationPermit,
        allowed_scope_paths: &[String],
        on_freeze: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> PgResult<crate::write_freeze::WriteFreezeWatchGuard> {
        let set = &permit.read_set;
        let mut ws_targets = vec![set.workstream_id.to_string()];
        let mut resources: Vec<String> = Vec::new();
        for path in permit
            .scope_paths()
            .iter()
            .chain(allowed_scope_paths.iter())
        {
            if !path.is_empty() && !resources.contains(path) {
                resources.push(path.clone());
            }
        }
        for path in candidate_manifest_paths(permit.candidate()) {
            if !path.is_empty() && !resources.contains(&path) {
                resources.push(path);
            }
        }
        let target_resource = &permit.candidate().binding.target.resource;
        if !target_resource.is_empty() && !resources.contains(target_resource) {
            resources.push(target_resource.clone());
        }

        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;

        let mut extra_ws_ids = vec![set.workstream_id];
        if let Some(intent_row) = tx
            .query_opt(
                "SELECT request_json::text FROM awr_team.delivery_integration_intents
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND work_id=$4",
                &[
                    &tenant,
                    &project,
                    &permit.request.request_id.as_str(),
                    &set.work_id,
                ],
            )
            .await?
        {
            let req_text: String = intent_row.get(0);
            let req_val: Value =
                serde_json::from_str(&req_text).map_err(|_| PgError::SourceDivergence)?;
            if let Some(prepare_val) = req_val.get("prepare").cloned()
                && let Ok(prepare) =
                    serde_json::from_value::<PrepareDeliveryIntegration>(prepare_val)
            {
                let prep_ws = prepare.read_set.workstream_id;
                if !extra_ws_ids.contains(&prep_ws) {
                    extra_ws_ids.push(prep_ws);
                }
                let prep_ws_str = prep_ws.to_string();
                if !ws_targets.contains(&prep_ws_str) {
                    ws_targets.push(prep_ws_str);
                }
            }
        }
        if let Some(cat_row) = tx
            .query_opt(
                "SELECT catalog_json FROM awr_team.workstream_catalogs
                 WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
                &[&tenant, &project, &set.source_snapshot_id],
            )
            .await?
            && let Ok(catalog) =
                serde_json::from_value::<awr_core::WorkstreamCatalog>(cat_row.get(0))
        {
            for ws_id in &extra_ws_ids {
                if let Ok(ws_meta) = catalog.get(*ws_id)
                    && !ws_meta.external_key.is_empty()
                    && !ws_targets.contains(&ws_meta.external_key)
                {
                    ws_targets.push(ws_meta.external_key.clone());
                }
            }
        }
        let (contract_scopes, contract_logical) = load_contract_resources_in_tx(
            &tx,
            tenant,
            project,
            &set.source_snapshot_id,
            &set.work_id,
        )
        .await?;
        for path in contract_scopes {
            if !path.is_empty() && !resources.contains(&path) {
                resources.push(path);
            }
        }
        for logical in contract_logical {
            if !logical.key.is_empty() && !resources.contains(&logical.key) {
                resources.push(logical.key);
            }
        }
        tx.commit().await?;

        let target = crate::write_freeze::WriteFreezeTarget {
            tenant_id: tenant.to_owned(),
            project_id: project.to_owned(),
            workstream_targets: ws_targets,
            work_id: Some(set.work_id.clone()),
            resources,
        };
        let stop_tx = self
            .pool
            .spawn_write_freeze_listener(target.clone(), std::sync::Arc::clone(&on_freeze))
            .await?;
        Ok(crate::write_freeze::register_freeze_watch(
            target,
            on_freeze,
            Some(stop_tx),
        ))
    }

    /// Observe the immutable original dispatch even after selection/source
    /// changes. Current connector authority is required; no permit is issued.
    pub async fn reserve_integration_inspection(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        integration_id: &str,
        request: ReserveDeliveryInspection,
    ) -> PgResult<Value> {
        bounded(&request)?;
        identity(integration_id)?;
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
        let intent = load(&tx, tenant, project, integration_id, &set.work_id).await?;
        if auth.actor_kind != "system" {
            return Err(PgError::Forbidden);
        }
        if !matches!(
            intent.state.as_str(),
            "dispatched" | "unknown" | "confirmed" | "rejected"
        ) || intent.dispatch_receipt.is_none()
        {
            return Err(PgError::RecoveryBlocked);
        }
        let connector =
            connectors::load(&tx, tenant, project, &auth, set, &request.connector_id).await?;
        if connector.source != FactSource::AdapterObservation
            || connector.version != version(&request.connector_version)?
            || request.connector_id != intent.prepare.connector_id
            || request.candidate_digest != intent.prepare.candidate_digest
            || connector.resource != intent.request.binding.target.resource
            || set.workstream_id != intent.prepare.read_set.workstream_id
        {
            return Err(PgError::PreconditionsChanged);
        }
        auth::bind_candidate(
            tenant,
            project,
            &intent.prepare.read_set,
            &intent.request.binding,
        )?;
        let candidate_row = tx
            .query_opt(
                "SELECT work_id,candidate_id,candidate_version,body_json::text FROM awr_team.delivery_candidates
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND binding_digest=$4",
                &[
                    &tenant,
                    &project,
                    &set.work_id,
                    &intent.prepare.candidate_digest,
                ],
            )
            .await?
            .ok_or(PgError::SourceDivergence)?;
        let cand_work: String = candidate_row.get(0);
        let cand_id: String = candidate_row.get(1);
        let cand_ver: String = candidate_row.get(2);
        let candidate_text: String = candidate_row.get(3);
        let candidate_typed = inbox::validate_candidate_row(
            &cand_work,
            &cand_id,
            &cand_ver,
            &intent.prepare.candidate_digest,
            &candidate_text,
        )?;
        if candidate_typed.binding != intent.request.binding {
            return Err(PgError::SourceDivergence);
        }
        let op = "delivery.integration.inspection.reserve";
        let (request_hash, replay) = auth::replay(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &json!({"integration_id":integration_id,"request":request}),
        )
        .await?;
        if let Some(receipt) = replay {
            let receipt = inspection_lease(&tx, tenant, project, receipt).await?;
            tx.commit().await?;
            return Ok(receipt);
        }
        let result = snapshots::reserve_bound(
            &tx,
            tenant,
            project,
            &auth,
            &request,
            &connector,
            snapshots::InspectionBinding {
                candidate_digest: &intent.prepare.candidate_digest,
                snapshot: &intent.prepare.read_set.source_snapshot_id,
                ownership: version(&intent.prepare.read_set.ownership_version)?,
                selection_version: version(&intent.prepare.selection_version)?,
            },
            op,
            &request_hash,
        )
        .await?;
        let result = inspection_lease(&tx, tenant, project, result).await?;
        tx.commit().await?;
        Ok(result)
    }

    /// A bound neutral adapter fact resolves an effect, never completes the task.
    pub async fn confirm_integration(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: ConfirmDeliveryIntegration,
    ) -> PgResult<Value> {
        bounded(&request)?;
        identity(&request.fact_id)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let set = &request.read_set;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        let op = "delivery.integration.confirm";
        let (request_hash, replay) = auth::replay(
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
        if let Some(receipt) = replay {
            tx.commit().await?;
            return Ok(receipt);
        }
        let intent = load(&tx, tenant, project, &request.integration_id, &set.work_id).await?;
        // Current mapped identity may record an old effect after issuer/source
        // changes; the original binding remains immutable and historical.
        if auth.actor_kind != "system" {
            return Err(PgError::Forbidden);
        }
        let connector = connectors::load(
            &tx,
            tenant,
            project,
            &auth,
            set,
            &intent.prepare.connector_id,
        )
        .await?;
        if connector.source != FactSource::AdapterObservation {
            return Err(PgError::Forbidden);
        }
        if !matches!(intent.state.as_str(), "dispatched" | "unknown") {
            return Err(PgError::RecoveryBlocked);
        }
        require_owns_target_guard(
            &tx,
            tenant,
            project,
            &request.integration_id,
            &intent.request.binding.target,
        )
        .await?;
        let row = tx.query_opt("SELECT f.envelope_json::text,i.connector_id,x.binding_digest,x.connector_version,i.id,
                i.state,x.selection_version,x.source_snapshot_id,x.ownership_version,x.coordinator_epoch,
                f.slot,i.receipt_json::text,x.id,x.connector_id,x.generation,i.event_id,i.input_digest
            FROM awr_team.delivery_facts f JOIN awr_team.delivery_inbox i ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
            JOIN awr_team.delivery_inspections x ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
            JOIN awr_team.delivery_integration_intents d ON d.tenant_id=f.tenant_id AND d.project_id=f.project_id AND d.id=$4
            WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.id=$3 AND i.connector_id=x.connector_id AND x.created_at>=d.dispatched_at AND i.recorded_at>=d.dispatched_at",
            &[&tenant,&project,&request.fact_id,&request.integration_id]).await?.ok_or(PgError::EvidenceInvalid)?;
        let env_text: String = row.get(0);
        let inbox_conn: String = row.get(1);
        let insp_digest: String = row.get(2);
        let inbox_id: String = row.get(4);
        let inbox_state: String = row.get(5);
        let insp_selection_version: i64 = row.get(6);
        let insp_snapshot: String = row.get(7);
        let insp_ownership: i64 = row.get(8);
        let insp_epoch: String = row.get(9);
        let fact_slot: String = row.get(10);
        let receipt_text: String = row.get(11);
        let insp_id: String = row.get(12);
        let insp_conn: String = row.get(13);
        let insp_gen: i64 = row.get(14);
        let inbox_event_id: String = row.get(15);
        let inbox_input_digest: String = row.get(16);
        let envelope: DeliveryEnvelope =
            serde_json::from_str(&env_text).map_err(|_| PgError::SourceDivergence)?;
        envelope.validate().map_err(|_| PgError::EvidenceInvalid)?;
        envelope
            .record
            .validate_against(&intent.request.binding)
            .map_err(|_| PgError::BindingInvalid)?;
        if !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
            inbox_id: &inbox_id,
            inbox_connector_id: &inbox_conn,
            inbox_event_id: &inbox_event_id,
            inbox_input_digest: &inbox_input_digest,
            inbox_state: &inbox_state,
            inspection_id: &insp_id,
            inspection_connector_id: &insp_conn,
            inspection_generation: insp_gen,
            inspection_binding_digest: &insp_digest,
            inspection_selection_version: insp_selection_version,
            inspection_source_snapshot_id: &insp_snapshot,
            receipt_text: &receipt_text,
            fact_id: &request.fact_id,
            fact_slot: &fact_slot,
            envelope: &envelope,
            expected_fact_source: Some(connector.source.as_str()),
            head_connector_id: None,
            head_slot: None,
            head_generation: None,
            require_applied: false,
            allow_string_recorded_at: false,
        }) || !inbox::validate_inbox_receipt_batch_in_tx(
            &tx,
            tenant,
            project,
            &inbox_id,
            &set.work_id,
            &receipt_text,
        )
        .await?
        {
            return Err(PgError::EvidenceInvalid);
        }
        let DeliveryRecord::IntegrationObservation(observation) = &envelope.record else {
            return Err(PgError::EvidenceInvalid);
        };
        if inbox_conn != intent.prepare.connector_id
            || insp_conn != intent.prepare.connector_id
            || insp_digest != intent.prepare.candidate_digest
            || observation.request_id.as_ref().map(|r| r.as_str())
                != Some(request.integration_id.as_str())
            || observation.provenance.source != FactSource::AdapterObservation
        {
            return Err(PgError::EvidenceInvalid);
        }
        let content_proof = content::resolve(
            &tx,
            tenant,
            project,
            content::ConfirmationBinding {
                inbox_id: &row.get::<_, String>(4),
                original_connector_version: version(&intent.prepare.connector_version)?,
                observed_connector_version: row.get(3),
                observation,
            },
        )
        .await?;
        let peer_or_newer_rows = tx
            .query(
                "SELECT f.id,f.slot,f.envelope_json::text,
                        i.id,i.connector_id,i.event_id,i.input_digest,i.state,i.receipt_json::text,
                        x.id,x.connector_id,x.generation,x.binding_digest,
                        x.selection_version,x.source_snapshot_id,x.connector_version,
                        COALESCE(x.created_at >= d.dispatched_at AND i.recorded_at >= d.dispatched_at, FALSE)
                 FROM awr_team.delivery_facts f
                 JOIN awr_team.delivery_inbox i
                   ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
                 JOIN awr_team.delivery_inspections x
                   ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
                 JOIN awr_team.delivery_integration_intents d
                   ON d.tenant_id=f.tenant_id AND d.project_id=f.project_id AND d.id=$6
                 WHERE f.tenant_id=$1 AND f.project_id=$2
                   AND (i.connector_id=$3 OR x.connector_id=$3)
                   AND i.state='applied'
                   AND x.generation >= $4
                   AND f.id <> $7
                   AND (
                       f.slot=$5
                       OR f.envelope_json#>>'{record,data,request_id}'=$6
                   )
                 ORDER BY x.generation DESC, f.id DESC",
                &[
                    &tenant,
                    &project,
                    &intent.prepare.connector_id,
                    &insp_gen,
                    &fact_slot,
                    &request.integration_id,
                    &request.fact_id,
                ],
            )
            .await?;
        for other_row in peer_or_newer_rows {
            let other_fact_id: String = other_row.get(0);
            let other_slot: String = other_row.get(1);
            let other_text: String = other_row.get(2);
            let other_inbox_id: String = other_row.get(3);
            let other_inbox_conn: String = other_row.get(4);
            let other_event_id: String = other_row.get(5);
            let other_input_digest: String = other_row.get(6);
            let other_inbox_state: String = other_row.get(7);
            let other_receipt_text: String = other_row.get(8);
            let other_insp_id: String = other_row.get(9);
            let other_insp_conn: String = other_row.get(10);
            let other_insp_gen: i64 = other_row.get(11);
            let other_insp_digest: String = other_row.get(12);
            let other_insp_sel_ver: i64 = other_row.get(13);
            let other_insp_snap: String = other_row.get(14);
            let other_insp_conn_ver: i64 = other_row.get(15);
            let other_after_dispatch: bool = other_row.get(16);
            let Ok(other_env) = serde_json::from_str::<DeliveryEnvelope>(&other_text) else {
                return Err(PgError::PreconditionsChanged);
            };
            if !other_after_dispatch
                || other_inbox_conn != intent.prepare.connector_id
                || other_insp_conn != intent.prepare.connector_id
                || other_env.validate().is_err()
                || inbox::canonical_slot(&other_env.record).ok().as_deref()
                    != Some(other_slot.as_str())
                || !inbox::validate_inbox_receipt_batch_in_tx(
                    &tx,
                    tenant,
                    project,
                    &other_inbox_id,
                    &set.work_id,
                    &other_receipt_text,
                )
                .await?
            {
                return Err(PgError::PreconditionsChanged);
            }
            let same_batch_sibling_proof = other_inbox_id == inbox_id
                && other_slot != fact_slot
                && matches!(other_env.record, DeliveryRecord::IntegrationContentProof(_));
            if !same_batch_sibling_proof
                && !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
                    inbox_id: &other_inbox_id,
                    inbox_connector_id: &other_inbox_conn,
                    inbox_event_id: &other_event_id,
                    inbox_input_digest: &other_input_digest,
                    inbox_state: &other_inbox_state,
                    inspection_id: &other_insp_id,
                    inspection_connector_id: &other_insp_conn,
                    inspection_generation: other_insp_gen,
                    inspection_binding_digest: &other_insp_digest,
                    inspection_selection_version: other_insp_sel_ver,
                    inspection_source_snapshot_id: &other_insp_snap,
                    receipt_text: &other_receipt_text,
                    fact_id: &other_fact_id,
                    fact_slot: &other_slot,
                    envelope: &other_env,
                    expected_fact_source: Some(connector.source.as_str()),
                    head_connector_id: None,
                    head_slot: None,
                    head_generation: None,
                    require_applied: true,
                    allow_string_recorded_at: false,
                })
            {
                return Err(PgError::PreconditionsChanged);
            }
            if other_slot != fact_slot
                && matches!(
                    other_env.record,
                    DeliveryRecord::IntegrationContentProof(_)
                        | DeliveryRecord::IntegrationRequest(_)
                )
            {
                if other_insp_digest != intent.prepare.candidate_digest
                    || other_env
                        .record
                        .validate_against(&intent.request.binding)
                        .is_err()
                {
                    return Err(PgError::PreconditionsChanged);
                }
                continue;
            }
            let DeliveryRecord::IntegrationObservation(other_obs) = &other_env.record else {
                return Err(PgError::PreconditionsChanged);
            };
            if other_obs.request_id.as_ref().map(|r| r.as_str())
                == Some(request.integration_id.as_str())
                && (other_insp_digest != intent.prepare.candidate_digest
                    || other_env
                        .record
                        .validate_against(&intent.request.binding)
                        .is_err())
            {
                return Err(PgError::PreconditionsChanged);
            }
            if other_obs.outcome != observation.outcome
                || other_obs.result_revision != observation.result_revision
            {
                return Err(PgError::PreconditionsChanged);
            }
            if other_obs.outcome == IntegrationOutcome::Applied
                && other_obs.provenance.source == FactSource::AdapterObservation
                && other_obs.binding.source_revision.as_ref() != other_obs.result_revision.as_ref()
                && content::resolve(
                    &tx,
                    tenant,
                    project,
                    content::ConfirmationBinding {
                        inbox_id: &other_inbox_id,
                        original_connector_version: version(&intent.prepare.connector_version)?,
                        observed_connector_version: other_insp_conn_ver,
                        observation: other_obs,
                    },
                )
                .await
                .is_err()
            {
                return Err(PgError::PreconditionsChanged);
            }
        }
        let (state, terminal) = match observation.outcome {
            IntegrationOutcome::Applied => ("confirmed", true),
            IntegrationOutcome::Rejected => ("rejected", true),
            IntegrationOutcome::Unknown => ("unknown", false),
            IntegrationOutcome::Pending => ("dispatched", false),
        };
        let inspection_matches_intent = version(&intent.prepare.selection_version)?
            == insp_selection_version
            && insp_snapshot == intent.prepare.read_set.source_snapshot_id
            && version(&intent.prepare.read_set.ownership_version)? == insp_ownership
            && insp_epoch == intent.prepare.read_set.coordinator_epoch
            && connector.version == version(&intent.prepare.connector_version)?
            && row.get::<_, i64>(3) == connector.version;
        let eligible = if inspection_matches_intent && (inbox_state == "applied" || terminal) {
            match revalidate(&tx, tenant, project, &intent).await {
                Ok(eligibility) => eligibility.is_some(),
                // An old issuer, selection or approval binding can settle as
                // history. A temporary gate or unverifiable evidence cannot.
                Err(
                    PgError::Forbidden
                    | PgError::Workstream(awr_core::WorkstreamError::AccessDenied)
                    | PgError::EpochChanged
                    | PgError::InactiveCandidate
                    | PgError::PreconditionsChanged,
                ) => false,
                Err(error) => return Err(error),
            }
        } else {
            false
        };
        // A concurrent inspection can supersede the original observation without
        // changing the approved binding. Keep the guard until a fresh observation
        // resolves it. A truly historical binding can still settle its old effect.
        if terminal && eligible && inbox_state == "superseded" {
            return Err(PgError::PreconditionsChanged);
        }
        let current = eligible && inbox_state == "applied";
        tx.execute("UPDATE awr_team.delivery_integration_intents SET state=$4,confirmation_fact_id=$5,confirmation_current=$6
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant,&project,&request.integration_id,&state,&request.fact_id,&current]).await?;
        if terminal {
            release_guard(
                &tx,
                tenant,
                project,
                &request.integration_id,
                &intent.request.binding.target,
            )
            .await?;
        }
        let receipt = auth::finish(&tx,tenant,project,&auth,set,op,&request.request_id,&request_hash,
            json!({"integration_id":request.integration_id,"state":state,"fact_id":request.fact_id,
                "current":current,"guard_released":terminal,"candidate_digest":intent.prepare.candidate_digest,
                "content_proof":content_proof})).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Cancellation before dispatch is safe; uncertain effects cannot be cancelled here.
    pub async fn reject_prepared_integration(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: RejectPreparedDeliveryIntegration,
    ) -> PgResult<Value> {
        bounded(&request)?;
        text(&request.reason, 1024)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let set = &request.read_set;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::DeliveryFinalize,
            None,
        )
        .await?;
        let op = "delivery.integration.reject_prepared";
        let (request_hash, replay) = auth::replay(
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
        if let Some(receipt) = replay {
            tx.commit().await?;
            return Ok(receipt);
        }
        let intent = load(&tx, tenant, project, &request.integration_id, &set.work_id).await?;
        let reference = credential_reference(bearer)?;
        if reference.credential_id != intent.issuer.credential_id
            || reference.secret_hash != intent.issuer.secret_hash
        {
            worker(&tx, tenant, project, &auth, set, &intent).await?;
        }
        if !matches!(intent.state.as_str(), "prepared" | "leased") {
            return Err(PgError::RecoveryBlocked);
        }
        if intent.dispatched || intent.dispatch_receipt.is_some() {
            return Err(PgError::SourceDivergence);
        }
        require_owns_target_guard(
            &tx,
            tenant,
            project,
            &request.integration_id,
            &intent.request.binding.target,
        )
        .await?;
        if tx.execute(
            "UPDATE awr_team.delivery_integration_intents SET state='rejected'
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3
               AND state IN ('prepared','leased') AND dispatched_at IS NULL AND dispatch_receipt_json IS NULL
               AND confirmation_fact_id IS NULL AND confirmation_current IS NULL",
            &[&tenant, &project, &request.integration_id],
        )
        .await?
            != 1
        {
            return Err(PgError::SourceDivergence);
        }
        release_guard(
            &tx,
            tenant,
            project,
            &request.integration_id,
            &intent.request.binding.target,
        )
        .await?;
        let receipt = auth::finish(&tx,tenant,project,&auth,set,op,&request.request_id,&request_hash,
            json!({"integration_id":request.integration_id,"state":"rejected","before_dispatch":true,"reason":request.reason,"guard_released":true})).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Receipts are inspectable after reconstruction; private authority is omitted.
    pub async fn inspect_integration(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        work: &str,
        id: &str,
    ) -> PgResult<Value> {
        identity(work)?;
        identity(id)?;
        // A write to the project between this read's snapshot and its locks makes PostgreSQL
        // roll the read back (serialization failure). It changes nothing, so it runs again.
        crate::retry_rolled_back(|| {
            self.inspect_integration_once(tenant, project, bearer, work, id)
        })
        .await
    }

    async fn inspect_integration_once(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        work: &str,
        id: &str,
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
            now_ms(),
        )
        .await?;
        let result = Self::inspect_integration_in_tx(&tx, tenant, project, &auth, work, id).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn inspect_integration_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        work: &str,
        id: &str,
    ) -> PgResult<Value> {
        identity(work)?;
        identity(id)?;
        let (binding, _) =
            crate::workstream_read::work_binding(tx, tenant, project, auth, work).await?;
        crate::workstream_auth::authorize_domain_action(
            auth,
            Action::WorkRead,
            Some(binding.workstream_id),
            Some(work),
        )?;
        let row = tx.query_opt("SELECT state,request_json::text,eligibility_digest,lease_id,lease_expires_at::text,dispatched_at::text,
            dispatch_receipt_json::text,confirmation_fact_id,confirmation_current,eligibility_json::text,connector_id
            FROM awr_team.delivery_integration_intents
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND work_id=$4",
            &[&tenant,&project,&id,&work]).await?.ok_or(PgError::Forbidden)?;
        let state: String = row.get(0);
        let stored_text: String = row.get(1);
        let stored: Value =
            serde_json::from_str(&stored_text).map_err(|_| PgError::SourceDivergence)?;
        let eligibility_digest: String = row.get(2);
        let lease_id: Option<String> = row.get(3);
        let dispatched_at: Option<String> = row.get(5);
        let dispatch_receipt = match row.get::<_, Option<String>>(6) {
            Some(text) => {
                Some(serde_json::from_str::<Value>(&text).map_err(|_| PgError::SourceDivergence)?)
            }
            None => None,
        };
        let confirmation_fact_id: Option<String> = row.get(7);
        let confirmation_current: Option<bool> = row.get(8);
        let eligibility_text: String = row.get(9);
        let connector_id: String = row.get(10);
        let eligibility_json: Value =
            serde_json::from_str(&eligibility_text).map_err(|_| PgError::SourceDivergence)?;
        let prepare: PrepareDeliveryIntegration = serde_json::from_value(stored["prepare"].clone())
            .map_err(|_| PgError::SourceDivergence)?;
        let request: IntegrationRequest = serde_json::from_value(stored["request"].clone())
            .map_err(|_| PgError::SourceDivergence)?;
        if !recovery::validate_intent_records(
            id,
            work,
            &connector_id,
            &state,
            dispatched_at.is_some(),
            lease_id.as_deref(),
            confirmation_fact_id.as_deref(),
            confirmation_current,
            &prepare,
            &request,
            &eligibility_json,
            &eligibility_digest,
            dispatch_receipt.as_ref(),
        ) || !Box::pin(
            recovery::validate_intent_db_invariants_for_inspection_in_tx(
                tx,
                tenant,
                project,
                id,
                work,
                &connector_id,
                &state,
                dispatched_at.is_some(),
                dispatch_receipt.as_ref(),
                confirmation_fact_id.as_deref(),
                &prepare,
                &request,
                &eligibility_json,
            ),
        )
        .await?
        {
            return Err(PgError::SourceDivergence);
        }
        let scope_paths: Vec<String> = match eligibility_json.get("scope_paths") {
            Some(val) if !val.is_null() => {
                serde_json::from_value(val.clone()).map_err(|_| PgError::SourceDivergence)?
            }
            _ => tx
                .query_opt(
                    "SELECT contract_json::text FROM awr_team.work_contracts
                     WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
                       AND scope_id='main' AND work_id=$4 AND contract_hash=$5",
                    &[
                        &tenant,
                        &project,
                        &prepare.read_set.source_snapshot_id,
                        &work,
                        &prepare.read_set.contract_hash,
                    ],
                )
                .await?
                .map(|r| {
                    let text: String = r.get(0);
                    serde_json::from_str::<awr_team::WorkContract>(&text)
                        .map(|c| c.scope_paths)
                        .map_err(|_| PgError::SourceDivergence)
                })
                .transpose()?
                .unwrap_or_default(),
        };
        let candidate_row = tx
            .query_opt(
                "SELECT work_id,candidate_id,candidate_version,body_json::text FROM awr_team.delivery_candidates
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND binding_digest=$4",
                &[&tenant, &project, &work, &prepare.candidate_digest],
            )
            .await?
            .ok_or(PgError::SourceDivergence)?;
        let cand_work: String = candidate_row.get(0);
        let cand_id: String = candidate_row.get(1);
        let cand_ver: String = candidate_row.get(2);
        let candidate_text: String = candidate_row.get(3);
        let candidate_typed = inbox::validate_candidate_row(
            &cand_work,
            &cand_id,
            &cand_ver,
            &prepare.candidate_digest,
            &candidate_text,
        )?;
        if candidate_typed.binding != request.binding {
            return Err(PgError::SourceDivergence);
        }
        let candidate = json!(candidate_typed);
        let confirmation = if let Some(fact) = row.get::<_, Option<String>>(7) {
            let proof = tx.query_opt("SELECT f.envelope_json::text,i.receipt_json::text,x.connector_version,
                x.binding_digest,x.id,i.id FROM awr_team.delivery_facts f
                JOIN awr_team.delivery_inbox i ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
                JOIN awr_team.delivery_inspections x ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
                JOIN awr_team.delivery_candidates c ON c.tenant_id=x.tenant_id AND c.project_id=x.project_id AND c.binding_digest=x.binding_digest
                WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.id=$3 AND i.connector_id=$4 AND x.connector_id=i.connector_id AND c.work_id=$5",
                &[&tenant, &project, &fact, &prepare.connector_id, &work]).await?
                .ok_or(PgError::SourceDivergence)?;
            let env_text: String = proof.get(0);
            let envelope: Value =
                serde_json::from_str(&env_text).map_err(|_| PgError::SourceDivergence)?;
            let inbox_receipt_text: String = proof.get(1);
            let inbox_receipt: Value =
                serde_json::from_str(&inbox_receipt_text).map_err(|_| PgError::SourceDivergence)?;
            let reference = envelope["record"]["data"]["external_reference"]
                .as_str()
                .ok_or(PgError::SourceDivergence)?;
            let content_facts =
                content::details(tx, tenant, project, &proof.get::<_, String>(5), reference)
                    .await?;
            json!({"fact_id":fact,"envelope":envelope,
                "receipt":inbox_receipt,"connector_version":proof.get::<_,i64>(2).to_string(),
                "candidate_digest":proof.get::<_,String>(3),"inspection_id":proof.get::<_,String>(4),
                "content_proof_facts":content_facts})
        } else {
            Value::Null
        };
        let current =
            Self::integration_summary_in_tx(tx, tenant, project, auth, work, Some(id)).await?;
        let action = match state.as_str() {
            "prepared" | "leased" => {
                "Await the configured integrator; inspect this original request for its outcome"
            }
            "dispatched" | "unknown" => {
                "Await original-attempt reconciliation; preserve this request and do not redispatch"
            }
            "rejected"
                if current["current_binding"] == true && current["target_changed"] == true =>
            {
                crate::delivery_guidance::TARGET_CHANGED_INSPECT_ACTION
            }
            "rejected" if current["current_binding"] == true => {
                "Inspect the refusal and current neutral facts with the responsible member or supervisor. No changed target was confirmed; do not infer that code revision is required or retry before resolving the refusal."
            }
            "rejected" => {
                "This rejection is historical for the current selection or source. Inspect current neutral facts; do not redo work solely because an older attempt was rejected."
            }
            _ => "Read current neutral facts and source status before any acceptance action",
        };
        let receipt = json!({"integration_id":id,"state":state,"integration_request":stored["request"],
            "eligibility_digest":row.get::<_,String>(2),"lease_id":row.get::<_,Option<String>>(3),"lease_expires_at":row.get::<_,Option<String>>(4),
            "dispatched_at":row.get::<_,Option<String>>(5),"dispatch_receipt":dispatch_receipt,
            "confirmation_fact_id":row.get::<_,Option<String>>(7),"confirmation_current":row.get::<_,Option<bool>>(8),
            "confirmation":confirmation,
            "current_binding":current["current_binding"],
            "target_changed":current["target_changed"],
            "candidate":candidate,"original_read_set":prepare.read_set,
            "scope_paths":scope_paths,
            "connector_id":prepare.connector_id,"connector_version":prepare.connector_version,
            "execution_authorized":false,"acceptance_ready":false,"source_synchronized":false,
            "request_binding":"original_candidate_and_read_set",
            "next_query":if state=="rejected" {
                json!({"protocol_version":1,"op":if current["current_binding"]==true && current["target_changed"]==true {"work.prepare"}else{"delivery.neutral.inspect"},"work_id":work})
            } else { json!({"protocol_version":1,"op":"delivery.integration.inspect","work_id":work,"request_id":id}) },
            "guidance":{"when":"An integration request exists",
                "because":"Intent state describes the original requested version; it does not authorize repository effects or acceptance",
                "action":action,"recheck_on":"Intent, approval, source or permission changes"}});
        if serde_json::to_vec(&receipt).map_err(|_| invalid())?.len() > 262144 {
            return Err(PgError::ResponseTooLarge);
        }
        Ok(receipt)
    }
}

/// Fresh liveness stays outside the immutable original reservation receipt.
/// A superseded batch cannot be published again as current. If the same
/// selection still needs confirmation, the worker must reserve a fresh read.
async fn inspection_lease(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    mut receipt: Value,
) -> PgResult<Value> {
    let id = receipt["data"]["inspection_id"].as_str().ok_or(invalid())?;
    let live: bool = tx
        .query_one(
            "SELECT x.expires_at > clock_timestamp() AND NOT EXISTS (
                SELECT 1 FROM awr_team.delivery_inbox i
                JOIN awr_team.delivery_connectors c
                  ON (c.tenant_id,c.project_id,c.id)=(i.tenant_id,i.project_id,i.connector_id)
                JOIN awr_team.delivery_selections s
                  ON (s.tenant_id,s.project_id,s.scope_id,s.work_id)
                    = (c.tenant_id,c.project_id,c.scope_id,c.work_id)
                WHERE (i.tenant_id,i.project_id,i.inspection_id,i.connector_id)
                    = (x.tenant_id,x.project_id,x.id,x.connector_id)
                  AND i.state='superseded' AND x.generation < c.inspection_generation
                  AND x.connector_version=c.version AND x.coordinator_epoch=c.coordinator_epoch
                  AND (x.binding_digest,x.selection_version,x.source_snapshot_id,x.ownership_version)
                    = (s.binding_digest,s.selection_version,s.source_snapshot_id,s.ownership_version)
             ) FROM awr_team.delivery_inspections x
             WHERE x.tenant_id=$1 AND x.project_id=$2 AND x.id=$3",
            &[&tenant, &project, &id],
        )
        .await?
        .get(0);
    receipt["inspection_lease"] = json!({"state_basis":"at_read","live":live});
    Ok(receipt)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
