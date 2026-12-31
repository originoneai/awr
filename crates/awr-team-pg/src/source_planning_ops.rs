//! Authenticated planning ops for HTTP/MCP (AWR-TMCP-023).
//!
//! Wraps TMCP-021/022 domain entrypoints with stable `request_id` receipts so
//! HTTP and MCP share identity, action auth, and idempotent replay. Clients
//! never receive SQL tools, arbitrary filesystem writes, or direct `done`.

use super::planning::{DraftCandidateCreate, SuggestionSubmit};
use super::writeback::WritebackActivateRequest;
use super::{PgError, PgResult, SoleSourceBinding, SoleSourceKind, SourceStore};
use crate::tx::bind_workstream_scope;
use crate::workstream_auth::authenticate;
use awr_team::{DraftChange, ExecutionSettlementPolicy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

pub(super) const RECEIPT_PROTOCOL: &str = "awr-team-planning-command-v1";

fn planning_protocol_v1() -> u32 {
    1
}

fn require_protocol(v: u32) -> PgResult<()> {
    if v != 1 {
        return Err(PgError::Protocol(
            "planning protocol_version must be 1".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanningSuggestRequest {
    #[serde(default = "planning_protocol_v1")]
    pub protocol_version: u32,
    pub request_id: String,
    pub rationale: String,
    pub affected_work_keys: Vec<String>,
    #[serde(default)]
    pub proposed_notes: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_person_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanningDraftRequest {
    #[serde(default = "planning_protocol_v1")]
    pub protocol_version: u32,
    pub request_id: String,
    /// `create` or `edit` (split/cancel/archive are DraftChange ops inside `changes`).
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(default)]
    pub changes: Vec<DraftChange>,
    #[serde(default)]
    pub suggestion_ids: Vec<String>,
    #[serde(default)]
    pub allowed_spec_roots: Vec<String>,
    #[serde(default)]
    pub project_goal_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_approve_policy: Option<awr_team::OrdinaryPlanningSelfApprovePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_person_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanningApproveRequest {
    #[serde(default = "planning_protocol_v1")]
    pub protocol_version: u32,
    pub request_id: String,
    pub candidate_id: String,
    pub candidate_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_person_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanningRejectRequest {
    #[serde(default = "planning_protocol_v1")]
    pub protocol_version: u32,
    pub request_id: String,
    pub candidate_id: String,
    pub candidate_digest: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_person_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "PlanningPublishWire")]
pub struct PlanningPublishRequest {
    #[serde(default = "planning_protocol_v1")]
    pub protocol_version: u32,
    pub request_id: String,
    pub candidate_id: String,
    pub candidate_digest: String,
    /// When true, also activate writeback using the registered sole source.
    #[serde(default)]
    pub activate: bool,
    /// When activating after a prior publish-only receipt, pass that receipt id
    /// (and omit re-publish). Uses a fresh request_id for the activate receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_receipt_id: Option<String>,
    #[serde(default)]
    pub impact_proven: bool,
    #[serde(default)]
    pub stopped_work_ids: Vec<String>,
}

const MISSING_ACTIVATION_CONFIRMATION: &str = "planning_input/impact_proven/required";

/// Preserve omitted publish-only defaults, but never turn a missing activation
/// confirmation into an intentional refusal after publication has already run.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanningPublishWire {
    #[serde(default = "planning_protocol_v1")]
    protocol_version: u32,
    request_id: String,
    candidate_id: String,
    candidate_digest: String,
    #[serde(default)]
    activate: bool,
    #[serde(default)]
    publish_receipt_id: Option<String>,
    #[serde(default, deserialize_with = "present_impact_confirmation")]
    impact_proven: Option<bool>,
    #[serde(default)]
    stopped_work_ids: Vec<String>,
}

fn present_impact_confirmation<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

impl TryFrom<PlanningPublishWire> for PlanningPublishRequest {
    type Error = &'static str;

    fn try_from(wire: PlanningPublishWire) -> Result<Self, Self::Error> {
        if wire.activate && wire.impact_proven.is_none() {
            return Err(MISSING_ACTIVATION_CONFIRMATION);
        }
        Ok(Self {
            protocol_version: wire.protocol_version,
            request_id: wire.request_id,
            candidate_id: wire.candidate_id,
            candidate_digest: wire.candidate_digest,
            activate: wire.activate,
            publish_receipt_id: wire.publish_receipt_id,
            impact_proven: wire.impact_proven.unwrap_or(false),
            stopped_work_ids: wire.stopped_work_ids,
        })
    }
}

impl PlanningPublishRequest {
    /// Only the fixed validation marker crosses the transport boundary. Other
    /// Serde messages can contain caller values and retain the generic error.
    pub fn decode_error(error: serde_json::Error) -> PgError {
        if error.is_data()
            && error
                .to_string()
                .starts_with(MISSING_ACTIVATION_CONFIRMATION)
        {
            PgError::Protocol(MISSING_ACTIVATION_CONFIRMATION.into())
        } else {
            PgError::Protocol("invalid planning publish".into())
        }
    }
}

fn identity(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
}

fn require_request_id(id: &str) -> PgResult<()> {
    if !identity(id) {
        return Err(PgError::Protocol(
            "request_id required (1..128, no controls) for idempotent planning ops".into(),
        ));
    }
    Ok(())
}

pub(super) fn intent_hash(op: &str, body: &Value) -> PgResult<String> {
    awr_team::request_hash(&json!({"protocol": RECEIPT_PROTOCOL, "op": op, "body": body}))
        .map_err(|_| PgError::Protocol("planning request hash failed".into()))
}

fn action_for_planning_op(op: &str) -> PgResult<awr_team::Action> {
    match op {
        "planning.propose" => Ok(awr_team::Action::PlanningPropose),
        "planning.edit_draft" => Ok(awr_team::Action::PlanningEditDraft),
        "planning.approve" | "planning.reject" => Ok(awr_team::Action::PlanningApprove),
        "planning.publish" | "planning.activate" => Ok(awr_team::Action::PlanningPublish),
        other => Err(PgError::Protocol(format!(
            "unsupported planning op '{other}'"
        ))),
    }
}

enum PlanningReservation {
    Completed(Value),
    /// `placeholder` is the reserved row's result_json, including `domain_id`
    /// and any resume markers stored by the first insert.
    Pending {
        domain_id: String,
        placeholder: Value,
    },
}

fn planning_decision_result(
    attempt: super::planning::PlanningDecisionAttempt,
    candidate_id: &str,
    candidate_digest: &str,
) -> Value {
    use super::planning::PlanningDecisionAttempt;
    let (code, reason) = match attempt {
        PlanningDecisionAttempt::Recorded(result) => return result,
        PlanningDecisionAttempt::SourceBaselineChanged => (
            "PlanningBaselineChanged",
            "the retained draft is bound to an earlier source baseline",
        ),
        PlanningDecisionAttempt::CandidateChanged => (
            "PlanningCandidateChanged",
            "the submitted digest does not match the current draft",
        ),
        PlanningDecisionAttempt::CandidateClosed => (
            "PlanningCandidateClosed",
            "the candidate already has a decision or is no longer a draft",
        ),
    };
    json!({
        "outcome":"known_rejection", "code":code,
        "candidate_id":candidate_id, "candidate_digest":candidate_digest,
        "decision_written":false, "approval_written":false,
        "effect_basis":"this_planning_decision_attempt",
        "guidance":{
            "when":reason,
            "because":["the authorized decision transaction rolled back before any decision write"],
            "action":{"op":"planning.preview","candidate_id":candidate_id,
                "note":"Review the current candidate. Create a fresh draft if a change is still needed, then use a new decision request. Do not retry this refused intent or treat it as a plan decision."},
            "recheck_on":"a fresh draft, source change or authority change"
        }
    })
}

#[derive(Clone, Copy)]
enum PlanningInput<'a> {
    Suggest(&'a PlanningSuggestRequest),
    Draft(&'a PlanningDraftRequest),
    Approve(&'a PlanningApproveRequest),
    Reject(&'a PlanningRejectRequest),
}

impl PlanningDraftRequest {
    fn create_input(&self, domain_id: &str) -> DraftCandidateCreate {
        DraftCandidateCreate {
            changes: self.changes.clone(),
            suggestion_ids: self.suggestion_ids.clone(),
            allowed_spec_roots: self.allowed_spec_roots.clone(),
            project_goal_keys: self.project_goal_keys.clone(),
            self_approve_policy: self.self_approve_policy.clone(),
            author_person_id: self.author_person_id.clone(),
            predetermined_candidate_id: Some(domain_id.to_owned()),
        }
    }
}

impl SourceStore {
    /// One in-flight command per request_id. The receipt commits before the
    /// domain mutation, so a peer must wait until finalize instead of applying
    /// the same edit, approval, or publish again.
    async fn with_planning_command_lock<T, Fut>(
        &self,
        tenant_id: &str,
        project_id: &str,
        request_id: &str,
        body: Fut,
    ) -> PgResult<T>
    where
        Fut: std::future::Future<Output = PgResult<T>>,
    {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        let lock_key = format!("{tenant_id}\u{1f}{project_id}\u{1f}{request_id}");
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtext($1)::bigint)",
            &[&lock_key],
        )
        .await?;
        let result = body.await;
        tx.commit().await?;
        result
    }
}

/// Both planning transports and the generic query use the same live authority
/// and receipt view. A reservation is visible but never proves a domain effect.
pub(crate) async fn read_planning_command_receipt(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    auth: &mut crate::workstream_auth::ReaderAuthority,
    request_id: &str,
) -> PgResult<Option<Value>> {
    require_request_id(request_id)?;
    bind_workstream_scope(tx, tenant_id, project_id).await?;
    let row = tx
        .query_opt(
            "SELECT op, request_hash, actor_id, client_id, result_json, created_at::text, status,
                    (expires_at IS NOT NULL AND expires_at <= clock_timestamp()),
                    CASE WHEN expires_at IS NOT NULL
                         THEN (extract(epoch FROM expires_at) * 1000)::bigint
                         ELSE NULL
                    END
         FROM awr_team.planning_command_receipts
         WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3",
            &[&tenant_id, &project_id, &request_id],
        )
        .await?;
    let identity = row.as_ref().map(|row| {
        (
            row.get::<_, String>(0),
            row.get::<_, String>(2),
            row.get::<_, String>(3),
        )
    });
    let mut affected = None;
    if let Some(row) = &row {
        if row.get::<_, String>(0) == "planning.propose" {
            let body: Value = row.get(4);
            if row.get::<_, String>(6) == "completed" {
                let suggestion = body
                    .pointer("/result/suggestion_id")
                    .and_then(Value::as_str);
                if let Some(id) = suggestion {
                    let suggestion = tx
                        .query_opt(
                            "SELECT affected_work_keys FROM awr_team.planning_suggestions
                         WHERE tenant_id=$1 AND project_id=$2 AND id=$3
                           AND author_actor_id=$4 AND author_client_id=$5",
                            &[
                                &tenant_id,
                                &project_id,
                                &id,
                                &row.get::<_, String>(2),
                                &row.get::<_, String>(3),
                            ],
                        )
                        .await?;
                    affected = suggestion
                        .and_then(|r| serde_json::from_value::<Vec<String>>(r.get(0)).ok());
                }
            } else {
                affected = body
                    .get("affected_work_keys")
                    .cloned()
                    .and_then(|keys| serde_json::from_value::<Vec<String>>(keys).ok());
            }
        }
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let visibility = crate::delegation_auth::authorize_planning_outcome(
        tx,
        auth,
        project_id,
        identity
            .as_ref()
            .map(|(op, actor, client)| (op.as_str(), actor.as_str(), client.as_str())),
        affected.as_deref(),
        now_ms,
    )
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let expired: bool = row.get(7);
    if expired {
        let expired_at_unix_ms = row.get::<_, Option<i64>>(8).unwrap_or(0);
        return Ok(Some(json!({
            "protocol": RECEIPT_PROTOCOL,
            "request_id": request_id,
            "state": "expired",
            "expired_at_unix_ms": expired_at_unix_ms,
            "already_recorded": false,
            "result": null,
            "retry": "manual_verification_required",
            "next_step": "this planning receipt has expired; verify authoritative planning state manually instead of replaying blindly"
        })));
    }
    let op: String = row.get(0);
    let status: String = row.get(6);
    let completed = status == "completed";
    if visibility == crate::delegation_auth::PlanningOutcomeVisibility::SamePersonMinimal {
        return Ok(Some(json!({
            "protocol": RECEIPT_PROTOCOL,
            "request_id": request_id,
            "op": op,
            "status": status,
            "state": if completed { "committed_by_other_client" } else { "reserved_by_other_client" },
            "already_recorded": completed,
            "replayable_by_caller": false,
            "result": null,
            "next_step": "this planning request belongs to another client of your member account; verify authoritative planning state rather than replaying"
        })));
    }
    if op == "planning.activate" {
        let outcome =
            super::writeback::journal::outcome_in_tx(tx, tenant_id, project_id, request_id).await?;
        if let Some(outcome) = outcome {
            if !completed || outcome["applied"] != true {
                return Ok(Some(
                    json!({"protocol":RECEIPT_PROTOCOL,"request_id":request_id,"op":"planning.activate",
                    "already_recorded":false,"result":null,"writeback":outcome,
                    "next_step":"inspect the durable phase and original confirmation before recovery; unconfirmed phases are not applied"}),
                ));
            }
        } else if !completed {
            return Ok(Some(json!({
                "protocol":RECEIPT_PROTOCOL,"request_id":request_id,"op":"planning.activate",
                "request_hash":row.get::<_,String>(1),"status":"reserved",
                "already_recorded":false,"result":null,"writeback":"absent",
                "next_step":format!("Retry the identical planning.publish operation and payload with this request_id. If it still fails without a writeback journal, ask the schema owner to run awr-server access writeback-inspect --tenant-id {tenant_id} --project-id {project_id} --request-id {request_id}.")
            })));
        } else if super::writeback::unlogged::recorded_decision(&row.get::<_, Value>(4), request_id)
            .is_none()
        {
            return Err(PgError::SourceDivergence);
        }
    }
    if !completed {
        return Ok(Some(json!({
            "protocol": RECEIPT_PROTOCOL,
            "request_id": request_id,
            "op": row.get::<_, String>(0),
            "request_hash": row.get::<_, String>(1),
            "status": "reserved",
            "already_recorded": false,
            "result": null,
            "next_step": "This request is reserved; its effect is unconfirmed. Retry the identical operation and payload with this request_id, then query planning.outcome. Do not change its payload or use a new request_id to repeat it."
        })));
    }
    Ok(Some(json!({
        "protocol": RECEIPT_PROTOCOL,
        "request_id": request_id,
        "op": row.get::<_, String>(0),
        "request_hash": row.get::<_, String>(1),
        "actor_id": row.get::<_, String>(2),
        "client_id": row.get::<_, String>(3),
        "result": row.get::<_, Value>(4),
        "created_at": row.get::<_, String>(5),
        "already_recorded": true,
        "next_step": "reuse this receipt; do not resubmit with a new request_id"
    })))
}

async fn require_activation_confirmation(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    request_id: &str,
    op: &str,
) -> PgResult<()> {
    if op != "planning.activate" {
        return Ok(());
    }
    if super::writeback::journal::outcome_in_tx(tx, tenant_id, project_id, request_id)
        .await?
        .is_some_and(|outcome| outcome["applied"] == true)
    {
        return Ok(());
    }
    let body = tx
        .query_opt(
            "SELECT result_json FROM awr_team.planning_command_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3 AND status='completed'",
            &[&tenant_id, &project_id, &request_id],
        )
        .await?;
    if body.is_some_and(|row| {
        super::writeback::unlogged::recorded_decision(&row.get::<_, Value>(0), request_id).is_some()
    }) {
        return Ok(());
    }
    Err(PgError::SourceDivergence)
}

impl SourceStore {
    /// Lookup a prior planning mutation receipt (disconnect recovery).
    pub async fn get_planning_command_receipt(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        request_id: &str,
    ) -> PgResult<Option<Value>> {
        require_request_id(request_id)?;
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        let out = read_planning_command_receipt(&tx, tenant_id, project_id, &mut auth, request_id)
            .await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Reserve an idempotency slot before the domain mutation. A completed
    /// receipt is returned as-is. A reserved row yields its original
    /// `domain_id` and placeholder so a crashed command can resume once.
    async fn reserve_planning_receipt(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        request_id: &str,
        op: &str,
        hash: &str,
        domain_id: &str,
        extra: &Value,
        input: Option<PlanningInput<'_>>,
    ) -> PgResult<PlanningReservation> {
        let action = action_for_planning_op(op)?;
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        // Read committed so a unique-conflict loser can see the winner's row
        // after rolling back to a savepoint. Repeatable read would keep the
        // pre-insert snapshot and could not replay the concurrent reserve.
        let mut tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        if action == awr_team::Action::PlanningPropose {
            let affected: Vec<String> = serde_json::from_value(
                extra
                    .get("affected_work_keys")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
            )
            .map_err(|_| PgError::Forbidden)?;
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            crate::delegation_auth::authorize_planning_suggestion(
                &tx, &mut auth, project_id, &affected, now_ms,
            )
            .await?;
        } else {
            crate::delegation_auth::authorize_project_action(&tx, &mut auth, project_id, action)
                .await?;
        }
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        if let Some(PlanningInput::Reject(req)) = input {
            let candidate =
                super::planning::load_candidate(&tx, tenant_id, project_id, &req.candidate_id)
                    .await?;
            super::planning::authorize_candidate_readable_scope(
                &tx, &auth, tenant_id, project_id, &candidate,
            )
            .await?;
        }
        let existing = tx
            .query_opt(
                "SELECT request_hash, status, result_json, actor_id, client_id
                 FROM awr_team.planning_command_receipts
                 WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3
                 FOR UPDATE",
                &[&tenant_id, &project_id, &request_id],
            )
            .await?;
        if let Some(row) = existing {
            let prior_hash: String = row.get(0);
            if prior_hash != hash
                || row.get::<_, String>(3) != auth.actor_id
                || row.get::<_, String>(4) != auth.client_id
            {
                return Err(PgError::IdempotencyConflict);
            }
            let status: String = row.get(1);
            let prior: Value = row.get(2);
            if status == "completed" {
                require_activation_confirmation(&tx, tenant_id, project_id, request_id, op).await?;
                let mut prior = prior;
                if let Some(obj) = prior.as_object_mut() {
                    obj.insert("already_recorded".into(), Value::Bool(true));
                }
                tx.commit().await?;
                return Ok(PlanningReservation::Completed(prior));
            }
            let domain = prior
                .get("domain_id")
                .and_then(|v| v.as_str())
                .unwrap_or(domain_id)
                .to_string();
            tx.commit().await?;
            return Ok(PlanningReservation::Pending {
                domain_id: domain,
                placeholder: prior,
            });
        }
        // Check only fresh slots. Existing requests retain immutable payloads and
        // resume semantics even when their domain state has moved on.
        if let Some(input) = input {
            let asserted = match input {
                PlanningInput::Suggest(req) => req.author_person_id.as_deref(),
                PlanningInput::Draft(req) => req.author_person_id.as_deref(),
                PlanningInput::Approve(req) => req.author_person_id.as_deref(),
                PlanningInput::Reject(req) => req.author_person_id.as_deref(),
            };
            awr_team::attested_actor_person(&auth.actor_id, asserted).map_err(|_| {
                PgError::Protocol("planning_input/author_person_id/actor_mismatch".into())
            })?;
            if let PlanningInput::Draft(req) = input {
                // Diagnose the original payload before reserving it. Never reconstruct
                // the change list from a failed attempt or retain a mutable draft.
                if let Some(index) = req
                    .changes
                    .iter()
                    .position(DraftChange::invalid_workspace_checks)
                {
                    return Err(PgError::planning_verification_invalid(index));
                }
                match req.mode.as_str() {
                    "create" => {
                        let create = req.create_input(domain_id);
                        // A create naming an existing candidate id is refused here, before
                        // this request is reserved, unless it is that candidate's creation.
                        let existing = super::planning::existing_candidate_for_create(
                            &tx, tenant_id, project_id, &auth, &create, domain_id,
                        )
                        .await?;
                        // Older candidates may already carry a task policy here. Preserve
                        // exact recovery, but reject new mix-ups before reserving the ID.
                        if existing.is_none()
                            && let Some(policy) = &req.self_approve_policy
                            && policy.delivery_completion_policy
                                == ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY
                        {
                            return Err(PgError::planning_task_policy_misplaced());
                        }
                        super::planning::prepare_candidate_create(
                            &tx, tenant_id, project_id, &auth, &create, domain_id,
                        )
                        .await
                        .map_err(PgError::fresh_draft_error)?;
                    }
                    "edit" => {
                        let candidate = req
                            .candidate_id
                            .as_deref()
                            .filter(|id| !id.trim().is_empty())
                            .ok_or_else(|| {
                                PgError::Protocol("candidate_id required for draft edit".into())
                            })?;
                        super::planning::prepare_candidate_edit(
                            &tx,
                            tenant_id,
                            project_id,
                            &auth,
                            candidate,
                            req.changes.clone(),
                        )
                        .await
                        .map_err(PgError::fresh_draft_error)?;
                    }
                    _ => {
                        return Err(PgError::Protocol(
                            "draft mode must be create or edit".into(),
                        ));
                    }
                }
            }
        }
        let mut placeholder = json!({
            "protocol": RECEIPT_PROTOCOL,
            "request_id": request_id,
            "op": op,
            "request_hash": hash,
            "status": "reserved",
            "domain_id": domain_id,
            "already_recorded": false
        });
        if let (Some(slot), Some(extra)) = (placeholder.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                slot.insert(key.clone(), value.clone());
            }
        }
        let reserve_sp = tx.savepoint("planning_reserve").await?;
        match reserve_sp
            .execute(
                "INSERT INTO awr_team.planning_command_receipts(
                    tenant_id, project_id, request_id, op, request_hash,
                    actor_id, client_id, status, result_json, expires_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,'reserved',$8,
                    clock_timestamp() + ($9::bigint * interval '1 second'))",
                &[
                    &tenant_id,
                    &project_id,
                    &request_id,
                    &op,
                    &hash,
                    &auth.actor_id,
                    &auth.client_id,
                    &placeholder,
                    &crate::workstream_command::RECEIPT_RETENTION_SECONDS,
                ],
            )
            .await
        {
            Ok(_) => {
                reserve_sp.commit().await?;
            }
            Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {
                // The failed insert aborts the transaction unless we roll back
                // to the savepoint first. Then the committed winner is visible.
                reserve_sp.rollback().await?;
                let row = tx
                    .query_one(
                        "SELECT request_hash, status, result_json, actor_id, client_id
                         FROM awr_team.planning_command_receipts
                         WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3",
                        &[&tenant_id, &project_id, &request_id],
                    )
                    .await?;
                let prior_hash: String = row.get(0);
                if prior_hash != hash
                    || row.get::<_, String>(3) != auth.actor_id
                    || row.get::<_, String>(4) != auth.client_id
                {
                    return Err(PgError::IdempotencyConflict);
                }
                let status: String = row.get(1);
                let prior: Value = row.get(2);
                if status == "completed" {
                    require_activation_confirmation(&tx, tenant_id, project_id, request_id, op)
                        .await?;
                }
                tx.commit().await?;
                if status == "completed" {
                    let mut prior = prior;
                    if let Some(obj) = prior.as_object_mut() {
                        obj.insert("already_recorded".into(), Value::Bool(true));
                    }
                    return Ok(PlanningReservation::Completed(prior));
                }
                let domain = prior
                    .get("domain_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(domain_id)
                    .to_string();
                return Ok(PlanningReservation::Pending {
                    domain_id: domain,
                    placeholder: prior,
                });
            }
            Err(e) => return Err(e.into()),
        }
        tx.commit().await?;
        Ok(PlanningReservation::Pending {
            domain_id: domain_id.to_string(),
            placeholder,
        })
    }

    async fn finalize_planning_receipt(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        request_id: &str,
        op: &str,
        hash: &str,
        result: Value,
    ) -> PgResult<Value> {
        let mut client = self.connect().await?;
        // Read committed: two finishes of the same reserved receipt must not
        // turn the second UPDATE into a serialization failure.
        let tx = client.transaction().await?;
        let _auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        require_activation_confirmation(&tx, tenant_id, project_id, request_id, op).await?;
        let wrapped = json!({
            "protocol": RECEIPT_PROTOCOL,
            "request_id": request_id,
            "op": op,
            "request_hash": hash,
            "result": result,
            "already_recorded": false
        });
        let updated = tx
            .execute(
                "UPDATE awr_team.planning_command_receipts
                 SET status='completed', result_json=$4, updated_at=clock_timestamp()
                 WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3
                   AND request_hash=$5",
                &[&tenant_id, &project_id, &request_id, &wrapped, &hash],
            )
            .await?;
        if updated == 0 {
            let row = tx
                .query_opt(
                    "SELECT request_hash, status, result_json
                     FROM awr_team.planning_command_receipts
                     WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3",
                    &[&tenant_id, &project_id, &request_id],
                )
                .await?
                .ok_or_else(|| {
                    PgError::Protocol("planning receipt missing after finalize".into())
                })?;
            let prior_hash: String = row.get(0);
            if prior_hash != hash {
                return Err(PgError::IdempotencyConflict);
            }
            let status: String = row.get(1);
            if status != "completed" {
                return Err(PgError::Protocol(
                    "planning receipt finalize lost the reserved row".into(),
                ));
            }
            let prior: Value = row.get(2);
            tx.commit().await?;
            return Ok(prior);
        }
        tx.commit().await?;
        Ok(wrapped)
    }

    pub async fn planning_suggest(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningSuggestRequest,
    ) -> PgResult<Value> {
        require_request_id(&req.request_id)?;
        self.with_planning_command_lock(
            tenant_id,
            project_id,
            &req.request_id,
            self.planning_suggest_locked(tenant_id, project_id, bearer, req),
        )
        .await
    }

    async fn planning_suggest_locked(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningSuggestRequest,
    ) -> PgResult<Value> {
        let intent = serde_json::to_value(req).map_err(|e| PgError::Protocol(e.to_string()))?;
        require_request_id(&req.request_id)?;
        require_protocol(req.protocol_version)?;
        let hash = intent_hash("planning.propose", &intent)?;
        let domain_id = crate::tx::new_id();
        let reserved = self
            .reserve_planning_receipt(
                tenant_id,
                project_id,
                bearer,
                &req.request_id,
                "planning.propose",
                &hash,
                &domain_id,
                &json!({"affected_work_keys": req.affected_work_keys}),
                Some(PlanningInput::Suggest(req)),
            )
            .await?;
        let domain_id = match reserved {
            PlanningReservation::Completed(existing) => return Ok(existing),
            PlanningReservation::Pending { domain_id, .. } => domain_id,
        };
        let submit = SuggestionSubmit {
            rationale: req.rationale.clone(),
            affected_work_keys: req.affected_work_keys.clone(),
            proposed_notes: req.proposed_notes.clone(),
            author_person_id: req.author_person_id.clone(),
            predetermined_suggestion_id: Some(domain_id),
        };
        let bind = crate::source::planning::PlanningCommandBind {
            request_id: req.request_id.clone(),
            op: "planning.propose".into(),
            request_hash: hash.clone(),
        };
        let result = self
            .submit_planning_suggestion_bound(tenant_id, project_id, bearer, &submit, Some(&bind))
            .await?;
        self.finalize_planning_receipt(
            tenant_id,
            project_id,
            bearer,
            &req.request_id,
            "planning.propose",
            &hash,
            result,
        )
        .await
    }

    pub async fn planning_draft(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningDraftRequest,
    ) -> PgResult<Value> {
        require_request_id(&req.request_id)?;
        // Both refusals depend on the payload alone, so no receipt can exist for them: they come
        // before the command lock and before any receipt is reserved.
        match req.mode.as_str() {
            "create" => {}
            "edit" => {
                if req
                    .candidate_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
                {
                    return Err(PgError::planning_draft_candidate_required());
                }
            }
            _ => return Err(PgError::planning_draft_mode_invalid()),
        }
        self.with_planning_command_lock(
            tenant_id,
            project_id,
            &req.request_id,
            self.planning_draft_locked(tenant_id, project_id, bearer, req),
        )
        .await
    }

    async fn planning_draft_locked(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningDraftRequest,
    ) -> PgResult<Value> {
        let intent = serde_json::to_value(req).map_err(|e| PgError::Protocol(e.to_string()))?;
        require_request_id(&req.request_id)?;
        require_protocol(req.protocol_version)?;
        let hash = intent_hash("planning.edit_draft", &intent)?;
        let domain_id = req
            .candidate_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(crate::tx::new_id);
        let mut extra = json!({});
        if req.mode == "edit" {
            let revision = self
                .candidate_draft_revision(tenant_id, project_id, bearer, &domain_id)
                .await?;
            extra["pre_revision"] = json!(revision);
        }
        let reserved = self
            .reserve_planning_receipt(
                tenant_id,
                project_id,
                bearer,
                &req.request_id,
                "planning.edit_draft",
                &hash,
                &domain_id,
                &extra,
                Some(PlanningInput::Draft(req)),
            )
            .await?;
        let (domain_id, placeholder) = match reserved {
            PlanningReservation::Completed(existing) => return Ok(existing),
            PlanningReservation::Pending {
                domain_id,
                placeholder,
            } => (domain_id, placeholder),
        };
        let mut reservation = None;
        if req.mode == "edit" {
            let pre_revision = placeholder
                .get("pre_revision")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| {
                    PgError::Protocol(
                        "reserved draft edit is missing pre_revision; refusing to apply it twice"
                            .into(),
                    )
                })?;
            reservation = Some((req.request_id.as_str(), pre_revision));
            if let Some(replay) = self
                .replay_applied_draft_edit(
                    tenant_id,
                    project_id,
                    bearer,
                    &domain_id,
                    pre_revision,
                    req,
                )
                .await?
            {
                return self
                    .finalize_planning_receipt(
                        tenant_id,
                        project_id,
                        bearer,
                        &req.request_id,
                        "planning.edit_draft",
                        &hash,
                        replay,
                    )
                    .await;
            }
        }
        let result = match req.mode.as_str() {
            "create" => {
                let create = req.create_input(&domain_id);
                let bind = crate::source::planning::PlanningCommandBind {
                    request_id: req.request_id.clone(),
                    op: "planning.edit_draft".into(),
                    request_hash: hash.clone(),
                };
                self.create_planning_candidate_bound(
                    tenant_id,
                    project_id,
                    bearer,
                    &create,
                    Some(&bind),
                )
                .await?
            }
            "edit" => {
                let candidate_id = req.candidate_id.as_deref().ok_or_else(|| {
                    PgError::Protocol("candidate_id required for draft edit".into())
                })?;
                self.edit_planning_candidate_bound(
                    tenant_id,
                    project_id,
                    bearer,
                    candidate_id,
                    req.changes.clone(),
                    reservation,
                )
                .await?
            }
            other => {
                return Err(PgError::Protocol(format!(
                    "unsupported draft mode '{other}'; use create or edit (split/cancel/archive via changes[].op)"
                )));
            }
        };
        self.finalize_planning_receipt(
            tenant_id,
            project_id,
            bearer,
            &req.request_id,
            "planning.edit_draft",
            &hash,
            result,
        )
        .await
    }

    pub async fn planning_approve(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningApproveRequest,
    ) -> PgResult<Value> {
        require_request_id(&req.request_id)?;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let result = self
                .with_planning_command_lock(
                    tenant_id,
                    project_id,
                    &req.request_id,
                    self.planning_approve_locked(tenant_id, project_id, bearer, req),
                )
                .await;
            // Retry only a PostgreSQL-proven rollback. A connection loss keeps
            // its unknown outcome and the original durable recovery path.
            if attempts == 3 || !result.as_ref().is_err_and(|error| error.is_retryable()) {
                return result;
            }
        }
    }

    async fn planning_approve_locked(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningApproveRequest,
    ) -> PgResult<Value> {
        let intent = serde_json::to_value(req).map_err(|e| PgError::Protocol(e.to_string()))?;
        require_request_id(&req.request_id)?;
        require_protocol(req.protocol_version)?;
        let hash = intent_hash("planning.approve", &intent)?;
        let reserved = self
            .reserve_planning_receipt(
                tenant_id,
                project_id,
                bearer,
                &req.request_id,
                "planning.approve",
                &hash,
                &req.candidate_id,
                &json!({}),
                Some(PlanningInput::Approve(req)),
            )
            .await?;
        if let PlanningReservation::Completed(existing) = reserved {
            return Ok(existing);
        }
        let result = if let Some(existing) = self
            .existing_approval_result(
                tenant_id,
                project_id,
                bearer,
                &req.candidate_id,
                &req.candidate_digest,
            )
            .await?
        {
            existing
        } else {
            let bind = super::planning::PlanningCommandBind {
                request_id: req.request_id.clone(),
                op: "planning.approve".into(),
                request_hash: hash.clone(),
            };
            let attempt = self
                .approve_planning_attempt(
                    tenant_id,
                    project_id,
                    bearer,
                    &req.candidate_id,
                    &req.candidate_digest,
                    req.author_person_id.as_deref(),
                    Some(&bind),
                )
                .await?;
            planning_decision_result(attempt, &req.candidate_id, &req.candidate_digest)
        };
        self.finalize_planning_receipt(
            tenant_id,
            project_id,
            bearer,
            &req.request_id,
            "planning.approve",
            &hash,
            result,
        )
        .await
    }

    /// Explicitly reject an unchanged draft under the existing planning decision authority.
    pub async fn planning_reject(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningRejectRequest,
    ) -> PgResult<Value> {
        require_request_id(&req.request_id)?;
        require_protocol(req.protocol_version)?;
        if !identity(&req.candidate_id)
            || req.candidate_digest.len() != 64
            || !req
                .candidate_digest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || req.reason.trim().is_empty()
            || req.reason.len() > 4096
            || req.reason.contains('\0')
        {
            return Err(PgError::Protocol("invalid planning rejection".into()));
        }
        let mut attempts = 0;
        loop {
            attempts += 1;
            let result = self
                .with_planning_command_lock(
                    tenant_id,
                    project_id,
                    &req.request_id,
                    self.planning_reject_locked(tenant_id, project_id, bearer, req),
                )
                .await;
            if attempts == 3 || !result.as_ref().is_err_and(|error| error.is_retryable()) {
                return result;
            }
        }
    }

    async fn planning_reject_locked(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningRejectRequest,
    ) -> PgResult<Value> {
        let intent = serde_json::to_value(req)
            .map_err(|_| PgError::Protocol("invalid planning rejection".into()))?;
        let hash = intent_hash("planning.reject", &intent)?;
        let reserved = self
            .reserve_planning_receipt(
                tenant_id,
                project_id,
                bearer,
                &req.request_id,
                "planning.reject",
                &hash,
                &req.candidate_id,
                &json!({}),
                Some(PlanningInput::Reject(req)),
            )
            .await?;
        if let PlanningReservation::Completed(existing) = reserved {
            return Ok(existing);
        }
        let attempt = self
            .reject_planning_attempt(tenant_id, project_id, bearer, req, &hash)
            .await?;
        let result = planning_decision_result(attempt, &req.candidate_id, &req.candidate_digest);
        self.finalize_planning_receipt(
            tenant_id,
            project_id,
            bearer,
            &req.request_id,
            "planning.reject",
            &hash,
            result,
        )
        .await
    }

    /// A fresh activation must prove its deterministic package fits before any
    /// reservation or publication is committed. Existing reservations retain the
    /// original recovery path and immutable request binding.
    async fn preflight_fresh_activation(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningPublishRequest,
        request_hash: &str,
    ) -> PgResult<()> {
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        crate::delegation_auth::authorize_project_action(
            &tx,
            &mut auth,
            project_id,
            awr_team::Action::PlanningPublish,
        )
        .await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let existing = tx
            .query_opt(
                "SELECT request_hash,actor_id,client_id FROM awr_team.planning_command_receipts
                 WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3",
                &[&tenant_id, &project_id, &req.request_id],
            )
            .await?;
        if let Some(row) = existing {
            if row.get::<_, String>(0) != request_hash
                || row.get::<_, String>(1) != auth.actor_id
                || row.get::<_, String>(2) != auth.client_id
            {
                return Err(PgError::IdempotencyConflict);
            }
            tx.commit().await?;
            return Ok(());
        }
        let candidate =
            super::planning::load_candidate(&tx, tenant_id, project_id, &req.candidate_id).await?;
        super::planning::authorize_candidate_readable_scope(
            &tx, &auth, tenant_id, project_id, &candidate,
        )
        .await?;
        let digest = candidate
            .candidate_digest()
            .map_err(|_| PgError::StaleApproval)?;
        let pending_publication = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.planning_publish_receipts
                 WHERE tenant_id=$1 AND project_id=$2 AND candidate_id=$3
                   AND candidate_digest=$4 AND source_writeback_pending)",
                &[
                    &tenant_id,
                    &project_id,
                    &req.candidate_id,
                    &req.candidate_digest,
                ],
            )
            .await?
            .get::<_, bool>(0);
        if digest != req.candidate_digest
            || !matches!(
                candidate.state,
                awr_team::CandidateState::Approved | awr_team::CandidateState::Published
            )
            || (candidate.state == awr_team::CandidateState::Published && !pending_publication)
        {
            tx.commit().await?;
            return Ok(());
        }
        let source = tx
            .query_one(
                "SELECT s.source_ref_json FROM awr_team.projects p
                 JOIN awr_team.source_snapshots s ON s.tenant_id=p.tenant_id
                   AND s.project_id=p.id AND s.id=p.active_snapshot_id
                 WHERE p.tenant_id=$1 AND p.id=$2",
                &[&tenant_id, &project_id],
            )
            .await?;
        let source_ref: Value = source.get(0);
        let binding: SoleSourceBinding = serde_json::from_value(
            source_ref
                .get("sole_source")
                .cloned()
                .filter(|value| !value.is_null())
                .ok_or_else(|| {
                    PgError::Protocol("active source lacks sole_source binding".into())
                })?,
        )
        .map_err(|e| PgError::Protocol(format!("invalid registered sole_source: {e}")))?;
        let changes = candidate.changes.clone();
        tx.commit().await?;
        super::writeback::preflight_candidate_package(&binding, project_id, &changes)
    }

    pub async fn planning_publish(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningPublishRequest,
    ) -> PgResult<Value> {
        require_request_id(&req.request_id)?;
        self.with_planning_command_lock(
            tenant_id,
            project_id,
            &req.request_id,
            // Keep the durable source workflow out of the transport dispatcher's
            // inline future; unrelated commands share that dispatch boundary.
            Box::pin(self.planning_publish_locked(tenant_id, project_id, bearer, req, None)),
        )
        .await
    }

    /// Interrupt the authenticated command at a real durable writeback boundary.
    /// This is only compiled into the isolated PostgreSQL regression harness.
    #[cfg(feature = "pg-tests")]
    pub async fn planning_publish_abort_for_test(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningPublishRequest,
        boundary: &str,
    ) -> PgResult<Value> {
        require_request_id(&req.request_id)?;
        self.with_planning_command_lock(
            tenant_id,
            project_id,
            &req.request_id,
            Box::pin(self.planning_publish_locked(
                tenant_id,
                project_id,
                bearer,
                req,
                Some(boundary),
            )),
        )
        .await
    }

    async fn planning_publish_locked(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        req: &PlanningPublishRequest,
        abort: Option<&str>,
    ) -> PgResult<Value> {
        let intent = serde_json::to_value(req).map_err(|e| PgError::Protocol(e.to_string()))?;
        require_request_id(&req.request_id)?;
        require_protocol(req.protocol_version)?;
        let op = if req.activate {
            "planning.activate"
        } else {
            "planning.publish"
        };
        let hash = intent_hash(op, &intent)?;
        if req.activate && req.impact_proven {
            self.preflight_fresh_activation(tenant_id, project_id, bearer, req, &hash)
                .await?;
        }
        let reserved = self
            .reserve_planning_receipt(
                tenant_id,
                project_id,
                bearer,
                &req.request_id,
                op,
                &hash,
                &req.candidate_id,
                &json!({"canonical_request":intent}),
                None,
            )
            .await?;
        if let PlanningReservation::Completed(existing) = reserved {
            return Ok(existing);
        }
        let result = if req.activate {
            let receipt_id = if let Some(id) = req.publish_receipt_id.as_deref() {
                id.to_string()
            } else if let Some(original) = self
                .get_planning_activation_receipt(tenant_id, project_id, bearer, &req.request_id)
                .await?
            {
                // Activation may have committed before this command's reply was
                // finalized. Its baseline has moved; recover the original
                // publication instead of republishing the now-stale candidate.
                // Reservation already bound the complete request and identity;
                // writeback still verifies the immutable original intent.
                if original["candidate_id"] != req.candidate_id
                    || original["candidate_digest"] != req.candidate_digest
                {
                    return Err(PgError::SourceDivergence);
                }
                original["publish_receipt_id"]
                    .as_str()
                    .ok_or(PgError::SourceDivergence)?
                    .to_string()
            } else {
                let published = self
                    .publish_or_existing(
                        tenant_id,
                        project_id,
                        bearer,
                        &req.candidate_id,
                        &req.candidate_digest,
                    )
                    .await?;
                published["receipt_id"]
                    .as_str()
                    .ok_or_else(|| PgError::Protocol("publish receipt missing".into()))?
                    .to_string()
            };
            if abort == Some("after_publication_before_journal") {
                return Err(PgError::Protocol(
                    "injected writeback interruption: after_publication_before_journal".into(),
                ));
            }
            let activated = self
                .activate_planning_writeback_registered_inner(
                    tenant_id,
                    project_id,
                    bearer,
                    &req.request_id,
                    &receipt_id,
                    req.impact_proven,
                    &req.stopped_work_ids,
                    abort,
                )
                .await?;
            json!({
                "publish_receipt_id": receipt_id,
                "activation": activated,
                "next_step": null
            })
        } else {
            let published = self
                .publish_or_existing(
                    tenant_id,
                    project_id,
                    bearer,
                    &req.candidate_id,
                    &req.candidate_digest,
                )
                .await?;
            json!({
                "publish": published,
                "activation": null,
                "next_step": "after disconnect query planning.outcome with this request_id; to activate later call publish with activate=true, publish_receipt_id from this result, and a new request_id after stop/reconcile"
            })
        };
        self.finalize_planning_receipt(
            tenant_id,
            project_id,
            bearer,
            &req.request_id,
            op,
            &hash,
            result,
        )
        .await
    }

    /// Activate using the project's registered sole source — never a client path/URL.
    pub async fn activate_planning_writeback_registered(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        request_id: &str,
        publish_receipt_id: &str,
        impact_proven: bool,
        stopped_work_ids: &[String],
    ) -> PgResult<Value> {
        self.activate_planning_writeback_registered_inner(
            tenant_id,
            project_id,
            bearer,
            request_id,
            publish_receipt_id,
            impact_proven,
            stopped_work_ids,
            None,
        )
        .await
    }

    async fn activate_planning_writeback_registered_inner(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        request_id: &str,
        publish_receipt_id: &str,
        impact_proven: bool,
        stopped_work_ids: &[String],
        abort: Option<&str>,
    ) -> PgResult<Value> {
        let binding = self
            .load_registered_sole_source(tenant_id, project_id, bearer)
            .await?;
        match binding.kind {
            SoleSourceKind::ServerDirectory => {
                let ledger = binding
                    .ledger_relative_path
                    .clone()
                    .unwrap_or_else(|| "ledger.yaml".into());
                if ledger.contains("..")
                    || ledger.starts_with('/')
                    || ledger.contains('\\')
                    || ledger.contains(':')
                {
                    return Err(PgError::UnsafeSourcePath(ledger));
                }
                let req = WritebackActivateRequest {
                    request_id: request_id.into(),
                    publish_receipt_id: publish_receipt_id.into(),
                    source_root: PathBuf::from(&binding.locator),
                    ledger_relative_path: ledger,
                    impact_proven,
                    stopped_work_ids: stopped_work_ids.to_vec(),
                };
                self.activate_planning_writeback_inner(tenant_id, project_id, bearer, &req, abort)
                    .await
            }
            SoleSourceKind::PrivateManagementRepo => Err(PgError::Unsupported(
                "private management repo writeback adapter is not enabled for MCP/HTTP; register a server_directory sole source or use the operator-local writeback path".into(),
            )),
        }
    }

    async fn candidate_draft_revision(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        candidate_id: &str,
    ) -> PgResult<i32> {
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        crate::delegation_auth::authorize_project_action(
            &tx,
            &mut auth,
            project_id,
            awr_team::Action::PlanningEditDraft,
        )
        .await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT draft_revision FROM awr_team.planning_candidates
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant_id, &project_id, &candidate_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("planning candidate not found".into()))?;
        let revision: i32 = row.get(0);
        tx.commit().await?;
        Ok(revision)
    }

    /// A crashed edit already replaced `changes` and bumped revision. Applying
    /// the same request again would bump a second time.
    async fn replay_applied_draft_edit(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        candidate_id: &str,
        pre_revision: i32,
        req: &PlanningDraftRequest,
    ) -> PgResult<Option<Value>> {
        let requested =
            serde_json::to_value(&req.changes).map_err(|e| PgError::Protocol(e.to_string()))?;
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        crate::delegation_auth::authorize_project_action(
            &tx,
            &mut auth,
            project_id,
            awr_team::Action::PlanningEditDraft,
        )
        .await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT c.draft_revision, c.candidate_digest, c.state, (c.changes_json = $4::jsonb),
                        c.self_approve_policy_json, c.requested_allow_self_approve_ordinary,
                        h.edit_request_id, h.actor_id, h.client_id, h.editor_person_id
                 FROM awr_team.planning_candidates c
                 JOIN awr_team.planning_candidate_history h
                   ON (h.tenant_id,h.project_id,h.candidate_id,h.draft_revision,h.candidate_digest) =
                      (c.tenant_id,c.project_id,c.id,c.draft_revision,c.candidate_digest)
                 WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.id=$3",
                &[&tenant_id, &project_id, &candidate_id, &requested],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("planning candidate not found".into()))?;
        let revision: i32 = row.get(0);
        let digest: String = row.get(1);
        let state: String = row.get(2);
        let same_changes: bool = row.get(3);
        let member = super::planning::planning_member(&tx, &auth).await?;
        tx.commit().await?;
        // Equal changes can come from another writer. Only the exact reserved
        // edit may recover this version and its policy.
        if same_changes
            && pre_revision.checked_add(1) == Some(revision)
            && row.get::<_, Option<&str>>(6) == Some(req.request_id.as_str())
            && row.get::<_, &str>(7) == auth.actor_id
            && row.get::<_, &str>(8) == auth.client_id
            && row.get::<_, Option<&str>>(9) == Some(member.as_str())
        {
            return Ok(Some(json!({
                "candidate_id": candidate_id,
                "draft_revision": revision,
                "candidate_digest": digest,
                "state": state,
                "prior_approval_cleared": state == "drafting",
                "self_approve_policy": super::planning::stored_draft_policy(row.get(4), row.get(5))?,
                "resumed": true
            })));
        }
        if revision == pre_revision {
            return Ok(None);
        }
        Err(PgError::Protocol(
            "planning draft changed during an incomplete edit; inspect the candidate before using a new request_id".into(),
        ))
    }

    async fn existing_approval_result(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        candidate_id: &str,
        candidate_digest: &str,
    ) -> PgResult<Option<Value>> {
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        crate::delegation_auth::authorize_project_action(
            &tx,
            &mut auth,
            project_id,
            awr_team::Action::PlanningApprove,
        )
        .await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT a.id, a.draft_revision, a.self_approved, c.delivery_completion_policy
                 FROM awr_team.planning_approvals a
                 JOIN awr_team.planning_candidates c
                   ON c.tenant_id=a.tenant_id AND c.project_id=a.project_id AND c.id=a.candidate_id
                 WHERE a.tenant_id=$1 AND a.project_id=$2 AND a.candidate_id=$3
                   AND a.candidate_digest=$4 AND c.state='approved'
                   AND c.candidate_digest=a.candidate_digest AND c.draft_revision=a.draft_revision
                   AND a.approver_actor_id=$5 AND a.approver_client_id=$6
                 ORDER BY a.decided_at DESC
                 LIMIT 1",
                &[
                    &tenant_id,
                    &project_id,
                    &candidate_id,
                    &candidate_digest,
                    &auth.actor_id,
                    &auth.client_id,
                ],
            )
            .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let approval_id: String = row.get(0);
        let draft_revision: i32 = row.get(1);
        let self_approved: bool = row.get(2);
        let delivery_policy: String = row.get(3);
        tx.commit().await?;
        Ok(Some(json!({
            "approval_id": approval_id,
            "candidate_id": candidate_id,
            "candidate_digest": candidate_digest,
            "draft_revision": draft_revision,
            "self_approved": self_approved,
            "state": "approved",
            "delivery_completion_policy": delivery_policy,
            "independent_review_downgraded": false,
            "resumed": true
        })))
    }

    async fn publish_or_existing(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        candidate_id: &str,
        candidate_digest: &str,
    ) -> PgResult<Value> {
        match self
            .publish_planning_candidate(
                tenant_id,
                project_id,
                bearer,
                candidate_id,
                candidate_digest,
            )
            .await
        {
            Ok(published) => Ok(published),
            Err(PgError::CandidateNotApproved) => self
                .existing_publish_result(
                    tenant_id,
                    project_id,
                    bearer,
                    candidate_id,
                    candidate_digest,
                )
                .await?
                .ok_or(PgError::CandidateNotApproved),
            Err(error) => Err(error),
        }
    }

    async fn existing_publish_result(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        candidate_id: &str,
        candidate_digest: &str,
    ) -> PgResult<Option<Value>> {
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        crate::delegation_auth::authorize_project_action(
            &tx,
            &mut auth,
            project_id,
            awr_team::Action::PlanningPublish,
        )
        .await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT id, draft_revision, approval_id, source_writeback_pending
                 FROM awr_team.planning_publish_receipts
                 WHERE tenant_id=$1 AND project_id=$2 AND candidate_id=$3 AND candidate_digest=$4
                 ORDER BY created_at DESC
                 LIMIT 1",
                &[&tenant_id, &project_id, &candidate_id, &candidate_digest],
            )
            .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let receipt_id: String = row.get(0);
        let draft_revision: i32 = row.get(1);
        let approval_id: String = row.get(2);
        let pending: bool = row.get(3);
        tx.commit().await?;
        Ok(Some(json!({
            "receipt_id": receipt_id,
            "candidate_id": candidate_id,
            "candidate_digest": candidate_digest,
            "draft_revision": draft_revision,
            "approval_id": approval_id,
            "state": "published",
            "source_writeback_pending": pending,
            "source_bytes_written": !pending,
            "resumed": true
        })))
    }

    async fn load_registered_sole_source(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
    ) -> PgResult<SoleSourceBinding> {
        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        crate::delegation_auth::authorize_project_action(
            &tx,
            &mut auth,
            project_id,
            awr_team::Action::PlanningPublish,
        )
        .await?;
        let row = tx
            .query_opt(
                "SELECT s.source_ref_json
                 FROM awr_team.projects p
                 JOIN awr_team.source_snapshots s
                   ON s.tenant_id=p.tenant_id AND s.project_id=p.id
                  AND s.id=p.active_snapshot_id
                 WHERE p.tenant_id=$1 AND p.id=$2",
                &[&tenant_id, &project_id],
            )
            .await?
            .ok_or_else(|| {
                PgError::Protocol(
                    "no active source snapshot; ingest and activate a sole-source package first"
                        .into(),
                )
            })?;
        let source_ref: Value = row.get(0);
        let sole = source_ref
            .get("sole_source")
            .cloned()
            .ok_or_else(|| PgError::Protocol("active source lacks sole_source binding".into()))?;
        if sole.is_null() {
            return Err(PgError::Protocol(
                "active source lacks sole_source binding".into(),
            ));
        }
        let binding: SoleSourceBinding = serde_json::from_value(sole)
            .map_err(|e| PgError::Protocol(format!("invalid registered sole_source: {e}")))?;
        tx.commit().await?;
        Ok(binding)
    }
}
