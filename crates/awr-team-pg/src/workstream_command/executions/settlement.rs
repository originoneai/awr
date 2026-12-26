//! Explicit lower-trust settlement of the exact admitted workspace resources.
//! Caller assertions never attest to an OS sandbox or external repository effects.
use super::*;
use awr_team::{ExecutionSettlementMode, ExecutionSettlementPolicy};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    pub workspace_id: String,
    pub input_digest: String,
    pub environment_digest: String,
    pub claim_id: String,
    pub expected_fence: String,
    pub expected_lease_version: String,
    pub executor_stopped: Option<bool>,
    pub no_external_effects: Option<bool>,
}

impl Declaration {
    pub(super) fn validate(&self) -> PgResult<()> {
        ExecutionSettlementPolicy {
            mode: ExecutionSettlementMode::IndependentWorkspaceV1,
            workspace_id: self.workspace_id.clone(),
        }
        .validate()
        .map_err(|_| invalid())?;
        if !digest(&self.input_digest)
            || !digest(&self.environment_digest)
            || !identity(&self.claim_id)
            || canonical_positive_receipt_version(&self.expected_fence).is_none()
            || canonical_positive_receipt_version(&self.expected_lease_version).is_none()
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ResourceProof {
    reservation_id: String,
    kind: String,
    key: String,
    workspace_id: String,
    fence: String,
    admission_lease_version: String,
}

pub(super) struct Settled {
    pub policy: ExecutionSettlementPolicy,
    pub declaration: Declaration,
    pub resources: Vec<ResourceProof>,
    lease_observation: Option<LeaseObservation>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LeaseObservation {
    basis: LeaseBasis,
    expires_at: String,
    observed_at: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum LeaseBasis {
    Live,
    ExpiredCurrent,
}

async fn terminal_lease(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    ownership: i64,
    run: &Row,
    policy: &ExecutionSettlementPolicy,
    declaration: &Declaration,
) -> PgResult<Option<LeaseObservation>> {
    let session = run
        .get::<_, Option<String>>("session_id")
        .ok_or(PgError::Forbidden)?;
    match policy.mode {
        ExecutionSettlementMode::IndependentWorkspaceV1 => {
            claims::require_live(
                tx,
                tenant,
                project,
                auth,
                command,
                ownership,
                &session,
                &declaration.claim_id,
                &declaration.expected_fence,
                &declaration.expected_lease_version,
            )
            .await?;
            Ok(None)
        }
        ExecutionSettlementMode::IndependentWorkspaceV2 => {
            let observed = claims::current_terminal_lease(
                tx,
                tenant,
                project,
                auth,
                command,
                ownership,
                &session,
                &declaration.claim_id,
                &declaration.expected_fence,
                &declaration.expected_lease_version,
            )
            .await?;
            Ok(Some(LeaseObservation {
                basis: if observed.live {
                    LeaseBasis::Live
                } else {
                    LeaseBasis::ExpiredCurrent
                },
                expires_at: observed.expires_at,
                observed_at: observed.observed_at,
            }))
        }
    }
}

pub(super) fn normalized_scope(paths: &[String]) -> PgResult<Vec<String>> {
    if paths.is_empty() || paths.len() > 128 || paths.iter().any(|p| !canonical_path(p)) {
        return Err(PgError::ScopeExceeded);
    }
    let normalized = paths
        .iter()
        .map(|p| crate::graph::normalize_resource_key("dir", p))
        .collect::<PgResult<Vec<_>>>()?;
    if normalized.iter().collect::<BTreeSet<_>>().len() != normalized.len() {
        return Err(PgError::ScopeExceeded);
    }
    Ok(normalized)
}

pub(crate) fn policy(run: &Row) -> PgResult<Option<ExecutionSettlementPolicy>> {
    run.get::<_, Option<Value>>("settlement_policy_json")
        .map(|value| {
            let policy: ExecutionSettlementPolicy =
                serde_json::from_value(value).map_err(|_| PgError::SourceDivergence)?;
            policy.validate().map_err(|_| PgError::SourceDivergence)?;
            Ok(policy)
        })
        .transpose()
}

/// A terminal report of a caller-managed run admitted under a stored settlement policy must state
/// both declarations as booleans. Omission or a null (an unreplaced `reporting_hint` placeholder)
/// is indistinguishable from an accident, so it is refused before any write instead of committing
/// a recovery barrier the member cannot clear. `outcome=unknown` remains the way to say "I do not
/// know"; explicit false declarations keep their fail-closed recovery path in `evaluate`.
pub(super) fn require_terminal_declarations(
    run: &Row,
    outcome: &str,
    declaration: Option<&Declaration>,
) -> PgResult<()> {
    if outcome == "unknown"
        || run.get::<_, Option<String>>("admission_mode").as_deref() != Some("caller_managed")
        || policy(run)?.is_none()
    {
        return Ok(());
    }
    let missing = match declaration {
        None => "workspace_settlement",
        Some(d) if d.executor_stopped.is_none() => "executor_stopped",
        Some(d) if d.no_external_effects.is_none() => "no_external_effects",
        Some(_) => return Ok(()),
    };
    Err(PgError::settlement_declaration_incomplete(missing))
}

/// Bind advice to recorded admission without asserting that the executor stopped.
pub(super) fn reporting_hint(run: &Row, policy: &ExecutionSettlementPolicy) -> Value {
    json!({
        "when":"this admitted workspace run has actually stopped, its original claim remains current, and external publication has not begun",
        "because":"caller_managed workspace settlement requires an explicit terminal declaration",
        "action":{
            "op":"execution.report",
            "declared_scope":run.get::<_,Value>("declared_scope_json"),
            "workspace_settlement":{
                "workspace_id":policy.workspace_id,
                "input_digest":run.get::<_,Option<String>>("input_digest"),
                "environment_digest":run.get::<_,Option<String>>("environment_digest"),
                "claim_id":run.get::<_,Option<String>>("claim_id"),
                "expected_fence":run.get::<_,i64>("fence").to_string(),
                "expected_lease_version":run.get::<_,i64>("claim_lease_version").to_string(),
                "executor_stopped":null,"no_external_effects":null
            },
            "note":"Bound CLI: awr team execution report --help. Report changed paths, including deletions, not read-only inputs. Measure the environment digest. Omit baseline_transition unless importing a Git baseline. Outside-scope imports need a reviewed baseline task. Settle before push/publication, external review, shared-target merge or deployment; use separate delivery operations. Prior or unknown external effects from this run require recovery; never declare no_external_effects=true for them. V1 needs a live lease; V2 allows unchanged-claim elapsed time, never execution after expiry. Success binds exact artifact bytes. A succeeded, failed or cancelled report must replace both null placeholders with true or false; omission or null is refused unchanged. False or outcome unknown keeps recovery; no new authority."
        },
        "recheck_on":"contract, epoch, claim, execution or effects change"
    })
}

async fn exact_resources(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
    policy: &ExecutionSettlementPolicy,
    active: bool,
) -> PgResult<Option<Vec<ResourceProof>>> {
    let declared: Vec<String> = serde_json::from_value(run.get("declared_scope_json"))
        .map_err(|_| PgError::SourceDivergence)?;
    let paths = normalized_scope(&declared)?;
    let execution: String = run.get("id");
    let work: String = run.get("work_id");
    let fence: i64 = run.get("fence");
    let generation: i64 = run
        .get::<_, Option<i64>>("admission_lease_version")
        .ok_or(PgError::SourceDivergence)?;
    let rows = tx
        .query(
            "SELECT id,execution_id,resource_kind,canonical_key,worktree_id,lease_generation,fence,state
             FROM awr_team.resource_reservations
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND (($5 AND state IN ('reserved','unknown')) OR (NOT $5 AND execution_id=$4))
             ORDER BY id",
            &[&tenant, &project, &work, &execution, &active],
        )
        .await?;
    if rows.len() != paths.len() {
        return Ok(None);
    }
    let mut keys = BTreeSet::new();
    let mut resources = Vec::new();
    for row in rows {
        let key: String = row.get(3);
        if row.get::<_, Option<String>>(1).as_deref() != Some(&execution)
            || row.get::<_, String>(2) != "dir"
            || !paths.contains(&key)
            || !keys.insert(key.clone())
            || row.get::<_, String>(4) != policy.workspace_id
            || row.get::<_, i64>(5) != generation
            || row.get::<_, i64>(6) != fence
            || row.get::<_, String>(7) != if active { "reserved" } else { "released" }
        {
            return Ok(None);
        }
        resources.push(ResourceProof {
            reservation_id: row.get(0),
            kind: "dir".into(),
            key,
            workspace_id: policy.workspace_id.clone(),
            fence: fence.to_string(),
            admission_lease_version: generation.to_string(),
        });
    }
    Ok(Some(resources))
}

pub(super) async fn evaluate(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    ownership: i64,
    run: &Row,
    contract: &awr_team::WorkContract,
    declaration: Option<&Declaration>,
    outcome: &str,
    scope_violation: bool,
) -> PgResult<Option<Settled>> {
    let Some(declaration) = declaration else {
        return Ok(None);
    };
    let stored = policy(run)?.ok_or(PgError::PreconditionsChanged)?;
    // Invalid identity declarations fail before any caller receipt is written.
    if run.get::<_, Option<String>>("admission_mode").as_deref() != Some("caller_managed")
        || declaration.workspace_id != stored.workspace_id
        || run.get::<_, Option<String>>("input_digest").as_deref()
            != Some(&declaration.input_digest)
        || run.get::<_, Option<String>>("claim_id").as_deref() != Some(&declaration.claim_id)
        || run.get::<_, i64>("fence") != version(&declaration.expected_fence)?
        || run.get::<_, i64>("claim_lease_version") != version(&declaration.expected_lease_version)?
        || (stored.mode == ExecutionSettlementMode::IndependentWorkspaceV2
            && run
                .get::<_, Option<String>>("environment_digest")
                .is_some_and(|digest| digest != declaration.environment_digest))
    {
        return Err(PgError::PreconditionsChanged);
    }
    let generation = run
        .get::<_, Option<i64>>("admission_lease_version")
        .ok_or(PgError::PreconditionsChanged)?;
    if generation > version(&declaration.expected_lease_version)? {
        return Err(PgError::PreconditionsChanged);
    }
    if declaration.executor_stopped != Some(true)
        || declaration.no_external_effects != Some(true)
        || outcome == "unknown"
        || scope_violation
        || run.get::<_, String>("state") != "running"
        || run.get::<_, bool>("recovery_blocked")
        || (stored.mode == ExecutionSettlementMode::IndependentWorkspaceV1
            && !run.get::<_, bool>("lease_live"))
        || run.get::<_, String>("contract_hash") != command.expected_contract_hash
        || contract.execution_settlement.as_ref() != Some(&stored)
    {
        return Ok(None);
    }
    let lease_observation = match terminal_lease(
        tx,
        tenant,
        project,
        auth,
        command,
        ownership,
        run,
        &stored,
        declaration,
    )
    .await
    {
        Ok(observation) => observation,
        Err(PgError::LeaseExpired) => return Ok(None),
        Err(error) => return Err(error),
    };
    let protected: bool = tx.query_one(
        "SELECT
          NOT EXISTS(SELECT 1 FROM awr_team.work_contracts c JOIN awr_team.work_scopes s
            ON s.tenant_id=c.tenant_id AND s.project_id=c.project_id AND s.id=c.scope_id
            WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND c.scope_id='main'
              AND c.work_id=$4 AND c.definition_state='enabled' AND s.status='active')
          OR EXISTS(SELECT 1 FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2 AND work_id=$4
            AND id<>$5 AND state NOT IN ('succeeded','failed','cancelled'))
          OR EXISTS(SELECT 1 FROM awr_team.outbox WHERE tenant_id=$1 AND project_id=$2 AND aggregate_id=$5)
          OR EXISTS(SELECT 1 FROM awr_team.execution_receipts WHERE tenant_id=$1 AND project_id=$2 AND execution_id=$5)
          OR EXISTS(SELECT 1 FROM awr_team.planning_change_action_blocks WHERE tenant_id=$1 AND project_id=$2 AND work_id=$4 AND active=true)
          OR EXISTS(SELECT 1 FROM awr_team.dependency_bindings WHERE tenant_id=$1 AND project_id=$2 AND downstream_work_id=$4 AND valid=false)",
        &[&tenant, &project, &auth.snapshot, &command.work_id, &run.get::<_, String>("id")],
    ).await?.get(0);
    if protected {
        return Ok(None);
    }
    let Some(resources) = exact_resources(tx, tenant, project, run, &stored, true).await? else {
        return Ok(None);
    };
    Ok(Some(Settled {
        policy: stored,
        declaration: declaration.clone(),
        resources,
        lease_observation,
    }))
}

pub(super) async fn release(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    run: &Row,
    settled: &Settled,
) -> PgResult<()> {
    let ids: Vec<_> = settled
        .resources
        .iter()
        .map(|r| r.reservation_id.clone())
        .collect();
    let affected = tx
        .execute(
            "UPDATE awr_team.resource_reservations SET state='released'
         WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND execution_id=$4
           AND id=ANY($5) AND state='reserved'",
            &[
                &tenant,
                &project,
                &run.get::<_, String>("work_id"),
                &run.get::<_, String>("id"),
                &ids,
            ],
        )
        .await?;
    if affected != ids.len() as u64 {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(())
}

impl Settled {
    pub(super) async fn recheck_lease(
        &mut self,
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        command: &WorkstreamCommand,
        ownership: i64,
        run: &Row,
    ) -> PgResult<()> {
        self.lease_observation = terminal_lease(
            tx,
            tenant,
            project,
            auth,
            command,
            ownership,
            run,
            &self.policy,
            &self.declaration,
        )
        .await?;
        Ok(())
    }

    pub(super) fn bind_payload(&self, payload: &mut Value, run: &Row, session_version: &str) {
        let fields = json!({
            "execution_id": run.get::<_, String>("id"), "work_id": run.get::<_, String>("work_id"),
            "claim_id": self.declaration.claim_id, "fence": self.declaration.expected_fence,
            "input_digest": self.declaration.input_digest, "environment_digest": self.declaration.environment_digest,
            "session_version": session_version, "admission_mode": "caller_managed",
            "admission_lease_version": run.get::<_, Option<i64>>("admission_lease_version").map(|v| v.to_string()),
            "settlement_policy": self.policy, "workspace_settlement": self.declaration,
            "terminal_reported": true, "effects_settled": true, "artifact_verified": false,
            "settlement_scope": "admitted_workspace_paths", "resource_proof": self.resources,
        });
        payload
            .as_object_mut()
            .expect("caller payload")
            .extend(fields.as_object().unwrap().clone());
        // V1 receipts keep their original closed shape and canonical digest.
        if let Some(observation) = &self.lease_observation {
            payload["lease_observation"] = json!(observation);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceReceipt {
    outcome: String,
    output_digest: Option<String>,
    observed_paths: Vec<String>,
    note: String,
    client_id: String,
    session_id: String,
    session_version: String,
    workstream_id: String,
    ownership_version: String,
    execution_version: String,
    coordinator_epoch: String,
    contract_hash: String,
    scope_violation: bool,
    execution_id: String,
    work_id: String,
    claim_id: String,
    fence: String,
    input_digest: String,
    environment_digest: String,
    admission_mode: String,
    admission_lease_version: String,
    settlement_policy: ExecutionSettlementPolicy,
    workspace_settlement: Declaration,
    terminal_reported: bool,
    effects_settled: bool,
    artifact_verified: bool,
    settlement_scope: String,
    resource_proof: Vec<ResourceProof>,
    #[serde(default, rename = "lease_observation")]
    _lease_observation: Option<LeaseObservation>,
    #[serde(default, rename = "baseline_transition")]
    _baseline_transition: Option<baseline_transition::BaselineTransition>,
    #[serde(default, rename = "baseline_transition_provenance")]
    _baseline_transition_provenance: Option<Value>,
    #[serde(default, rename = "reviewed_receipt_id")]
    _reviewed_receipt_id: Option<()>,
}

pub(crate) struct ReceiptVerifyContext<'a> {
    pub work_id: &'a str,
    pub workstream_id: &'a str,
    pub ownership_version: &'a str,
    pub contract_hash: &'a str,
    pub coordinator_epoch: &'a str,
    pub snapshot_id: &'a str,
}

/// The caller supplies a digest only after re-reading and verifying artifact bytes.
pub(crate) async fn verify_receipt_with_context(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    ctx: &ReceiptVerifyContext<'_>,
    run: &Row,
    payload: &Value,
    artifact_digest: Option<&str>,
) -> PgResult<Value> {
    verify_receipt_at_version_with_context(
        tx,
        tenant,
        project,
        ctx,
        run,
        payload,
        artifact_digest,
        run.get::<_, i64>("execution_version"),
        true,
    )
    .await
}

/// Verify that a settled caller receipt's `lease_observation` field matches the
/// execution's admitted settlement policy mode (absent under V1, valid typed
/// timestamp comparison under V2).
pub(crate) async fn verify_lease_observation_for_policy(
    tx: &Transaction<'_>,
    run: &Row,
    payload: &Value,
) -> PgResult<bool> {
    let Ok(Some(stored)) = policy(run) else {
        return Ok(false);
    };
    let lease_observation: Option<LeaseObservation> = match payload.get("lease_observation") {
        None => None,
        Some(v) => match serde_json::from_value(v.clone()) {
            Ok(obs) => Some(obs),
            Err(_) => return Ok(false),
        },
    };
    match (stored.mode, &lease_observation) {
        (ExecutionSettlementMode::IndependentWorkspaceV1, None)
            if payload.get("lease_observation").is_none() =>
        {
            Ok(true)
        }
        (ExecutionSettlementMode::IndependentWorkspaceV2, Some(observation)) => {
            let valid = tx
                .query_one(
                    "SELECT CASE WHEN $1='live' THEN $2::text::timestamptz>$3::text::timestamptz
                 ELSE $2::text::timestamptz<=$3::text::timestamptz END",
                    &[
                        &if observation.basis == LeaseBasis::Live {
                            "live"
                        } else {
                            "expired_current"
                        },
                        &observation.expires_at,
                        &observation.observed_at,
                    ],
                )
                .await
                .map(|r| r.get::<_, bool>(0))
                .unwrap_or(false);
            Ok(valid)
        }
        _ => Ok(false),
    }
}

/// Shared verifier for workspace-settled `caller_asserted` receipts, parameterized
/// by the execution version that immediately followed that receipt so both direct
/// completion and reconciled chains run the exact same settlement checks.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn verify_receipt_at_version_with_context(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    ctx: &ReceiptVerifyContext<'_>,
    run: &Row,
    payload: &Value,
    artifact_digest: Option<&str>,
    expected_terminal_version: i64,
    require_exec_workspace_settled_flag: bool,
) -> PgResult<Value> {
    let receipt: WorkspaceReceipt =
        serde_json::from_value(payload.clone()).map_err(|_| PgError::EvidenceInvalid)?;
    let baseline_transition_provenance = baseline_transition::validate_stored_receipt(payload)?;
    receipt
        .workspace_settlement
        .validate()
        .map_err(|_| PgError::EvidenceInvalid)?;
    receipt
        .settlement_policy
        .validate()
        .map_err(|_| PgError::EvidenceInvalid)?;
    let stored = policy(run)
        .map_err(|_| PgError::EvidenceInvalid)?
        .ok_or(PgError::EvidenceInvalid)?;
    if !verify_lease_observation_for_policy(tx, run, payload).await? {
        return Err(PgError::EvidenceInvalid);
    }
    let retained_session_version: Option<i64> = match run.get::<_, Option<String>>("session_id") {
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
    let declaration = &receipt.workspace_settlement;
    let parsed_exec_version = canonical_positive_receipt_version(&receipt.execution_version)
        .filter(|&v| v >= 2)
        .ok_or(PgError::EvidenceInvalid)?;
    let terminal_version = parsed_exec_version.checked_add(1);
    if receipt.outcome != "succeeded"
        || !receipt.terminal_reported
        || !receipt.effects_settled
        || receipt.artifact_verified
        || !run.get::<_, bool>("terminal_reported")
        || (require_exec_workspace_settled_flag && !run.get::<_, bool>("workspace_effects_settled"))
        || receipt.scope_violation
        || receipt.settlement_scope != "admitted_workspace_paths"
        || receipt.admission_mode != "caller_managed"
        || run.get::<_, Option<String>>("admission_mode").as_deref() != Some("caller_managed")
        || receipt.execution_id != run.get::<_, String>("id")
        || receipt.work_id != ctx.work_id
        || receipt.client_id
            != run
                .get::<_, Option<String>>("executor_client_id")
                .unwrap_or_default()
        || receipt.session_id
            != run
                .get::<_, Option<String>>("session_id")
                .unwrap_or_default()
        || canonical_positive_receipt_version(&receipt.session_version)
            .zip(retained_session_version)
            .is_none_or(|(declared, retained)| declared > retained)
        || receipt.workstream_id != ctx.workstream_id
        || receipt.ownership_version != ctx.ownership_version
        || terminal_version != Some(expected_terminal_version)
        || receipt.coordinator_epoch != ctx.coordinator_epoch
        || run.get::<_, Option<String>>("coordinator_epoch").as_deref()
            != Some(&receipt.coordinator_epoch)
        || receipt.contract_hash != ctx.contract_hash
        || receipt.contract_hash != run.get::<_, String>("contract_hash")
        || receipt.claim_id != run.get::<_, Option<String>>("claim_id").unwrap_or_default()
        || receipt.claim_id != declaration.claim_id
        || receipt.fence != declaration.expected_fence
        || canonical_positive_receipt_version(&receipt.fence) != Some(run.get::<_, i64>("fence"))
        || canonical_positive_receipt_version(&receipt.admission_lease_version)
            != run.get::<_, Option<i64>>("admission_lease_version")
        || canonical_positive_receipt_version(&declaration.expected_lease_version)
            .zip(canonical_positive_receipt_version(
                &receipt.admission_lease_version,
            ))
            .zip(retained_lease_version)
            .is_none_or(|((declared, admitted), retained)| {
                declared < admitted || declared > retained
            })
        || receipt.settlement_policy != stored
        || declaration.workspace_id != stored.workspace_id
        || declaration.executor_stopped != Some(true)
        || declaration.no_external_effects != Some(true)
        || receipt.input_digest != declaration.input_digest
        || run.get::<_, Option<String>>("input_digest").as_deref() != Some(&receipt.input_digest)
        || receipt.environment_digest != declaration.environment_digest
        || run
            .get::<_, Option<String>>("environment_digest")
            .as_deref()
            != Some(&receipt.environment_digest)
        || receipt.output_digest.as_deref() != artifact_digest
        || artifact_digest.is_none()
        || run.get::<_, Option<String>>("result_digest").as_deref() != artifact_digest
        || run.get::<_, Option<Value>>("observed_paths_json") != Some(json!(receipt.observed_paths))
        || receipt.note.trim().is_empty()
        || receipt.note.len() > 4096
        || receipt.note.contains('\0')
    {
        return Err(PgError::EvidenceInvalid);
    }
    let current_text: String = tx
        .query_opt(
            "SELECT contract_json::text FROM awr_team.work_contracts WHERE tenant_id=$1 AND project_id=$2
         AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &ctx.snapshot_id, &ctx.work_id],
        )
        .await?
        .ok_or(PgError::EvidenceInvalid)?
        .get(0);
    let contract: awr_team::WorkContract =
        serde_json::from_str(&current_text).map_err(|_| PgError::EvidenceInvalid)?;
    let declared: Vec<String> = serde_json::from_value(run.get("declared_scope_json"))
        .map_err(|_| PgError::EvidenceInvalid)?;
    let claim_id: Option<String> = run.get("claim_id");
    if contract.work_id.as_str() != ctx.work_id
        || contract.hash().map_err(|_| PgError::EvidenceInvalid)? != ctx.contract_hash
        || contract.execution_settlement.as_ref() != Some(&stored)
        || require_paths(&contract, &declared).is_err()
        || receipt.observed_paths.len() > 128
        || receipt
            .observed_paths
            .iter()
            .any(|path| !canonical_path(path))
        || observed_paths_exceed_effective_scope(
            tx,
            tenant,
            project,
            ctx.work_id,
            claim_id.as_deref(),
            &contract,
            &declared,
            &receipt.observed_paths,
        )
        .await?
    {
        return Err(PgError::EvidenceInvalid);
    }
    let resources = exact_resources(tx, tenant, project, run, &stored, false)
        .await
        .map_err(|_| PgError::EvidenceInvalid)?
        .ok_or(PgError::EvidenceInvalid)?;
    if resources != receipt.resource_proof {
        return Err(PgError::EvidenceInvalid);
    }
    let mut binding = json!({"execution_basis": "caller_asserted_workspace_settled", "settlement_mode": stored.mode,
        "workspace_id": stored.workspace_id, "terminal_reported": true, "artifact_verified": true,
        "effects_settled": true, "settlement_scope": "admitted_workspace_paths"});
    if let Some(provenance) = baseline_transition_provenance {
        binding["baseline_transition_provenance"] = provenance;
    }
    Ok(binding)
}

/// Maximum execution receipt version representable in the 1–18 digit canonical
/// decimal ordering domain (`^[1-9][0-9]{0,17}$`).
pub(crate) const MAX_RECEIPT_VERSION: i64 = 999_999_999_999_999_999;

/// Canonical positive 1–18 digit decimal string matching SQL receipt ordering
/// (`^[1-9][0-9]{0,17}$`) and source-activation terminal version checks.
pub(crate) fn canonical_positive_receipt_version(s: &str) -> Option<i64> {
    if s.is_empty() || s.len() > 18 || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse::<i64>().ok().filter(|&v| v > 0)
}

/// Canonical positive signed 64-bit decimal string (`1..=i64::MAX`, no leading zeros)
/// for BIGINT counters (`grant_version`, `inspection_generation`, `selection_version`)
/// that are not SQL-lexicographically ordered receipt coordinates.
pub(crate) fn canonical_positive_i64(s: &str) -> Option<i64> {
    if s.is_empty() || s.len() > 19 || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse::<i64>().ok().filter(|&v| v > 0)
}

/// Validate a retained `workspace_settlement` declaration on an unsettled caller
/// receipt against the admitted settlement policy, run identity, and retained
/// monotonic lease counter bound.
pub(crate) fn validate_unsettled_declaration_shape(
    run: &Row,
    outcome: &str,
    value: &Value,
    max_lease_version: Option<i64>,
) -> bool {
    let Ok(declaration) = serde_json::from_value::<Declaration>(value.clone()) else {
        return false;
    };
    if declaration.validate().is_err() {
        return false;
    }
    let Ok(Some(stored)) = policy(run) else {
        return false;
    };
    if run.get::<_, Option<String>>("admission_mode").as_deref() != Some("caller_managed")
        || declaration.workspace_id != stored.workspace_id
        || run.get::<_, Option<String>>("input_digest").as_deref()
            != Some(declaration.input_digest.as_str())
        || run.get::<_, Option<String>>("claim_id").as_deref()
            != Some(declaration.claim_id.as_str())
        || version(&declaration.expected_fence).ok() != Some(run.get::<_, i64>("fence"))
    {
        return false;
    }
    let Some(admitted) = run.get::<_, Option<i64>>("admission_lease_version") else {
        return false;
    };
    let Some(declared_lease) =
        canonical_positive_receipt_version(&declaration.expected_lease_version)
    else {
        return false;
    };
    if declared_lease < admitted
        || max_lease_version.is_none_or(|retained| declared_lease > retained)
    {
        return false;
    }
    if outcome != "unknown"
        && (declaration.executor_stopped.is_none() || declaration.no_external_effects.is_none())
    {
        return false;
    }
    true
}

/// Validate a retained `workspace_settlement` declaration stored on an unsettled
/// caller report (`effects_settled = false`) against the execution's admitted
/// settlement policy, active work contract policy, and immutable run identity.
pub(crate) async fn verify_unsettled_declaration(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    ctx: &ReceiptVerifyContext<'_>,
    run: &Row,
    value: &Value,
) -> PgResult<()> {
    let declaration: Declaration =
        serde_json::from_value(value.clone()).map_err(|_| PgError::EvidenceInvalid)?;
    declaration
        .validate()
        .map_err(|_| PgError::EvidenceInvalid)?;
    let stored = policy(run)
        .map_err(|_| PgError::EvidenceInvalid)?
        .ok_or(PgError::EvidenceInvalid)?;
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
    if run.get::<_, Option<String>>("admission_mode").as_deref() != Some("caller_managed")
        || declaration.workspace_id != stored.workspace_id
        || run.get::<_, Option<String>>("input_digest").as_deref()
            != Some(declaration.input_digest.as_str())
        || run.get::<_, Option<String>>("claim_id").as_deref()
            != Some(declaration.claim_id.as_str())
        || run.get::<_, i64>("fence")
            != version(&declaration.expected_fence).map_err(|_| PgError::EvidenceInvalid)?
        || run
            .get::<_, Option<i64>>("admission_lease_version")
            .zip(retained_lease_version)
            .is_none_or(|(admitted, retained)| {
                canonical_positive_receipt_version(&declaration.expected_lease_version)
                    .is_none_or(|v| v < admitted || v > retained)
            })
        || declaration.executor_stopped.is_none()
        || declaration.no_external_effects.is_none()
        || (stored.mode == ExecutionSettlementMode::IndependentWorkspaceV2
            && run
                .get::<_, Option<String>>("environment_digest")
                .is_some_and(|digest| digest != declaration.environment_digest))
    {
        return Err(PgError::EvidenceInvalid);
    }
    let current_text: String = tx
        .query_opt(
            "SELECT contract_json::text FROM awr_team.work_contracts WHERE tenant_id=$1 AND project_id=$2
         AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &ctx.snapshot_id, &ctx.work_id],
        )
        .await?
        .ok_or(PgError::EvidenceInvalid)?
        .get(0);
    let contract: awr_team::WorkContract =
        serde_json::from_str(&current_text).map_err(|_| PgError::EvidenceInvalid)?;
    if contract.work_id.as_str() != ctx.work_id
        || contract.hash().map_err(|_| PgError::EvidenceInvalid)? != ctx.contract_hash
        || contract.execution_settlement.as_ref() != Some(&stored)
    {
        return Err(PgError::EvidenceInvalid);
    }
    Ok(())
}
