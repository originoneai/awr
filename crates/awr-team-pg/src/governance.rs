//! Governance of a Team snapshot: the admission policy a source declares and what it says of each
//! governed work. The rows describe governance and never decide anything; a decision is a separate,
//! attributed record. A work the declaration does not list owes a definition, so work added to a
//! governed snapshot after the fact can never escape governance by being absent from it.
use crate::{PgError, PgResult};
use awr_core::{
    AdmissionBinding, AdmissionDecision, AdmissionPolicy, AdmissionStatus, DefinitionSummary, Id,
    RecordedAdmission,
};
use awr_team::{
    GovernanceCandidate, WorkContract, WorkGovernance, admission_status, binding_fingerprint,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio_postgres::{Row, Transaction};

/// Default maximum rejected review rounds under one contract/governance binding
/// before structured escalation is required (never auto-passing).
pub const DEFAULT_REWORK_ROUND_LIMIT: u32 = 2;

/// Valid supervisor decisions for resolving a rework escalation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReworkEscalationOption {
    ReduceScope,
    IncreaseBudget,
    PauseOrCancel,
}

impl ReworkEscalationOption {
    pub const ALL: &'static [&'static str] =
        &["reduce_scope", "increase_budget", "pause_or_cancel"];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReduceScope => "reduce_scope",
            Self::IncreaseBudget => "increase_budget",
            Self::PauseOrCancel => "pause_or_cancel",
        }
    }

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "reduce_scope" => Ok(Self::ReduceScope),
            "increase_budget" => Ok(Self::IncreaseBudget),
            "pause_or_cancel" => Ok(Self::PauseOrCancel),
            _ => Err(PgError::invalid_command_fields()),
        }
    }
}

/// Persisted structured escalation record opened when rework hits the cap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReworkEscalationRecord {
    pub escalation_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub work_id: String,
    pub governance_binding: String,
    pub rejected_rounds: i32,
    pub rework_limit: i32,
    pub dispute_summary: String,
    pub choices: Vec<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_option: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by_actor_id: Option<String>,
}

/// Returns true when recorded rejections have reached the rework cap.
///
/// For positive limits (`allowed >= 1`), reaching `used >= allowed` blocks further
/// blind rework (fixing the off-by-one where strict `>` allowed an extra round).
/// For an explicitly declared zero-rework budget (`allowed == 0`), the initial
/// review round (`used == 0`) is permitted and the first rejection (`used > 0`)
/// immediately triggers reassessment.
pub fn rework_limit_reached(used: u64, allowed: u64) -> bool {
    if allowed == 0 {
        used > 0
    } else {
        used >= allowed
    }
}

fn effective_allowed_with_bonus(base_limit: u32, increase_budget_count: i64) -> u64 {
    let bonus = u64::try_from(increase_budget_count.max(0)).unwrap_or(0);
    if bonus > 0 {
        u64::from(base_limit.max(1)).saturating_add(bonus)
    } else {
        u64::from(base_limit)
    }
}

/// What governs one work in one snapshot.
pub(crate) struct Governed {
    pub policy: AdmissionPolicy,
    pub work: WorkGovernance,
    pub governance_hash: String,
    rework: Option<awr_core::BudgetLine>,
}

/// Writes the declaration of a snapshot; called once, with the snapshot's contracts.
pub(crate) async fn install(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    candidate: &GovernanceCandidate,
    contracts: &[WorkContract],
) -> PgResult<()> {
    let hash = candidate
        .hash()
        .map_err(|e| PgError::Protocol(e.to_string()))?;
    let policy =
        serde_json::to_value(&candidate.policy).map_err(|e| PgError::Protocol(e.to_string()))?;
    tx.execute(
        "INSERT INTO awr_team.snapshot_governance(tenant_id,project_id,snapshot_id,governance_hash,policy_json)
        VALUES($1,$2,$3,$4,$5)",
        &[&tenant, &project, &snapshot, &hash, &policy],
    )
    .await?;
    let ids: BTreeMap<&str, &str> = contracts
        .iter()
        .map(|c| (c.external_key.as_str(), c.work_id.as_str()))
        .collect();
    for work in &candidate.works {
        let id = ids
            .get(work.external_key.as_str())
            .ok_or_else(|| PgError::Protocol("governance names a work of no contract".into()))?;
        let value = serde_json::to_value(work).map_err(|e| PgError::Protocol(e.to_string()))?;
        tx.execute(
            "INSERT INTO awr_team.work_governance(tenant_id,project_id,snapshot_id,work_id,external_key,governance_json)
            VALUES($1,$2,$3,$4,$5,$6)",
            &[&tenant, &project, &snapshot, id, &work.external_key, &value],
        )
        .await?;
    }
    Ok(())
}

/// The governance of `work` in `snapshot`, or none when the snapshot declares none. Stored
/// governance that cannot be read is a divergence, never a pass.
pub(crate) async fn load(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<Option<Governed>> {
    let Some(header) = tx
        .query_opt(
            "SELECT governance_hash, policy_json FROM awr_team.snapshot_governance
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
            &[&tenant, &project, &snapshot],
        )
        .await?
    else {
        return Ok(None);
    };
    let governance_hash: String = header.get(0);
    let policy_json: Value = header.get(1);
    let policy: AdmissionPolicy =
        serde_json::from_value(policy_json).map_err(|_| PgError::SourceDivergence)?;
    policy.validate().map_err(|_| PgError::SourceDivergence)?;
    let declared = tx
        .query_opt(
            "SELECT governance_json FROM awr_team.work_governance
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND work_id=$4",
            &[&tenant, &project, &snapshot, &work],
        )
        .await?;
    let work = match declared {
        Some(row) => {
            let value: Value = row.get(0);
            serde_json::from_value(value).map_err(|_| PgError::SourceDivergence)?
        }
        None => {
            let key: String = tx
                .query_one(
                    "SELECT external_key FROM awr_team.work_items
                    WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant, &project, &work],
                )
                .await?
                .get(0);
            WorkGovernance {
                external_key: key,
                tags: vec![],
                definition: None,
                summary: DefinitionSummary {
                    declared: false,
                    intent_adopted: false,
                    gaps: vec![],
                },
            }
        }
    };
    Ok(Some(Governed {
        policy,
        work,
        governance_hash,
        rework: None,
    }))
}

/// The latest decision recorded for a work, as the Core evaluator reads it.
async fn latest(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<Option<RecordedAdmission>> {
    let Some(row) = tx
        .query_opt(
            "SELECT id, decision, binding_json, reason FROM awr_team.work_admissions
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
            ORDER BY created_at DESC, id DESC LIMIT 1",
            &[&tenant, &project, &work],
        )
        .await?
    else {
        return Ok(None);
    };
    let id: String = row.get(0);
    let decision: String = row.get(1);
    let binding: Value = row.get(2);
    let decision: AdmissionDecision =
        serde_json::from_value(Value::String(decision)).map_err(|_| PgError::SourceDivergence)?;
    Ok(Some(RecordedAdmission {
        event: id.parse::<Id>().map_err(|_| PgError::SourceDivergence)?,
        decision,
        bound: serde_json::from_value::<AdmissionBinding>(binding)
            .map_err(|_| PgError::SourceDivergence)?,
        reason: row.get(3),
        proposer_session: None,
        decider_session: None,
    }))
}

/// How many decisions are recorded for `work`: the history a decider read. A decision states it, so
/// two deciders who read the same history get one decision and the other reads again.
pub(crate) async fn admission_version(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<i64> {
    Ok(tx
        .query_one(
            "SELECT count(*) FROM awr_team.work_admissions
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3",
            &[&tenant, &project, &work],
        )
        .await?
        .get(0))
}

/// The admission state of `work` in `snapshot`, with the binding a decider must have read. None
/// when the snapshot declares no governance.
pub(crate) async fn status(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<Option<(AdmissionStatus, AdmissionBinding, Governed)>> {
    let Some(mut governed) = load(tx, tenant, project, snapshot, work).await? else {
        return Ok(None);
    };
    let contract_hash: String = tx
        .query_opt(
            "SELECT contract_hash FROM awr_team.work_contracts
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &snapshot, &work],
        )
        .await?
        .ok_or(PgError::SourceDivergence)?
        .get(0);
    let completed: bool = tx
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM awr_team.work_runtime
            WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
              AND (state='completed' OR selected_completion_id IS NOT NULL))",
            &[&tenant, &project, &work],
        )
        .await?
        .get(0);
    let recorded = latest(tx, tenant, project, work).await?;
    let current = governed
        .work
        .binding(&governed.policy, &contract_hash)
        .map_err(|_| PgError::SourceDivergence)?;
    let mut status = admission_status(
        &governed.policy,
        &governed.work,
        &contract_hash,
        completed,
        recorded.as_ref(),
    )
    .map_err(|_| PgError::SourceDivergence)?;
    if let Some((base_limit, allowance)) = effective_base_limit(&status, &governed) {
        let key = binding_fingerprint(&current).map_err(|_| PgError::SourceDivergence)?;
        let line = returns(tx, tenant, project, work, &key, base_limit, allowance).await?;
        if rework_limit_reached(line.used, line.allowed) {
            status.facts.admitted = false;
            status.diagnostics.push(awr_core::AdmissionDiagnostic {
                code: REWORK_LIMIT,
                detail: format!(
                    "{} returns reached the rework limit of {}. Resolve the open rework escalation or publish a reviewed scope or budget change before continuing.",
                    line.used, line.allowed
                ),
            });
        }
        governed.rework = Some(line);
    }
    Ok(Some((status, current, governed)))
}

/// Governed work needs a current approved decision before it is claimed, dispatched or executed.
/// Observing a policy reports and holds nothing; recovery paths never call this.
pub(crate) async fn require_current(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<()> {
    let Some((status, _, _)) = status(tx, tenant, project, snapshot, work).await? else {
        return Ok(());
    };
    if !status.enforced {
        return Ok(());
    }
    match status.diagnostics.first() {
        Some(first) => Err(PgError::AdmissionRequired {
            code: first.code,
            detail: first.detail.clone(),
        }),
        None => Ok(()),
    }
}

pub const REWORK_LIMIT: &str = "rework_budget_exceeded";

fn effective_base_limit(
    status: &AdmissionStatus,
    governed: &Governed,
) -> Option<(u32, &'static str)> {
    if !status.enforced {
        return None;
    }
    match governed
        .work
        .definition
        .as_ref()
        .and_then(|d| d.budget.as_ref())
        .and_then(|b| b.rework_cycles)
    {
        Some(declared) => Some((declared, "declared")),
        None => Some((DEFAULT_REWORK_ROUND_LIMIT, "default")),
    }
}

async fn increase_budget_resolutions(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    governance_binding: &str,
) -> PgResult<i64> {
    Ok(tx
        .query_one(
            "SELECT count(*) FROM awr_team.rework_escalations
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND governance_binding=$4 AND status='resolved'
               AND chosen_option='increase_budget'",
            &[&tenant, &project, &work, &governance_binding],
        )
        .await?
        .get(0))
}

// Count decisions, not acknowledgements, failed requests or individual findings.
// A different scope starts its own history. Returning to an old scope restores its history.
async fn returns(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    key: &str,
    base_limit: u32,
    allowance: &'static str,
) -> PgResult<awr_core::BudgetLine> {
    let used: i64 = tx
        .query_one(
            "SELECT count(*) FROM awr_team.review_rounds r
         WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.work_id=$3 AND r.governance_binding=$4
           AND EXISTS(SELECT 1 FROM awr_team.review_decisions d WHERE
            d.tenant_id=r.tenant_id AND d.project_id=r.project_id AND d.review_round_id=r.id AND d.decision='reject')",
            &[&tenant, &project, &work, &key],
        )
        .await?
        .get(0);
    let bonus = increase_budget_resolutions(tx, tenant, project, work, key).await?;
    Ok(awr_core::BudgetLine {
        used: used as u64,
        allowed: effective_allowed_with_bonus(base_limit, bonus),
        counted_from: "recorded",
        allowance,
    })
}

/// Default rework budget tracking for ungoverned work, scoped per contract hash.
pub(crate) async fn ungoverned_rework_status(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    contract_hash: &str,
) -> PgResult<(String, awr_core::BudgetLine)> {
    let key = format!("contract:{contract_hash}");
    let used: i64 = tx
        .query_one(
            "SELECT count(*) FROM awr_team.review_rounds r
         WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.work_id=$3
           AND r.governance_binding IS NULL AND r.contract_hash=$4
           AND EXISTS(SELECT 1 FROM awr_team.review_decisions d WHERE
            d.tenant_id=r.tenant_id AND d.project_id=r.project_id AND d.review_round_id=r.id AND d.decision='reject')",
            &[&tenant, &project, &work, &contract_hash],
        )
        .await?
        .get(0);
    let bonus = increase_budget_resolutions(tx, tenant, project, work, &key).await?;
    Ok((
        key,
        awr_core::BudgetLine {
            used: used as u64,
            allowed: effective_allowed_with_bonus(DEFAULT_REWORK_ROUND_LIMIT, bonus),
            counted_from: "recorded",
            allowance: "default",
        },
    ))
}

/// Enforce the default rework cap on ungoverned work when no snapshot governance is installed.
pub(crate) async fn require_ungoverned_rework_within_limit(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    contract_hash: &str,
) -> PgResult<()> {
    let (_, line) = ungoverned_rework_status(tx, tenant, project, work, contract_hash).await?;
    if rework_limit_reached(line.used, line.allowed) {
        return Err(PgError::AdmissionRequired {
            code: REWORK_LIMIT,
            detail: format!(
                "{} returns reached the default rework limit of {}. Resolve the open rework escalation or update the contract before continuing.",
                line.used, line.allowed
            ),
        });
    }
    Ok(())
}

fn valid_bounded_id(raw: &str) -> bool {
    !raw.trim().is_empty()
        && raw.len() <= 128
        && raw == raw.trim()
        && !raw.chars().any(char::is_control)
}

fn valid_bounded_text(raw: &str, max_bytes: usize) -> bool {
    !raw.trim().is_empty()
        && raw.len() <= max_bytes
        && !raw
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

fn decode_escalation_row(row: &Row) -> PgResult<ReworkEscalationRecord> {
    let choices_json: Value = row.get(8);
    let choices: Vec<String> =
        serde_json::from_value(choices_json).map_err(|_| PgError::SourceDivergence)?;
    Ok(ReworkEscalationRecord {
        tenant_id: row.get(0),
        project_id: row.get(1),
        escalation_id: row.get(2),
        work_id: row.get(3),
        governance_binding: row.get(4),
        rejected_rounds: row.get(5),
        rework_limit: row.get(6),
        dispute_summary: row.get(7),
        choices,
        status: row.get(9),
        chosen_option: row.get(10),
        decision_note: row.get(11),
        decided_by_actor_id: row.get(12),
    })
}

async fn open_escalation_for_binding(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    governance_binding: &str,
) -> PgResult<Option<ReworkEscalationRecord>> {
    let row = tx
        .query_opt(
            "SELECT tenant_id, project_id, escalation_id, work_id, governance_binding,
                    rejected_rounds, rework_limit, dispute_summary, choices_json,
                    status, chosen_option, decision_note, decided_by_actor_id
             FROM awr_team.rework_escalations
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND governance_binding=$4 AND status='open'
             ORDER BY created_at DESC, escalation_id DESC LIMIT 1",
            &[&tenant, &project, &work_id, &governance_binding],
        )
        .await?;
    row.as_ref().map(decode_escalation_row).transpose()
}

/// Synthesize a concise, deterministic dispute summary from blocking findings
/// across rejected rounds (falling back to recorded rejection reasons).
async fn synthesize_dispute_summary(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    governed_binding: Option<&str>,
    contract_hash: &str,
    rejected_rounds: i32,
    rework_limit: i32,
) -> PgResult<String> {
    let finding_rows = match governed_binding {
        Some(binding) => {
            tx.query(
                "SELECT f.round_index, f.finding_key, COALESCE(f.input_json->>'summary', f.basis, '')
                 FROM awr_team.review_findings f
                 JOIN awr_team.review_rounds r
                   ON r.tenant_id=f.tenant_id AND r.project_id=f.project_id AND r.id=f.review_round_id
                 WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.work_id=$3
                   AND r.governance_binding=$4
                   AND f.action='record' AND f.severity='blocking'
                 ORDER BY f.round_index ASC, f.created_at ASC, f.id ASC",
                &[&tenant, &project, &work_id, &binding],
            )
            .await?
        }
        None => {
            tx.query(
                "SELECT f.round_index, f.finding_key, COALESCE(f.input_json->>'summary', f.basis, '')
                 FROM awr_team.review_findings f
                 JOIN awr_team.review_rounds r
                   ON r.tenant_id=f.tenant_id AND r.project_id=f.project_id AND r.id=f.review_round_id
                 WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.work_id=$3
                   AND r.governance_binding IS NULL AND r.contract_hash=$4
                   AND f.action='record' AND f.severity='blocking'
                 ORDER BY f.round_index ASC, f.created_at ASC, f.id ASC",
                &[&tenant, &project, &work_id, &contract_hash],
            )
            .await?
        }
    };
    let mut parts: Vec<String> = finding_rows
        .iter()
        .map(|row| {
            let round: i32 = row.get(0);
            let key: String = row.get(1);
            let summary: String = row.get(2);
            let clean = summary
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>();
            let trimmed = clean.trim();
            if trimmed.is_empty() {
                format!("[R{round} {key}]")
            } else {
                format!("[R{round} {key}] {trimmed}")
            }
        })
        .collect();
    if parts.is_empty() {
        let decision_rows = match governed_binding {
            Some(binding) => {
                tx.query(
                    "SELECT r.round_index, d.reason
                     FROM awr_team.review_decisions d
                     JOIN awr_team.review_rounds r
                       ON r.tenant_id=d.tenant_id AND r.project_id=d.project_id AND r.id=d.review_round_id
                     WHERE d.tenant_id=$1 AND d.project_id=$2 AND d.work_id=$3
                       AND r.governance_binding=$4 AND d.decision='reject'
                     ORDER BY r.round_index ASC, d.created_at ASC, d.id ASC",
                    &[&tenant, &project, &work_id, &binding],
                )
                .await?
            }
            None => {
                tx.query(
                    "SELECT r.round_index, d.reason
                     FROM awr_team.review_decisions d
                     JOIN awr_team.review_rounds r
                       ON r.tenant_id=d.tenant_id AND r.project_id=d.project_id AND r.id=d.review_round_id
                     WHERE d.tenant_id=$1 AND d.project_id=$2 AND d.work_id=$3
                       AND r.governance_binding IS NULL AND r.contract_hash=$4
                       AND d.decision='reject'
                     ORDER BY r.round_index ASC, d.created_at ASC, d.id ASC",
                    &[&tenant, &project, &work_id, &contract_hash],
                )
                .await?
            }
        };
        parts = decision_rows
            .iter()
            .map(|row| {
                let round: i32 = row.get(0);
                let reason: String = row.get(1);
                let clean = reason
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect::<String>();
                format!("[R{round}] {}", clean.trim())
            })
            .collect();
    }
    let header = format!("Rework cap reached ({rejected_rounds}/{rework_limit} rejected rounds)");
    let mut summary = if parts.is_empty() {
        format!("{header}: repeated review rejections require supervisor decision")
    } else {
        format!("{header}: {}", parts.join("; "))
    };
    if summary.len() > 4000 {
        let mut end = 3997;
        while !summary.is_char_boundary(end) {
            end -= 1;
        }
        summary.truncate(end);
        summary.push_str("...");
    }
    Ok(summary)
}

/// Create or update (idempotently per open escalation on `(work_id, governance_binding)`)
/// a structured `rework_escalations` record.
#[allow(clippy::too_many_arguments)]
pub async fn open_rework_escalation(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    governance_binding: &str,
    rejected_rounds: i32,
    limit: i32,
    dispute_summary: &str,
) -> PgResult<ReworkEscalationRecord> {
    if !valid_bounded_id(work_id)
        || governance_binding.len() > 256
        || governance_binding.chars().any(char::is_control)
        || rejected_rounds < 1
        || limit < 0
        || !valid_bounded_text(dispute_summary, 4096)
    {
        return Err(PgError::invalid_command_fields());
    }
    let escalation_id = crate::tx::new_id();
    let choices = json!(ReworkEscalationOption::ALL);
    let row = tx
        .query_one(
            "INSERT INTO awr_team.rework_escalations(
                 tenant_id, project_id, escalation_id, work_id, governance_binding,
                 rejected_rounds, rework_limit, dispute_summary, choices_json, status
             )
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'open')
             ON CONFLICT (tenant_id, project_id, work_id, governance_binding)
                 WHERE status = 'open'
             DO UPDATE SET
                 rejected_rounds = GREATEST(awr_team.rework_escalations.rejected_rounds, EXCLUDED.rejected_rounds),
                 rework_limit = EXCLUDED.rework_limit,
                 dispute_summary = EXCLUDED.dispute_summary
             RETURNING tenant_id, project_id, escalation_id, work_id, governance_binding,
                       rejected_rounds, rework_limit, dispute_summary, choices_json,
                       status, chosen_option, decision_note, decided_by_actor_id",
            &[
                &tenant,
                &project,
                &escalation_id,
                &work_id,
                &governance_binding,
                &rejected_rounds,
                &limit,
                &dispute_summary,
                &choices,
            ],
        )
        .await?;
    decode_escalation_row(&row)
}

/// Automatically open or update a structured escalation when a rejection reaches
/// the effective rework cap under the current governance binding (or contract).
pub(crate) async fn ensure_rework_escalation_if_capped(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work_id: &str,
    contract_hash: &str,
) -> PgResult<Option<ReworkEscalationRecord>> {
    if let Some((status, current, governed)) =
        status(tx, tenant, project, snapshot, work_id).await?
    {
        if !status.enforced {
            return Ok(None);
        }
        let Some(line) = governed.rework else {
            return Ok(None);
        };
        if !rework_limit_reached(line.used, line.allowed) {
            return Ok(None);
        }
        let key = binding_fingerprint(&current).map_err(|_| PgError::SourceDivergence)?;
        let rejected_rounds = i32::try_from(line.used).unwrap_or(i32::MAX);
        let limit = i32::try_from(line.allowed).unwrap_or(i32::MAX);
        let summary = synthesize_dispute_summary(
            tx,
            tenant,
            project,
            work_id,
            Some(&key),
            contract_hash,
            rejected_rounds,
            limit,
        )
        .await?;
        return open_rework_escalation(
            tx,
            tenant,
            project,
            work_id,
            &key,
            rejected_rounds,
            limit,
            &summary,
        )
        .await
        .map(Some);
    }
    let (key, line) = ungoverned_rework_status(tx, tenant, project, work_id, contract_hash).await?;
    if !rework_limit_reached(line.used, line.allowed) {
        return Ok(None);
    }
    let rejected_rounds = i32::try_from(line.used).unwrap_or(i32::MAX);
    let limit = i32::try_from(line.allowed).unwrap_or(i32::MAX);
    let summary = synthesize_dispute_summary(
        tx,
        tenant,
        project,
        work_id,
        None,
        contract_hash,
        rejected_rounds,
        limit,
    )
    .await?;
    open_rework_escalation(
        tx,
        tenant,
        project,
        work_id,
        &key,
        rejected_rounds,
        limit,
        &summary,
    )
    .await
    .map(Some)
}

/// Verify that `actor_id` is an active human supervisor / maintainer / project admin
/// authorized to resolve a rework escalation for this project.
async fn require_escalation_decider(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    actor_id: &str,
) -> PgResult<()> {
    let row = tx
        .query_opt(
            "SELECT a.kind, m.role, m.independent_review, m.agent_review,
                    m.assignment_grant, m.business_roles, m.membership_version
             FROM awr_team.actors a
             JOIN awr_team.tenants t ON t.id = a.tenant_id
             JOIN awr_team.project_memberships m
               ON m.tenant_id = a.tenant_id AND m.actor_id = a.id AND m.project_id = $2
             WHERE a.tenant_id = $1 AND a.id = $3
               AND t.status = 'active' AND a.status = 'active'",
            &[&tenant, &project, &actor_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let actor_kind: String = row.get(0);
    let role: String = row.get(1);
    let independent_review: bool = row.get(2);
    let agent_review: bool = row.get(3);
    let assignment_grant: bool = row.get(4);
    let business_roles = crate::workstream_auth::decode_business_roles(row.get(5))?;
    let membership_version: i64 = row.get(6);
    if actor_kind != "human" || membership_version < 1 {
        return Err(PgError::Forbidden);
    }
    let template = crate::workstream_auth::map_membership_role(&role).ok_or(PgError::Forbidden)?;
    let actions = crate::workstream_auth::membership_action_ceiling(
        &role,
        template,
        &actor_kind,
        independent_review,
        agent_review,
        assignment_grant,
        business_roles.as_ref(),
    );
    let authorized = actions.contains(&awr_team::Action::PlanningApprove)
        || actions.contains(&awr_team::Action::AccessManageProject)
        || actions.contains(&awr_team::Action::WorkAssign);
    if !authorized {
        return Err(PgError::Forbidden);
    }
    Ok(())
}

/// Resolve an open rework escalation with one of `reduce_scope`, `increase_budget`,
/// or `pause_or_cancel`. Only an authorized human supervisor/admin may decide.
///
/// Resolving with `increase_budget` raises the effective allowed rework limit by 1
/// for that `(work_id, governance_binding)` so rework can resume cleanly; `reduce_scope`
/// and `pause_or_cancel` record the decision without allowing blind rework or auto-passing.
pub async fn resolve_rework_escalation(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    escalation_id: &str,
    actor_id: &str,
    chosen_option: &str,
    decision_note: &str,
) -> PgResult<ReworkEscalationRecord> {
    let option = ReworkEscalationOption::parse(chosen_option)?;
    if !valid_bounded_id(escalation_id)
        || !valid_bounded_id(actor_id)
        || !valid_bounded_text(decision_note, 4096)
    {
        return Err(PgError::invalid_command_fields());
    }
    require_escalation_decider(tx, tenant, project, actor_id).await?;
    let existing = tx
        .query_opt(
            "SELECT status FROM awr_team.rework_escalations
             WHERE tenant_id=$1 AND project_id=$2 AND escalation_id=$3
             FOR UPDATE",
            &[&tenant, &project, &escalation_id],
        )
        .await?
        .ok_or_else(|| PgError::Protocol("rework escalation not found".into()))?;
    let status: String = existing.get(0);
    if status != "open" {
        return Err(PgError::PreconditionsChanged);
    }
    let row = tx
        .query_one(
            "UPDATE awr_team.rework_escalations
             SET status='resolved',
                 chosen_option=$4,
                 decision_note=$5,
                 decided_by_actor_id=$6,
                 decided_at=clock_timestamp()
             WHERE tenant_id=$1 AND project_id=$2 AND escalation_id=$3
             RETURNING tenant_id, project_id, escalation_id, work_id, governance_binding,
                       rejected_rounds, rework_limit, dispute_summary, choices_json,
                       status, chosen_option, decision_note, decided_by_actor_id",
            &[
                &tenant,
                &project,
                &escalation_id,
                &option.as_str(),
                &decision_note,
                &actor_id,
            ],
        )
        .await?;
    decode_escalation_row(&row)
}

/// List all rework escalations recorded for `work_id`, newest first.
pub async fn list_rework_escalations(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
) -> PgResult<Vec<ReworkEscalationRecord>> {
    let rows = tx
        .query(
            "SELECT tenant_id, project_id, escalation_id, work_id, governance_binding,
                    rejected_rounds, rework_limit, dispute_summary, choices_json,
                    status, chosen_option, decision_note, decided_by_actor_id
             FROM awr_team.rework_escalations
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
             ORDER BY created_at DESC, escalation_id DESC",
            &[&tenant, &project, &work_id],
        )
        .await?;
    rows.iter().map(decode_escalation_row).collect()
}

/// What a decider reads before deciding: the state of the work, why, and the fingerprint of the
/// scope that a decision will be checked against.
pub(crate) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<Value> {
    let Some((status, current, governed)) = status(tx, tenant, project, snapshot, work).await?
    else {
        return Ok(
            serde_json::json!({"governed": false, "basis": "the snapshot declares no governance"}),
        );
    };
    let fingerprint = binding_fingerprint(&current).map_err(|_| PgError::SourceDivergence)?;
    let history = admission_version(tx, tenant, project, work).await?;
    let mut response = serde_json::json!({
        "governed": status.governed, "enforced": status.enforced, "state": status.state, "mode": status.mode,
        "admitted": status.facts.admitted, "independent_review_required": status.independent_review_required,
        "diagnostics": status.diagnostics, "facts": status.facts, "basis": status.basis,
        "binding": current, "binding_fingerprint": fingerprint, "admission_version": history.to_string(),
        "governance_hash": governed.governance_hash,
        "definition_summary": governed.work.summary,
    });
    if let Some(line) = governed.rework {
        let exhausted = rework_limit_reached(line.used, line.allowed);
        response["rework"] = serde_json::json!({
            "returns": line.used,
            "allowed": line.allowed,
            "reassessment_required": exhausted,
        });
        if exhausted {
            response["next_step"] = serde_json::json!(
                "Review the returns and resolve the open rework escalation or revise the scope or budget through reviewed planning. A retry or another admission of the same scope does not reset the limit."
            );
            if let Some(escalation) =
                open_escalation_for_binding(tx, tenant, project, work, &fingerprint).await?
            {
                response["rework_escalation"] =
                    serde_json::to_value(escalation).map_err(|_| PgError::SourceDivergence)?;
            }
        }
    }
    Ok(response)
}

/// The fingerprint of the governed scope a review of `work` covers, or none when the work is not
/// governed. A review that opened under one fingerprint no longer covers a work whose scope moved.
pub(crate) async fn current_binding(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<Option<String>> {
    let Some((status, current, _)) = status(tx, tenant, project, snapshot, work).await? else {
        return Ok(None);
    };
    if !status.governed {
        return Ok(None);
    }
    if let Some(stop) = status.diagnostics.iter().find(|d| d.code == REWORK_LIMIT) {
        return Err(PgError::AdmissionRequired {
            code: stop.code,
            detail: stop.detail.clone(),
        });
    }
    Ok(Some(
        binding_fingerprint(&current).map_err(|_| PgError::SourceDivergence)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rework_limit_cap_fixes_off_by_one_and_preserves_zero_budget_initial_round() {
        assert_eq!(DEFAULT_REWORK_ROUND_LIMIT, 2);
        // Default 2-round cap: rounds 1 and 2 can proceed (0 and 1 rejections),
        // and the 2nd rejection hits the cap so a 3rd blind round is blocked.
        assert!(!rework_limit_reached(0, 2));
        assert!(!rework_limit_reached(1, 2));
        assert!(rework_limit_reached(2, 2));
        assert!(rework_limit_reached(3, 2));

        // Explicit zero-rework budget still allows the initial review (0 rejections)
        // and blocks immediately after the first rejection.
        assert!(!rework_limit_reached(0, 0));
        assert!(rework_limit_reached(1, 0));

        // Increasing budget unlocks one additional round at a time.
        assert_eq!(effective_allowed_with_bonus(2, 0), 2);
        assert_eq!(effective_allowed_with_bonus(2, 1), 3);
        assert!(!rework_limit_reached(2, effective_allowed_with_bonus(2, 1)));
        assert!(rework_limit_reached(3, effective_allowed_with_bonus(2, 1)));
        assert_eq!(effective_allowed_with_bonus(0, 1), 2);
        assert!(!rework_limit_reached(1, effective_allowed_with_bonus(0, 1)));
        assert!(rework_limit_reached(2, effective_allowed_with_bonus(0, 1)));
    }

    #[test]
    fn escalation_option_parser_accepts_only_closed_choices() {
        assert_eq!(
            ReworkEscalationOption::parse("reduce_scope").unwrap(),
            ReworkEscalationOption::ReduceScope
        );
        assert_eq!(
            ReworkEscalationOption::parse("increase_budget").unwrap(),
            ReworkEscalationOption::IncreaseBudget
        );
        assert_eq!(
            ReworkEscalationOption::parse("pause_or_cancel").unwrap(),
            ReworkEscalationOption::PauseOrCancel
        );
        assert!(ReworkEscalationOption::parse("auto_approve").is_err());
        assert!(ReworkEscalationOption::parse("").is_err());
    }
}
