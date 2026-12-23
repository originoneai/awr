use super::*;
use awr_team::{Action, delivery::DeliveryRecord};
use serde_json::json;
use std::collections::BTreeSet;

pub(crate) fn canonical_slot(record: &DeliveryRecord) -> PgResult<String> {
    slot(record)
}

pub(crate) fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn validate_candidate_row(
    work_id: &str,
    candidate_id: &str,
    candidate_version: &str,
    binding_digest: &str,
    body_text: &str,
) -> PgResult<DeliveryCandidate> {
    let candidate: DeliveryCandidate =
        serde_json::from_str(body_text).map_err(|_| PgError::SourceDivergence)?;
    if DeliveryRecord::Candidate(candidate.clone())
        .validate()
        .is_err()
        || candidate
            .binding
            .digest()
            .map_err(|_| PgError::SourceDivergence)?
            != binding_digest
        || candidate.binding.work_id.as_str() != work_id
        || candidate.binding.candidate_id.as_str() != candidate_id
        || candidate.binding.candidate_version != candidate_version
    {
        return Err(PgError::SourceDivergence);
    }
    Ok(candidate)
}

pub(crate) struct InboxFactValidation<'a> {
    pub inbox_id: &'a str,
    pub inbox_connector_id: &'a str,
    pub inbox_event_id: &'a str,
    pub inbox_input_digest: &'a str,
    pub inbox_state: &'a str,
    pub inspection_id: &'a str,
    pub inspection_connector_id: &'a str,
    pub inspection_generation: i64,
    pub inspection_binding_digest: &'a str,
    pub inspection_selection_version: i64,
    pub inspection_source_snapshot_id: &'a str,
    pub receipt_text: &'a str,
    pub fact_id: &'a str,
    pub fact_slot: &'a str,
    pub envelope: &'a DeliveryEnvelope,
    pub expected_fact_source: Option<&'a str>,
    pub head_connector_id: Option<&'a str>,
    pub head_slot: Option<&'a str>,
    pub head_generation: Option<i64>,
    pub require_applied: bool,
    pub allow_string_recorded_at: bool,
}

/// Shared consistency validator for a persisted `delivery_facts` row joined to
/// its `delivery_inbox`, `delivery_inspections`, and optional `delivery_fact_heads`
/// coordinates: verifies connector identity parity, head generation/slot parity,
/// canonical typed record slot, provenance source, and original inbox observation
/// receipt integrity (event/input identity, positive timestamp, and well-formed
/// unique `fact_ids` containing `fact_id`).
pub(crate) fn validate_inbox_fact(b: &InboxFactValidation<'_>) -> bool {
    if b.require_applied && b.inbox_state != "applied" {
        return false;
    }
    if b.inbox_connector_id != b.inspection_connector_id {
        return false;
    }
    if let Some(hc) = b.head_connector_id
        && hc != b.inbox_connector_id
    {
        return false;
    }
    if let Some(hs) = b.head_slot
        && hs != b.fact_slot
    {
        return false;
    }
    if let Some(hg) = b.head_generation
        && hg != b.inspection_generation
    {
        return false;
    }
    let Ok(expected_slot) = slot(&b.envelope.record) else {
        return false;
    };
    if expected_slot != b.fact_slot {
        return false;
    }
    if let Some(expected_source) = b.expected_fact_source {
        let record_source = match &b.envelope.record {
            DeliveryRecord::Verification(v) => Some(v.provenance.source.as_str()),
            DeliveryRecord::IntegrationObservation(o) => Some(o.provenance.source.as_str()),
            DeliveryRecord::IntegrationContentProof(p) => Some(p.provenance.source.as_str()),
            DeliveryRecord::ChangeRequest(c) => Some(c.provenance.source.as_str()),
            _ => None,
        };
        if let Some(rs) = record_source
            && rs != expected_source
        {
            return false;
        }
    }
    let Ok(receipt) = serde_json::from_str::<Value>(b.receipt_text) else {
        return false;
    };
    let gen_str = b.inspection_generation.to_string();
    let sel_str = b.inspection_selection_version.to_string();
    if receipt.get("receipt_id").and_then(Value::as_str) != Some(b.inbox_id)
        || receipt.get("connector_id").and_then(Value::as_str) != Some(b.inbox_connector_id)
        || receipt.get("event_id").and_then(Value::as_str) != Some(b.inbox_event_id)
        || receipt.get("input_digest").and_then(Value::as_str) != Some(b.inbox_input_digest)
        || receipt.get("inspection_id").and_then(Value::as_str) != Some(b.inspection_id)
        || receipt.get("generation").and_then(Value::as_str) != Some(gen_str.as_str())
        || receipt.get("candidate_digest").and_then(Value::as_str)
            != Some(b.inspection_binding_digest)
        || receipt.get("selection_version").and_then(Value::as_str) != Some(sel_str.as_str())
        || receipt.get("source_snapshot_id").and_then(Value::as_str)
            != Some(b.inspection_source_snapshot_id)
        || receipt.get("state").and_then(Value::as_str) != Some(b.inbox_state)
        || receipt.get("acceptance_ready") != Some(&Value::Bool(false))
        || receipt.get("source_synchronized") != Some(&Value::Bool(false))
        || receipt
            .get("notification_id")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
    {
        return false;
    }
    let recorded_ms_valid = match receipt.get("recorded_at_unix_ms") {
        Some(v) if v.as_u64().is_some_and(|ms| ms > 0) => true,
        Some(v) if b.allow_string_recorded_at => v
            .as_str()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .is_some_and(|ms| ms > 0),
        _ => false,
    };
    if !recorded_ms_valid {
        return false;
    }
    if let Some(expected_source) = b.expected_fact_source
        && receipt.get("fact_source").and_then(Value::as_str) != Some(expected_source)
    {
        return false;
    }
    let Some(fact_ids) = receipt.get("fact_ids").and_then(Value::as_array) else {
        return false;
    };
    let mut seen_fact_ids = BTreeSet::new();
    for item in fact_ids {
        let Some(fid) = item.as_str() else {
            return false;
        };
        if fid.trim().is_empty() || !seen_fact_ids.insert(fid) {
            return false;
        }
    }
    seen_fact_ids.contains(b.fact_id)
}

fn immutable_observation_fields_match(
    inbox_receipt: &Value,
    fact_ids_text: Option<&str>,
    connector_id: Option<&str>,
    event_id: Option<&str>,
    input_digest: Option<&str>,
    inspection_id: Option<&str>,
    candidate_digest: Option<&str>,
    selection_version: Option<&str>,
    source_snapshot_id: Option<&str>,
    state: Option<&str>,
    fact_source: Option<&str>,
    notification_id: Option<&str>,
    acceptance_ready_false: bool,
    source_synchronized_false: bool,
    all_strings_typed: bool,
) -> bool {
    if !acceptance_ready_false || !source_synchronized_false || !all_strings_typed {
        return false;
    }
    let Some(orig_fact_ids) = fact_ids_text.and_then(|t| serde_json::from_str::<Value>(t).ok())
    else {
        return false;
    };
    inbox_receipt.get("fact_ids") == Some(&orig_fact_ids)
        && inbox_receipt.get("connector_id").and_then(Value::as_str) == connector_id
        && inbox_receipt.get("event_id").and_then(Value::as_str) == event_id
        && inbox_receipt.get("input_digest").and_then(Value::as_str) == input_digest
        && inbox_receipt.get("inspection_id").and_then(Value::as_str) == inspection_id
        && inbox_receipt
            .get("candidate_digest")
            .and_then(Value::as_str)
            == candidate_digest
        && inbox_receipt
            .get("selection_version")
            .and_then(Value::as_str)
            == selection_version
        && inbox_receipt
            .get("source_snapshot_id")
            .and_then(Value::as_str)
            == source_snapshot_id
        && inbox_receipt.get("state").and_then(Value::as_str) == state
        && inbox_receipt.get("fact_source").and_then(Value::as_str) == fact_source
        && inbox_receipt.get("notification_id").and_then(Value::as_str) == notification_id
}

/// Verify database-backed completeness of an inbox observation receipt:
/// non-acceptance flags, exact notification linkage (including work identity),
/// persisted membership of all listed facts, prohibition of unlisted non-proof
/// siblings, and exact `fact_ids` parity with the original durable ingest record.
pub(crate) async fn validate_inbox_receipt_batch_in_tx(
    tx: &tokio_postgres::Transaction<'_>,
    tenant: &str,
    project: &str,
    inbox_id: &str,
    expected_work_id: &str,
    receipt_text: &str,
) -> PgResult<bool> {
    let Ok(receipt) = serde_json::from_str::<Value>(receipt_text) else {
        return Ok(false);
    };
    if receipt.get("acceptance_ready") != Some(&Value::Bool(false))
        || receipt.get("source_synchronized") != Some(&Value::Bool(false))
    {
        return Ok(false);
    }
    let Some(receipt_notification_id) = receipt
        .get("notification_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(false);
    };
    let notif_rows = tx
        .query(
            "SELECT id,work_id FROM awr_team.delivery_notifications
             WHERE tenant_id=$1 AND project_id=$2 AND inbox_id=$3
             ORDER BY id LIMIT 2",
            &[&tenant, &project, &inbox_id],
        )
        .await?;
    if notif_rows.len() != 1
        || notif_rows[0].get::<_, String>(0) != receipt_notification_id
        || notif_rows[0].get::<_, String>(1) != expected_work_id
    {
        return Ok(false);
    }
    let Some(fact_ids_arr) = receipt.get("fact_ids").and_then(Value::as_array) else {
        return Ok(false);
    };
    if fact_ids_arr.is_empty() {
        return Ok(false);
    }
    let mut receipt_ids = BTreeSet::new();
    for item in fact_ids_arr {
        let Some(fid) = item.as_str() else {
            return Ok(false);
        };
        if fid.trim().is_empty() || !receipt_ids.insert(fid.to_owned()) {
            return Ok(false);
        }
    }
    let persisted_rows = tx
        .query(
            "SELECT id,slot,envelope_json::text
             FROM awr_team.delivery_facts
             WHERE tenant_id=$1 AND project_id=$2 AND inbox_id=$3",
            &[&tenant, &project, &inbox_id],
        )
        .await?;
    let mut persisted_ids = BTreeSet::new();
    let mut listed_obs_refs = BTreeSet::new();
    let mut unlisted_rows = Vec::new();
    let mut proof_count = 0usize;
    for row in persisted_rows {
        let fid: String = row.get(0);
        let fslot: String = row.get(1);
        let env_text: String = row.get(2);
        if receipt_ids.contains(&fid) {
            let Ok(env) = serde_json::from_str::<DeliveryEnvelope>(&env_text) else {
                return Ok(false);
            };
            if slot(&env.record).ok().as_deref() != Some(fslot.as_str()) {
                return Ok(false);
            }
            match env.record {
                DeliveryRecord::IntegrationObservation(obs) => {
                    listed_obs_refs.insert(obs.external_reference);
                }
                DeliveryRecord::IntegrationContentProof(_) => {
                    proof_count += 1;
                }
                _ => {}
            }
        } else {
            unlisted_rows.push((fslot, env_text));
        }
        persisted_ids.insert(fid);
    }
    if !receipt_ids.is_subset(&persisted_ids) {
        return Ok(false);
    }
    for (fslot, env_text) in unlisted_rows {
        let Ok(env) = serde_json::from_str::<DeliveryEnvelope>(&env_text) else {
            return Ok(false);
        };
        if env.validate().is_err() || slot(&env.record).ok().as_deref() != Some(fslot.as_str()) {
            return Ok(false);
        }
        let DeliveryRecord::IntegrationContentProof(proof) = env.record else {
            return Ok(false);
        };
        if listed_obs_refs.contains(&proof.observation_reference) {
            return Ok(false);
        }
        proof_count += 1;
    }
    if proof_count > 32 {
        return Ok(false);
    }
    let binding_row = tx
        .query_opt(
            "SELECT c.work_id, c.workstream_id,
                    dc.work_id, dc.candidate_id, dc.candidate_version, dc.body_json::text,
                    x.binding_digest
             FROM awr_team.delivery_inbox i
             JOIN awr_team.delivery_connectors c
               ON c.tenant_id=i.tenant_id AND c.project_id=i.project_id AND c.id=i.connector_id
             JOIN awr_team.delivery_inspections x
               ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
             JOIN awr_team.delivery_candidates dc
               ON dc.tenant_id=x.tenant_id AND dc.project_id=x.project_id
              AND dc.work_id=c.work_id AND dc.binding_digest=x.binding_digest
             WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.id=$3",
            &[&tenant, &project, &inbox_id],
        )
        .await?;
    let Some(brow) = binding_row else {
        return Ok(false);
    };
    let conn_work_id: String = brow.get(0);
    let conn_ws_id: String = brow.get(1);
    let cand_work_id: String = brow.get(2);
    let cand_id: String = brow.get(3);
    let cand_ver: String = brow.get(4);
    let cand_body: String = brow.get(5);
    let insp_binding_digest: String = brow.get(6);
    let Ok(candidate) = validate_candidate_row(
        &cand_work_id,
        &cand_id,
        &cand_ver,
        &insp_binding_digest,
        &cand_body,
    ) else {
        return Ok(false);
    };
    let expected_ws_id = candidate.binding.workstream_id.to_string();
    if conn_work_id != expected_work_id || conn_ws_id != expected_ws_id {
        return Ok(false);
    }
    let journal_rows = tx
        .query(
            "SELECT request_id,
                    result_json->>'request_id',
                    result_json->>'work_id',
                    result_json->>'workstream_id',
                    (result_json#>'{data,observation_receipt,fact_ids}')::text,
                    result_json#>>'{data,observation_receipt,connector_id}',
                    result_json#>>'{data,observation_receipt,event_id}',
                    result_json#>>'{data,observation_receipt,input_digest}',
                    result_json#>>'{data,observation_receipt,inspection_id}',
                    result_json#>>'{data,observation_receipt,candidate_digest}',
                    result_json#>>'{data,observation_receipt,selection_version}',
                    result_json#>>'{data,observation_receipt,source_snapshot_id}',
                    result_json#>>'{data,observation_receipt,state}',
                    result_json#>>'{data,observation_receipt,fact_source}',
                    result_json#>>'{data,observation_receipt,notification_id}',
                    COALESCE(result_json#>'{data,observation_receipt,acceptance_ready}'='false'::jsonb, FALSE),
                    COALESCE(result_json#>'{data,observation_receipt,source_synchronized}'='false'::jsonb, FALSE),
                    COALESCE(
                        jsonb_typeof(result_json->'request_id')='string'
                        AND jsonb_typeof(result_json->'work_id')='string'
                        AND jsonb_typeof(result_json->'workstream_id')='string'
                        AND jsonb_typeof(result_json->'committed_project_revision')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,connector_id}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,event_id}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,input_digest}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,inspection_id}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,candidate_digest}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,selection_version}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,source_snapshot_id}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,state}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,fact_source}')='string'
                        AND jsonb_typeof(result_json#>'{data,observation_receipt,notification_id}')='string',
                        FALSE
                    ),
                    actor_id,
                    result_json->>'committed_project_revision',
                    client_id,
                    result_json->>'source_snapshot_id'
             FROM awr_team.delivery_sync_requests
             WHERE tenant_id=$1 AND project_id=$2
               AND jsonb_typeof(result_json)='object'
               AND jsonb_typeof(result_json->'protocol')='string'
               AND result_json->>'protocol'='awr-delivery-sync-v1'
               AND jsonb_typeof(result_json->'state_basis')='string'
               AND result_json->>'state_basis'='at_commit'
               AND result_json->'source_synchronized'='false'::jsonb
               AND result_json->'acceptance_ready'='false'::jsonb
               AND result_json->'execution_authorized'='false'::jsonb
               AND jsonb_typeof(result_json->'op')='string'
               AND result_json->>'op'='delivery.facts.ingest'
               AND result_json->'replayed'='false'::jsonb
               AND jsonb_typeof(result_json#>'{data,observation_receipt,receipt_id}')='string'
               AND result_json#>>'{data,observation_receipt,receipt_id}'=$3
               AND result_json#>'{data,event_replayed}'='false'::jsonb
             LIMIT 2",
            &[&tenant, &project, &inbox_id],
        )
        .await?;
    if journal_rows.len() != 1 {
        return Ok(false);
    }
    let jrow = &journal_rows[0];
    let journal_col_req_id: String = jrow.get(0);
    let journal_json_req_id: Option<String> = jrow.get(1);
    let journal_work_id: Option<String> = jrow.get(2);
    let journal_ws_id: Option<String> = jrow.get(3);
    let journal_actor_id: String = jrow.get(18);
    let journal_committed_rev: Option<String> = jrow.get(19);
    let journal_client_id: String = jrow.get(20);
    let journal_source_snapshot: Option<String> = jrow.get(21);
    if journal_json_req_id.as_deref() != Some(journal_col_req_id.as_str())
        || journal_work_id.as_deref() != Some(expected_work_id)
        || journal_ws_id.as_deref() != Some(expected_ws_id.as_str())
        || !immutable_observation_fields_match(
            &receipt,
            jrow.get::<_, Option<String>>(4).as_deref(),
            jrow.get::<_, Option<String>>(5).as_deref(),
            jrow.get::<_, Option<String>>(6).as_deref(),
            jrow.get::<_, Option<String>>(7).as_deref(),
            jrow.get::<_, Option<String>>(8).as_deref(),
            jrow.get::<_, Option<String>>(9).as_deref(),
            jrow.get::<_, Option<String>>(10).as_deref(),
            jrow.get::<_, Option<String>>(11).as_deref(),
            jrow.get::<_, Option<String>>(12).as_deref(),
            jrow.get::<_, Option<String>>(13).as_deref(),
            jrow.get::<_, Option<String>>(14).as_deref(),
            jrow.get::<_, bool>(15),
            jrow.get::<_, bool>(16),
            jrow.get::<_, bool>(17),
        )
    {
        return Ok(false);
    }
    let event_rows = tx
        .query(
            "SELECT work_id,
                    workstream_id,
                    (payload_json#>'{observation_receipt,fact_ids}')::text,
                    payload_json#>>'{observation_receipt,connector_id}',
                    payload_json#>>'{observation_receipt,event_id}',
                    payload_json#>>'{observation_receipt,input_digest}',
                    payload_json#>>'{observation_receipt,inspection_id}',
                    payload_json#>>'{observation_receipt,candidate_digest}',
                    payload_json#>>'{observation_receipt,selection_version}',
                    payload_json#>>'{observation_receipt,source_snapshot_id}',
                    payload_json#>>'{observation_receipt,state}',
                    payload_json#>>'{observation_receipt,fact_source}',
                    payload_json#>>'{observation_receipt,notification_id}',
                    COALESCE(payload_json#>'{observation_receipt,acceptance_ready}'='false'::jsonb, FALSE),
                    COALESCE(payload_json#>'{observation_receipt,source_synchronized}'='false'::jsonb, FALSE),
                    COALESCE(
                        jsonb_typeof(payload_json#>'{observation_receipt,connector_id}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,event_id}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,input_digest}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,inspection_id}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,candidate_digest}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,selection_version}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,source_snapshot_id}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,state}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,fact_source}')='string'
                        AND jsonb_typeof(payload_json#>'{observation_receipt,notification_id}')='string',
                        FALSE
                    ),
                    actor_id,
                    project_revision,
                    event_index,
                    payload_json::text
             FROM awr_team.events
             WHERE tenant_id=$1 AND project_id=$2
               AND event_type='delivery.facts.ingest'
               AND jsonb_typeof(payload_json)='object'
               AND jsonb_typeof(payload_json#>'{observation_receipt,receipt_id}')='string'
               AND payload_json#>>'{observation_receipt,receipt_id}'=$3
               AND payload_json->'event_replayed'='false'::jsonb
             LIMIT 2",
            &[&tenant, &project, &inbox_id],
        )
        .await?;
    if event_rows.len() != 1 {
        return Ok(false);
    }
    let erow = &event_rows[0];
    let ev_work_id: Option<String> = erow.get(0);
    let ev_ws_id: Option<String> = erow.get(1);
    let ev_actor_id: String = erow.get(16);
    let ev_proj_rev: i64 = erow.get(17);
    let ev_index: i32 = erow.get(18);
    let ev_payload_text: String = erow.get(19);
    let Ok(event_payload) = serde_json::from_str::<Value>(&ev_payload_text) else {
        return Ok(false);
    };
    if ev_index != 0
        || ev_work_id.as_deref() != Some(expected_work_id)
        || ev_ws_id.as_deref() != Some(expected_ws_id.as_str())
        || ev_actor_id != journal_actor_id
        || journal_committed_rev.as_deref() != Some(ev_proj_rev.to_string().as_str())
        || !auth::validate_ingest_observation_data(&event_payload)
        || event_payload.get("observation_receipt") != Some(&receipt)
        || !immutable_observation_fields_match(
            &receipt,
            erow.get::<_, Option<String>>(2).as_deref(),
            erow.get::<_, Option<String>>(3).as_deref(),
            erow.get::<_, Option<String>>(4).as_deref(),
            erow.get::<_, Option<String>>(5).as_deref(),
            erow.get::<_, Option<String>>(6).as_deref(),
            erow.get::<_, Option<String>>(7).as_deref(),
            erow.get::<_, Option<String>>(8).as_deref(),
            erow.get::<_, Option<String>>(9).as_deref(),
            erow.get::<_, Option<String>>(10).as_deref(),
            erow.get::<_, Option<String>>(11).as_deref(),
            erow.get::<_, Option<String>>(12).as_deref(),
            erow.get::<_, bool>(13),
            erow.get::<_, bool>(14),
            erow.get::<_, bool>(15),
        )
        || !auth::verify_originating_ingest_audit(
            tx,
            tenant,
            project,
            &journal_actor_id,
            &journal_client_id,
            &journal_col_req_id,
            ev_proj_rev,
            expected_work_id,
            &expected_ws_id,
            inbox_id,
            journal_source_snapshot.as_deref(),
            &event_payload,
        )
        .await?
    {
        return Ok(false);
    }
    Ok(true)
}

fn slot(record: &DeliveryRecord) -> PgResult<String> {
    hash(&match record {
        DeliveryRecord::ChangeRequest(r) => json!(["change_request", r.provider, r.resource_id]),
        DeliveryRecord::Verification(r) => json!(["verification", r.check]),
        DeliveryRecord::ReviewDecision(r) => json!(["review_reference", r.round_id, r.decision_id]),
        DeliveryRecord::IntegrationRequest(r) => {
            json!(["integration_intent_reference", r.request_id])
        }
        DeliveryRecord::IntegrationObservation(r) => {
            json!(["integration_observation", r.external_reference])
        }
        DeliveryRecord::IntegrationContentProof(r) => {
            json!(["integration_content_proof", r.observation_reference])
        }
        _ => return Err(invalid()),
    })
}

fn normalize(
    envelope: &mut DeliveryEnvelope,
    source: &FactSource,
    recorded_at: u64,
) -> PgResult<()> {
    let provenance = match &mut envelope.record {
        DeliveryRecord::ChangeRequest(r) => Some(&mut r.provenance),
        DeliveryRecord::Verification(r) => Some(&mut r.provenance),
        DeliveryRecord::IntegrationObservation(r) => Some(&mut r.provenance),
        DeliveryRecord::IntegrationContentProof(r) => Some(&mut r.provenance),
        DeliveryRecord::ReviewDecision(_) | DeliveryRecord::IntegrationRequest(_) => None,
        _ => return Err(invalid()),
    };
    if let Some(p) = provenance {
        if &p.source != source {
            return Err(PgError::Forbidden);
        }
        p.recorded_at_unix_ms = recorded_at;
        // Unknown observation time stays unknown; server receipt time is distinct.
    }
    envelope.validate().map_err(|_| invalid())
}

pub(super) fn summary(envelope: &DeliveryEnvelope) -> Value {
    match &envelope.record {
        DeliveryRecord::ChangeRequest(r) => json!({"kind":"change_request","provider":r.provider,
            "resource_id":r.resource_id,"provenance":r.provenance}),
        DeliveryRecord::Verification(r) => {
            json!({"kind":"verification","check":r.check,"run_id":r.run_id,
            "outcome":r.outcome,"provenance":r.provenance})
        }
        DeliveryRecord::ReviewDecision(r) => {
            json!({"kind":"review_reference","round_id":r.round_id,"decision_id":r.decision_id,
            "resolved":false})
        }
        DeliveryRecord::IntegrationRequest(r) => {
            json!({"kind":"integration_intent_reference","request_id":r.request_id,
            "resolved":false})
        }
        DeliveryRecord::IntegrationObservation(r) => {
            json!({"kind":"integration_observation","external_reference":r.external_reference,
            "outcome":r.outcome,"result_revision":r.result_revision,"provenance":r.provenance})
        }
        DeliveryRecord::IntegrationContentProof(r) => {
            json!({"kind":"integration_content_proof","observation_reference":r.observation_reference,
                "request_id":r.request_id,"result_revision":r.result_revision,
                "witness_kind":r.witness.kind(),"provenance":r.provenance})
        }
        _ => json!({"kind":"unsupported"}),
    }
}

impl DeliverySyncStore {
    /// Query, poll and optional webhook wakeups all reconcile through this inbox.
    /// This method consumes a reserved observation, never the notification body itself.
    pub async fn ingest_facts(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: IngestDeliveryFacts,
    ) -> PgResult<Value> {
        bounded(&request)?;
        for id in [&request.inspection_id, &request.event_id] {
            identity(id)?;
        }
        if request.records.is_empty() || request.records.len() > 32 {
            return Err(invalid());
        }
        let mut slots = BTreeSet::new();
        for record in &request.records {
            record.validate().map_err(|_| invalid())?;
            if !slots.insert(slot(&record.record)?) {
                return Err(invalid());
            }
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
        let reserved = tx
            .query_opt(
                "SELECT x.connector_version,x.generation,x.binding_digest,x.source_snapshot_id,
            x.ownership_version,x.coordinator_epoch,x.actor_id,x.client_id,x.authority_binding,
            x.expires_at>clock_timestamp(),c.body_json::text,x.selection_version,
            c.work_id,c.candidate_id,c.candidate_version FROM awr_team.delivery_inspections x
            JOIN awr_team.delivery_candidates c USING(tenant_id,project_id,binding_digest)
            WHERE x.tenant_id=$1 AND x.project_id=$2 AND x.id=$3 AND x.connector_id=$4",
                &[
                    &tenant,
                    &project,
                    &request.inspection_id,
                    &request.connector_id,
                ],
            )
            .await?
            .ok_or(PgError::Forbidden)?;
        if reserved.get::<_, String>(6) != auth.actor_id
            || reserved.get::<_, String>(7) != auth.client_id
            || reserved.get::<_, String>(8) != auth::authority_binding(&auth, set)?
        {
            return Err(PgError::Forbidden);
        }
        if reserved.get::<_, String>(5) != auth.epoch {
            return Err(PgError::EpochChanged);
        }
        if reserved.get::<_, i64>(0) != connector.version {
            return Err(PgError::PreconditionsChanged);
        }
        let reserved_binding_digest: String = reserved.get(2);
        let candidate_text: String = reserved.get(10);
        let cand_work: String = reserved.get(12);
        let cand_id: String = reserved.get(13);
        let cand_ver: String = reserved.get(14);
        let candidate = validate_candidate_row(
            &cand_work,
            &cand_id,
            &cand_ver,
            &reserved_binding_digest,
            &candidate_text,
        )?;
        if cand_work != set.work_id {
            return Err(PgError::SourceDivergence);
        }
        for envelope in &request.records {
            envelope
                .record
                .validate_against(&candidate.binding)
                .map_err(|_| PgError::BindingInvalid)?;
        }
        let input_digest =
            hash(&json!({"inspection_id":request.inspection_id,"records":request.records}))?;
        let op = "delivery.facts.ingest";
        let (request_hash, replayed) = auth::replay(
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
            let obs = result
                .get("data")
                .and_then(|d| d.get("observation_receipt"))
                .ok_or(PgError::SourceDivergence)?;
            if obs.get("connector_id").and_then(Value::as_str)
                != Some(request.connector_id.as_str())
                || obs.get("event_id").and_then(Value::as_str) != Some(request.event_id.as_str())
                || obs.get("inspection_id").and_then(Value::as_str)
                    != Some(request.inspection_id.as_str())
                || obs.get("input_digest").and_then(Value::as_str) != Some(input_digest.as_str())
            {
                return Err(PgError::SourceDivergence);
            }
            tx.commit().await?;
            return Ok(result);
        }
        if let Some(row) = tx
            .query_opt(
                "SELECT i.id,i.input_digest,i.state,i.receipt_json::text,
                        i.inspection_id,x.connector_id,x.generation,x.binding_digest,
                        x.selection_version,x.source_snapshot_id
                 FROM awr_team.delivery_inbox i
                 JOIN awr_team.delivery_inspections x
                   ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
                 WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.connector_id=$3 AND i.event_id=$4",
                &[&tenant, &project, &request.connector_id, &request.event_id],
            )
            .await?
        {
            let existing_inbox_id: String = row.get(0);
            let existing_input_digest: String = row.get(1);
            if existing_input_digest != input_digest {
                return Err(PgError::IdempotencyConflict);
            }
            let existing_state: String = row.get(2);
            let receipt_text: String = row.get(3);
            let existing_insp_id: String = row.get(4);
            let existing_insp_conn: String = row.get(5);
            let existing_insp_gen: i64 = row.get(6);
            let existing_insp_digest: String = row.get(7);
            let existing_insp_sel_ver: i64 = row.get(8);
            let existing_insp_snap: String = row.get(9);
            let receipt: Value =
                serde_json::from_str(&receipt_text).map_err(|_| PgError::SourceDivergence)?;
            if !validate_inbox_receipt_batch_in_tx(
                &tx,
                tenant,
                project,
                &existing_inbox_id,
                &set.work_id,
                &receipt_text,
            )
            .await?
            {
                return Err(PgError::SourceDivergence);
            }
            let fact_rows = tx
                .query(
                    "SELECT id,slot,envelope_json::text FROM awr_team.delivery_facts
                     WHERE tenant_id=$1 AND project_id=$2 AND inbox_id=$3 ORDER BY id",
                    &[&tenant, &project, &existing_inbox_id],
                )
                .await?;
            let receipt_fact_ids: Vec<&str> = receipt
                .get("fact_ids")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .map(|v| v.as_str().filter(|s| !s.trim().is_empty()))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or(PgError::SourceDivergence)?;
            let recorded_at = receipt
                .get("recorded_at_unix_ms")
                .and_then(Value::as_u64)
                .filter(|&ms| ms > 0)
                .ok_or(PgError::SourceDivergence)?;
            let listed_ids: BTreeSet<&str> = receipt_fact_ids.iter().copied().collect();
            if existing_insp_id != request.inspection_id
                || !matches!(existing_state.as_str(), "applied" | "superseded")
                || receipt_fact_ids.is_empty()
                || receipt_fact_ids.len() != request.records.len()
                || listed_ids.len() != receipt_fact_ids.len()
            {
                return Err(PgError::SourceDivergence);
            }
            let mut stored_by_id = std::collections::HashMap::with_capacity(receipt_fact_ids.len());
            for frow in fact_rows {
                let fid: String = frow.get(0);
                if !listed_ids.contains(fid.as_str()) {
                    // Valid nonmatching supplemental proofs were already verified by
                    // `validate_inbox_receipt_batch_in_tx` above.
                    continue;
                }
                let fslot: String = frow.get(1);
                let fenv_text: String = frow.get(2);
                let fenv: DeliveryEnvelope =
                    serde_json::from_str(&fenv_text).map_err(|_| PgError::SourceDivergence)?;
                if fenv.validate().is_err()
                    || !validate_inbox_fact(&InboxFactValidation {
                        inbox_id: &existing_inbox_id,
                        inbox_connector_id: &request.connector_id,
                        inbox_event_id: &request.event_id,
                        inbox_input_digest: &existing_input_digest,
                        inbox_state: &existing_state,
                        inspection_id: &existing_insp_id,
                        inspection_connector_id: &existing_insp_conn,
                        inspection_generation: existing_insp_gen,
                        inspection_binding_digest: &existing_insp_digest,
                        inspection_selection_version: existing_insp_sel_ver,
                        inspection_source_snapshot_id: &existing_insp_snap,
                        receipt_text: &receipt_text,
                        fact_id: &fid,
                        fact_slot: &fslot,
                        envelope: &fenv,
                        expected_fact_source: Some(connector.source.as_str()),
                        head_connector_id: None,
                        head_slot: None,
                        head_generation: None,
                        require_applied: false,
                        allow_string_recorded_at: false,
                    })
                {
                    return Err(PgError::SourceDivergence);
                }
                let fenv_val =
                    serde_json::to_value(&fenv).map_err(|_| PgError::SourceDivergence)?;
                stored_by_id.insert(fid, (fslot, fenv_val));
            }
            let mut expected_records = request.records.clone();
            for record in &mut expected_records {
                normalize(record, &connector.source, recorded_at)?;
            }
            for (fid, expected_env) in receipt_fact_ids.iter().zip(&expected_records) {
                let Some((stored_slot, stored_env_val)) = stored_by_id.get(*fid) else {
                    return Err(PgError::SourceDivergence);
                };
                let expected_slot = slot(&expected_env.record)?;
                let expected_env_val =
                    serde_json::to_value(expected_env).map_err(|_| PgError::SourceDivergence)?;
                if stored_slot != &expected_slot || stored_env_val != &expected_env_val {
                    return Err(PgError::SourceDivergence);
                }
            }
            let result = auth::finish(
                &tx,
                tenant,
                project,
                &auth,
                set,
                op,
                &request.request_id,
                &request_hash,
                json!({"event_replayed":true,"observation_receipt":receipt}),
            )
            .await?;
            tx.commit().await?;
            return Ok(result);
        }
        // A reservation may precede publication preparation. Defer new facts,
        // while preserving original request/event replays above, until the
        // pending source effect is settled under the same project writer lock.
        snapshots::require_source_publication_settled(&tx, tenant, project, set).await?;
        let generation: i64 = reserved.get(1);
        let binding_digest: String = reserved.get(2);
        let source_snapshot: String = reserved.get(3);
        let ownership: i64 = reserved.get(4);
        let selection_version: i64 = reserved.get(11);
        let selected = snapshots::selection(&tx, tenant, project, &set.work_id).await?;
        let current = generation == connector.generation
            && reserved.get::<_, bool>(9)
            && source_snapshot == auth.snapshot
            && ownership == version(&set.ownership_version)?
            && selected.as_ref().is_some_and(|s| {
                s.1 == binding_digest
                    && s.2 == auth.snapshot
                    && s.3 == ownership
                    && s.4
                    && s.5 == selection_version
            })
            && candidate.binding.contract_hash == set.contract_hash;
        let state = if current { "applied" } else { "superseded" };
        let at: i64 = tx
            .query_one(
                "SELECT (EXTRACT(EPOCH FROM clock_timestamp())*1000)::bigint",
                &[],
            )
            .await?
            .get(0);
        let mut records = request.records.clone();
        for record in &mut records {
            normalize(record, &connector.source, at as u64)?;
        }
        let inbox_id = crate::tx::new_id();
        let notification_id = crate::tx::new_id();
        let fact_ids: Vec<_> = records.iter().map(|_| crate::tx::new_id()).collect();
        let receipt = json!({"receipt_id":inbox_id,"connector_id":request.connector_id,"event_id":request.event_id,
            "input_digest":input_digest,"inspection_id":request.inspection_id,"generation":generation.to_string(),
            "candidate_digest":binding_digest,"selection_version":selection_version.to_string(),"source_snapshot_id":source_snapshot,"state":state,
            "fact_source":connector.source,"recorded_at_unix_ms":at,"fact_ids":fact_ids,"notification_id":notification_id,
            "acceptance_ready":false,"source_synchronized":false});
        tx.execute("INSERT INTO awr_team.delivery_inbox(tenant_id,project_id,id,connector_id,event_id,inspection_id,input_digest,state,receipt_json)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            &[&tenant,&project,&inbox_id,&request.connector_id,&request.event_id,&request.inspection_id,&input_digest,&state,&receipt]).await?;
        for (record, id) in records.iter().zip(&fact_ids) {
            let slot = slot(&record.record)?;
            tx.execute("INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json) VALUES($1,$2,$3,$4,$5,$6)",
                &[&tenant,&project,&id,&inbox_id,&slot,&json!(record)]).await?;
            if current {
                let updated = tx.execute("INSERT INTO awr_team.delivery_fact_heads(tenant_id,project_id,connector_id,work_id,slot,generation,fact_id)
                    VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(tenant_id,project_id,connector_id,slot) DO UPDATE
                    SET generation=EXCLUDED.generation,fact_id=EXCLUDED.fact_id WHERE awr_team.delivery_fact_heads.generation<EXCLUDED.generation",
                    &[&tenant,&project,&request.connector_id,&set.work_id,&slot,&generation,&id]).await?;
                if updated != 1 {
                    return Err(PgError::IdempotencyConflict);
                }
            }
        }
        tx.execute("INSERT INTO awr_team.delivery_notifications(tenant_id,project_id,id,inbox_id,work_id,state) VALUES($1,$2,$3,$4,$5,$6)",
            &[&tenant,&project,&notification_id,&inbox_id,&set.work_id,&if current {"pending"} else {"superseded"}]).await?;
        if current {
            pump::enqueue(
                &tx,
                tenant,
                project,
                &notification_id,
                &request,
                connector.version,
                generation,
                &binding_digest,
                selection_version,
            )
            .await?;
        }
        let result = auth::finish(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &request_hash,
            json!({"event_replayed":false,"observation_receipt":receipt}),
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }
}
