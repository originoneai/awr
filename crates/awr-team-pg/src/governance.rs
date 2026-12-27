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

pub(crate) const REWORK_DECIDER_ACTIONS: [awr_team::Action; 3] = [
    awr_team::Action::PlanningApprove,
    awr_team::Action::AccessManageProject,
    awr_team::Action::WorkAssign,
];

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

// A decision grants the round after the returns it actually reviewed. Older
// work can already be past today's limit when its first decision is recorded.
fn allowed_rounds(base: u32, granted_after: Option<i32>) -> u64 {
    let next = granted_after
        .and_then(|n| u64::try_from(n).ok())
        .map_or(0, |n| n + 1);
    u64::from(base).max(next)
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

async fn contract_hash(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<String> {
    let contract_hash: String = tx
        .query_opt(
            "SELECT contract_hash FROM awr_team.work_contracts
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &snapshot, &work],
        )
        .await?
        .ok_or(PgError::SourceDivergence)?
        .get(0);
    Ok(contract_hash)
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
    let contract_hash = contract_hash(tx, tenant, project, snapshot, work).await?;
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
                    "{} returns reached the rework limit of {}. Check work.admission for the decision required from an authorized human supervisor before retrying.",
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
    let contract_hash =
        if let Some((status, binding, _)) = status(tx, tenant, project, snapshot, work).await? {
            if status.governed {
                return require_governed(&status);
            }
            binding.contract_fingerprint
        } else {
            contract_hash(tx, tenant, project, snapshot, work).await?
        };
    require_ungoverned_rework_within_limit(tx, tenant, project, work, &contract_hash).await
}

pub(crate) async fn require_for_navigation(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    policy_snapshot: Option<&str>,
    work: &str,
    default: &awr_core::BudgetLine,
) -> PgResult<()> {
    if let Some(snapshot) = policy_snapshot
        && let Some((status, _, _)) = status(tx, tenant, project, snapshot, work).await?
        && status.governed
    {
        return require_governed(&status);
    }
    require_within_default_limit(default)
}

fn require_governed(status: &AdmissionStatus) -> PgResult<()> {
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

async fn last_extension_round(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    governance_binding: &str,
) -> PgResult<Option<i32>> {
    Ok(tx
        .query_one(
            "SELECT max(rejected_rounds) FROM awr_team.rework_escalations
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
    let extension = last_extension_round(tx, tenant, project, work, key).await?;
    Ok(awr_core::BudgetLine {
        used: used as u64,
        allowed: allowed_rounds(base_limit, extension),
        counted_from: "recorded",
        allowance,
    })
}

/// Read contract-bound returns and extensions for a whole navigation page at once.
/// A single review also uses this query with its already verified contract hash.
pub(crate) async fn default_lines(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    works: &[&str],
    hashes: &[&str],
) -> PgResult<BTreeMap<String, awr_core::BudgetLine>> {
    let rows = tx.query(
        "SELECT w.work_id,
            (SELECT count(*) FROM awr_team.review_rounds r
             WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.work_id=w.work_id
               AND r.governance_binding IS NULL AND r.contract_hash=w.contract_hash
               AND EXISTS(SELECT 1 FROM awr_team.review_decisions d WHERE
                 d.tenant_id=r.tenant_id AND d.project_id=r.project_id AND d.review_round_id=r.id AND d.decision='reject')),
            (SELECT max(e.rejected_rounds) FROM awr_team.rework_escalations e
             WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=w.work_id
               AND e.governance_binding='contract:' || w.contract_hash
               AND e.status='resolved' AND e.chosen_option='increase_budget')
         FROM unnest($3::text[], $4::text[]) w(work_id,contract_hash)",
        &[&tenant, &project, &works, &hashes],
    ).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get(0),
                awr_core::BudgetLine {
                    used: r.get::<_, i64>(1) as u64,
                    allowed: allowed_rounds(DEFAULT_REWORK_ROUND_LIMIT, r.get(2)),
                    counted_from: "recorded",
                    allowance: "default",
                },
            )
        })
        .collect())
}

pub(crate) async fn ungoverned_rework_status(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    contract_hash: &str,
) -> PgResult<(String, awr_core::BudgetLine)> {
    let line = default_lines(tx, tenant, project, &[work], &[contract_hash])
        .await?
        .remove(work)
        .ok_or(PgError::SourceDivergence)?;
    Ok((format!("contract:{contract_hash}"), line))
}

pub(crate) async fn require_ungoverned_rework_within_limit(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    contract_hash: &str,
) -> PgResult<()> {
    let (_, line) = ungoverned_rework_status(tx, tenant, project, work, contract_hash).await?;
    require_within_default_limit(&line)
}

fn require_within_default_limit(line: &awr_core::BudgetLine) -> PgResult<()> {
    if rework_limit_reached(line.used, line.allowed) {
        return Err(PgError::AdmissionRequired {
            code: REWORK_LIMIT,
            detail: format!(
                "{} returns reached the default rework limit of {}. Check work.admission for the decision required from an authorized human supervisor before retrying.",
                line.used, line.allowed
            ),
        });
    }
    Ok(())
}

pub(crate) fn valid_bounded_id(raw: &str) -> bool {
    !raw.trim().is_empty()
        && raw.len() <= 128
        && raw == raw.trim()
        && !raw.chars().any(char::is_control)
}

pub(crate) fn valid_bounded_text(raw: &str, max_bytes: usize) -> bool {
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
    persist_open_escalation(
        tx,
        tenant,
        project,
        &crate::tx::new_id(),
        work_id,
        governance_binding,
        rejected_rounds,
        limit,
        dispute_summary,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn persist_open_escalation(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    escalation_id: &str,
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
    // A policy on another tag does not govern this work. Only covered
    // work in observation mode keeps a binding without enforcing a cap.
    let (key, line, governed) = match status(tx, tenant, project, snapshot, work_id).await? {
        Some((status, current, governed)) if status.governed => {
            let Some(line) = governed.rework else {
                return Ok(None);
            };
            let key = binding_fingerprint(&current).map_err(|_| PgError::SourceDivergence)?;
            (key, line, true)
        }
        _ => {
            let (key, line) =
                ungoverned_rework_status(tx, tenant, project, work_id, contract_hash).await?;
            (key, line, false)
        }
    };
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
        governed.then_some(key.as_str()),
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
    let authorized = REWORK_DECIDER_ACTIONS
        .iter()
        .any(|action| actions.contains(action));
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
    resolve_current_rework_escalation(
        tx,
        tenant,
        project,
        None,
        escalation_id,
        actor_id,
        chosen_option,
        decision_note,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_current_rework_escalation(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    expected_work: Option<&str>,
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
    // Commands supply the authorized work ID. The transaction-level entry
    // also requires a live project, matching scope and the current open round.
    let current = tx
        .query_opt(
            "SELECT COALESCE($4::text, e.work_id), p.active_snapshot_id
         FROM awr_team.projects p LEFT JOIN awr_team.rework_escalations e
           ON e.tenant_id=p.tenant_id AND e.project_id=p.id AND e.escalation_id=$3
         WHERE p.tenant_id=$1 AND p.id=$2 AND p.status='active'
           AND (($4::text IS NOT NULL AND e.work_id IS NULL) OR
                (e.status='open' AND ($4::text IS NULL OR e.work_id=$4)))
         FOR UPDATE OF p",
            &[&tenant, &project, &escalation_id, &expected_work],
        )
        .await?
        .ok_or(PgError::PreconditionsChanged)?;
    let work: String = current.get(0);
    let snapshot = current
        .get::<_, Option<String>>(1)
        .ok_or(PgError::PreconditionsChanged)?;
    let view = read(tx, tenant, project, &snapshot, &work).await?;
    let open = view.escalation.ok_or(PgError::PreconditionsChanged)?;
    if open.escalation_id != escalation_id
        || !open.choices.iter().any(|choice| choice == option.as_str())
    {
        return Err(PgError::PreconditionsChanged);
    }
    if view.data["rework_escalation_basis"] == "recorded_rejections" {
        // An older rejection may have reached the limit before escalation
        // records were written. Only the authorized decision materializes it.
        let stored = persist_open_escalation(
            tx,
            tenant,
            project,
            escalation_id,
            &work,
            &open.governance_binding,
            open.rejected_rounds,
            open.rework_limit,
            &open.dispute_summary,
        )
        .await?;
        if stored.escalation_id != escalation_id {
            return Err(PgError::PreconditionsChanged);
        }
    }
    let row = tx
        .query_opt(
            "UPDATE awr_team.rework_escalations
             SET status='resolved',
                 chosen_option=$4,
                 decision_note=$5,
                 decided_by_actor_id=$6,
                 decided_at=clock_timestamp()
             WHERE tenant_id=$1 AND project_id=$2 AND escalation_id=$3 AND status='open'
               AND work_id=$7 AND governance_binding=$8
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
                &work,
                &open.governance_binding,
            ],
        )
        .await?
        .ok_or(PgError::PreconditionsChanged)?;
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

/// A missing historical escalation can be addressed by its last rejected
/// round. Never invent a round or reopen a settled decision on this scope.
async fn unrecorded_escalation(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    binding: &str,
    contract_hash: &str,
    line: &awr_core::BudgetLine,
) -> PgResult<Option<ReworkEscalationRecord>> {
    let rejected_rounds = i32::try_from(line.used).map_err(|_| PgError::SourceDivergence)?;
    let limit = i32::try_from(line.allowed).map_err(|_| PgError::SourceDivergence)?;
    let governed = (!binding.starts_with("contract:")).then_some(binding);
    let Some(row) = tx
        .query_opt(
            "SELECT r.id FROM awr_team.review_rounds r
         WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.work_id=$3
           AND r.governance_binding IS NOT DISTINCT FROM $4 AND r.contract_hash=$5
           AND r.state='rejected' AND EXISTS (
             SELECT 1 FROM awr_team.review_decisions d
             WHERE d.tenant_id=r.tenant_id AND d.project_id=r.project_id
               AND d.work_id=r.work_id AND d.review_round_id=r.id AND d.decision='reject')
           AND NOT EXISTS (
             SELECT 1 FROM awr_team.rework_escalations e
             WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=$3
               AND e.governance_binding=$6 AND (e.status='open' OR e.rejected_rounds >= $7
                    OR e.chosen_option <> 'increase_budget'))
         ORDER BY r.round_index DESC LIMIT 1",
            &[
                &tenant,
                &project,
                &work,
                &governed,
                &contract_hash,
                &binding,
                &rejected_rounds,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    let summary = synthesize_dispute_summary(
        tx,
        tenant,
        project,
        work,
        governed,
        contract_hash,
        rejected_rounds,
        limit,
    )
    .await?;
    Ok(Some(ReworkEscalationRecord {
        escalation_id: row.get(0),
        tenant_id: tenant.into(),
        project_id: project.into(),
        work_id: work.into(),
        governance_binding: binding.into(),
        rejected_rounds,
        rework_limit: limit,
        dispute_summary: summary,
        choices: ReworkEscalationOption::ALL
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        status: "open".into(),
        chosen_option: None,
        decision_note: None,
        decided_by_actor_id: None,
    }))
}

/// The same current binding and exhausted limit gate both disclosure and resolution.
pub(crate) struct AdmissionRead {
    pub data: Value,
    pub escalation: Option<ReworkEscalationRecord>,
}

pub(crate) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<AdmissionRead> {
    let (mut data, contract_hash, governed_rework) = if let Some((status, current, governed)) =
        status(tx, tenant, project, snapshot, work).await?
    {
        let fingerprint = binding_fingerprint(&current).map_err(|_| PgError::SourceDivergence)?;
        let history = admission_version(tx, tenant, project, work).await?;
        let data = json!({
            "governed": status.governed, "enforced": status.enforced, "state": status.state, "mode": status.mode,
            "admitted": status.facts.admitted, "independent_review_required": status.independent_review_required,
            "diagnostics": status.diagnostics, "facts": status.facts, "basis": status.basis,
            "binding": current, "binding_fingerprint": fingerprint, "admission_version": history.to_string(),
            "governance_hash": governed.governance_hash,
            "definition_summary": governed.work.summary,
        });
        (
            data,
            current.contract_fingerprint,
            status.governed.then_some((fingerprint, governed.rework)),
        )
    } else {
        let contract_hash = contract_hash(tx, tenant, project, snapshot, work).await?;
        let data = json!({"governed": false, "basis": "the snapshot declares no governance"});
        (data, contract_hash, None)
    };
    let (fingerprint, rework) = if let Some(binding) = governed_rework {
        binding
    } else {
        let (key, line) =
            ungoverned_rework_status(tx, tenant, project, work, &contract_hash).await?;
        (key, Some(line))
    };
    data["work_id"] = json!(work);
    data["contract_hash"] = json!(contract_hash);
    let mut escalation = None;
    if let Some(line) = rework {
        let exhausted = rework_limit_reached(line.used, line.allowed);
        data["rework"] = json!({
            "returns": line.used,
            "allowed": line.allowed,
            "reassessment_required": exhausted,
        });
        if exhausted {
            escalation = open_escalation_for_binding(tx, tenant, project, work, &fingerprint)
                .await?
                .filter(|record| {
                    u64::try_from(record.rejected_rounds) == Ok(line.used)
                        && u64::try_from(record.rework_limit) == Ok(line.allowed)
                });
            if escalation.is_none() {
                escalation = unrecorded_escalation(
                    tx,
                    tenant,
                    project,
                    work,
                    &fingerprint,
                    &contract_hash,
                    &line,
                )
                .await?;
                if escalation.is_some() {
                    data["rework_escalation_basis"] = json!("recorded_rejections");
                }
            }
            if escalation.is_none() {
                data["next_step"] = json!(
                    "Rework is blocked with no open decision. Check the supervisor's decision before revising the plan or stopping work. Retrying does not reset the limit."
                );
            }
        }
    }
    Ok(AdmissionRead { data, escalation })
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
        assert_eq!(allowed_rounds(2, None), 2);
        for (base, used) in [(2, 2), (0, 1), (2, 3)] {
            let allowed = allowed_rounds(base, Some(used));
            assert_eq!(allowed, used as u64 + 1);
            assert!(!rework_limit_reached(used as u64, allowed));
            assert!(rework_limit_reached(used as u64 + 1, allowed));
        }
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
