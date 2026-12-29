//! Resolve original AWR records and authenticated observations, never caller flags.
use super::*;
use std::collections::BTreeSet;

/// Policies whose approved round can authorize a repository integration. Ordinary human
/// confirmation keeps its own completion workflow and can never be integrated.
pub(crate) fn supports_integration(policy: &str) -> bool {
    policy == crate::review::AGENT_REVIEW_POLICY
        || policy == crate::review::simulated_member::POLICY
        || matches!(
            policy,
            "review"
                | "trusted_execution_and_review"
                | "trusted_execution_and_author_self_review"
                | "independent_review"
        )
}

/// Returns true only when the active contract explicitly opts into
/// operator-recorded integration attestations.
pub(crate) fn contract_allows_operator_recorded_integration(
    contract: &awr_team::WorkContract,
) -> bool {
    contract
        .manual_attestation_policy
        .as_ref()
        .is_some_and(|policy| policy.allow_operator_recorded_integration)
}

impl DeliverySyncStore {
    pub(crate) fn repository_integration_policy(policy: &str) -> bool {
        supports_integration(policy)
    }
}

/// Only an authenticated, explicitly failed check yields `Ok(None)`. That
/// invalidates approval for new effects but can settle a historical result.
pub(super) async fn resolve(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request: &PrepareDeliveryIntegration,
    stage: crate::BindingStage,
) -> PgResult<Option<Eligibility>> {
    if request.operation != IntegrationOperation::FastForward {
        return Err(PgError::Unsupported(
            "only fast-forward integration is supported".into(),
        ));
    }
    let set = &request.read_set;
    crate::source::writeback::admission::require_effect_clear(tx, tenant, project, &set.work_id)
        .await?;
    crate::workstream_command::task_intake::require_admissible(
        tx,
        tenant,
        project,
        auth,
        &command(auth, set, &request.request_id),
    )
    .await?;
    let (candidate, selected, snapshot, ownership, fence_current, selection) =
        snapshots::selection(tx, tenant, project, &set.work_id)
            .await?
            .ok_or(PgError::InactiveCandidate)?;
    auth::bind_candidate(tenant, project, set, &candidate.binding)?;
    if selected != request.candidate_digest
        || candidate.binding.digest().map_err(|_| invalid())? != selected
        || snapshot != auth.snapshot
        || ownership != version(&set.ownership_version)?
        || !fence_current
        || selection != version(&request.selection_version)?
    {
        return Err(PgError::PreconditionsChanged);
    }
    DeliveryRecord::Candidate(candidate.clone())
        .validate()
        .map_err(|_| PgError::BindingInvalid)?;
    let connector = tx.query_opt(
        "SELECT c.version,c.inspection_generation,c.resource,c.fact_source,c.enabled,c.coordinator_epoch,
                c.principal_actor_id,c.principal_client_id,a.kind,c.work_id,c.workstream_id
         FROM awr_team.delivery_connectors c JOIN awr_team.actors a ON a.tenant_id=c.tenant_id AND a.id=c.principal_actor_id
         WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.id=$3 FOR SHARE OF c,a",
        &[&tenant,&project,&request.connector_id],
    ).await?.ok_or(PgError::Forbidden)?;
    let contract_text: String = tx.query_one(
        "SELECT contract_json::text FROM awr_team.work_contracts WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
        &[&tenant,&project,&auth.snapshot,&set.work_id],
    ).await?.get(0);
    let contract: awr_team::WorkContract =
        serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
    let connector_fact_source: String = connector.get(3);
    let operator_recorded_integration = connector_fact_source == "operator_recorded";
    let allowed_fact_source = connector_fact_source == "adapter_observation"
        || (operator_recorded_integration
            && contract_allows_operator_recorded_integration(&contract));
    if connector.get::<_, i64>(0) != version(&request.connector_version)?
        || connector.get::<_, String>(2) != candidate.binding.target.resource
        || candidate
            .binding
            .source_revision
            .as_ref()
            .is_none_or(|r| r.resource != candidate.binding.target.resource)
        || !allowed_fact_source
        || !connector.get::<_, bool>(4)
        || connector.get::<_, String>(5) != auth.epoch
        || connector.get::<_, String>(8) != "system"
        || connector.get::<_, String>(9) != set.work_id
        || connector.get::<_, String>(10) != set.workstream_id.to_string()
    {
        return Err(PgError::PreconditionsChanged);
    }
    if contract.hash().map_err(|_| PgError::SourceDivergence)? != set.contract_hash
        || contract
            .verification_requirements
            .iter()
            .collect::<BTreeSet<_>>()
            != candidate.binding.required_checks.iter().collect()
    {
        return Err(PgError::BindingInvalid);
    }
    let ev = tx.query_opt(
        "SELECT work_id,contract_hash,digest,trust_basis,payload_json,artifact_id,output_digest,
                execution_result_digest,input_digest,execution_id,created_by,status,
                revoked_at IS NOT NULL AS is_revoked
         FROM awr_team.evidence WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&tenant,&project,&request.evidence_id],
    ).await?.ok_or(PgError::EvidenceInvalid)?;
    let ev_status: String = ev.get("status");
    let ev_revoked: bool = ev.get("is_revoked");
    if ev_status != "active" || ev_revoked {
        return Err(PgError::EvidenceInvalid);
    }
    let payload: Value = ev.get("payload_json");
    let input: Option<String> = ev.get("input_digest");
    let output: Option<String> = ev.get("output_digest");
    let result: Option<String> = ev.get("execution_result_digest");
    let execution_id: Option<String> = ev.get("execution_id");
    let evidence_digest: String = ev.get("digest");
    let artifact_id: String = ev
        .get::<_, Option<String>>("artifact_id")
        .ok_or(PgError::EvidenceInvalid)?;
    if ev.get::<_, String>("work_id") != set.work_id
        || ev.get::<_, String>("contract_hash") != set.contract_hash
        || !crate::delivery_releases::evidence_payload_matches_candidate(
            &payload, &candidate, &selected,
        )
        || crate::delivery_releases::evidence_payload_declares_failure(&payload)
        || crate::review::evidence_digest(
            &set.work_id,
            &set.contract_hash,
            input.as_deref(),
            output.as_deref(),
            result.as_deref(),
            &payload,
        )? != evidence_digest
    {
        return Err(PgError::EvidenceInvalid);
    }
    // Review, completion and integration validate the same exact report and
    // candidate-bound manifest bytes. Only manifest files belong in Git effects.
    let references = completion::artifact_refs(
        tx,
        tenant,
        project,
        &candidate,
        &selected,
        completion::AcceptedEvidence {
            payload: &payload,
            artifact_id: Some(&artifact_id),
            output_digest: output.as_deref(),
        },
        Some(auth.epoch.as_str()),
    )
    .await?;
    let artifacts: Vec<Value> = references
        .into_iter()
        .filter(|reference| reference["manifest_artifact_id"].is_string())
        .map(|reference| {
            json!({
                "manifest_artifact_id":reference["manifest_artifact_id"],
                "stored_artifact_id":reference["query"]["artifact_id"],
                "sha256":reference["query"]["expected_sha256"],
                "byte_length":reference["byte_length"]
            })
        })
        .collect();
    let policy = contract.completion_policy.as_str();
    let simulated_policy = policy == crate::review::simulated_member::POLICY;
    let agent_policy = policy == crate::review::AGENT_REVIEW_POLICY || simulated_policy;
    // Integration always requires an explicit approved round. Ordinary human
    // confirmation remains available through its existing completion workflow.
    if !supports_integration(policy) {
        return Err(PgError::ReviewRequired);
    }
    if ev.get::<_, String>("trust_basis")
        != if agent_policy {
            "caller_asserted"
        } else {
            "trusted_executor"
        }
    {
        return Err(PgError::EvidenceInvalid);
    }
    let execution_id = execution_id.ok_or(PgError::EvidenceInvalid)?;
    let exec = tx.query_opt(
        "SELECT state,contract_hash,input_digest,executor_actor_id,scope_id,result_digest,
                id,work_id,executor_client_id,session_id,workstream_id,ownership_version,environment_digest,
                observed_paths_json,coordinator_epoch,execution_version,claim_id,fence,declared_scope_json,
                settlement_policy_json,admission_mode,admission_lease_version,terminal_reported,workspace_effects_settled
         FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&tenant,&project,&execution_id],
    ).await?.ok_or(PgError::EvidenceInvalid)?;
    // The digest relations the review rule checks, with their reasons, before the generic refusal below.
    let submitter: String = ev.get("created_by");
    crate::workstream_command::reviews::require_result_binding_for_prepare(
        tx,
        tenant,
        project,
        &crate::workstream_command::reviews::ResultBindingSubject {
            policy,
            execution_id: Some(execution_id.as_str()),
            submitter: submitter.as_str(),
            input: input.as_deref(),
            declared: result.as_deref(),
            artifact: output.as_deref(),
        },
        stage,
    )
    .await?;
    if exec.get::<_, String>("state") != "succeeded"
        || exec.get::<_, String>("contract_hash") != set.contract_hash
        || exec.get::<_, String>("scope_id") != "main"
        || exec.get::<_, String>("work_id") != set.work_id
        || (!simulated_policy
            && exec.get::<_, String>("executor_actor_id") != ev.get::<_, String>("created_by"))
        || input.is_none()
        || exec.get::<_, Option<String>>("input_digest") != input
        || result.is_none()
        || exec.get::<_, Option<String>>("result_digest") != result
    {
        return Err(PgError::EvidenceInvalid);
    }
    let settlement = if agent_policy {
        crate::workstream_command::reviews::verify_integration_execution(
            tx,
            tenant,
            project,
            auth,
            &command(auth, set, &request.request_id),
            &exec,
            output.as_deref(),
        )
        .await?
    } else {
        let exec_epoch: Option<String> = exec.get("coordinator_epoch");
        crate::delivery_releases::DeliveryReleaseStore::validate_evidence_against_active_selection_in_tx(
            tx,
            tenant,
            project,
            &set.work_id,
            &set.contract_hash,
            &request.evidence_id,
            &payload,
            exec_epoch.as_deref(),
        )
        .await?;
        Value::Null
    };
    let round = tx.query_opt(
        "SELECT id,work_id,contract_hash,state,bundle_hash,evidence_id,execution_id,artifact_digest,
                execution_result_digest,author_actor_id,author_client_id,author_person_id,governance_binding
         FROM awr_team.review_rounds WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND bundle_hash=$4 ORDER BY round_index DESC LIMIT 1",
        &[&tenant,&project,&set.work_id,&evidence_digest],
    ).await?.ok_or(PgError::ReviewRequired)?;
    if round.get::<_, String>("id") != request.review_round_id
        || round.get::<_, String>("state") != "approved"
        || round.get::<_, String>("contract_hash") != set.contract_hash
        || round.get::<_, Option<String>>("evidence_id").as_deref()
            != Some(request.evidence_id.as_str())
        || round.get::<_, Option<String>>("execution_id").as_deref() != Some(execution_id.as_str())
        || round.get::<_, Option<String>>("artifact_digest") != output
        || round.get::<_, Option<String>>("execution_result_digest") != result
    {
        return Err(PgError::ReviewRequired);
    }
    crate::workstream_command::require_after_reopen(
        tx,
        tenant,
        project,
        &set.work_id,
        Some(execution_id.as_str()),
        &request.evidence_id,
        Some(request.review_round_id.as_str()),
    )
    .await?;
    let current =
        crate::governance::current_binding(tx, tenant, project, &auth.snapshot, &set.work_id)
            .await?;
    if current != round.get::<_, Option<String>>("governance_binding") {
        return Err(PgError::ReviewRequired);
    }
    crate::review_findings::require_none_open(tx, tenant, project, &auth.snapshot, &set.work_id)
        .await?;
    let decision = tx.query_opt(
        "SELECT id,work_id,bundle_hash,decision,reviewer_actor_id,reviewer_person_id,independence_kind,reviewer_client_id,approval_basis
         FROM awr_team.review_decisions WHERE tenant_id=$1 AND project_id=$2 AND review_round_id=$3 ORDER BY created_at DESC,id DESC LIMIT 1",
        &[&tenant,&project,&request.review_round_id],
    ).await?.ok_or(PgError::ReviewRequired)?;
    let reviewer: String = decision.get("reviewer_actor_id");
    let reviewer_client: Option<String> = decision.get("reviewer_client_id");
    let independence: String = decision.get("independence_kind");
    let basis: String = decision.get("approval_basis");
    let round_author: String = round.get("author_actor_id");
    let round_author_person: Option<String> = round.get("author_person_id");
    let reviewer_person: Option<String> = decision.get("reviewer_person_id");
    let author_conflict_or_match = crate::review::author_matches_or_ambiguous_readonly(
        tx,
        tenant,
        project,
        &round_author,
        round_author_person.as_deref(),
        &reviewer,
        reviewer_person.as_deref(),
    )
    .await?;
    if decision.get::<_, String>("id") != request.review_decision_id
        || decision.get::<_, String>("decision") != "approve"
        || decision.get::<_, String>("work_id") != set.work_id
        || decision.get::<_, String>("bundle_hash") != evidence_digest
        || if simulated_policy {
            independence != crate::review::simulated_member::INDEPENDENCE
                || basis != crate::review::simulated_member::APPROVAL_BASIS
        } else if agent_policy {
            independence != "agent_review"
                || basis != "agent_review"
                || reviewer == ev.get::<_, String>("created_by")
                || reviewer == round_author
                || reviewer_client.as_deref().is_none_or(|c| {
                    Some(c)
                        == round
                            .get::<_, Option<String>>("author_client_id")
                            .as_deref()
                        || Some(c) == settlement["executor_client_id"].as_str()
                })
                || round.get::<_, Option<String>>("author_client_id").is_none()
        } else {
            !matches!(
                independence.as_str(),
                "team_independent" | "personal_self_review"
            ) || basis != crate::review::approval_basis(&independence)
                || independence == "personal_self_review"
                    && !crate::review::self_review_permitted(policy)
                || independence == "team_independent"
                    && (reviewer_person.is_none() || author_conflict_or_match)
        }
    {
        return Err(PgError::ReviewRequired);
    }
    let member_review_basis = if simulated_policy {
        Some(
            crate::review::simulated_member::verify_completion(
                tx,
                tenant,
                project,
                crate::review::simulated_member::CompletionBind {
                    work: &set.work_id,
                    contract_hash: &set.contract_hash,
                    evidence: &request.evidence_id,
                    round: &request.review_round_id,
                    decision: &request.review_decision_id,
                    snapshot: &auth.snapshot,
                },
            )
            .await?,
        )
    } else {
        None
    };
    let mut checks = Vec::new();
    let mut facts = Vec::new();
    let mut failed_check = false;
    for check in &candidate.binding.required_checks {
        let row = tx.query_opt(
            "SELECT f.id,f.envelope_json::text,h.generation,x.binding_digest,x.source_snapshot_id,x.ownership_version,x.coordinator_epoch,x.connector_version,x.selection_version,
                    i.id,i.connector_id,i.state,i.receipt_json::text,x.id,x.connector_id,f.slot,h.slot,h.connector_id,i.event_id,i.input_digest
             FROM awr_team.delivery_fact_heads h JOIN awr_team.delivery_facts f ON f.tenant_id=h.tenant_id AND f.project_id=h.project_id AND f.id=h.fact_id
             JOIN awr_team.delivery_inbox i ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
             JOIN awr_team.delivery_inspections x ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
             WHERE h.tenant_id=$1 AND h.project_id=$2 AND h.connector_id=$3 AND h.work_id=$4 AND h.slot=$5 AND f.slot=h.slot AND h.generation=x.generation AND i.connector_id=h.connector_id AND x.connector_id=i.connector_id AND i.state='applied'
               AND x.created_at<=clock_timestamp() AND i.recorded_at<=clock_timestamp()",
            &[&tenant,&project,&request.connector_id,&set.work_id,&hash(&json!(["verification",check]))?],
        ).await?.ok_or(PgError::EvidenceInvalid)?;
        let fact_id: String = row.get(0);
        let envelope_text: String = row.get(1);
        let generation: i64 = row.get(2);
        let insp_digest: String = row.get(3);
        let insp_snapshot: String = row.get(4);
        let insp_ownership: i64 = row.get(5);
        let insp_epoch: String = row.get(6);
        let insp_conn_ver: i64 = row.get(7);
        let insp_sel_ver: i64 = row.get(8);
        let inbox_id: String = row.get(9);
        let inbox_conn: String = row.get(10);
        let inbox_state: String = row.get(11);
        let receipt_text: String = row.get(12);
        let insp_id: String = row.get(13);
        let insp_conn: String = row.get(14);
        let fact_slot: String = row.get(15);
        let head_slot: String = row.get(16);
        let head_conn: String = row.get(17);
        let inbox_event_id: String = row.get(18);
        let inbox_input_digest: String = row.get(19);
        let envelope: DeliveryEnvelope =
            serde_json::from_str(&envelope_text).map_err(|_| PgError::SourceDivergence)?;
        envelope.validate().map_err(|_| PgError::EvidenceInvalid)?;
        envelope
            .record
            .validate_against(&candidate.binding)
            .map_err(|_| PgError::BindingInvalid)?;
        if !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
            inbox_id: &inbox_id,
            inbox_connector_id: &inbox_conn,
            inbox_event_id: &inbox_event_id,
            inbox_input_digest: &inbox_input_digest,
            inbox_state: &inbox_state,
            inspection_id: &insp_id,
            inspection_connector_id: &insp_conn,
            inspection_generation: generation,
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
            head_generation: Some(generation),
            require_applied: true,
            allow_string_recorded_at: false,
        }) || !inbox::validate_inbox_receipt_batch_in_tx(
            tx,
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
        let DeliveryRecord::Verification(verification) = &envelope.record else {
            return Err(PgError::EvidenceInvalid);
        };
        let check_source_allowed = verification.provenance.source == FactSource::AdapterObservation
            || (operator_recorded_integration
                && verification.provenance.source == FactSource::OperatorRecorded);
        if verification.check != *check
            || !check_source_allowed
            || insp_digest != selected
            || insp_snapshot != auth.snapshot
            || insp_ownership != ownership
            || insp_epoch != auth.epoch
            || insp_conn_ver != connector.get::<_, i64>(0)
            || insp_sel_ver != selection
        {
            return Err(PgError::EvidenceInvalid);
        }
        // Check every required head, including those after a failure. Missing
        // or corrupt evidence must never release an unresolved target guard.
        match verification.outcome {
            VerificationOutcome::Passed => {}
            VerificationOutcome::Failed => failed_check = true,
            VerificationOutcome::Running | VerificationOutcome::Unknown => {
                return Err(PgError::EvidenceInvalid);
            }
        }
        checks.push(VerificationRef {
            check: check.clone(),
            run_id: verification.run_id.clone(),
        });
        facts.push(json!({"fact_id":fact_id,"generation":generation.to_string(),"envelope_digest":hash(&json!(envelope))?}));
    }
    let inputs_current = if contract.required_dependencies.is_empty() {
        true
    } else {
        let (covered, inputs) = crate::review::required_dependencies_covered(
            tx,
            tenant,
            project,
            &set.work_id,
            "main",
            &serde_json::to_value(&contract).map_err(|_| PgError::SourceDivergence)?,
        )
        .await?;
        if !covered {
            return Err(PgError::MissingDependency);
        }
        crate::cross_workstream_adoption::execution_inputs_current(
            tx,
            tenant,
            project,
            &set.work_id,
            &contract,
            &execution_id,
            &inputs,
        )
        .await?
    };
    if failed_check {
        return Ok(None);
    }
    if Box::pin(
        crate::delivery_releases::DeliveryReleaseStore::has_unrecovered_verification_failure_with_contract_in_tx(
            tx,
            tenant,
            project,
            &set.work_id,
            &contract,
            &set.contract_hash,
            result.as_deref().or(output.as_deref()),
            Some(execution_id.as_str()),
        ),
    )
    .await?
    {
        return Err(PgError::EvidenceInvalid);
    }
    let exec_claim_id: Option<String> = exec.get("claim_id");
    let selection_claim_id: Option<String> = tx
        .query_opt(
            "SELECT claim_id FROM awr_team.delivery_selections
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &set.work_id],
        )
        .await?
        .and_then(|r| r.get(0));
    let effective_scope_paths = effective_integration_scope_paths(
        tx,
        tenant,
        project,
        &set.work_id,
        &contract.scope_paths,
        exec_claim_id.as_deref(),
        selection_claim_id.as_deref(),
    )
    .await?;

    let mut binding = json!({"read_set":set,"candidate_digest":selected,"selection_version":selection.to_string(),
            "connector_id":request.connector_id,"connector_version":request.connector_version,
            "worker_actor_id":connector.get::<_,String>(6),"worker_client_id":connector.get::<_,String>(7),
            "policy":policy,"evidence_id":request.evidence_id,"evidence_digest":evidence_digest,"artifact_id":artifact_id,"artifacts":artifacts,
            "review_round_id":request.review_round_id,"review_decision_id":request.review_decision_id,
            "reviewer_actor_id":reviewer,"reviewer_client_id":reviewer_client,"approval_basis":basis,"settlement":settlement,"verification_facts":facts,
            "scope_paths":effective_scope_paths});
    if let Some(basis) = member_review_basis {
        binding["member_review_basis"] = basis;
    }
    if operator_recorded_integration {
        binding["trust_level"] = json!("operator_recorded");
        binding["automatically_verified"] = json!(false);
    }
    if !inputs_current {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(Some(Eligibility {
        candidate,
        checks,
        binding,
        scope_paths: effective_scope_paths,
    }))
}

fn intersect_scope_lists(base: &[String], narrowing: &[String]) -> PgResult<Vec<String>> {
    if narrowing.is_empty() {
        return Ok(base.to_vec());
    }
    if base.is_empty() {
        return Ok(narrowing.to_vec());
    }
    let mut result = Vec::new();
    for a in base {
        for b in narrowing {
            let candidate = if crate::graph::path_within_scope(a, b) {
                Some(b)
            } else if crate::graph::path_within_scope(b, a) {
                Some(a)
            } else {
                None
            };
            if let Some(path) = candidate
                && !result.iter().any(|existing: &String| existing == path)
            {
                result.push(path.clone());
            }
        }
    }
    if result.is_empty() {
        return Err(PgError::ScopeExceeded);
    }
    Ok(result)
}

async fn effective_integration_scope_paths(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    contract_scope_paths: &[String],
    exec_claim_id: Option<&str>,
    selection_claim_id: Option<&str>,
) -> PgResult<Vec<String>> {
    let mut effective = contract_scope_paths.to_vec();
    let mut seen_claims = Vec::new();
    for claim_id in [exec_claim_id, selection_claim_id].into_iter().flatten() {
        if !claim_id.is_empty() && !seen_claims.contains(&claim_id) {
            seen_claims.push(claim_id);
        }
    }
    for claim_id in seen_claims {
        if let Some(pi) = crate::workstream_command::claims::load_claim_parallel_intent(
            tx, tenant, project, work_id, claim_id,
        )
        .await?
            && !pi.declared_scope.is_empty()
        {
            effective = intersect_scope_lists(&effective, &pi.declared_scope)?;
        }
    }
    Ok(effective)
}
