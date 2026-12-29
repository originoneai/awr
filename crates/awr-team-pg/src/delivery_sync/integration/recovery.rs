//! Bind terminal advice to the selected version; unsettled effects retain priority.
use super::*;

pub(crate) struct ConfirmedIntentRecords<'a> {
    pub work_id: &'a str,
    pub intent_id: &'a str,
    pub intent_connector_id: &'a str,
    pub lease_id: Option<&'a str>,
    pub request_text: &'a str,
    pub eligibility_text: &'a str,
    pub eligibility_digest: &'a str,
    pub dispatch_receipt_text: Option<&'a str>,
    pub candidate_work_id: &'a str,
    pub candidate_id: &'a str,
    pub candidate_version: &'a str,
    pub candidate_text: &'a str,
    pub fact_id: &'a str,
    pub fact_slot: &'a str,
    pub fact_envelope_text: &'a str,
    pub inbox_id: Option<&'a str>,
    pub inbox_event_id: Option<&'a str>,
    pub inbox_input_digest: Option<&'a str>,
    pub inbox_state: Option<&'a str>,
    pub inbox_connector_id: Option<&'a str>,
    pub inbox_receipt_text: Option<&'a str>,
    pub insp_id: Option<&'a str>,
    pub insp_connector_id: Option<&'a str>,
    pub insp_generation: Option<i64>,
    pub insp_binding_digest: Option<&'a str>,
    pub insp_selection_version: Option<i64>,
    pub insp_source_snapshot_id: Option<&'a str>,
    pub insp_ownership_version: Option<i64>,
    pub insp_coordinator_epoch: Option<&'a str>,
    pub insp_connector_version: Option<i64>,
    pub conn_fact_source: Option<&'a str>,
    pub conn_work_id: Option<&'a str>,
    pub conn_workstream_id: Option<&'a str>,
    pub current_epoch: &'a str,
    pub selected: Option<(&'a str, i64, &'a str, i64, &'a str, &'a str)>,
}

fn canonical_positive_i64(s: &str) -> Option<i64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok().filter(|&v| v > 0)
}

/// Shared structural and cryptographic consistency check for one integration
/// intent's persisted `state`, `lease_id`, `dispatched_at`, `confirmation_fact_id`,
/// `confirmation_current`, `prepare`, `request`, `eligibility_json`,
/// `eligibility_digest`, and `dispatch_receipt_json`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_intent_records(
    id: &str,
    work_id: &str,
    connector_id: &str,
    state: &str,
    dispatched: bool,
    lease_id: Option<&str>,
    confirmation_fact_id: Option<&str>,
    confirmation_current: Option<bool>,
    prepare: &PrepareDeliveryIntegration,
    request: &awr_team::delivery::IntegrationRequest,
    eligibility_json: &Value,
    eligibility_digest: &str,
    dispatch_receipt: Option<&Value>,
) -> bool {
    if DeliveryRecord::IntegrationRequest(request.clone())
        .validate()
        .is_err()
    {
        return false;
    }
    if awr_team::request_hash(eligibility_json).ok().as_deref() != Some(eligibility_digest) {
        return false;
    }
    if prepare.operation != IntegrationOperation::FastForward
        || request.operation != prepare.operation
        || request.request_id.as_str() != id
        || prepare.connector_id != connector_id
        || prepare.read_set.work_id != work_id
        || prepare.read_set.authority_version.trim().is_empty()
        || prepare.evidence_id.trim().is_empty()
        || request.review_round_id != prepare.review_round_id
        || request.review_decision_id != prepare.review_decision_id
        || request.binding.digest().ok().as_deref() != Some(prepare.candidate_digest.as_str())
    {
        return false;
    }
    if eligibility_json.get("connector_id").and_then(Value::as_str)
        != Some(prepare.connector_id.as_str())
        || eligibility_json
            .get("connector_version")
            .and_then(Value::as_str)
            != Some(prepare.connector_version.as_str())
        || eligibility_json
            .get("candidate_digest")
            .and_then(Value::as_str)
            != Some(prepare.candidate_digest.as_str())
        || eligibility_json
            .get("selection_version")
            .and_then(Value::as_str)
            != Some(prepare.selection_version.as_str())
        || eligibility_json.get("read_set") != Some(&json!(&prepare.read_set))
        || eligibility_json.get("evidence_id").and_then(Value::as_str)
            != Some(prepare.evidence_id.as_str())
        || eligibility_json
            .get("review_round_id")
            .and_then(Value::as_str)
            != Some(prepare.review_round_id.as_str())
        || eligibility_json
            .get("review_decision_id")
            .and_then(Value::as_str)
            != Some(prepare.review_decision_id.as_str())
    {
        return false;
    }
    let Some(vfacts) = eligibility_json
        .get("verification_facts")
        .and_then(Value::as_array)
    else {
        return false;
    };
    if request.verified_checks.len() != request.binding.required_checks.len()
        || vfacts.len() != request.verified_checks.len()
        || request
            .binding
            .required_checks
            .iter()
            .zip(&request.verified_checks)
            .any(|(expected, recorded)| recorded.check != *expected)
    {
        return false;
    }
    let has_lease = lease_id.is_some_and(|l| !l.trim().is_empty());
    let has_confirmation_metadata =
        confirmation_fact_id.is_some() || confirmation_current.is_some();
    match state {
        "prepared" => {
            if dispatched
                || dispatch_receipt.is_some()
                || lease_id.is_some()
                || has_confirmation_metadata
            {
                return false;
            }
        }
        "leased" => {
            if dispatched || dispatch_receipt.is_some() || !has_lease || has_confirmation_metadata {
                return false;
            }
        }
        "dispatched" | "unknown" => {
            if !dispatched
                || dispatch_receipt.is_none()
                || !has_lease
                || (confirmation_fact_id.is_none() && confirmation_current == Some(true))
            {
                return false;
            }
        }
        "confirmed" => {
            if !dispatched
                || dispatch_receipt.is_none()
                || !has_lease
                || confirmation_fact_id.is_none()
            {
                return false;
            }
        }
        "rejected" => {
            // Either a genuine pre-dispatch withdrawal (no dispatch or confirmation markers)
            // or a post-dispatch adapter rejection (both dispatch markers + lease + confirmation).
            if dispatched != dispatch_receipt.is_some()
                || (dispatched && (!has_lease || confirmation_fact_id.is_none()))
                || (!dispatched && has_confirmation_metadata)
            {
                return false;
            }
        }
        _ => return false,
    }
    if let Some(rcpt) = dispatch_receipt
        && !validate_dispatch_receipt_fields(
            rcpt,
            id,
            work_id,
            lease_id,
            prepare,
            request,
            eligibility_digest,
        )
    {
        return false;
    }
    true
}

pub(crate) fn validate_dispatch_journal_receipt_self(
    rcpt: &Value,
    request: &DispatchDeliveryIntegration,
) -> bool {
    let Some(data) = rcpt.get("data") else {
        return false;
    };
    let Some(cand_digest) = data.get("candidate_digest").and_then(Value::as_str) else {
        return false;
    };
    let Some(elig_digest) = data.get("eligibility_digest").and_then(Value::as_str) else {
        return false;
    };
    let Some(ir_val) = data.get("integration_request") else {
        return false;
    };
    let Ok(ir) = serde_json::from_value::<awr_team::delivery::IntegrationRequest>(ir_val.clone())
    else {
        return false;
    };
    rcpt.get("protocol").and_then(Value::as_str) == Some("awr-delivery-sync-v1")
        && rcpt.get("op").and_then(Value::as_str) == Some("delivery.integration.dispatch")
        && rcpt.get("request_id").and_then(Value::as_str) == Some(request.request_id.as_str())
        && rcpt.get("work_id").and_then(Value::as_str) == Some(request.read_set.work_id.as_str())
        && rcpt.get("workstream_id").and_then(Value::as_str)
            == Some(request.read_set.workstream_id.to_string().as_str())
        && rcpt.get("source_snapshot_id").and_then(Value::as_str)
            == Some(request.read_set.source_snapshot_id.as_str())
        && rcpt
            .get("committed_project_revision")
            .and_then(Value::as_str)
            .and_then(canonical_positive_i64)
            .is_some()
        && rcpt.get("state_basis").and_then(Value::as_str) == Some("at_commit")
        && rcpt.get("acceptance_ready") == Some(&Value::Bool(false))
        && rcpt.get("execution_authorized") == Some(&Value::Bool(false))
        && rcpt.get("source_synchronized") == Some(&Value::Bool(false))
        && data.get("state").and_then(Value::as_str) == Some("dispatched")
        && data.get("integration_id").and_then(Value::as_str)
            == Some(request.integration_id.as_str())
        && data.get("lease_id").and_then(Value::as_str) == Some(request.lease_id.as_str())
        && inbox::is_hex_sha256(cand_digest)
        && inbox::is_hex_sha256(elig_digest)
        && DeliveryRecord::IntegrationRequest(ir.clone())
            .validate()
            .is_ok()
        && ir.request_id.as_str() == request.integration_id
        && ir.binding.digest().ok().as_deref() == Some(cand_digest)
}

pub(crate) fn validate_dispatch_receipt_fields(
    rcpt: &Value,
    id: &str,
    work_id: &str,
    lease_id: Option<&str>,
    prepare: &PrepareDeliveryIntegration,
    request: &awr_team::delivery::IntegrationRequest,
    eligibility_digest: &str,
) -> bool {
    let Some(data) = rcpt.get("data") else {
        return false;
    };
    let Some(rcpt_lease) = data.get("lease_id").and_then(Value::as_str) else {
        return false;
    };
    rcpt.get("protocol").and_then(Value::as_str) == Some("awr-delivery-sync-v1")
        && rcpt.get("op").and_then(Value::as_str) == Some("delivery.integration.dispatch")
        && rcpt
            .get("request_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        && rcpt.get("work_id").and_then(Value::as_str) == Some(work_id)
        && rcpt.get("workstream_id").and_then(Value::as_str)
            == Some(prepare.read_set.workstream_id.to_string().as_str())
        && rcpt.get("source_snapshot_id").and_then(Value::as_str)
            == Some(prepare.read_set.source_snapshot_id.as_str())
        && rcpt
            .get("committed_project_revision")
            .and_then(Value::as_str)
            .and_then(canonical_positive_i64)
            .is_some()
        && rcpt.get("state_basis").and_then(Value::as_str) == Some("at_commit")
        && rcpt.get("acceptance_ready") == Some(&Value::Bool(false))
        && rcpt.get("execution_authorized") == Some(&Value::Bool(false))
        && rcpt.get("source_synchronized") == Some(&Value::Bool(false))
        && !rcpt_lease.trim().is_empty()
        && lease_id == Some(rcpt_lease)
        && data.get("state").and_then(Value::as_str) == Some("dispatched")
        && data.get("integration_id").and_then(Value::as_str) == Some(id)
        && data.get("candidate_digest").and_then(Value::as_str)
            == Some(prepare.candidate_digest.as_str())
        && data.get("eligibility_digest").and_then(Value::as_str) == Some(eligibility_digest)
        && data.get("integration_request") == Some(&json!(request))
}

pub(crate) async fn validate_dispatch_event_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    workstream_id: &str,
    actor_id: &str,
    receipt: &Value,
) -> PgResult<bool> {
    let Some(committed_rev) = receipt
        .get("committed_project_revision")
        .and_then(Value::as_str)
        .and_then(canonical_positive_i64)
    else {
        return Ok(false);
    };
    let Some(event_row) = tx
        .query_opt(
            "SELECT p.project_revision >= $3,
                    e.work_id,
                    e.workstream_id,
                    e.actor_id,
                    e.payload_json::text
             FROM awr_team.projects p
             JOIN awr_team.events e
               ON e.tenant_id = p.tenant_id
              AND e.project_id = p.id
              AND e.project_revision = $3
              AND e.event_index = 0
              AND e.event_type = 'delivery.integration.dispatch'
             WHERE p.tenant_id = $1 AND p.id = $2",
            &[&tenant, &project, &committed_rev],
        )
        .await?
    else {
        return Ok(false);
    };
    let rev_in_bounds: bool = event_row.get(0);
    let ev_work_id: Option<String> = event_row.get(1);
    let ev_workstream_id: Option<String> = event_row.get(2);
    let ev_actor_id: Option<String> = event_row.get(3);
    let ev_payload_text: String = event_row.get(4);
    let Ok(ev_payload) = serde_json::from_str::<Value>(&ev_payload_text) else {
        return Ok(false);
    };
    Ok(rev_in_bounds
        && ev_work_id.as_deref() == Some(work_id)
        && ev_workstream_id.as_deref() == Some(workstream_id)
        && ev_actor_id.as_deref() == Some(actor_id)
        && receipt.get("data") == Some(&ev_payload))
}

fn dispatch_receipt_matches_journal(receipt: &Value, journal: &Value) -> bool {
    const FIELDS: [&str; 12] = [
        "protocol",
        "request_id",
        "op",
        "committed_project_revision",
        "source_snapshot_id",
        "work_id",
        "workstream_id",
        "data",
        "state_basis",
        "acceptance_ready",
        "execution_authorized",
        "source_synchronized",
    ];
    FIELDS.iter().all(|key| {
        matches!(
            (receipt.get(*key), journal.get(*key)),
            (Some(a), Some(b)) if a == b
        )
    })
}

/// Shared database-backed invariant check for an integration intent:
/// 1. Durable dispatch journal parity in `delivery_sync_requests` (0 entries before
///    dispatch, exact 1 matching entry after dispatch), preventing restored pre-dispatch
///    rows from issuing duplicate permits or altered receipts/digests from drifting.
/// 2. Confirmation observation outcome agreement with intent `state` whenever
///    `confirmation_fact_id` is recorded.
/// 3. Resolution and causal-order validation of every pinned verification fact in
///    `eligibility_json.verification_facts`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn validate_intent_db_invariants_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    intent_id: &str,
    work_id: &str,
    connector_id: &str,
    state: &str,
    dispatched: bool,
    dispatch_receipt: Option<&Value>,
    confirmation_fact_id: Option<&str>,
    prepare: &PrepareDeliveryIntegration,
    request: &awr_team::delivery::IntegrationRequest,
    eligibility_json: &Value,
) -> PgResult<bool> {
    Box::pin(validate_intent_db_invariants_core(
        tx,
        tenant,
        project,
        intent_id,
        work_id,
        connector_id,
        state,
        dispatched,
        dispatch_receipt,
        confirmation_fact_id,
        prepare,
        request,
        eligibility_json,
        true,
    ))
    .await
}

/// Same database-backed invariant check as `validate_intent_db_invariants_in_tx`,
/// except historical inspection skips live rewritten-content proof resolution so
/// callers can still view the stored envelope while `integration_summary_in_tx`
/// reports `current_binding: false`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn validate_intent_db_invariants_for_inspection_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    intent_id: &str,
    work_id: &str,
    connector_id: &str,
    state: &str,
    dispatched: bool,
    dispatch_receipt: Option<&Value>,
    confirmation_fact_id: Option<&str>,
    prepare: &PrepareDeliveryIntegration,
    request: &awr_team::delivery::IntegrationRequest,
    eligibility_json: &Value,
) -> PgResult<bool> {
    Box::pin(validate_intent_db_invariants_core(
        tx,
        tenant,
        project,
        intent_id,
        work_id,
        connector_id,
        state,
        dispatched,
        dispatch_receipt,
        confirmation_fact_id,
        prepare,
        request,
        eligibility_json,
        false,
    ))
    .await
}

#[allow(clippy::too_many_arguments)]
async fn validate_intent_db_invariants_core(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    intent_id: &str,
    work_id: &str,
    connector_id: &str,
    state: &str,
    dispatched: bool,
    dispatch_receipt: Option<&Value>,
    confirmation_fact_id: Option<&str>,
    prepare: &PrepareDeliveryIntegration,
    request: &awr_team::delivery::IntegrationRequest,
    eligibility_json: &Value,
    require_content_proof: bool,
) -> PgResult<bool> {
    // 1. Durable dispatch journal parity.
    let journal_rows = tx
        .query(
            "SELECT r.actor_id,r.client_id,r.request_id,r.request_hash,r.result_json::text,
                    d.lease_actor_id,d.lease_client_id
             FROM awr_team.delivery_sync_requests r
             JOIN awr_team.delivery_integration_intents d
               ON d.tenant_id=r.tenant_id AND d.project_id=r.project_id AND d.id=$3
             WHERE r.tenant_id=$1 AND r.project_id=$2
               AND r.result_json->>'op'='delivery.integration.dispatch'
               AND r.result_json#>>'{data,integration_id}'=$3
             LIMIT 2",
            &[&tenant, &project, &intent_id],
        )
        .await?;
    if !dispatched {
        if !journal_rows.is_empty() {
            return Ok(false);
        }
    } else {
        if journal_rows.len() != 1 {
            return Ok(false);
        }
        let Some(receipt) = dispatch_receipt else {
            return Ok(false);
        };
        let journal_actor_id: String = journal_rows[0].get(0);
        let journal_client_id: String = journal_rows[0].get(1);
        let journal_request_id: String = journal_rows[0].get(2);
        let journal_request_hash: String = journal_rows[0].get(3);
        let journal_text: String = journal_rows[0].get(4);
        let lease_actor_id: Option<String> = journal_rows[0].get(5);
        let lease_client_id: Option<String> = journal_rows[0].get(6);
        let Ok(journal) = serde_json::from_str::<Value>(&journal_text) else {
            return Ok(false);
        };
        if journal_request_id.trim().is_empty()
            || !inbox::is_hex_sha256(&journal_request_hash)
            || lease_actor_id.as_deref() != Some(journal_actor_id.as_str())
            || lease_client_id.as_deref() != Some(journal_client_id.as_str())
            || journal.get("replayed") != Some(&Value::Bool(false))
            || receipt.get("replayed") != Some(&Value::Bool(false))
            || journal.get("request_id").and_then(Value::as_str)
                != Some(journal_request_id.as_str())
            || receipt.get("request_id").and_then(Value::as_str)
                != Some(journal_request_id.as_str())
            || !dispatch_receipt_matches_journal(receipt, &journal)
        {
            return Ok(false);
        }
        let Some(lease_id) = receipt
            .get("data")
            .and_then(|d| d.get("lease_id"))
            .and_then(Value::as_str)
        else {
            return Ok(false);
        };
        let expected_dispatch = DispatchDeliveryIntegration {
            request_id: journal_request_id.clone(),
            read_set: prepare.read_set.clone(),
            integration_id: intent_id.to_owned(),
            lease_id: lease_id.to_owned(),
        };
        let Ok(expected_request_hash) = auth::request_hash(
            tenant,
            project,
            &journal_actor_id,
            &journal_client_id,
            "delivery.integration.dispatch",
            &expected_dispatch,
        ) else {
            return Ok(false);
        };
        if journal_request_hash != expected_request_hash
            || !validate_dispatch_event_in_tx(
                tx,
                tenant,
                project,
                work_id,
                &prepare.read_set.workstream_id.to_string(),
                &journal_actor_id,
                receipt,
            )
            .await?
        {
            return Ok(false);
        }
    }
    // 2. Confirmation fact integrity, binding, causal order, and outcome agreement with intent state.
    if let Some(cfid) = confirmation_fact_id {
        let cf_row = tx
            .query_opt(
                "SELECT f.slot,f.envelope_json::text,
                        i.id,i.connector_id,i.event_id,i.input_digest,i.state,i.receipt_json::text,
                        x.id,x.connector_id,x.generation,x.binding_digest,
                        x.selection_version,x.source_snapshot_id,
                        COALESCE(x.created_at >= d.dispatched_at AND i.recorded_at >= d.dispatched_at, FALSE),
                        c.fact_source,c.work_id,c.workstream_id,x.connector_version
                 FROM awr_team.delivery_facts f
                 JOIN awr_team.delivery_inbox i
                   ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
                 JOIN awr_team.delivery_inspections x
                   ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
                 JOIN awr_team.delivery_connectors c
                   ON c.tenant_id=i.tenant_id AND c.project_id=i.project_id AND c.id=i.connector_id
                 JOIN awr_team.delivery_integration_intents d
                   ON d.tenant_id=f.tenant_id AND d.project_id=f.project_id AND d.id=$4
                 WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.id=$3",
                &[&tenant, &project, &cfid, &intent_id],
            )
            .await?;
        let Some(cf_row) = cf_row else {
            return Ok(false);
        };
        let cf_slot: String = cf_row.get(0);
        let env_text: String = cf_row.get(1);
        let cf_inbox_id: String = cf_row.get(2);
        let cf_inbox_conn: String = cf_row.get(3);
        let cf_event_id: String = cf_row.get(4);
        let cf_input_digest: String = cf_row.get(5);
        let cf_inbox_state: String = cf_row.get(6);
        let cf_receipt_text: String = cf_row.get(7);
        let cf_insp_id: String = cf_row.get(8);
        let cf_insp_conn: String = cf_row.get(9);
        let cf_insp_gen: i64 = cf_row.get(10);
        let cf_insp_digest: String = cf_row.get(11);
        let cf_insp_sel_ver: i64 = cf_row.get(12);
        let cf_insp_snap: String = cf_row.get(13);
        let cf_after_dispatch: bool = cf_row.get(14);
        let cf_conn_source: String = cf_row.get(15);
        let cf_conn_work: String = cf_row.get(16);
        let cf_conn_ws: String = cf_row.get(17);
        let cf_insp_conn_ver: i64 = cf_row.get(18);
        let Ok(env) = serde_json::from_str::<DeliveryEnvelope>(&env_text) else {
            return Ok(false);
        };
        if !cf_after_dispatch
            || cf_conn_work != work_id
            || cf_conn_ws != prepare.read_set.workstream_id.to_string()
            || cf_inbox_conn != connector_id
            || cf_insp_conn != connector_id
            || cf_insp_digest != prepare.candidate_digest
            || env.validate().is_err()
            || env.record.validate_against(&request.binding).is_err()
            || !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
                inbox_id: &cf_inbox_id,
                inbox_connector_id: &cf_inbox_conn,
                inbox_event_id: &cf_event_id,
                inbox_input_digest: &cf_input_digest,
                inbox_state: &cf_inbox_state,
                inspection_id: &cf_insp_id,
                inspection_connector_id: &cf_insp_conn,
                inspection_generation: cf_insp_gen,
                inspection_binding_digest: &cf_insp_digest,
                inspection_selection_version: cf_insp_sel_ver,
                inspection_source_snapshot_id: &cf_insp_snap,
                receipt_text: &cf_receipt_text,
                fact_id: cfid,
                fact_slot: &cf_slot,
                envelope: &env,
                expected_fact_source: Some(&cf_conn_source),
                head_connector_id: None,
                head_slot: None,
                head_generation: None,
                require_applied: false,
                allow_string_recorded_at: false,
            })
            || !inbox::validate_inbox_receipt_batch_in_tx(
                tx,
                tenant,
                project,
                &cf_inbox_id,
                work_id,
                &cf_receipt_text,
            )
            .await?
        {
            return Ok(false);
        }
        let DeliveryRecord::IntegrationObservation(obs) = &env.record else {
            return Ok(false);
        };
        if obs.request_id.as_ref().map(|r| r.as_str()) != Some(intent_id) {
            return Ok(false);
        }
        let expected_state = match obs.outcome {
            IntegrationOutcome::Applied => "confirmed",
            IntegrationOutcome::Rejected => "rejected",
            IntegrationOutcome::Unknown => "unknown",
            IntegrationOutcome::Pending => "dispatched",
        };
        if state != expected_state {
            return Ok(false);
        }
        if require_content_proof && obs.outcome == IntegrationOutcome::Applied {
            let Ok(original_connector_version) = version(&prepare.connector_version) else {
                return Ok(false);
            };
            match Box::pin(content::resolve(
                tx,
                tenant,
                project,
                content::ConfirmationBinding {
                    inbox_id: &cf_inbox_id,
                    original_connector_version,
                    observed_connector_version: cf_insp_conn_ver,
                    observation: obs,
                },
            ))
            .await
            {
                Ok(_) => {}
                Err(PgError::EvidenceInvalid | PgError::Forbidden | PgError::SourceDivergence) => {
                    return Ok(false);
                }
                Err(err) => return Err(err),
            }
        }
    }
    // 3. Pinned verification facts + pre-dispatch causal order.
    Box::pin(validate_pinned_verification_facts_in_tx(
        tx,
        tenant,
        project,
        intent_id,
        work_id,
        connector_id,
        prepare,
        request,
        eligibility_json,
    ))
    .await
}

/// Resolve every original verification fact pinned in `eligibility_json.verification_facts`
/// and verify its persisted envelope, digest, run identity, generation, connector,
/// inspection coordinates, canonical slot, observation receipt, and causal precedence
/// before intent creation/dispatch against `request` and `prepare`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn validate_pinned_verification_facts_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    intent_id: &str,
    work_id: &str,
    connector_id: &str,
    prepare: &PrepareDeliveryIntegration,
    request: &awr_team::delivery::IntegrationRequest,
    eligibility_json: &Value,
) -> PgResult<bool> {
    let Some(vfacts) = eligibility_json
        .get("verification_facts")
        .and_then(Value::as_array)
    else {
        return Ok(false);
    };
    if request.verified_checks.len() != request.binding.required_checks.len()
        || vfacts.len() != request.verified_checks.len()
    {
        return Ok(false);
    }
    let Some(expected_conn_ver) = canonical_positive_i64(&prepare.connector_version) else {
        return Ok(false);
    };
    let Some(expected_sel_ver) = canonical_positive_i64(&prepare.selection_version) else {
        return Ok(false);
    };
    let Some(expected_own_ver) = canonical_positive_i64(&prepare.read_set.ownership_version) else {
        return Ok(false);
    };
    for ((req_check, vcheck), vfact) in request
        .binding
        .required_checks
        .iter()
        .zip(&request.verified_checks)
        .zip(vfacts)
    {
        if vcheck.check != *req_check {
            return Ok(false);
        }
        let Some(fact_id) = vfact.get("fact_id").and_then(Value::as_str) else {
            return Ok(false);
        };
        let Some(gen_str) = vfact.get("generation").and_then(Value::as_str) else {
            return Ok(false);
        };
        let Some(expected_gen) = canonical_positive_i64(gen_str) else {
            return Ok(false);
        };
        let Some(expected_env_digest) = vfact.get("envelope_digest").and_then(Value::as_str) else {
            return Ok(false);
        };
        let row = tx
            .query_opt(
                "SELECT f.slot,f.envelope_json::text,
                        i.id,i.connector_id,i.event_id,i.input_digest,i.state,i.receipt_json::text,
                        x.id,x.connector_id,x.generation,x.binding_digest,
                        x.selection_version,x.source_snapshot_id,x.ownership_version,
                        x.coordinator_epoch,x.connector_version,
                        c.work_id,c.workstream_id,c.fact_source,
                        (x.created_at <= d.created_at AND i.recorded_at <= d.created_at
                          AND (d.dispatched_at IS NULL
                            OR (x.created_at <= d.dispatched_at AND i.recorded_at <= d.dispatched_at)))
                 FROM awr_team.delivery_facts f
                 JOIN awr_team.delivery_inbox i
                   ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
                 JOIN awr_team.delivery_inspections x
                   ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
                 JOIN awr_team.delivery_connectors c
                   ON c.tenant_id=i.tenant_id AND c.project_id=i.project_id AND c.id=i.connector_id
                 JOIN awr_team.delivery_integration_intents d
                   ON d.tenant_id=f.tenant_id AND d.project_id=f.project_id AND d.id=$4
                 WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.id=$3",
                &[&tenant, &project, &fact_id, &intent_id],
            )
            .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let fact_slot: String = row.get(0);
        let env_text: String = row.get(1);
        let inbox_id: String = row.get(2);
        let inbox_conn: String = row.get(3);
        let inbox_event_id: String = row.get(4);
        let inbox_input_digest: String = row.get(5);
        let inbox_state: String = row.get(6);
        let receipt_text: String = row.get(7);
        let insp_id: String = row.get(8);
        let insp_conn: String = row.get(9);
        let insp_gen: i64 = row.get(10);
        let insp_digest: String = row.get(11);
        let insp_sel_ver: i64 = row.get(12);
        let insp_snap: String = row.get(13);
        let insp_own_ver: i64 = row.get(14);
        let insp_epoch: String = row.get(15);
        let insp_conn_ver: i64 = row.get(16);
        let conn_work: String = row.get(17);
        let conn_ws: String = row.get(18);
        let conn_fact_source: String = row.get(19);
        let recorded_before_intent: bool = row.get(20);
        if !recorded_before_intent
            || conn_work != work_id
            || conn_ws != prepare.read_set.workstream_id.to_string()
            || inbox_conn != connector_id
            || insp_conn != connector_id
            || insp_gen != expected_gen
            || insp_digest != prepare.candidate_digest
            || insp_sel_ver != expected_sel_ver
            || insp_snap != prepare.read_set.source_snapshot_id
            || insp_own_ver != expected_own_ver
            || insp_epoch != prepare.read_set.coordinator_epoch
            || insp_conn_ver != expected_conn_ver
        {
            return Ok(false);
        }
        let Ok(envelope) = serde_json::from_str::<DeliveryEnvelope>(&env_text) else {
            return Ok(false);
        };
        if envelope.validate().is_err()
            || envelope.record.validate_against(&request.binding).is_err()
            || awr_team::request_hash(&json!(envelope)).ok().as_deref() != Some(expected_env_digest)
        {
            return Ok(false);
        }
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
            inspection_selection_version: insp_sel_ver,
            inspection_source_snapshot_id: &insp_snap,
            receipt_text: &receipt_text,
            fact_id,
            fact_slot: &fact_slot,
            envelope: &envelope,
            expected_fact_source: Some(&conn_fact_source),
            head_connector_id: None,
            head_slot: None,
            head_generation: None,
            require_applied: true,
            allow_string_recorded_at: false,
        }) || !inbox::validate_inbox_receipt_batch_in_tx(
            tx,
            tenant,
            project,
            &inbox_id,
            work_id,
            &receipt_text,
        )
        .await?
        {
            return Ok(false);
        }
        let DeliveryRecord::Verification(verification) = &envelope.record else {
            return Ok(false);
        };
        if verification.check != *req_check
            || verification.run_id != vcheck.run_id
            || verification.outcome != VerificationOutcome::Passed
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Shared typed validation of a confirmed integration intent's persisted
/// `request_json`, `eligibility_json`, `eligibility_digest`, `dispatch_receipt_json`,
/// candidate record, confirmation observation fact/inbox receipt, and inspection binding
/// across both replay (`require_confirmed_integration_in_tx`) and projection (`project_merged`).
pub(crate) fn validate_confirmed_intent_records(r: &ConfirmedIntentRecords<'_>) -> bool {
    if r.inbox_state != Some("applied")
        || r.inbox_connector_id != Some(r.intent_connector_id)
        || r.insp_connector_id != Some(r.intent_connector_id)
        || r.conn_work_id != Some(r.work_id)
    {
        return false;
    }
    let Ok(req_val) = serde_json::from_str::<Value>(r.request_text) else {
        return false;
    };
    let Ok(prepare) = serde_json::from_value::<PrepareDeliveryIntegration>(
        req_val.get("prepare").cloned().unwrap_or(Value::Null),
    ) else {
        return false;
    };
    let Ok(request) = serde_json::from_value::<awr_team::delivery::IntegrationRequest>(
        req_val.get("request").cloned().unwrap_or(Value::Null),
    ) else {
        return false;
    };
    let Ok(elig_val) = serde_json::from_str::<Value>(r.eligibility_text) else {
        return false;
    };
    let Some(dispatch_text) = r.dispatch_receipt_text else {
        return false;
    };
    let Ok(dispatch_val) = serde_json::from_str::<Value>(dispatch_text) else {
        return false;
    };
    if !validate_intent_records(
        r.intent_id,
        r.work_id,
        r.intent_connector_id,
        "confirmed",
        true,
        r.lease_id,
        Some(r.fact_id),
        Some(true),
        &prepare,
        &request,
        &elig_val,
        r.eligibility_digest,
        Some(&dispatch_val),
    ) || r.conn_workstream_id != Some(prepare.read_set.workstream_id.to_string().as_str())
    {
        return false;
    }
    let Ok(candidate) = inbox::validate_candidate_row(
        r.candidate_work_id,
        r.candidate_id,
        r.candidate_version,
        &prepare.candidate_digest,
        r.candidate_text,
    ) else {
        return false;
    };
    if candidate.binding != request.binding || r.candidate_work_id != r.work_id {
        return false;
    }
    let Some(prep_conn_ver) = canonical_positive_i64(&prepare.connector_version) else {
        return false;
    };
    let Some(prep_sel_ver) = canonical_positive_i64(&prepare.selection_version) else {
        return false;
    };
    let Some(prep_own_ver) = canonical_positive_i64(&prepare.read_set.ownership_version) else {
        return false;
    };
    if r.insp_connector_version != Some(prep_conn_ver)
        || r.insp_binding_digest != Some(prepare.candidate_digest.as_str())
        || r.insp_selection_version != Some(prep_sel_ver)
        || r.insp_source_snapshot_id != Some(prepare.read_set.source_snapshot_id.as_str())
        || r.insp_ownership_version != Some(prep_own_ver)
        || r.insp_coordinator_epoch != Some(prepare.read_set.coordinator_epoch.as_str())
    {
        return false;
    }
    let (
        Some(inbox_id),
        Some(inbox_event_id),
        Some(inbox_input_digest),
        Some(inbox_state),
        Some(inbox_conn),
        Some(receipt_text),
        Some(insp_id),
        Some(insp_conn),
        Some(insp_gen),
        Some(insp_digest),
        Some(insp_sel_ver),
        Some(insp_snap),
        Some(conn_fact_source),
    ) = (
        r.inbox_id,
        r.inbox_event_id,
        r.inbox_input_digest,
        r.inbox_state,
        r.inbox_connector_id,
        r.inbox_receipt_text,
        r.insp_id,
        r.insp_connector_id,
        r.insp_generation,
        r.insp_binding_digest,
        r.insp_selection_version,
        r.insp_source_snapshot_id,
        r.conn_fact_source,
    )
    else {
        return false;
    };
    let Ok(obs_env) = serde_json::from_str::<DeliveryEnvelope>(r.fact_envelope_text) else {
        return false;
    };
    if obs_env.validate().is_err()
        || !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
            inbox_id,
            inbox_connector_id: inbox_conn,
            inbox_event_id,
            inbox_input_digest,
            inbox_state,
            inspection_id: insp_id,
            inspection_connector_id: insp_conn,
            inspection_generation: insp_gen,
            inspection_binding_digest: insp_digest,
            inspection_selection_version: insp_sel_ver,
            inspection_source_snapshot_id: insp_snap,
            receipt_text,
            fact_id: r.fact_id,
            fact_slot: r.fact_slot,
            envelope: &obs_env,
            expected_fact_source: Some(conn_fact_source),
            head_connector_id: None,
            head_slot: None,
            head_generation: None,
            require_applied: true,
            allow_string_recorded_at: false,
        })
    {
        return false;
    }
    if !r.current_epoch.is_empty() && prepare.read_set.coordinator_epoch != r.current_epoch {
        return false;
    }
    if let Some((sel_digest, sel_ver, sel_snap, sel_own, sel_ws, sel_contract)) = r.selected
        && (prepare.candidate_digest != sel_digest
            || prep_sel_ver != sel_ver
            || prepare.read_set.source_snapshot_id != sel_snap
            || prep_own_ver != sel_own
            || prepare.read_set.workstream_id.to_string() != sel_ws
            || prepare.read_set.contract_hash != sel_contract)
    {
        return false;
    }
    true
}

impl DeliverySyncStore {
    pub(crate) async fn integration_summary_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        work: &str,
        id: Option<&str>,
    ) -> PgResult<Value> {
        Ok(Box::pin(Self::integration_summaries_in_tx(
            tx,
            tenant,
            project,
            auth,
            &[work.into()],
            id,
        ))
        .await?
        .remove(work)
        .unwrap_or(Value::Null))
    }

    /// The same selected-version summary used by work.snapshot, batched for a page.
    pub(crate) async fn integration_summaries_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        works: &[String],
        id: Option<&str>,
    ) -> PgResult<std::collections::BTreeMap<String, Value>> {
        // The carry across snapshots below repeats completion::carried_across_snapshots.
        // A rejection still tells the owner why a revision is needed after
        // reacquiring a lease. It is never a confirmation. A later explicit
        // correction ends that advice as well as any earlier approval.
        let row = tx.query("SELECT DISTINCT ON (i.work_id) i.id,i.state,r.execution_id,
            coalesce((s.source_snapshot_id=$4
                OR (wr.state='completed' AND wr.selected_completion_id IS NOT NULL
                  AND EXISTS(SELECT 1 FROM awr_team.work_contracts oc
                     WHERE (oc.tenant_id,oc.project_id,oc.scope_id,oc.work_id,oc.snapshot_id)
                       =(s.tenant_id,s.project_id,s.scope_id,s.work_id,s.source_snapshot_id)
                       AND oc.contract_hash=wc.contract_hash)))
              AND (wr.last_fence=s.fence OR (i.state='rejected' AND NOT EXISTS (
                  SELECT 1 FROM awr_team.events b
                  WHERE b.tenant_id=i.tenant_id AND b.project_id=i.project_id AND b.event_type='delivery.reopen'
                    AND (b.work_id=i.work_id OR b.payload_json->'reopened_consumers' @>
                        jsonb_build_array(jsonb_build_object('work_id',i.work_id)))
                    AND NOT EXISTS (
                        SELECT 1 FROM awr_team.events v
                        WHERE (v.tenant_id,v.project_id,v.work_id)=(s.tenant_id,s.project_id,s.work_id)
                          AND v.event_type='delivery.candidate.select' AND v.project_revision>b.project_revision
                          AND v.payload_json->>'candidate_digest'=s.binding_digest
                          AND v.payload_json->>'selection_version'=s.selection_version::text))))
              AND s.ownership_version=o.ownership_version
              AND ($5 = '' OR cl.coordinator_epoch = $5)
              AND c.body_json->'binding'->>'contract_hash'=wc.contract_hash
              AND i.request_json#>>'{prepare,candidate_digest}'=s.binding_digest
              AND jsonb_typeof(i.request_json#>'{prepare,selection_version}')='string'
              AND i.request_json#>>'{prepare,selection_version}'=s.selection_version::text
              AND i.request_json#>>'{prepare,read_set,source_snapshot_id}'=s.source_snapshot_id
              AND i.request_json#>>'{prepare,read_set,coordinator_epoch}'=$5
              AND jsonb_typeof(i.request_json#>'{prepare,read_set,ownership_version}')='string'
              AND i.request_json#>>'{prepare,read_set,ownership_version}'=o.ownership_version::text
              AND i.request_json#>>'{prepare,read_set,work_id}'=wc.work_id
              AND i.request_json#>>'{prepare,read_set,workstream_id}'=o.workstream_id
              AND i.request_json#>>'{prepare,read_set,contract_hash}'=wc.contract_hash,false),
            coalesce(f.envelope_json#>>'{record,data,outcome}'='rejected'
              AND jsonb_typeof(f.envelope_json#>'{record,data,result_revision}')='object'
              AND (f.envelope_json#>>'{record,data,binding,target,precondition,kind}'='missing'
                OR f.envelope_json#>'{record,data,result_revision}'<>f.envelope_json#>'{record,data,binding,target,precondition,revision}'),false),i.work_id,
            wc.contract_json::text,wc.contract_hash,wc.work_id,
            c.body_json::text,s.binding_digest,
            i.connector_id,i.dispatched_at IS NOT NULL,
            i.request_json::text,i.eligibility_json::text,i.eligibility_digest,
            i.dispatch_receipt_json::text,i.lease_id,
            i.confirmation_fact_id,i.confirmation_current,
            c.work_id,c.candidate_id,c.candidate_version
        FROM awr_team.delivery_integration_intents i
        LEFT JOIN awr_team.delivery_selections s ON (s.tenant_id,s.project_id,s.work_id)=(i.tenant_id,i.project_id,i.work_id) AND s.scope_id='main'
        LEFT JOIN awr_team.work_runtime wr ON (wr.tenant_id,wr.project_id,wr.scope_id,wr.work_id)=(s.tenant_id,s.project_id,s.scope_id,s.work_id)
        LEFT JOIN awr_team.claims cl ON (cl.tenant_id,cl.project_id,cl.id)=(s.tenant_id,s.project_id,s.claim_id)
        LEFT JOIN awr_team.delivery_candidates c ON (c.tenant_id,c.project_id,c.binding_digest)=(s.tenant_id,s.project_id,s.binding_digest)
        LEFT JOIN awr_team.workstream_snapshot_ownership o ON (o.tenant_id,o.project_id,o.work_id,o.scope_id)=(s.tenant_id,s.project_id,s.work_id,s.scope_id) AND o.snapshot_id=$4
        LEFT JOIN awr_team.work_contracts wc ON (wc.tenant_id,wc.project_id,wc.work_id,wc.scope_id,wc.snapshot_id)=(o.tenant_id,o.project_id,o.work_id,o.scope_id,o.snapshot_id)
        LEFT JOIN awr_team.review_rounds r ON (r.tenant_id,r.project_id,r.work_id)=(i.tenant_id,i.project_id,i.work_id) AND r.id=i.request_json#>>'{prepare,review_round_id}'
        LEFT JOIN awr_team.delivery_facts f ON (f.tenant_id,f.project_id,f.id)=(i.tenant_id,i.project_id,i.confirmation_fact_id)
        WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.work_id=ANY($3) AND ($6::text IS NULL OR i.id=$6)
        ORDER BY i.work_id,(i.state IN ('dispatched','unknown')) DESC,i.created_at DESC,i.id DESC",
            &[&tenant,&project,&works,&auth.snapshot,&auth.epoch,&id]).await?;
        let mut out = std::collections::BTreeMap::new();
        for r in row {
            let contract_body_valid = match (
                r.get::<_, Option<String>>(6),
                r.get::<_, Option<String>>(7),
                r.get::<_, Option<String>>(8),
            ) {
                (Some(text), Some(hash), Some(wid)) => {
                    serde_json::from_str::<awr_team::WorkContract>(&text)
                        .ok()
                        .is_some_and(|c| {
                            c.work_id.as_str() == wid
                                && c.hash().ok().as_deref() == Some(hash.as_str())
                        })
                }
                _ => false,
            };
            let parsed_candidate = match (
                r.get::<_, Option<String>>(9),
                r.get::<_, Option<String>>(10),
                r.get::<_, Option<String>>(20),
                r.get::<_, Option<String>>(21),
                r.get::<_, Option<String>>(22),
            ) {
                (Some(text), Some(digest), Some(cwork), Some(cid), Some(cver)) => {
                    inbox::validate_candidate_row(&cwork, &cid, &cver, &digest, &text).ok()
                }
                _ => None,
            };
            let candidate_body_valid = parsed_candidate.is_some();
            let intent_id: String = r.get(0);
            let intent_state: String = r.get(1);
            let work_id: String = r.get(5);
            let connector_id: String = r.get(11);
            let dispatched: bool = r.get(12);
            let req_text: String = r.get(13);
            let elig_text: String = r.get(14);
            let elig_digest: String = r.get(15);
            let dispatch_receipt: Option<String> = r.get(16);
            let lease_id: Option<String> = r.get(17);
            let confirmation_fact_id: Option<String> = r.get(18);
            let confirmation_current: Option<bool> = r.get(19);
            let parsed_intent = (|| -> Option<(
                PrepareDeliveryIntegration,
                awr_team::delivery::IntegrationRequest,
                Value,
                Option<Value>,
            )> {
                let req_val = serde_json::from_str::<Value>(&req_text).ok()?;
                let prepare = serde_json::from_value::<PrepareDeliveryIntegration>(
                    req_val["prepare"].clone(),
                )
                .ok()?;
                let request =
                    serde_json::from_value::<awr_team::delivery::IntegrationRequest>(
                        req_val["request"].clone(),
                    )
                    .ok()?;
                let elig_val = serde_json::from_str::<Value>(&elig_text).ok()?;
                let dispatch_receipt_val = match dispatch_receipt.as_deref() {
                    Some(text) => Some(serde_json::from_str::<Value>(text).ok()?),
                    None => None,
                };
                if !validate_intent_records(
                    &intent_id,
                    &work_id,
                    &connector_id,
                    &intent_state,
                    dispatched,
                    lease_id.as_deref(),
                    confirmation_fact_id.as_deref(),
                    confirmation_current,
                    &prepare,
                    &request,
                    &elig_val,
                    &elig_digest,
                    dispatch_receipt_val.as_ref(),
                ) {
                    return None;
                }
                if let Some(cand) = parsed_candidate.as_ref()
                    && cand.binding != request.binding
                {
                    return None;
                }
                Some((prepare, request, elig_val, dispatch_receipt_val))
            })();
            let intent_records_valid = match parsed_intent {
                Some((prepare, request, elig_val, dispatch_receipt_val)) => {
                    Box::pin(validate_intent_db_invariants_in_tx(
                        tx,
                        tenant,
                        project,
                        &intent_id,
                        &work_id,
                        &connector_id,
                        &intent_state,
                        dispatched,
                        dispatch_receipt_val.as_ref(),
                        confirmation_fact_id.as_deref(),
                        &prepare,
                        &request,
                        &elig_val,
                    ))
                    .await?
                }
                None => false,
            };
            out.insert(
                work_id,
                json!({"id":intent_id,
        "state":intent_state,"reviewed_execution_id":r.get::<_,Option<String>>(2),
        "current_binding":r.get::<_,bool>(3) && contract_body_valid && candidate_body_valid && intent_records_valid,"target_changed":r.get::<_,bool>(4)}),
            );
        }
        Ok(out)
    }

    /// Whether completing the work must wait for a confirmed integration: the project declared a
    /// delivery chain for it (the same test that makes a candidate mandatory for review), a
    /// candidate is selected, and its completion policy can be integrated at all. Report-only
    /// work and ordinary human confirmation, which cannot prepare an integration, complete as
    /// before.
    pub(crate) async fn delivers_into_repository_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        work: &str,
        policy: &str,
    ) -> PgResult<bool> {
        if !eligibility::supports_integration(policy)
            || !crate::delivery_sync::review_submission::configured(tx, tenant, project, work)
                .await?
        {
            return Ok(false);
        }
        Ok(tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_selections
                    WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3)",
                &[&tenant, &project, &work],
            )
            .await?
            .get(0))
    }

    /// A work that delivers a selected candidate into a repository is complete only after the
    /// integration of exactly that candidate was confirmed. An integration belongs to the
    /// selection it was prepared for: same candidate digest, selection version, source snapshot
    /// and ownership of the selection, and the candidate's own contract and workstream. Integrations
    /// of earlier versions are history and do not count, and a confirmation counts only if it was
    /// current when it was recorded. The refusal names the state that is missing.
    pub(crate) async fn require_confirmed_integration_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        work: &str,
    ) -> PgResult<()> {
        // Most relevant first (unsettled attempts, then the newest): the first intent of this
        // selection explains the refusal unless a later one is the confirmation. A rejected
        // attempt "saw another target" under the same rule as `integration_summary_in_tx`.
        let rows = tx
            .query(
                "SELECT i.state,i.confirmation_current,
                    coalesce(f.envelope_json#>>'{record,data,outcome}'='rejected'
                      AND jsonb_typeof(f.envelope_json#>'{record,data,result_revision}')='object'
                      AND (f.envelope_json#>>'{record,data,binding,target,precondition,kind}'='missing'
                        OR f.envelope_json#>'{record,data,result_revision}'<>f.envelope_json#>'{record,data,binding,target,precondition,revision}'),false),
                    f.envelope_json::text,f.inbox_id,s.binding_digest,c.body_json::text,
                    i.id,
                    COALESCE(p.coordinator_epoch, ''),
                    COALESCE(x.created_at >= i.dispatched_at AND di.recorded_at >= i.dispatched_at, FALSE),
                    i.connector_id,
                    i.request_json::text,
                    i.eligibility_json::text,
                    i.eligibility_digest,
                    di.state,
                    di.connector_id,
                    x.binding_digest,
                    x.selection_version,
                    x.source_snapshot_id,
                    x.ownership_version,
                    x.coordinator_epoch,
                    x.connector_version,
                    s.selection_version,
                    s.source_snapshot_id,
                    s.ownership_version,
                    c.body_json->'binding'->>'workstream_id',
                    c.body_json->'binding'->>'contract_hash',
                    i.dispatch_receipt_json::text,
                    i.lease_id,
                    f.id,
                    f.slot,
                    di.receipt_json::text,
                    x.id,
                    x.connector_id,
                    x.generation,
                    di.event_id,
                    di.input_digest,
                    c.work_id,
                    c.candidate_id,
                    c.candidate_version,
                    dc.fact_source,
                    dc.work_id,
                    dc.workstream_id
                 FROM awr_team.delivery_integration_intents i
                 JOIN awr_team.projects p ON (p.tenant_id,p.id)=(i.tenant_id,i.project_id)
                 JOIN awr_team.delivery_selections s ON (s.tenant_id,s.project_id,s.work_id)=(i.tenant_id,i.project_id,i.work_id) AND s.scope_id='main'
                 JOIN awr_team.work_runtime wr ON (wr.tenant_id,wr.project_id,wr.scope_id,wr.work_id)=(s.tenant_id,s.project_id,s.scope_id,s.work_id)
                   AND wr.last_fence=s.fence
                 JOIN awr_team.delivery_candidates c ON (c.tenant_id,c.project_id,c.binding_digest)=(s.tenant_id,s.project_id,s.binding_digest)
                 LEFT JOIN awr_team.delivery_connectors dc ON (dc.tenant_id,dc.project_id,dc.id)=(i.tenant_id,i.project_id,i.connector_id)
                 LEFT JOIN awr_team.delivery_facts f ON (f.tenant_id,f.project_id,f.id)=(i.tenant_id,i.project_id,i.confirmation_fact_id)
                 LEFT JOIN awr_team.delivery_inbox di ON (di.tenant_id,di.project_id,di.id)=(f.tenant_id,f.project_id,f.inbox_id)
                 LEFT JOIN awr_team.delivery_inspections x ON (x.tenant_id,x.project_id,x.id)=(di.tenant_id,di.project_id,di.inspection_id)
                 WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.work_id=$3
                   AND i.request_json#>>'{prepare,candidate_digest}'=s.binding_digest
                   AND i.request_json#>>'{prepare,selection_version}'=s.selection_version::text
                   AND i.request_json#>>'{prepare,read_set,source_snapshot_id}'=s.source_snapshot_id
                   AND i.request_json#>>'{prepare,read_set,ownership_version}'=s.ownership_version::text
                   AND i.request_json#>>'{prepare,read_set,work_id}'=s.work_id
                   AND i.request_json#>>'{prepare,read_set,workstream_id}'=c.body_json->'binding'->>'workstream_id'
                   AND i.request_json#>>'{prepare,read_set,contract_hash}'=c.body_json->'binding'->>'contract_hash'
                 ORDER BY (i.state IN ('dispatched','unknown')) DESC,i.created_at DESC,i.id DESC",
                &[&tenant, &project, &work],
            )
            .await?;
        let mut explained: Option<&'static str> = None;
        for row in &rows {
            let state: String = row.get(0);
            let confirmation_current = row.get::<_, Option<bool>>(1).unwrap_or(false);
            if state == "confirmed" && confirmation_current {
                let fact_env_text: Option<String> = row.get(3);
                let fact_inbox: Option<String> = row.get(4);
                let binding_digest: String = row.get(5);
                let candidate_text: String = row.get(6);
                let candidate_json: Value =
                    serde_json::from_str(&candidate_text).map_err(|_| PgError::SourceDivergence)?;
                let intent_id: String = row.get(7);
                let project_epoch: String = row.get(8);
                let after_dispatch: bool = row.get(9);
                let intent_connector_id: String = row.get(10);
                let request_text: String = row.get(11);
                let eligibility_text: String = row.get(12);
                let eligibility_digest: String = row.get(13);
                let inbox_state: Option<String> = row.get(14);
                let inbox_connector_id: Option<String> = row.get(15);
                let insp_binding_digest: Option<String> = row.get(16);
                let insp_selection_version: Option<i64> = row.get(17);
                let insp_source_snapshot_id: Option<String> = row.get(18);
                let insp_ownership_version: Option<i64> = row.get(19);
                let insp_coordinator_epoch: Option<String> = row.get(20);
                let insp_connector_version: Option<i64> = row.get(21);
                let sel_version: i64 = row.get(22);
                let sel_snapshot: String = row.get(23);
                let sel_ownership: i64 = row.get(24);
                let sel_workstream: Option<String> = row.get(25);
                let sel_contract: Option<String> = row.get(26);
                let dispatch_receipt_text: Option<String> = row.get(27);
                let lease_id: Option<String> = row.get(28);
                let fact_id: Option<String> = row.get(29);
                let fact_slot: Option<String> = row.get(30);
                let inbox_receipt_text: Option<String> = row.get(31);
                let insp_id: Option<String> = row.get(32);
                let insp_connector_id: Option<String> = row.get(33);
                let insp_generation: Option<i64> = row.get(34);
                let inbox_event_id: Option<String> = row.get(35);
                let inbox_input_digest: Option<String> = row.get(36);
                let cand_work_id: String = row.get(37);
                let cand_id: String = row.get(38);
                let cand_ver: String = row.get(39);
                let conn_fact_source: Option<String> = row.get(40);
                let conn_work_id: Option<String> = row.get(41);
                let conn_workstream_id: Option<String> = row.get(42);
                let intent_records_ok = after_dispatch
                    && fact_id
                        .as_deref()
                        .zip(fact_slot.as_deref())
                        .zip(fact_env_text.as_deref())
                        .zip(sel_workstream.as_deref().zip(sel_contract.as_deref()))
                        .is_some_and(|(((fid, fslot), fenv), (ws, ch))| {
                            validate_confirmed_intent_records(&ConfirmedIntentRecords {
                                work_id: work,
                                intent_id: &intent_id,
                                intent_connector_id: &intent_connector_id,
                                lease_id: lease_id.as_deref(),
                                request_text: &request_text,
                                eligibility_text: &eligibility_text,
                                eligibility_digest: &eligibility_digest,
                                dispatch_receipt_text: dispatch_receipt_text.as_deref(),
                                candidate_work_id: &cand_work_id,
                                candidate_id: &cand_id,
                                candidate_version: &cand_ver,
                                candidate_text: &candidate_text,
                                fact_id: fid,
                                fact_slot: fslot,
                                fact_envelope_text: fenv,
                                inbox_id: fact_inbox.as_deref(),
                                inbox_event_id: inbox_event_id.as_deref(),
                                inbox_input_digest: inbox_input_digest.as_deref(),
                                inbox_state: inbox_state.as_deref(),
                                inbox_connector_id: inbox_connector_id.as_deref(),
                                inbox_receipt_text: inbox_receipt_text.as_deref(),
                                insp_id: insp_id.as_deref(),
                                insp_connector_id: insp_connector_id.as_deref(),
                                insp_generation,
                                insp_binding_digest: insp_binding_digest.as_deref(),
                                insp_selection_version,
                                insp_source_snapshot_id: insp_source_snapshot_id.as_deref(),
                                insp_ownership_version,
                                insp_coordinator_epoch: insp_coordinator_epoch.as_deref(),
                                insp_connector_version,
                                conn_fact_source: conn_fact_source.as_deref(),
                                conn_work_id: conn_work_id.as_deref(),
                                conn_workstream_id: conn_workstream_id.as_deref(),
                                current_epoch: &project_epoch,
                                selected: Some((
                                    &binding_digest,
                                    sel_version,
                                    &sel_snapshot,
                                    sel_ownership,
                                    ws,
                                    ch,
                                )),
                            })
                        });
                let pinned_checks_ok = if intent_records_ok {
                    match (
                        serde_json::from_str::<Value>(&request_text).ok(),
                        serde_json::from_str::<Value>(&eligibility_text).ok(),
                        dispatch_receipt_text
                            .as_deref()
                            .and_then(|t| serde_json::from_str::<Value>(t).ok()),
                    ) {
                        (Some(rv), Some(ev), Some(dr)) => match (
                            serde_json::from_value::<PrepareDeliveryIntegration>(
                                rv["prepare"].clone(),
                            )
                            .ok(),
                            serde_json::from_value::<awr_team::delivery::IntegrationRequest>(
                                rv["request"].clone(),
                            )
                            .ok(),
                        ) {
                            (Some(prep), Some(req)) => {
                                Box::pin(validate_intent_db_invariants_in_tx(
                                    tx,
                                    tenant,
                                    project,
                                    &intent_id,
                                    work,
                                    &intent_connector_id,
                                    "confirmed",
                                    true,
                                    Some(&dr),
                                    fact_id.as_deref(),
                                    &prep,
                                    &req,
                                    &ev,
                                ))
                                .await?
                            }
                            _ => false,
                        },
                        _ => false,
                    }
                } else {
                    false
                };
                let fact_valid =
                    if pinned_checks_ok {
                        match (fact_env_text, fact_inbox) {
                            (Some(env_text), Some(inbox_id)) => Box::pin(
                                crate::delivery_releases::is_confirmed_integration_fact_valid_in_tx(
                                    tx,
                                    tenant,
                                    project,
                                    work,
                                    &env_text,
                                    inbox_id,
                                    &intent_id,
                                    &binding_digest,
                                    &candidate_json,
                                ),
                            )
                            .await?,
                            _ => false,
                        }
                    } else {
                        false
                    };
                if fact_valid {
                    return Ok(());
                }
                explained.get_or_insert(if row.get::<_, bool>(2) {
                    "integration_target_changed"
                } else {
                    "integration_confirmation_not_current"
                });
                continue;
            }
            explained.get_or_insert(match state.as_str() {
                "prepared" | "leased" => "integration_prepared",
                "dispatched" => "integration_dispatched",
                "unknown" => "integration_unknown",
                "rejected" if row.get::<_, bool>(2) => "integration_target_changed",
                "rejected" => "integration_rejected",
                "confirmed" => "integration_confirmation_not_current",
                _ => "integration_not_prepared",
            });
        }
        Err(PgError::IntegrationNotConfirmed {
            reason: explained.unwrap_or("integration_not_prepared"),
        })
    }
}
