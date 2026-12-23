use super::*;
use crate::workstream_auth::{
    CommandAuthPhase, CredentialReference, ReaderAuthority, authenticate_writer,
    authenticate_writer_reference, authorize_command,
};
use awr_core::WorkstreamAction;
use awr_team::{Action, delivery::CandidateBinding};
use serde_json::json;
use tokio_postgres::Transaction;

pub(super) async fn admit(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    bearer: &str,
    set: &DeliveryReadSet,
    action: Action,
    session: Option<&str>,
) -> PgResult<ReaderAuthority> {
    bounded(set)?;
    identity(&set.work_id)?;
    identity(&set.coordinator_epoch)?;
    identity(&set.source_snapshot_id)?;
    digest(&set.contract_hash)?;
    let auth = authenticate_writer(tx, tenant, project, bearer).await?;
    admit_authority(tx, tenant, project, auth, set, action, session).await
}

pub(super) async fn admit_reference(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    reference: &CredentialReference,
    set: &DeliveryReadSet,
    action: Action,
    session: Option<&str>,
) -> PgResult<ReaderAuthority> {
    bounded(set)?;
    identity(&set.work_id)?;
    identity(&set.coordinator_epoch)?;
    identity(&set.source_snapshot_id)?;
    digest(&set.contract_hash)?;
    let auth = authenticate_writer_reference(tx, tenant, project, reference).await?;
    admit_authority(tx, tenant, project, auth, set, action, session).await
}

async fn admit_authority(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    mut auth: ReaderAuthority,
    set: &DeliveryReadSet,
    action: Action,
    session: Option<&str>,
) -> PgResult<ReaderAuthority> {
    if action == Action::AccessManageProject {
        if !matches!(auth.actor_kind.as_str(), "human" | "system") {
            return Err(PgError::Forbidden);
        }
        crate::delegation_auth::authorize_project_action(tx, &mut auth, project, action).await?;
        auth.access
            .authorize(&auth.catalog, set.workstream_id, WorkstreamAction::Manage)?;
    } else {
        let op = match action {
            Action::DeliverySubmitAndRequestReview => "delivery.register_pr",
            Action::DeliveryFinalize => "delivery.finalize",
            Action::WorkAssign => "delivery.route.reuse",
            _ => return Err(PgError::Forbidden),
        };
        crate::delegation_auth::resolve_agent_delegation(
            tx,
            &mut auth,
            project,
            Some(&set.work_id),
            session,
            Some(action),
            now_ms(),
        )
        .await?;
        authorize_command(
            &auth,
            set.workstream_id,
            &set.work_id,
            op,
            CommandAuthPhase::Effect,
        )?;
    }
    let (binding, ownership) =
        crate::workstream_read::work_binding(tx, tenant, project, &auth, &set.work_id).await?;
    if binding.workstream_id != set.workstream_id {
        return Err(PgError::Forbidden);
    }
    if auth.project_status != "active" {
        return Err(PgError::ProjectNotAvailable);
    }
    if auth.epoch != set.coordinator_epoch {
        return Err(PgError::EpochChanged);
    }
    if auth.snapshot != set.source_snapshot_id
        || ownership != version(&set.ownership_version)?
        || auth.catalog.get(set.workstream_id)?.authority_version
            != version(&set.authority_version)? as u64
    {
        return Err(PgError::PreconditionsChanged);
    }
    let row = tx
        .query_opt(
            "SELECT contract_json::text,contract_hash FROM awr_team.work_contracts
        WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &auth.snapshot, &set.work_id],
        )
        .await?
        .ok_or(PgError::SourceDivergence)?;
    let contract_text: String = row.get(0);
    let contract: awr_team::WorkContract =
        serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
    let actual: String = row.get(1);
    if contract.work_id.as_str() != set.work_id
        || contract.hash().map_err(|_| PgError::SourceDivergence)? != actual
    {
        return Err(PgError::SourceDivergence);
    }
    if actual != set.contract_hash {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(auth)
}

pub(super) fn bind_candidate(
    tenant: &str,
    project: &str,
    set: &DeliveryReadSet,
    binding: &CandidateBinding,
) -> PgResult<()> {
    binding.validate().map_err(|_| invalid())?;
    if binding.tenant_id.as_str() != tenant
        || binding.project_id.as_str() != project
        || binding.scope_id.as_str() != "main"
        || binding.workstream_id != set.workstream_id.to_string()
        || binding.work_id.as_str() != set.work_id
        || binding.contract_hash != set.contract_hash
    {
        return Err(PgError::BindingInvalid);
    }
    Ok(())
}

pub(super) fn authority_binding(auth: &ReaderAuthority, set: &DeliveryReadSet) -> PgResult<String> {
    hash(&json!({"subject":auth.binding,"grants":auth.grant_versions,
        "delegation":auth.delegation_id,"actions":auth.delegated_actions,
        "authority_version":set.authority_version}))
}

pub(super) async fn require_executor(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request: &SelectDeliveryCandidate,
) -> PgResult<()> {
    for value in [&request.session_id, &request.claim_id] {
        identity(value)?;
    }
    version(&request.fence)?;
    version(&request.lease_version)?;
    crate::responsibility::lock_transition_keys(
        tx,
        tenant,
        project,
        &request.read_set.work_id,
        &[],
    )
    .await?;
    crate::lock_works_sorted(
        tx,
        tenant,
        project,
        "main",
        &[request.read_set.work_id.clone()],
    )
    .await?;
    crate::workstream_command::task_intake::require_enabled(
        tx,
        tenant,
        project,
        auth,
        &request.read_set.work_id,
    )
    .await?;
    let set = &request.read_set;
    let command = crate::WorkstreamCommand {
        protocol_version: 1,
        request_id: request.request_id.clone(),
        op: "delivery.register_pr".into(),
        work_id: set.work_id.clone(),
        workstream_id: set.workstream_id,
        coordinator_epoch: set.coordinator_epoch.clone(),
        expected_project_revision: auth.revision.to_string(),
        expected_authority_version: set.authority_version.clone(),
        expected_ownership_version: set.ownership_version.clone(),
        expected_contract_hash: set.contract_hash.clone(),
        args: json!({}),
    };
    crate::workstream_command::task_intake::require_executor(tx, tenant, project, auth, &command)
        .await?;
    let actual =
        crate::workstream_command::task_intake::actor_instance(tx, tenant, project, auth).await?;
    let responsibility = crate::responsibility::current(tx, tenant, project, &set.work_id).await?;
    if responsibility.current_executor.as_ref() != Some(&actual) {
        return Err(PgError::ClaimHeld);
    }
    let claim = crate::workstream_command::claims::inspect(
        tx,
        tenant,
        project,
        auth,
        &set.work_id,
        &set.workstream_id.to_string(),
        version(&set.ownership_version)?,
        &request.claim_id,
        Some(&request.session_id),
    )
    .await?;
    if claim["owned_by_client"] != true {
        return Err(PgError::Forbidden);
    }
    if claim["fence"] != request.fence {
        return Err(PgError::StaleFence);
    }
    if claim["lease_version"] != request.lease_version {
        return Err(PgError::PreconditionsChanged);
    }
    if claim["lease_live"] != true {
        return Err(PgError::LeaseExpired);
    }
    Ok(())
}

pub(super) fn request_hash<T: Serialize>(
    tenant: &str,
    project: &str,
    actor_id: &str,
    client_id: &str,
    op: &str,
    request: &T,
) -> PgResult<String> {
    hash(&json!({
        "protocol": "awr-delivery-sync-v1",
        "op": op,
        "request": request,
        "tenant": tenant,
        "project": project,
        "actor": actor_id,
        "client": client_id,
    }))
}

pub(super) async fn replay<T: Serialize>(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
    op: &str,
    request_id: &str,
    request: &T,
) -> PgResult<(String, Option<Value>)> {
    identity(request_id)?;
    bounded(request)?;
    let request_hash = request_hash(
        tenant,
        project,
        &auth.actor_id,
        &auth.client_id,
        op,
        request,
    )?;
    let row = tx
        .query_opt(
            "SELECT request_hash,result_json::text FROM awr_team.delivery_sync_requests
        WHERE tenant_id=$1 AND project_id=$2 AND actor_id=$3 AND client_id=$4 AND request_id=$5",
            &[
                &tenant,
                &project,
                &auth.actor_id,
                &auth.client_id,
                &request_id,
            ],
        )
        .await?;
    if let Some(row) = row {
        if row.get::<_, String>(0) != request_hash {
            return Err(PgError::IdempotencyConflict);
        }
        let result_text: String = row.get(1);
        let mut result: Value =
            serde_json::from_str(&result_text).map_err(|_| PgError::SourceDivergence)?;
        let expected_ws = set.workstream_id.to_string();
        let verified_data = validate_committed_receipt_inner(
            tx,
            tenant,
            project,
            auth,
            request_id,
            &result,
            Some(op),
            &set.work_id,
            Some(expected_ws.as_str()),
            Some(set.source_snapshot_id.as_str()),
            PgError::SourceDivergence,
        )
        .await?;
        let Some(obj) = result.as_object_mut() else {
            return Err(PgError::SourceDivergence);
        };
        if let Some(canonical_data) = verified_data {
            obj.insert("data".into(), canonical_data);
        }
        obj.insert("replayed".into(), Value::Bool(true));
        return Ok((request_hash, Some(result)));
    }
    let _ = preflight_commit_slot(tx, tenant, project, auth, request_id).await?;
    Ok((request_hash, None))
}

pub(super) async fn preflight_derived_write(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request_id: &str,
    request_hash: &str,
) -> PgResult<()> {
    identity(request_id)?;
    if let Some(row) = tx
        .query_opt(
            "SELECT request_hash FROM awr_team.delivery_sync_requests
             WHERE tenant_id=$1 AND project_id=$2 AND actor_id=$3 AND client_id=$4 AND request_id=$5",
            &[
                &tenant,
                &project,
                &auth.actor_id,
                &auth.client_id,
                &request_id,
            ],
        )
        .await?
    {
        return Err(if row.get::<_, String>(0) != request_hash {
            PgError::IdempotencyConflict
        } else {
            PgError::SourceDivergence
        });
    }
    let _ = preflight_commit_slot(tx, tenant, project, auth, request_id).await?;
    Ok(())
}

pub(super) fn validate_ingest_observation_data(data: &Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    if obj.len() != 2 || obj.get("event_replayed").and_then(Value::as_bool).is_none() {
        return false;
    }
    let Some(obs) = obj.get("observation_receipt").and_then(Value::as_object) else {
        return false;
    };
    let id_ok = |key: &str| {
        obs.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| identity(s).is_ok())
    };
    let digest_ok = |key: &str| {
        obs.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| digest(s).is_ok())
    };
    let pos_i64_ok = |key: &str| {
        obs.get(key)
            .and_then(Value::as_str)
            .and_then(crate::workstream_command::executions::settlement::canonical_positive_i64)
            .is_some()
    };
    let state_ok = obs
        .get("state")
        .and_then(Value::as_str)
        .is_some_and(|s| matches!(s, "applied" | "superseded"));
    let fact_source_ok = obs
        .get("fact_source")
        .and_then(Value::as_str)
        .is_some_and(|s| {
            matches!(
                s,
                "caller_declared" | "operator_recorded" | "adapter_observation"
            )
        });
    let recorded_at_ok = obs
        .get("recorded_at_unix_ms")
        .and_then(Value::as_i64)
        .is_some_and(|ms| (1..=9_007_199_254_740_991).contains(&ms));
    let fact_ids_ok = obs
        .get("fact_ids")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            let mut seen = std::collections::BTreeSet::new();
            !arr.is_empty()
                && arr.len() <= 32
                && arr.iter().all(|v| {
                    v.as_str()
                        .is_some_and(|s| identity(s).is_ok() && seen.insert(s))
                })
        });
    id_ok("receipt_id")
        && id_ok("connector_id")
        && id_ok("event_id")
        && digest_ok("input_digest")
        && id_ok("inspection_id")
        && pos_i64_ok("generation")
        && digest_ok("candidate_digest")
        && pos_i64_ok("selection_version")
        && id_ok("source_snapshot_id")
        && state_ok
        && fact_source_ok
        && recorded_at_ok
        && fact_ids_ok
        && id_ok("notification_id")
        && obs.get("acceptance_ready") == Some(&Value::Bool(false))
        && obs.get("source_synchronized") == Some(&Value::Bool(false))
}

async fn canonical_ingest_matches_inbox(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    canonical: &Value,
) -> PgResult<bool> {
    let Some(obs) = canonical
        .get("observation_receipt")
        .and_then(Value::as_object)
    else {
        return Ok(false);
    };
    let Some(receipt_id) = obs.get("receipt_id").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Some(row) = tx
        .query_opt(
            "SELECT connector_id, event_id, inspection_id, input_digest, state, receipt_json::text
             FROM awr_team.delivery_inbox
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &receipt_id],
        )
        .await?
    else {
        return Ok(false);
    };
    let col_conn: String = row.get(0);
    let col_ev: String = row.get(1);
    let col_insp: String = row.get(2);
    let col_in: String = row.get(3);
    let col_state: String = row.get(4);
    let inbox_text: String = row.get(5);
    let Ok(inbox_val) = serde_json::from_str::<Value>(&inbox_text) else {
        return Ok(false);
    };
    let Some(inbox_obj) = inbox_val.as_object() else {
        return Ok(false);
    };
    if obs.get("connector_id").and_then(Value::as_str) != Some(col_conn.as_str())
        || obs.get("event_id").and_then(Value::as_str) != Some(col_ev.as_str())
        || obs.get("inspection_id").and_then(Value::as_str) != Some(col_insp.as_str())
        || obs.get("input_digest").and_then(Value::as_str) != Some(col_in.as_str())
        || obs.get("state").and_then(Value::as_str) != Some(col_state.as_str())
    {
        return Ok(false);
    }
    const CANONICAL_OBSERVATION_KEYS: &[&str] = &[
        "receipt_id",
        "connector_id",
        "event_id",
        "input_digest",
        "inspection_id",
        "generation",
        "candidate_digest",
        "selection_version",
        "source_snapshot_id",
        "state",
        "fact_source",
        "recorded_at_unix_ms",
        "fact_ids",
        "notification_id",
        "acceptance_ready",
        "source_synchronized",
    ];
    Ok(CANONICAL_OBSERVATION_KEYS
        .iter()
        .all(|k| obs.get(*k) == inbox_obj.get(*k)))
}

#[allow(clippy::too_many_arguments)]
async fn source_snapshot_valid_at_revision(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    committed_rev: i64,
    active_snapshot: &str,
    work_id: &str,
    workstream_id: &str,
    receipt_snapshot: &str,
) -> PgResult<bool> {
    let same_rev_activation: bool = tx
        .query_one(
            "SELECT EXISTS(
                 SELECT 1 FROM awr_team.events
                 WHERE tenant_id=$1 AND project_id=$2
                   AND event_type='source.activated'
                   AND project_revision = $3
             )",
            &[&tenant, &project, &committed_rev],
        )
        .await?
        .get(0);
    if same_rev_activation {
        return Ok(false);
    }
    let prior_rows = tx
        .query(
            "SELECT event_index,
                    CASE WHEN jsonb_typeof(payload_json->'snapshot_id')='string'
                         THEN payload_json->>'snapshot_id' ELSE NULL END
             FROM awr_team.events
             WHERE tenant_id=$1 AND project_id=$2
               AND event_type='source.activated'
               AND project_revision = (
                   SELECT MAX(project_revision)
                   FROM awr_team.events
                   WHERE tenant_id=$1 AND project_id=$2
                     AND event_type='source.activated'
                     AND project_revision < $3
               )
             LIMIT 2",
            &[&tenant, &project, &committed_rev],
        )
        .await?;
    if prior_rows.len() > 1 {
        return Ok(false);
    }
    let prior_activation = match prior_rows.first() {
        Some(row) => {
            if row.get::<_, i32>(0) != 0 {
                return Ok(false);
            }
            Some(row.get::<_, Option<String>>(1))
        }
        None => None,
    };
    let next_rows = tx
        .query(
            "SELECT event_index,
                    CASE WHEN jsonb_typeof(payload_json->'previous_snapshot_id')='string'
                         THEN payload_json->>'previous_snapshot_id' ELSE NULL END
             FROM awr_team.events
             WHERE tenant_id=$1 AND project_id=$2
               AND event_type='source.activated'
               AND project_revision = (
                   SELECT MIN(project_revision)
                   FROM awr_team.events
                   WHERE tenant_id=$1 AND project_id=$2
                     AND event_type='source.activated'
                     AND project_revision > $3
               )
             LIMIT 2",
            &[&tenant, &project, &committed_rev],
        )
        .await?;
    if next_rows.len() > 1 {
        return Ok(false);
    }
    let next_activation = match next_rows.first() {
        Some(row) => {
            if row.get::<_, i32>(0) != 0 {
                return Ok(false);
            }
            Some(row.get::<_, Option<String>>(1))
        }
        None => None,
    };
    let snapshot_active_at_commit = match (prior_activation, next_activation) {
        (Some(prior), Some(next)) => {
            prior.as_deref() == Some(receipt_snapshot) && next.as_deref() == Some(receipt_snapshot)
        }
        (Some(prior), None) => {
            prior.as_deref() == Some(receipt_snapshot) && receipt_snapshot == active_snapshot
        }
        (None, Some(next)) => next.as_deref() == Some(receipt_snapshot),
        (None, None) => receipt_snapshot == active_snapshot,
    };
    if !snapshot_active_at_commit {
        return Ok(false);
    }
    let Some(ownership_row) = tx
        .query_opt(
            "SELECT workstream_id
             FROM awr_team.workstream_snapshot_ownership
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND work_id=$4",
            &[&tenant, &project, &receipt_snapshot, &work_id],
        )
        .await?
    else {
        return Ok(false);
    };
    Ok(ownership_row.get::<_, String>(0) == workstream_id)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_originating_ingest_audit(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    actor_id: &str,
    client_id: &str,
    request_id: &str,
    committed_rev: i64,
    work_id: &str,
    workstream_id: &str,
    inbox_id: &str,
    source_snapshot_id: Option<&str>,
    event_payload: &Value,
) -> PgResult<bool> {
    let Some(expected_snapshot) = source_snapshot_id else {
        return Ok(false);
    };
    let Some(project_row) = tx
        .query_opt(
            "SELECT project_revision, active_snapshot_id
             FROM awr_team.projects
             WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &project],
        )
        .await?
    else {
        return Ok(false);
    };
    let current_project_rev: i64 = project_row.get(0);
    let Some(active_snapshot): Option<String> = project_row.get(1) else {
        return Ok(false);
    };
    if committed_rev < 1
        || committed_rev > crate::workstream_command::executions::settlement::MAX_RECEIPT_VERSION
        || committed_rev > current_project_rev
    {
        return Ok(false);
    }
    let duplicate_journal_rev: bool = tx
        .query_one(
            "SELECT EXISTS(
                 SELECT 1
                 FROM awr_team.delivery_sync_requests
                 WHERE tenant_id=$1 AND project_id=$2
                   AND NOT (actor_id=$3 AND client_id=$4 AND request_id=$5)
                   AND jsonb_typeof(result_json)='object'
                   AND result_json->>'committed_project_revision' ~ '^[1-9][0-9]{0,17}$'
                   AND (result_json->>'committed_project_revision')::bigint = $6
             )",
            &[
                &tenant,
                &project,
                &actor_id,
                &client_id,
                &request_id,
                &committed_rev,
            ],
        )
        .await?
        .get(0);
    if duplicate_journal_rev {
        return Ok(false);
    }
    if !source_snapshot_valid_at_revision(
        tx,
        tenant,
        project,
        committed_rev,
        &active_snapshot,
        work_id,
        workstream_id,
        expected_snapshot,
    )
    .await?
    {
        return Ok(false);
    }
    let audit_rows = tx
        .query(
            "SELECT id, action, result, work_id, target_id, source_version, digest, summary_json::text
             FROM awr_team.ops_audit_records
             WHERE tenant_id=$1 AND project_id=$2
               AND category='delivery'
               AND action = ANY($3)
               AND actor_id=$4 AND client_id=$5 AND request_id=$6",
            &[
                &tenant,
                &project,
                &DELIVERY_SYNC_OPS,
                &actor_id,
                &client_id,
                &request_id,
            ],
        )
        .await?;
    if audit_rows.len() != 1 {
        return Ok(false);
    }
    let audit = &audit_rows[0];
    let audit_id: String = audit.get(0);
    let audit_action: String = audit.get(1);
    let audit_result: String = audit.get(2);
    let audit_work: Option<String> = audit.get(3);
    let audit_target_id: Option<String> = audit.get(4);
    let audit_source_version: Option<String> = audit.get(5);
    let audit_digest: Option<String> = audit.get(6);
    let audit_summary_text: String = audit.get(7);
    let Ok(mut audit_summary) = serde_json::from_str::<Value>(&audit_summary_text) else {
        return Ok(false);
    };
    let Some(audit_obj) = audit_summary.as_object_mut() else {
        return Ok(false);
    };
    let audit_rev_ok = match audit_obj.remove("committed_project_revision") {
        Some(Value::String(s)) => s == committed_rev.to_string(),
        Some(_) => false,
        None => true,
    };
    if audit_action != "delivery.facts.ingest"
        || audit_result != "committed"
        || audit_work.as_deref() != Some(work_id)
        || audit_target_id.as_deref() != Some(inbox_id)
        || audit_source_version.as_deref() != Some(expected_snapshot)
        || !audit_rev_ok
    {
        return Ok(false);
    }
    let duplicate_audit_rev: bool = tx
        .query_one(
            "SELECT EXISTS(
                 SELECT 1 FROM awr_team.ops_audit_records
                 WHERE tenant_id=$1 AND project_id=$2
                   AND category='delivery'
                   AND action = ANY($3)
                   AND id <> $4
                   AND summary_json ? 'committed_project_revision'
                   AND jsonb_typeof(summary_json->'committed_project_revision')='string'
                   AND summary_json->>'committed_project_revision' ~ '^[1-9][0-9]{0,17}$'
                   AND (summary_json->>'committed_project_revision')::bigint = $5
             )",
            &[
                &tenant,
                &project,
                &DELIVERY_SYNC_OPS,
                &audit_id,
                &committed_rev,
            ],
        )
        .await?
        .get(0);
    if duplicate_audit_rev {
        return Ok(false);
    }
    Ok(
        audit_digest.as_deref() == Some(crate::digest_of(event_payload).as_str())
            && audit_summary == crate::ops_audit::redact_summary(event_payload.clone()),
    )
}

async fn preflight_commit_slot(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request_id: &str,
) -> PgResult<i64> {
    let prior_audit_exists: bool = tx
        .query_one(
            "SELECT EXISTS(
                 SELECT 1 FROM awr_team.ops_audit_records
                 WHERE tenant_id=$1 AND project_id=$2
                   AND category='delivery'
                   AND action = ANY($3)
                   AND actor_id=$4 AND client_id=$5 AND request_id=$6
             )",
            &[
                &tenant,
                &project,
                &DELIVERY_SYNC_OPS,
                &auth.actor_id,
                &auth.client_id,
                &request_id,
            ],
        )
        .await?
        .get(0);
    if prior_audit_exists {
        return Err(PgError::SourceDivergence);
    }
    let next = auth
        .revision
        .checked_add(1)
        .filter(|&v| v <= crate::workstream_command::executions::settlement::MAX_RECEIPT_VERSION)
        .ok_or(PgError::PreconditionsChanged)?;
    let next_revision_occupied: bool = tx
        .query_one(
            "SELECT EXISTS(
                 SELECT 1 FROM awr_team.ops_audit_records
                 WHERE tenant_id=$1 AND project_id=$2
                   AND category='delivery'
                   AND action = ANY($3)
                   AND summary_json ? 'committed_project_revision'
                   AND jsonb_typeof(summary_json->'committed_project_revision')='string'
                   AND summary_json->>'committed_project_revision' ~ '^[1-9][0-9]{0,17}$'
                   AND (summary_json->>'committed_project_revision')::bigint = $4
             )
             OR EXISTS(
                 SELECT 1 FROM awr_team.delivery_sync_requests
                 WHERE tenant_id=$1 AND project_id=$2
                   AND jsonb_typeof(result_json)='object'
                   AND result_json->>'committed_project_revision' ~ '^[1-9][0-9]{0,17}$'
                   AND (result_json->>'committed_project_revision')::bigint = $4
             )
             OR EXISTS(
                 SELECT 1 FROM awr_team.events
                 WHERE tenant_id=$1 AND project_id=$2
                   AND project_revision = $4
             )",
            &[&tenant, &project, &DELIVERY_SYNC_OPS, &next],
        )
        .await?
        .get(0);
    if next_revision_occupied {
        return Err(PgError::SourceDivergence);
    }
    Ok(next)
}

const DELIVERY_SYNC_OPS: &[&str] = &[
    "delivery.facts.ingest",
    "delivery.candidate.select",
    "delivery.connector.configure",
    "delivery.inspection.reserve",
    "delivery.integration.inspection.reserve",
    "delivery.integration.prepare",
    "delivery.integration.lease",
    "delivery.integration.dispatch",
    "delivery.integration.confirm",
    "delivery.integration.reject_prepared",
    "delivery.source.prepare",
    "delivery.source.renew",
    "delivery.source.write",
    "delivery.source.confirm",
    "delivery.source.abandon",
    "delivery.pump.claim",
    "delivery.pump.refresh",
    "delivery.pump.defer",
    "delivery.route.configure",
    "delivery.route.reuse",
];

fn non_empty_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

#[derive(Debug, PartialEq, Eq)]
enum OpPayloadIdentity<'a> {
    FactsIngest {
        replayed: bool,
        receipt_id: &'a str,
    },
    CandidateSelect {
        candidate_digest: &'a str,
        selection_version: &'a str,
    },
    ConnectorConfigure {
        connector_id: &'a str,
        connector_version: &'a str,
    },
    InspectionReserve {
        inspection_id: &'a str,
        generation: &'a str,
    },
    IntegrationPrepare {
        integration_id: &'a str,
        eligibility_digest: &'a str,
    },
    IntegrationLease {
        integration_id: &'a str,
        lease_id: &'a str,
    },
    IntegrationDispatch {
        integration_id: &'a str,
        lease_id: &'a str,
        eligibility_digest: &'a str,
    },
    IntegrationConfirm {
        integration_id: &'a str,
        fact_id: &'a str,
    },
    IntegrationRejectPrepared {
        integration_id: &'a str,
        state: &'a str,
    },
    SourcePublication {
        publication_id: &'a str,
        fence: &'a str,
        phase: &'a str,
    },
    PumpIntent {
        intent_id: &'a str,
        fence: &'a str,
    },
    RouteConfigure {
        template_id: &'a str,
        template_version: &'a str,
    },
    RouteReuse {
        template_id: &'a str,
        template_version: &'a str,
        connector_id: &'a str,
    },
}

fn op_payload_identity<'a>(op: &str, data: &'a Value) -> Option<OpPayloadIdentity<'a>> {
    if !data.is_object() {
        return None;
    }
    match op {
        "delivery.facts.ingest" => {
            let replayed = data.get("event_replayed")?.as_bool()?;
            let receipt = data.get("observation_receipt")?;
            if !receipt.is_object() {
                return None;
            }
            let receipt_id = non_empty_str(receipt, "receipt_id")?;
            Some(OpPayloadIdentity::FactsIngest {
                replayed,
                receipt_id,
            })
        }
        "delivery.candidate.select" => Some(OpPayloadIdentity::CandidateSelect {
            candidate_digest: non_empty_str(data, "candidate_digest")?,
            selection_version: non_empty_str(data, "selection_version")?,
        }),
        "delivery.connector.configure" => Some(OpPayloadIdentity::ConnectorConfigure {
            connector_id: non_empty_str(data, "connector_id")?,
            connector_version: non_empty_str(data, "connector_version")?,
        }),
        "delivery.inspection.reserve" | "delivery.integration.inspection.reserve" => {
            Some(OpPayloadIdentity::InspectionReserve {
                inspection_id: non_empty_str(data, "inspection_id")?,
                generation: non_empty_str(data, "generation")?,
            })
        }
        "delivery.integration.prepare" => Some(OpPayloadIdentity::IntegrationPrepare {
            integration_id: non_empty_str(data, "integration_id")?,
            eligibility_digest: non_empty_str(data, "eligibility_digest")?,
        }),
        "delivery.integration.lease" => Some(OpPayloadIdentity::IntegrationLease {
            integration_id: non_empty_str(data, "integration_id")?,
            lease_id: non_empty_str(data, "lease_id")?,
        }),
        "delivery.integration.dispatch" => Some(OpPayloadIdentity::IntegrationDispatch {
            integration_id: non_empty_str(data, "integration_id")?,
            lease_id: non_empty_str(data, "lease_id")?,
            eligibility_digest: non_empty_str(data, "eligibility_digest")?,
        }),
        "delivery.integration.confirm" => Some(OpPayloadIdentity::IntegrationConfirm {
            integration_id: non_empty_str(data, "integration_id")?,
            fact_id: non_empty_str(data, "fact_id")?,
        }),
        "delivery.integration.reject_prepared" => {
            Some(OpPayloadIdentity::IntegrationRejectPrepared {
                integration_id: non_empty_str(data, "integration_id")?,
                state: non_empty_str(data, "state")?,
            })
        }
        "delivery.source.prepare"
        | "delivery.source.renew"
        | "delivery.source.write"
        | "delivery.source.confirm"
        | "delivery.source.abandon" => Some(OpPayloadIdentity::SourcePublication {
            publication_id: non_empty_str(data, "publication_id")?,
            fence: non_empty_str(data, "fence")?,
            phase: non_empty_str(data, "phase")?,
        }),
        "delivery.pump.claim" | "delivery.pump.refresh" | "delivery.pump.defer" => {
            Some(OpPayloadIdentity::PumpIntent {
                intent_id: non_empty_str(data, "intent_id")?,
                fence: non_empty_str(data, "fence")?,
            })
        }
        "delivery.route.configure" => Some(OpPayloadIdentity::RouteConfigure {
            template_id: non_empty_str(data, "template_id")?,
            template_version: non_empty_str(data, "template_version")?,
        }),
        "delivery.route.reuse" => Some(OpPayloadIdentity::RouteReuse {
            template_id: non_empty_str(data, "template_id")?,
            template_version: non_empty_str(data, "template_version")?,
            connector_id: non_empty_str(data, "connector_id")?,
        }),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn validate_committed_receipt_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request_id: &str,
    receipt: &Value,
    expected_op: Option<&str>,
    expected_work_id: &str,
    expected_workstream_id: Option<&str>,
    expected_snapshot_id: Option<&str>,
    wrong_work_error: PgError,
) -> PgResult<()> {
    validate_committed_receipt_inner(
        tx,
        tenant,
        project,
        auth,
        request_id,
        receipt,
        expected_op,
        expected_work_id,
        expected_workstream_id,
        expected_snapshot_id,
        wrong_work_error,
    )
    .await
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
async fn validate_committed_receipt_inner(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request_id: &str,
    receipt: &Value,
    expected_op: Option<&str>,
    expected_work_id: &str,
    expected_workstream_id: Option<&str>,
    expected_snapshot_id: Option<&str>,
    wrong_work_error: PgError,
) -> PgResult<Option<Value>> {
    if !receipt.is_object()
        || receipt.get("protocol").and_then(Value::as_str) != Some("awr-delivery-sync-v1")
        || receipt.get("replayed") != Some(&Value::Bool(false))
        || receipt.get("request_id").and_then(Value::as_str) != Some(request_id)
        || receipt.get("state_basis").and_then(Value::as_str) != Some("at_commit")
        || receipt.get("acceptance_ready") != Some(&Value::Bool(false))
        || receipt.get("execution_authorized") != Some(&Value::Bool(false))
        || receipt.get("source_synchronized") != Some(&Value::Bool(false))
    {
        return Err(PgError::SourceDivergence);
    }
    let Some(receipt_op) = non_empty_str(receipt, "op") else {
        return Err(PgError::SourceDivergence);
    };
    if let Some(op) = expected_op
        && receipt_op != op
    {
        return Err(PgError::SourceDivergence);
    }
    let Some(receipt_work) = non_empty_str(receipt, "work_id") else {
        return Err(PgError::SourceDivergence);
    };
    if receipt_work != expected_work_id {
        return Err(wrong_work_error);
    }
    let Some(receipt_ws) = non_empty_str(receipt, "workstream_id") else {
        return Err(PgError::SourceDivergence);
    };
    if let Some(ws) = expected_workstream_id
        && receipt_ws != ws
    {
        return Err(PgError::SourceDivergence);
    }
    let Some(receipt_snapshot) = non_empty_str(receipt, "source_snapshot_id") else {
        return Err(PgError::SourceDivergence);
    };
    if let Some(snap) = expected_snapshot_id
        && receipt_snapshot != snap
    {
        return Err(PgError::SourceDivergence);
    }
    let Some(committed_rev) = receipt
        .get("committed_project_revision")
        .and_then(Value::as_str)
        .and_then(
            crate::workstream_command::executions::settlement::canonical_positive_receipt_version,
        )
    else {
        return Err(PgError::SourceDivergence);
    };
    if committed_rev > auth.revision {
        return Err(PgError::SourceDivergence);
    }
    let duplicate_rev: bool = tx
        .query_one(
            "SELECT EXISTS(
                 SELECT 1
                 FROM awr_team.delivery_sync_requests
                 WHERE tenant_id=$1 AND project_id=$2
                   AND NOT (actor_id=$3 AND client_id=$4 AND request_id=$5)
                   AND jsonb_typeof(result_json)='object'
                   AND result_json->>'committed_project_revision' ~ '^[1-9][0-9]{0,17}$'
                   AND (result_json->>'committed_project_revision')::bigint = $6
             )",
            &[
                &tenant,
                &project,
                &auth.actor_id,
                &auth.client_id,
                &request_id,
                &committed_rev,
            ],
        )
        .await?
        .get(0);
    if duplicate_rev {
        return Err(PgError::SourceDivergence);
    }
    // Verify the snapshot recorded on this receipt matches every boundary of the
    // activation interval containing `committed_rev` and owns `receipt_work`.
    if !source_snapshot_valid_at_revision(
        tx,
        tenant,
        project,
        committed_rev,
        &auth.snapshot,
        receipt_work,
        receipt_ws,
        receipt_snapshot,
    )
    .await?
    {
        return Err(PgError::SourceDivergence);
    }
    let audit_rows = tx
        .query(
            "SELECT id, action, result, work_id, source_version, target_id, digest, summary_json::text
             FROM awr_team.ops_audit_records
             WHERE tenant_id=$1 AND project_id=$2
               AND category='delivery'
               AND action = ANY($3)
               AND actor_id=$4 AND client_id=$5 AND request_id=$6",
            &[
                &tenant,
                &project,
                &DELIVERY_SYNC_OPS,
                &auth.actor_id,
                &auth.client_id,
                &request_id,
            ],
        )
        .await?;
    if audit_rows.len() != 1 {
        return Err(PgError::SourceDivergence);
    }
    let audit_row = &audit_rows[0];
    let audit_id: String = audit_row.get(0);
    let audit_action: String = audit_row.get(1);
    let audit_result: String = audit_row.get(2);
    let audit_work: Option<String> = audit_row.get(3);
    let audit_source_version: Option<String> = audit_row.get(4);
    let audit_target_id: Option<String> = audit_row.get(5);
    let audit_digest: Option<String> = audit_row.get(6);
    let audit_summary_text: String = audit_row.get(7);
    let mut audit_summary: Value =
        serde_json::from_str(&audit_summary_text).map_err(|_| PgError::SourceDivergence)?;
    let Some(audit_summary_obj) = audit_summary.as_object_mut() else {
        return Err(PgError::SourceDivergence);
    };
    let audit_rev_ok = match audit_summary_obj.remove("committed_project_revision") {
        Some(rev_val) => rev_val.as_str().and_then(
            crate::workstream_command::executions::settlement::canonical_positive_receipt_version,
        ) == Some(committed_rev),
        // Retained pre-upgrade audits stored the data digest and data-only
        // summary without `committed_project_revision`.
        None => true,
    };
    if audit_action != receipt_op
        || audit_result != "committed"
        || audit_work.as_deref() != Some(receipt_work)
        || audit_source_version.as_deref() != Some(receipt_snapshot)
        || !audit_rev_ok
    {
        return Err(PgError::SourceDivergence);
    }
    let duplicate_audit_rev: bool = tx
        .query_one(
            "SELECT EXISTS(
                 SELECT 1 FROM awr_team.ops_audit_records
                 WHERE tenant_id=$1 AND project_id=$2
                   AND category='delivery'
                   AND action = ANY($3)
                   AND id <> $4
                   AND summary_json ? 'committed_project_revision'
                   AND jsonb_typeof(summary_json->'committed_project_revision')='string'
                   AND summary_json->>'committed_project_revision' ~ '^[1-9][0-9]{0,17}$'
                   AND (summary_json->>'committed_project_revision')::bigint = $5
             )",
            &[
                &tenant,
                &project,
                &DELIVERY_SYNC_OPS,
                &audit_id,
                &committed_rev,
            ],
        )
        .await?
        .get(0);
    if duplicate_audit_rev {
        return Err(PgError::SourceDivergence);
    }
    let Some(ev) = tx
        .query_opt(
            "SELECT event_type, actor_id, work_id, workstream_id, payload_json::text
             FROM awr_team.events
             WHERE tenant_id=$1 AND project_id=$2 AND project_revision=$3 AND event_index=0",
            &[&tenant, &project, &committed_rev],
        )
        .await?
    else {
        return Err(PgError::SourceDivergence);
    };
    if ev.get::<_, String>(0) != receipt_op
        || ev.get::<_, String>(1) != auth.actor_id
        || ev.get::<_, Option<String>>(2).as_deref() != Some(receipt_work)
        || ev.get::<_, Option<String>>(3).as_deref() != Some(receipt_ws)
    {
        return Err(PgError::SourceDivergence);
    }
    let ev_payload_text: String = ev.get(4);
    let ev_payload: Value =
        serde_json::from_str(&ev_payload_text).map_err(|_| PgError::SourceDivergence)?;
    let Some(receipt_data) = receipt.get("data") else {
        return Err(PgError::SourceDivergence);
    };
    let Some(receipt_identity) = op_payload_identity(receipt_op, receipt_data) else {
        return Err(PgError::SourceDivergence);
    };
    let Some(event_identity) = op_payload_identity(receipt_op, &ev_payload) else {
        return Err(PgError::SourceDivergence);
    };
    let Some(audit_identity) = op_payload_identity(receipt_op, &audit_summary) else {
        return Err(PgError::SourceDivergence);
    };
    if receipt_identity != event_identity || audit_identity != event_identity {
        return Err(PgError::SourceDivergence);
    }
    let expected_audit_target = ev_payload
        .get("candidate_digest")
        .or_else(|| ev_payload.get("inspection_id"))
        .or_else(|| ev_payload.get("connector_id"))
        .or_else(|| ev_payload.get("template_id"))
        .or_else(|| {
            ev_payload
                .get("observation_receipt")
                .and_then(|r| r.get("receipt_id"))
        })
        .and_then(Value::as_str);
    if audit_target_id.as_deref() != expected_audit_target {
        return Err(PgError::SourceDivergence);
    }
    if receipt_op == "delivery.facts.ingest" && expected_op.is_some() {
        let (Some(rd_obj), Some(ev_obj), Some(au_obj)) = (
            receipt_data.as_object(),
            ev_payload.as_object(),
            audit_summary.as_object(),
        ) else {
            return Err(PgError::SourceDivergence);
        };
        if rd_obj.len() != 2 || ev_obj.len() != 2 || au_obj.len() != 2 {
            return Err(PgError::SourceDivergence);
        }
        let (Some(r_obs_raw), Some(e_obs_raw), Some(a_obs_raw)) = (
            receipt_data
                .get("observation_receipt")
                .and_then(Value::as_object),
            ev_payload
                .get("observation_receipt")
                .and_then(Value::as_object),
            audit_summary
                .get("observation_receipt")
                .and_then(Value::as_object),
        ) else {
            return Err(PgError::SourceDivergence);
        };
        for k in [
            "event_id",
            "input_digest",
            "notification_id",
            "candidate_digest",
        ] {
            let Some(av) = a_obs_raw
                .get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                return Err(PgError::SourceDivergence);
            };
            let Some(rv) = r_obs_raw
                .get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                return Err(PgError::SourceDivergence);
            };
            let Some(ev_s) = e_obs_raw
                .get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                return Err(PgError::SourceDivergence);
            };
            if rv != av && ev_s != av {
                return Err(PgError::SourceDivergence);
            }
        }
        let strip_r25_compat = |val: &Value| -> Option<Value> {
            let mut cloned = val.get("observation_receipt")?.clone();
            let obj = cloned.as_object_mut()?;
            if obj.get("acceptance_ready") != Some(&Value::Bool(false))
                || obj.get("source_synchronized") != Some(&Value::Bool(false))
            {
                return None;
            }
            for k in [
                "event_id",
                "input_digest",
                "notification_id",
                "candidate_digest",
            ] {
                obj.remove(k);
            }
            Some(cloned)
        };
        let (Some(r_obs), Some(e_obs), Some(a_obs)) = (
            strip_r25_compat(receipt_data),
            strip_r25_compat(&ev_payload),
            strip_r25_compat(&audit_summary),
        ) else {
            return Err(PgError::SourceDivergence);
        };
        if r_obs != e_obs || a_obs != e_obs {
            return Err(PgError::SourceDivergence);
        }
        let ev_digest = crate::digest_of(&ev_payload);
        let rc_digest = crate::digest_of(receipt_data);
        let canonical = if audit_digest.as_deref() == Some(ev_digest.as_str())
            && audit_summary == crate::ops_audit::redact_summary(ev_payload.clone())
        {
            ev_payload
        } else if audit_digest.as_deref() == Some(rc_digest.as_str())
            && audit_summary == crate::ops_audit::redact_summary(receipt_data.clone())
        {
            receipt_data.clone()
        } else {
            return Err(PgError::SourceDivergence);
        };
        if !validate_ingest_observation_data(&canonical)
            || !canonical_ingest_matches_inbox(tx, tenant, project, &canonical).await?
        {
            return Err(PgError::SourceDivergence);
        }
        return Ok((receipt_data != &canonical).then_some(canonical));
    } else if receipt_data != &ev_payload
        || audit_digest.as_deref() != Some(crate::digest_of(&ev_payload).as_str())
        || audit_summary != crate::ops_audit::redact_summary(ev_payload.clone())
        || (receipt_op == "delivery.facts.ingest" && !validate_ingest_observation_data(&ev_payload))
    {
        return Err(PgError::SourceDivergence);
    }
    Ok(None)
}

pub(super) async fn finish(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
    op: &str,
    request_id: &str,
    request_hash: &str,
    data: Value,
) -> PgResult<Value> {
    let next = preflight_commit_slot(tx, tenant, project, auth, request_id).await?;
    tx.execute(
        "UPDATE awr_team.projects SET project_revision=$3 WHERE tenant_id=$1 AND id=$2",
        &[&tenant, &project, &next],
    )
    .await?;
    let result = json!({"protocol":"awr-delivery-sync-v1","request_id":request_id,"op":op,
        "replayed":false,"committed_project_revision":next.to_string(),"source_snapshot_id":auth.snapshot,
        "work_id":set.work_id,"workstream_id":set.workstream_id,"data":data,
        "state_basis":"at_commit","acceptance_ready":false,"execution_authorized":false,"source_synchronized":false});
    tx.execute("INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json)
        VALUES($1,$2,$3,$4,$5,$6,$7)",&[&tenant,&project,&auth.actor_id,&auth.client_id,&request_id,&request_hash,&result]).await?;
    tx.execute("INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json,workstream_id)
        VALUES($1,$2,$3,$4,0,$5,$6,$7,$8,$9)",
        &[&tenant,&project,&crate::tx::new_id(),&next,&op,&auth.actor_id,&set.work_id,&data,&set.workstream_id.to_string()]).await?;
    let mut audit =
        crate::ops_audit::write_from_auth(auth, crate::OpsCategory::Delivery, op, "delivery");
    audit.request_id = Some(request_id.into());
    audit.work_id = Some(set.work_id.clone());
    audit.authority_version = Some(version(&set.authority_version)?);
    audit.target_id = data
        .get("candidate_digest")
        .or_else(|| data.get("inspection_id"))
        .or_else(|| data.get("connector_id"))
        .or_else(|| data.get("template_id"))
        .or_else(|| {
            data.get("observation_receipt")
                .and_then(|r| r.get("receipt_id"))
        })
        .and_then(Value::as_str)
        .map(str::to_owned);
    audit.digest = Some(crate::digest_of(&data));
    let mut audit_summary = data;
    if let Some(obj) = audit_summary.as_object_mut() {
        obj.insert("committed_project_revision".into(), json!(next.to_string()));
    }
    audit.summary = audit_summary;
    crate::record_in_tx(tx, tenant, project, &audit).await?;
    Ok(result)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
