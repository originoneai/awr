//! Findings of a Team review, recorded under the verified identity of the reviewer. The severity
//! comes from the record (see `awr_team::judge_finding`), never from the reviewer's say-so: only a
//! blocking finding returns the work, every other finding is a deferred record. For governed work a
//! return needs a blocking finding, an approval resolves the blocking findings that were open, and
//! a completion needs none open. Other work keeps its review semantics and may still record them.
use crate::{PgError, PgResult};
use awr_core::{Counterexample, DeliveryTier, Risk};
use awr_team::{JudgedFinding, ReviewFinding, ReviewScope, WorkContract, judge_finding};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::Transaction;

/// Scope metadata accepted on review findings in Team PostgreSQL commands.
/// Extends `awr_team::ReviewScope` with an optional file `path` on `Delta`
/// findings so round >= 2 re-reviews enforce file-level delta scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SubmittedReviewScope {
    /// A blocking finding of an earlier round that is still open.
    Unresolved { finding_key: String },
    /// Content that changed since the reviewed bundle, optionally pinpointing a file path.
    Delta {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

/// One review finding submitted to `review.return`, `review.accept`, or `review.decide`.
/// Accepts both `scope: {"kind": "delta", "path": "..."}` and top-level `path: "..."`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmittedFinding {
    pub finding_key: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterexample: Option<Counterexample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<Risk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<SubmittedReviewScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

// Keep the public finding and its persisted shape unchanged. Strip only the two
// selectors, leaving all other fields to the original closed input schema.
#[derive(Deserialize)]
#[serde(try_from = "serde_json::Map<String, Value>")]
pub(crate) struct SubmittedFindingInput {
    finding: SubmittedFinding,
    criterion_ref: Option<String>,
    rule_ref: Option<String>,
    criterion_supplied: bool,
    rule_supplied: bool,
}

impl TryFrom<serde_json::Map<String, Value>> for SubmittedFindingInput {
    type Error = serde_json::Error;

    fn try_from(mut fields: serde_json::Map<String, Value>) -> Result<Self, Self::Error> {
        // A legacy null text parses as None, but still counts as a supplied
        // field when paired with a selector. Report it only after authorization.
        Ok(Self {
            criterion_supplied: fields.contains_key("criterion"),
            rule_supplied: fields.contains_key("rule"),
            criterion_ref: fields
                .remove("criterion_ref")
                .map(serde_json::from_value)
                .transpose()?,
            rule_ref: fields
                .remove("rule_ref")
                .map(serde_json::from_value)
                .transpose()?,
            finding: serde_json::from_value(Value::Object(fields))?,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct FindingReferences {
    acceptance: Vec<Option<String>>,
    hard_rules: Vec<Option<String>>,
}

impl FindingReferences {
    // Use exact text for identity, since the contract hash ignores entry order.
    fn key(kind: char, hash: &str, text: &str) -> String {
        let input = format!("awr-review-finding-v1\0{kind}\0{hash}\0{text}");
        let digest = crate::source::sha256_hex(input.as_bytes());
        format!("{kind}-{}", &digest[..16])
    }

    pub(crate) fn new(contract: &WorkContract, hash: &str) -> Option<Self> {
        let keys = |kind: char, entries: &[String]| {
            let mut seen = BTreeMap::new();
            let mut slots = Vec::with_capacity(entries.len());
            for (index, text) in entries.iter().enumerate() {
                let key = Self::key(kind, hash, text);
                // Leave nulls in published order. A collision invalidates every
                // occurrence, including the first, but no other entry.
                if let Some(previous) = seen.insert(key.clone(), index) {
                    slots[previous] = None;
                    slots.push(None);
                } else {
                    slots.push(ReviewFinding::can_cite_contract_entry(text).then_some(key));
                }
            }
            slots
        };
        let refs = Self {
            acceptance: keys('a', &contract.acceptance),
            hard_rules: keys('r', &contract.hard_rules),
        };
        let available = refs
            .acceptance
            .iter()
            .chain(&refs.hard_rules)
            .any(Option::is_some);
        available.then_some(refs)
    }
}

impl SubmittedFindingInput {
    fn has_references(&self) -> bool {
        self.criterion_ref.is_some() || self.rule_ref.is_some()
    }

    fn resolve_references(
        &self,
        index: usize,
        contract: &WorkContract,
        refs: Option<&FindingReferences>,
    ) -> PgResult<std::borrow::Cow<'_, SubmittedFinding>> {
        use std::borrow::Cow;
        if !self.has_references() {
            return Ok(Cow::Borrowed(&self.finding));
        }
        let mut finding = self.finding.clone();
        for (field, key, supplied, text, keys, entries) in [
            (
                "criterion_ref",
                self.criterion_ref.as_ref(),
                self.criterion_supplied,
                &mut finding.criterion,
                refs.map(|r| &r.acceptance),
                &contract.acceptance,
            ),
            (
                "rule_ref",
                self.rule_ref.as_ref(),
                self.rule_supplied,
                &mut finding.rule,
                refs.map(|r| &r.hard_rules),
                &contract.hard_rules,
            ),
        ] {
            let Some(key) = key else { continue };
            let invalid = || PgError::review_finding_reference(index, field);
            if supplied {
                return Err(invalid());
            }
            let (_, entry) = keys
                .ok_or_else(invalid)?
                .iter()
                .zip(entries)
                .find(|(candidate, _)| candidate.as_ref() == Some(key))
                .ok_or_else(invalid)?;
            *text = Some(entry.clone());
        }
        Ok(Cow::Owned(finding))
    }
}

impl SubmittedFinding {
    fn to_review_finding(&self) -> ReviewFinding {
        ReviewFinding {
            finding_key: self.finding_key.clone(),
            summary: self.summary.clone(),
            criterion: self.criterion.clone(),
            rule: self.rule.clone(),
            counterexample: self.counterexample.clone(),
            risk: self.risk.clone(),
            scope: self.scope.as_ref().map(|scope| match scope {
                SubmittedReviewScope::Unresolved { finding_key } => ReviewScope::Unresolved {
                    finding_key: finding_key.clone(),
                },
                SubmittedReviewScope::Delta { .. } => ReviewScope::Delta,
            }),
        }
    }

    fn resolved_path(&self) -> PgResult<Option<String>> {
        let scope_path = match &self.scope {
            Some(SubmittedReviewScope::Delta { path: Some(raw) }) => Some(normalize_rel_path(raw)?),
            _ => None,
        };
        let top_path = self.path.as_deref().map(normalize_rel_path).transpose()?;
        match (scope_path, top_path) {
            (Some(a), Some(b)) if a != b => Err(invalid()),
            (Some(a), _) => Ok(Some(a)),
            (None, Some(b)) => Ok(Some(b)),
            (None, None) => Ok(None),
        }
    }
}

/// Normalize a project-relative file path for re-review delta scope comparisons.
pub fn normalize_rel_path(raw: &str) -> PgResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
    {
        return Err(invalid());
    }
    let mut segments = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(invalid());
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        return Err(invalid());
    }
    Ok(segments.join("/"))
}

/// Evaluate whether a `Delta` finding's cited path is within the re-review changed files.
pub fn is_delta_path_in_scope(
    changed_files: Option<&[String]>,
    bundle_changed: bool,
    cited_path: Option<&str>,
) -> bool {
    if !bundle_changed {
        return false;
    }
    if let (Some(cited), Some(changed)) = (cited_path, changed_files) {
        if !changed.is_empty() {
            return changed.iter().any(|path| path == cited);
        }
    }
    true
}

/// How an approval deals with a blocking finding that was open.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resolution {
    pub finding_key: String,
    pub resolution: String,
}

pub(crate) struct Recorded {
    pub recorded: Vec<JudgedFinding>,
    pub resolved: Vec<String>,
    pub open_blocking: Vec<String>,
}

impl Recorded {
    pub(crate) fn summary(&self) -> Value {
        json!({
            "recorded": self.recorded.iter().map(|j| json!({
                "finding_key": j.finding.finding_key, "severity": j.severity,
                "disposition": j.disposition, "basis": j.basis,
            })).collect::<Vec<_>>(),
            "resolved": self.resolved,
            "open_blocking": self.open_blocking,
        })
    }
}

fn invalid() -> PgError {
    PgError::invalid_command_fields()
}

/// The keys of the blocking findings of `work` that no decision has resolved yet.
pub(crate) async fn open_blocking(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<BTreeSet<String>> {
    Ok(tx
        .query(
            "SELECT f.finding_key FROM awr_team.review_findings f
            WHERE f.tenant_id=$1 AND f.project_id=$2 AND f.work_id=$3
              AND f.action='record' AND f.severity='blocking'
              AND NOT EXISTS(SELECT 1 FROM awr_team.review_findings r
                WHERE r.tenant_id=f.tenant_id AND r.project_id=f.project_id
                  AND r.work_id=f.work_id AND r.finding_key=f.finding_key AND r.action='resolve')",
            &[&tenant, &project, &work],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// The tier adopted for the criteria of `work` when it is governed, or none when it is not.
async fn governed_tier(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<Option<DeliveryTier>> {
    let Some((status, _, governed)) =
        crate::governance::status(tx, tenant, project, snapshot, work).await?
    else {
        return Ok(None);
    };
    if !status.governed {
        return Ok(None);
    }
    Ok(Some(
        governed
            .work
            .definition
            .as_ref()
            .and_then(|d| d.tier)
            .unwrap_or(DeliveryTier::Required),
    ))
}

/// Records the findings and resolutions of one decision of round `round_index` and enforces what
/// governed work requires of a return or an approval.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
    round_id: &str,
    round_index: i32,
    contract: &WorkContract,
    decision: &str,
    reviewer_actor: &str,
    reviewer_person: &str,
    findings: &[SubmittedFindingInput],
    resolutions: &[Resolution],
) -> PgResult<Recorded> {
    let tier = governed_tier(tx, tenant, project, snapshot, work).await?;
    let unresolved = open_blocking(tx, tenant, project, work).await?;
    // Scope is based on a decided predecessor, never on an abandoned or concurrent open round.
    let previous = previous_decision(tx, tenant, project, work, round_index).await?;
    let round = if previous.is_some() { 2 } else { 1 };
    let mut keys = BTreeSet::new();
    let mut recorded = Vec::new();
    let refs = if findings.iter().any(SubmittedFindingInput::has_references) {
        let hash = contract.hash().map_err(|_| PgError::SourceDivergence)?;
        FindingReferences::new(contract, &hash)
    } else {
        None
    };
    for (index, input) in findings.iter().enumerate() {
        if !keys.insert(input.finding.finding_key.clone()) {
            return Err(invalid());
        }
        let cited_path = input.finding.resolved_path()?;
        // Store the exact contract text alongside the original path and scope.
        let submitted = input.resolve_references(index, contract, refs.as_ref())?;
        let finding = submitted.to_review_finding();
        let taken: bool = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.review_findings
                WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND finding_key=$4 AND action='record')",
                &[&tenant, &project, &work, &finding.finding_key],
            )
            .await?
            .get(0);
        if taken {
            // A finding key names one finding of the work for good.
            return Err(invalid());
        }
        if let Some(field) =
            finding.unmatched_contract_field(&contract.acceptance, &contract.hard_rules)
        {
            return Err(PgError::review_finding_reference(index, field));
        }
        let mut judged = judge_finding(
            &finding,
            round,
            &contract.acceptance,
            &contract.hard_rules,
            tier.unwrap_or(DeliveryTier::Required),
            &unresolved,
        )
        .map_err(|_| invalid())?;
        // Round >= 2 delta scope enforcement: Security / DataLoss findings and
        // unresolved prior blocking findings always remain in-scope; non-security
        // Delta findings on an unchanged bundle or untouched file are deferred.
        if judged.severity == "blocking"
            && finding.risk.is_none()
            && matches!(finding.scope, Some(ReviewScope::Delta))
        {
            if let Some(prev) = previous.as_ref() {
                if !prev.changed {
                    judged.severity = "non_blocking".into();
                    judged.disposition = "deferred";
                    judged.basis = "No change to the reviewed bundle. Reproduce a still-open finding or record this as a suggestion.".into();
                } else if !is_delta_path_in_scope(
                    prev.changed_files.as_deref(),
                    prev.changed,
                    cited_path.as_deref(),
                ) {
                    judged.severity = "non_blocking".into();
                    judged.disposition = "deferred";
                    judged.basis = format!(
                        "File '{}' is outside the re-review changed_files scope; non-security findings on untouched files are deferred.",
                        cited_path.as_deref().unwrap_or("")
                    );
                }
            }
        }
        tx.execute(
            "INSERT INTO awr_team.review_findings(tenant_id,project_id,id,work_id,review_round_id,round_index,
                finding_key,action,severity,disposition,basis,input_json,reviewer_actor_id,reviewer_person_id)
            VALUES($1,$2,$3,$4,$5,$6,$7,'record',$8,$9,$10,$11,$12,$13)",
            &[
                &tenant,
                &project,
                &crate::tx::new_id(),
                &work,
                &round_id,
                &round_index,
                &finding.finding_key,
                &judged.severity,
                &judged.disposition,
                &judged.basis,
                &json!(submitted),
                &reviewer_actor,
                &reviewer_person,
            ],
        )
        .await?;
        recorded.push(judged);
    }
    let mut resolved = Vec::new();
    if !resolutions.is_empty() && decision != "approve" {
        // Only an approval can say that a blocking finding was dealt with.
        return Err(invalid());
    }
    for (index, item) in resolutions.iter().enumerate() {
        let text = item.resolution.as_str();
        if !unresolved.contains(&item.finding_key) {
            return Err(PgError::review_resolution_reference(index));
        }
        if resolved.contains(&item.finding_key)
            || text.trim().is_empty()
            || text.len() > 2048
            || text.chars().any(char::is_control)
        {
            return Err(invalid());
        }
        tx.execute(
            "INSERT INTO awr_team.review_findings(tenant_id,project_id,id,work_id,review_round_id,round_index,
                finding_key,action,input_json,resolution,reviewer_actor_id,reviewer_person_id)
            VALUES($1,$2,$3,$4,$5,$6,$7,'resolve',$8,$9,$10,$11)",
            &[
                &tenant,
                &project,
                &crate::tx::new_id(),
                &work,
                &round_id,
                &round_index,
                &item.finding_key,
                &json!({"finding_key": item.finding_key}),
                &item.resolution,
                &reviewer_actor,
                &reviewer_person,
            ],
        )
        .await?;
        resolved.push(item.finding_key.clone());
    }
    let mut open: BTreeSet<String> = unresolved;
    open.extend(
        recorded
            .iter()
            .filter(|j| j.severity == "blocking")
            .map(|j| j.finding.finding_key.clone()),
    );
    for key in &resolved {
        open.remove(key);
    }
    if tier.is_some() {
        if decision == "approve" && !open.is_empty() {
            return Err(PgError::FindingsBlock {
                detail: format!(
                    "an approval resolves every open blocking finding; still open: {}",
                    open.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
            });
        }
        if decision != "approve" && !recorded.iter().any(|j| j.severity == "blocking") {
            return Err(PgError::FindingsBlock {
                detail: "a return needs a blocking finding on this decision; earlier findings alone do not suffice: a required criterion or a hard rule broken and shown with a counterexample, or a stated security or data-loss risk; other findings are deferred records".into(),
            });
        }
    }
    Ok(Recorded {
        recorded,
        resolved,
        open_blocking: open.into_iter().collect(),
    })
}

/// A completion of governed work needs no blocking finding open.
pub(crate) async fn require_none_open(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot: &str,
    work: &str,
) -> PgResult<()> {
    if governed_tier(tx, tenant, project, snapshot, work)
        .await?
        .is_none()
    {
        return Ok(());
    }
    let open = open_blocking(tx, tenant, project, work).await?;
    if open.is_empty() {
        return Ok(());
    }
    Err(PgError::FindingsBlock {
        detail: format!(
            "blocking findings are open: {}",
            open.into_iter().collect::<Vec<_>>().join(", ")
        ),
    })
}

struct PreviousDecision {
    round_id: String,
    bundle: String,
    changed: bool,
    changed_files: Option<Vec<String>>,
}

// The immutable decision survives invalidation of a superseded approval. Looking only at the
// current round state would lose that history when a different bundle is submitted.
async fn previous_decision(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    index: i32,
) -> PgResult<Option<PreviousDecision>> {
    let prior = tx
        .query_opt(
            "SELECT p.id,p.bundle_hash,p.bundle_hash<>r.bundle_hash AS changed,r.changed_files_json
         FROM awr_team.review_rounds r JOIN awr_team.review_rounds p
           ON p.tenant_id=r.tenant_id AND p.project_id=r.project_id AND p.work_id=r.work_id
           AND p.round_index<r.round_index AND p.contract_hash=r.contract_hash
           AND p.governance_binding IS NOT DISTINCT FROM r.governance_binding
         WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.work_id=$3 AND r.round_index=$4
           AND EXISTS(SELECT 1 FROM awr_team.review_decisions d WHERE
             d.tenant_id=p.tenant_id AND d.project_id=p.project_id AND d.review_round_id=p.id)
         ORDER BY p.round_index DESC LIMIT 1",
            &[&tenant, &project, &work, &index],
        )
        .await?;
    prior
        .map(|r| {
            let changed_files = r
                .get::<_, Option<Value>>(3)
                .map(serde_json::from_value::<Vec<String>>)
                .transpose()
                .map_err(|_| PgError::SourceDivergence)?;
            Ok(PreviousDecision {
                round_id: r.get(0),
                bundle: r.get(1),
                changed: r.get(2),
                changed_files,
            })
        })
        .transpose()
}

pub(crate) async fn re_review(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    round_index: i32,
) -> PgResult<Option<Value>> {
    let Some(previous) = previous_decision(tx, tenant, project, work, round_index).await? else {
        return Ok(None);
    };
    let changed_files = previous.changed_files.unwrap_or_default();
    Ok(Some(json!({
        "previous_round_id": previous.round_id,
        "previous_bundle_hash": previous.bundle,
        "bundle_changed": previous.changed,
        "changed_files": changed_files,
        "unresolved_blocking": open_blocking(tx, tenant, project, work).await?,
        "covers": "the unresolved blocking findings and the delta since the previous bundle",
    })))
}

/// The findings of a work as the record leaves them, for inspection; none when there are none.
pub(crate) async fn block(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<Option<Value>> {
    let rows = tx
        .query(
            "SELECT finding_key, action, severity, disposition, basis, input_json, resolution,
                    round_index, reviewer_actor_id
            FROM awr_team.review_findings
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
            ORDER BY created_at, id",
            &[&tenant, &project, &work],
        )
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let resolved: BTreeSet<String> = rows
        .iter()
        .filter(|r| r.get::<_, String>(1) == "resolve")
        .map(|r| r.get(0))
        .collect();
    let mut findings = Vec::new();
    let mut open_blocking = Vec::new();
    let mut deferred = Vec::new();
    for row in rows.iter().filter(|r| r.get::<_, String>(1) == "record") {
        let key: String = row.get(0);
        let severity: String = row.get(2);
        let state = if resolved.contains(&key) {
            "resolved"
        } else {
            "open"
        };
        if state == "open" && severity == "blocking" {
            open_blocking.push(key.clone());
        }
        if severity != "blocking" {
            deferred.push(key.clone());
        }
        let input: Value = row.get(5);
        findings.push(json!({
            "finding_key": key, "round": row.get::<_, i32>(7), "severity": severity,
            "disposition": row.get::<_, String>(3), "basis": row.get::<_, String>(4),
            "state": state, "summary": input["summary"], "criterion": input["criterion"],
            "rule": input["rule"], "counterexample": input["counterexample"], "risk": input["risk"],
            "recorded_by": row.get::<_, String>(8),
        }));
    }
    Ok(Some(json!({
        "findings": findings, "open_blocking": open_blocking, "deferred": deferred,
        "basis": "A finding's severity is derived from the record: only a blocking finding returns the work, the rest are deferred records that block nothing.",
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review_contract() -> WorkContract {
        serde_json::from_value(json!({
            "codec": WorkContract::CODEC, "work_id":"a", "external_key":"a",
            "goals":["publish"], "scope_paths":["src"], "required_dependencies":[],
            "acceptance":["save offline", "save online"],
            "hard_rules":["retain drafts", "retain history"],
            "completion_policy":"review", "verification_requirements":["report"]
        }))
        .unwrap()
    }

    #[test]
    fn references_follow_exact_text_across_reordering_but_expire_with_the_contract() {
        let mut contract = review_contract();
        let hash = contract.hash().unwrap();
        let first = FindingReferences::new(&contract, &hash).unwrap();
        let input: SubmittedFindingInput = serde_json::from_value(json!({
            "finding_key":"F1", "summary":"A draft was lost",
            "criterion_ref":first.acceptance[0], "rule_ref":first.hard_rules[0]
        }))
        .unwrap();
        contract.acceptance.reverse();
        contract.hard_rules.reverse();
        assert_eq!(contract.hash().unwrap(), hash);
        let reordered = FindingReferences::new(&contract, &hash).unwrap();
        assert_eq!(reordered.acceptance[1], first.acceptance[0]);
        assert_eq!(reordered.hard_rules[1], first.hard_rules[0]);
        let resolved = input
            .resolve_references(0, &contract, Some(&reordered))
            .unwrap();
        assert_eq!(resolved.criterion.as_deref(), Some("save offline"));
        assert_eq!(resolved.rule.as_deref(), Some("retain drafts"));

        contract.goals.push("release".into());
        let changed = FindingReferences::new(&contract, &contract.hash().unwrap()).unwrap();
        assert!(
            input
                .resolve_references(0, &contract, Some(&changed))
                .is_err()
        );

        contract.acceptance.push("save offline".into());
        let hash = contract.hash().unwrap();
        let ambiguous = FindingReferences::new(&contract, &hash).unwrap();
        assert!(ambiguous.acceptance[0].is_some());
        assert_eq!(ambiguous.acceptance[1..], [None, None]);
        assert!(ambiguous.hard_rules.iter().all(Option::is_some));
        let duplicate: SubmittedFindingInput = serde_json::from_value(json!({
            "finding_key":"F1", "summary":"A draft was lost",
            "criterion_ref":FindingReferences::key('a', &hash, "save offline")
        }))
        .unwrap();
        assert!(
            duplicate
                .resolve_references(0, &contract, Some(&ambiguous))
                .is_err()
        );
    }

    #[test]
    fn reference_slots_preserve_valid_rows_at_the_utf8_limit_and_reject_unusable_keys() {
        let mut contract = review_contract();
        let limit = format!("{}AB", "保存".repeat(341));
        let over = format!("{limit}C");
        assert_eq!((limit.len(), over.len()), (2048, 2049));
        contract.acceptance = vec![over.clone(), limit.clone(), " \n\t".into()];
        contract.hard_rules = vec!["no\rdrafts".into(), "保留\n草稿".into(), over.clone()];
        // The contract permits entries which cannot fit in a review finding.
        let hash = contract.hash().unwrap();
        let refs = FindingReferences::new(&contract, &hash).unwrap();
        let slots = json!(refs);
        for category in ["acceptance", "hard_rules"] {
            let entries = slots[category].as_array().unwrap();
            assert_eq!(entries.len(), 3);
            assert!(entries[0].is_null());
            assert!(entries[1].is_string());
            assert!(entries[2].is_null());
        }
        let valid: SubmittedFindingInput = serde_json::from_value(json!({
            "finding_key":"F1", "summary":"A draft was lost",
            "criterion_ref":slots["acceptance"][1], "rule_ref":slots["hard_rules"][1],
            "counterexample":{"given":"Offline", "when":"Save", "then":"No draft remains"}
        }))
        .unwrap();
        let submitted = valid.resolve_references(0, &contract, Some(&refs)).unwrap();
        assert_eq!(submitted.criterion.as_deref(), Some(limit.as_str()));
        assert_eq!(submitted.rule.as_deref(), Some("保留\n草稿"));
        let judged = judge_finding(
            &submitted.to_review_finding(),
            1,
            &contract.acceptance,
            &contract.hard_rules,
            DeliveryTier::Required,
            &BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(judged.severity, "blocking");

        // A client that already has a key for an invalid row cannot cite it.
        for (kind, field) in [('a', "criterion_ref"), ('r', "rule_ref")] {
            let mut value = json!({"finding_key":"F2", "summary":"A draft was lost"});
            value[field] = json!(FindingReferences::key(kind, &hash, &over));
            let submitted: SubmittedFindingInput = serde_json::from_value(value).unwrap();
            let error = submitted
                .resolve_references(0, &contract, Some(&refs))
                .unwrap_err();
            assert_eq!(
                error.review_finding_input_diagnostic().unwrap()["invalid_field"],
                format!("/args/findings/0/{field}")
            );
        }
    }

    #[test]
    fn references_allow_an_empty_category_and_omit_a_wholly_unusable_set() {
        let mut contract = review_contract();
        contract.hard_rules.clear();
        let refs = FindingReferences::new(&contract, &contract.hash().unwrap()).unwrap();
        assert!(refs.hard_rules.is_empty());
        assert!(refs.acceptance.iter().all(Option::is_some));

        contract.acceptance = vec!["x".repeat(2049)];
        assert!(FindingReferences::new(&contract, &contract.hash().unwrap()).is_none());
        contract.hard_rules = vec!["\t".into()];
        assert!(FindingReferences::new(&contract, &contract.hash().unwrap()).is_none());

        contract.hard_rules.push("retain drafts".into());
        let refs = FindingReferences::new(&contract, &contract.hash().unwrap()).unwrap();
        assert_eq!(refs.acceptance, [None]);
        assert!(refs.hard_rules[0].is_none());
        assert!(refs.hard_rules[1].is_some());
    }

    #[test]
    fn short_references_keep_finding_inputs_closed_and_require_strings() {
        for (field, value) in [
            ("criterion_ref", Value::Null),
            ("rule_ref", json!(1)),
            ("criterion_index", json!(0)),
            ("severity", json!("blocking")),
        ] {
            let mut input = json!({"finding_key":"A", "summary":"A draft was lost"});
            input[field] = value;
            assert!(serde_json::from_value::<SubmittedFindingInput>(input).is_err());
        }
    }

    #[test]
    fn normalize_rel_path_rejects_traversal_and_normalizes_dot_segments() {
        assert_eq!(
            normalize_rel_path("./src/retry.rs").unwrap(),
            "src/retry.rs"
        );
        assert_eq!(
            normalize_rel_path("src//sub/./file.rs").unwrap(),
            "src/sub/file.rs"
        );
        for bad in [
            "",
            "  ",
            "/etc/passwd",
            "../secret.rs",
            "src/../a.rs",
            "a\\b.rs",
            "a\nb",
        ] {
            assert!(normalize_rel_path(bad).is_err(), "expected err for {bad:?}");
        }
    }

    #[test]
    fn submitted_finding_accepts_legacy_and_file_scoped_delta_shapes() {
        let legacy: SubmittedFinding = serde_json::from_value(json!({
            "finding_key": "F1",
            "summary": "Legacy delta finding",
            "scope": {"kind": "delta"}
        }))
        .unwrap();
        assert_eq!(legacy.resolved_path().unwrap(), None);

        let scoped: SubmittedFinding = serde_json::from_value(json!({
            "finding_key": "F2",
            "summary": "File-scoped delta finding",
            "scope": {"kind": "delta", "path": "./src/retry.rs"}
        }))
        .unwrap();
        assert_eq!(
            scoped.resolved_path().unwrap().as_deref(),
            Some("src/retry.rs")
        );

        let top_level: SubmittedFinding = serde_json::from_value(json!({
            "finding_key": "F3",
            "summary": "Top-level path delta finding",
            "scope": {"kind": "delta"},
            "path": "src/unrelated.rs"
        }))
        .unwrap();
        assert_eq!(
            top_level.resolved_path().unwrap().as_deref(),
            Some("src/unrelated.rs")
        );

        let conflict: SubmittedFinding = serde_json::from_value(json!({
            "finding_key": "F4",
            "summary": "Conflicting paths",
            "scope": {"kind": "delta", "path": "src/a.rs"},
            "path": "src/b.rs"
        }))
        .unwrap();
        assert!(conflict.resolved_path().is_err());
    }

    #[test]
    fn delta_path_scope_filters_untouched_files_and_keeps_changed_ones() {
        let changed = vec!["src/retry.rs".to_string()];
        assert!(is_delta_path_in_scope(
            Some(&changed),
            true,
            Some("src/retry.rs")
        ));
        assert!(!is_delta_path_in_scope(
            Some(&changed),
            true,
            Some("src/unrelated.rs")
        ));
        assert!(!is_delta_path_in_scope(
            Some(&changed),
            false,
            Some("src/retry.rs")
        ));
        assert!(is_delta_path_in_scope(None, true, Some("src/retry.rs")));
    }
}
