//! Mainline evidence / review / rework / complete commands (WS-018).
mod agent_completion;
pub(crate) use agent_completion::{
    verify_execution as verify_integration_execution,
    verify_execution_with_context as verify_projection_execution,
};
pub(crate) use executions::settlement::ReceiptVerifyContext as ProjectionExecutionContext;
mod artifact_input;
mod result_binding;
pub(crate) use result_binding::{
    Subject as ResultBindingSubject, require_for_prepare as require_result_binding_for_prepare,
};

use super::*;
use crate::BindingStage;
use crate::review::simulated_member;
use crate::review::{
    evidence_digest, legacy_pr_snapshot, required_dependencies_covered, resolve_person_id,
    self_review_permitted,
};
use awr_team::{CompletionView, EvidenceBundle, EvidenceGrade, ReviewPolicy, current_completion};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SubmitEvidence {
    session_id: String,
    expected_session_version: String,
    claimed_trust: Option<String>,
    payload: Value,
    artifact_hex: Option<String>,
    artifact_text: Option<String>,
    input_digest: Option<String>,
    dirty_tree: bool,
    execution_id: Option<String>,
}
/// Typed delivery evidence entry. The real delivery_payload object moves
/// unchanged into the shared SubmitEvidence payload — no string parsing,
/// normalization or field injection.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SubmitDeliveryEvidence {
    session_id: String,
    expected_session_version: String,
    claimed_trust: Option<String>,
    delivery_payload: Value,
    artifact_hex: Option<String>,
    artifact_text: Option<String>,
    input_digest: Option<String>,
    dirty_tree: bool,
    execution_id: Option<String>,
}

impl SubmitDeliveryEvidence {
    fn into_submit_evidence(self) -> SubmitEvidence {
        SubmitEvidence {
            session_id: self.session_id,
            expected_session_version: self.expected_session_version,
            claimed_trust: self.claimed_trust,
            payload: self.delivery_payload,
            artifact_hex: self.artifact_hex,
            artifact_text: self.artifact_text,
            input_digest: self.input_digest,
            dirty_tree: self.dirty_tree,
            execution_id: self.execution_id,
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenReview {
    session_id: String,
    expected_session_version: String,
    evidence_id: String,
    requested_reviewer: Option<RequestedReviewer>,
    #[serde(default)]
    changed_files: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RequestedReviewer {
    Member { person_id: String },
    Role { role: ReviewerDuty },
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReviewerDuty {
    Reviewer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decide {
    session_id: String,
    expected_session_version: String,
    round_id: String,
    reason: String,
    /// Findings of this decision; the severity of each is derived, never stated.
    #[serde(default)]
    findings: Vec<crate::review_findings::SubmittedFindingInput>,
    /// How an approval deals with the blocking findings that were open.
    #[serde(default)]
    resolutions: Vec<crate::review_findings::Resolution>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rework {
    session_id: String,
    expected_session_version: String,
    round_id: String,
    note: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Complete {
    session_id: String,
    expected_session_version: String,
    evidence_id: String,
    requested_policy: Option<String>,
    context_complete: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DecideUnified {
    session_id: String,
    expected_session_version: String,
    round_id: String,
    decision: String,
    reason: String,
    #[serde(default)]
    findings: Vec<crate::review_findings::SubmittedFindingInput>,
    #[serde(default)]
    resolutions: Vec<crate::review_findings::Resolution>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisterPr {
    session_id: String,
    expected_session_version: String,
    repository: String,
    pr_number: i32,
    pr_url: String,
    head_sha: String,
    merge_sha: Option<String>,
    test_evidence_id: Option<String>,
    fact_source: String,
    observed_at: String,
    author_actor_id: Option<String>,
    owner_person_id: Option<String>,
    executor_actor_id: Option<String>,
    gh_submitted: Option<bool>,
    gh_approved: Option<bool>,
    gh_merged: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ObservePr {
    session_id: String,
    expected_session_version: String,
    delivery_id: String,
    expected_head_sha: String,
    fact_source: String,
    observed_at: String,
    gh_approved: Option<bool>,
    gh_merged: Option<bool>,
    merge_sha: Option<String>,
}

pub(super) enum Action {
    Submit(SubmitEvidence),
    Open(OpenReview),
    Accept(Decide),
    Return(Decide),
    Decide(DecideUnified),
    Rework(Rework),
    Reopen(reopen::Request),
    Complete(Complete),
    RegisterPr(RegisterPr),
    ObservePr(ObservePr),
    SubmitAndRequest(OpenReview),
}

impl Action {
    pub(super) fn parse(op: &str, args: Value) -> PgResult<Self> {
        fn parse_args<T: serde::de::DeserializeOwned>(args: Value) -> PgResult<T> {
            if args.is_object() && args.get("expected_session_version").is_none() {
                return Err(PgError::missing_review_session_version());
            }
            serde_json::from_value(args).map_err(|_| invalid())
        }
        let action = match op {
            "evidence.submit" => Self::Submit(parse_args(args)?),
            "delivery.evidence.submit" => Self::Submit(parse_delivery_evidence(args)?),
            "review.open" => Self::Open(parse_args(args)?),
            "review.accept" => Self::Accept(parse_args(args)?),
            "review.return" => Self::Return(parse_args(args)?),
            "review.decide" => Self::Decide(parse_args(args)?),
            "work.rework" => Self::Rework(parse_args(args)?),
            "delivery.reopen" => {
                let request: reopen::Request = parse_args(args)?;
                request.validate()?;
                Self::Reopen(request)
            }
            "work.complete" | "delivery.finalize" => Self::Complete(parse_args(args)?),
            "delivery.register_pr" => Self::RegisterPr(parse_args(args)?),
            "delivery.observe_pr" => Self::ObservePr(parse_args(args)?),
            "delivery.submit_and_request_review" => Self::SubmitAndRequest(parse_args(args)?),
            _ => return Err(invalid()),
        };
        let (s, v) = action.session();
        if !identity(s) || version(v)? == 0 {
            return Err(invalid());
        }
        Ok(action)
    }
    fn session(&self) -> (&str, &str) {
        match self {
            Self::Submit(a) => (&a.session_id, &a.expected_session_version),
            Self::Open(a) | Self::SubmitAndRequest(a) => {
                (&a.session_id, &a.expected_session_version)
            }
            Self::Accept(a) | Self::Return(a) => (&a.session_id, &a.expected_session_version),
            Self::Decide(a) => (&a.session_id, &a.expected_session_version),
            Self::Rework(a) => (&a.session_id, &a.expected_session_version),
            Self::Reopen(a) => (&a.session_id, &a.expected_session_version),
            Self::Complete(a) => (&a.session_id, &a.expected_session_version),
            Self::RegisterPr(a) => (&a.session_id, &a.expected_session_version),
            Self::ObservePr(a) => (&a.session_id, &a.expected_session_version),
        }
    }
    pub(super) fn requires_active_stream(&self) -> bool {
        !matches!(self, Self::Return(_) | Self::Rework(_))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Debug)]
struct EvidenceExecutionBinding<'a> {
    work_id: &'a str,
    execution_id: Option<&'a str>,
    contract_hash: &'a str,
    input_digest: Option<&'a str>,
    claimed_success: Option<bool>,
}

#[derive(Debug)]
struct RecordedExecution {
    work_id: String,
    scope_id: String,
    contract_hash: String,
    input_digest: Option<String>,
    state: String,
}

#[derive(Debug, PartialEq, Eq)]
struct ExecutionConsistencyAssessment {
    status: &'static str,
    claimed_success: Option<bool>,
    execution_success: Option<bool>,
    recorded_state: Option<String>,
    reason: &'static str,
}

impl ExecutionConsistencyAssessment {
    fn not_inspectable(reason: &'static str) -> Self {
        Self::unverifiable(None, None, None, reason)
    }

    fn unverifiable(
        claimed_success: Option<bool>,
        recorded_state: Option<&str>,
        execution_success: Option<bool>,
        reason: &'static str,
    ) -> Self {
        Self {
            status: "unverifiable",
            claimed_success,
            execution_success,
            recorded_state: recorded_state.map(str::to_owned),
            reason,
        }
    }

    fn contradicted(
        claimed_success: Option<bool>,
        recorded_state: &str,
        execution_success: Option<bool>,
        reason: &'static str,
    ) -> Self {
        Self {
            status: "contradicted",
            claimed_success,
            execution_success,
            recorded_state: Some(recorded_state.to_owned()),
            reason,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "status": self.status,
            "claimed_success": self.claimed_success,
            "execution_success": self.execution_success,
            "recorded_state": self.recorded_state,
            "fact_source": self.recorded_state.as_ref().map(|_| "team_execution_record"),
            // An execution record can itself originate from the caller. Receipt
            // kind therefore never upgrades this comparison into independent
            // verification.
            "independent_verification": false,
            "reason": self.reason,
        })
    }
}

fn assess_execution_consistency(
    binding: &EvidenceExecutionBinding<'_>,
    execution: Option<&RecordedExecution>,
) -> ExecutionConsistencyAssessment {
    let Some(_) = binding.execution_id else {
        return ExecutionConsistencyAssessment::unverifiable(
            binding.claimed_success,
            None,
            None,
            "no_bound_execution",
        );
    };
    let Some(execution) = execution else {
        return ExecutionConsistencyAssessment::unverifiable(
            binding.claimed_success,
            None,
            None,
            "execution_record_not_found",
        );
    };
    let state = execution.state.as_str();
    let contradiction = |reason| {
        ExecutionConsistencyAssessment::contradicted(binding.claimed_success, state, None, reason)
    };
    if execution.work_id != binding.work_id {
        return contradiction("execution_work_mismatch");
    }
    if execution.scope_id != "main" {
        return contradiction("execution_scope_mismatch");
    }
    if execution.contract_hash != binding.contract_hash {
        return contradiction("execution_contract_mismatch");
    }
    let incomplete_input_binding = match (binding.input_digest, execution.input_digest.as_deref()) {
        (Some(expected), Some(recorded)) if expected == recorded => None,
        (Some(_), Some(_)) => return contradiction("execution_input_digest_mismatch"),
        (Some(_), None) => Some("execution_input_digest_not_recorded"),
        (None, Some(_)) => Some("evidence_input_digest_not_declared"),
        (None, None) => Some("input_digest_not_recorded"),
    };
    let execution_success = match state {
        "succeeded" => Some(true),
        "failed" | "cancelled" => Some(false),
        _ => None,
    };
    let Some(execution_success) = execution_success else {
        // Caller-managed reports deliberately remain unknown until
        // reconciliation and do not persist their reported result digest on
        // the execution row. Preserve that historical submission path as
        // unverifiable instead of treating the absent terminal fact as a
        // contradiction.
        return ExecutionConsistencyAssessment::unverifiable(
            binding.claimed_success,
            Some(state),
            None,
            "execution_not_terminal",
        );
    };
    if binding
        .claimed_success
        .is_some_and(|claimed_success| claimed_success != execution_success)
    {
        return ExecutionConsistencyAssessment::contradicted(
            binding.claimed_success,
            state,
            Some(execution_success),
            "caller_claim_disagrees_with_execution",
        );
    }
    if let Some(reason) = incomplete_input_binding {
        return ExecutionConsistencyAssessment::unverifiable(
            binding.claimed_success,
            Some(state),
            Some(execution_success),
            reason,
        );
    }
    // Generic and delivery evidence can describe an auxiliary artifact whose
    // payload.output_digest is not the bound execution's result digest. Exact
    // result binding is enforced by the completion/integration domain once an
    // evidence item is explicitly selected as the execution result.
    let Some(claimed_success) = binding.claimed_success else {
        return ExecutionConsistencyAssessment::unverifiable(
            None,
            Some(state),
            Some(execution_success),
            "caller_success_not_boolean",
        );
    };
    ExecutionConsistencyAssessment {
        status: "consistent",
        claimed_success: Some(claimed_success),
        execution_success: Some(execution_success),
        recorded_state: Some(state.to_owned()),
        reason: "caller_claim_matches_execution",
    }
}

async fn load_recorded_execution(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    execution_id: Option<&str>,
) -> PgResult<Option<RecordedExecution>> {
    let Some(execution_id) = execution_id else {
        return Ok(None);
    };
    Ok(tx
        .query_opt(
            "SELECT work_id, scope_id, contract_hash, input_digest, state
             FROM awr_team.executions
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &execution_id],
        )
        .await?
        .map(|row| RecordedExecution {
            work_id: row.get(0),
            scope_id: row.get(1),
            contract_hash: row.get(2),
            input_digest: row.get(3),
            state: row.get(4),
        }))
}

fn evidence_integrity_matches(
    stored_digest: &str,
    work_id: &str,
    contract_hash: &str,
    input_digest: Option<&str>,
    output_digest: Option<&str>,
    execution_result_digest: Option<&str>,
    payload: &Value,
) -> bool {
    evidence_digest(
        work_id,
        contract_hash,
        input_digest,
        output_digest,
        execution_result_digest,
        payload,
    )
    .is_ok_and(|recomputed| recomputed == stored_digest)
}

#[cfg(test)]
mod execution_consistency_tests {
    use super::*;

    const INPUT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const RESULT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn binding(claimed_success: Option<bool>) -> EvidenceExecutionBinding<'static> {
        EvidenceExecutionBinding {
            work_id: "work",
            execution_id: Some("execution"),
            contract_hash: "contract",
            input_digest: Some(INPUT),
            claimed_success,
        }
    }

    fn execution(state: &str) -> RecordedExecution {
        RecordedExecution {
            work_id: "work".into(),
            scope_id: "main".into(),
            contract_hash: "contract".into(),
            input_digest: Some(INPUT.into()),
            state: state.into(),
        }
    }

    #[test]
    fn exact_terminal_claims_are_consistent_with_recorded_outcomes() {
        for (state, claim, success) in [
            ("succeeded", true, true),
            ("failed", false, false),
            ("cancelled", false, false),
        ] {
            let assessment =
                assess_execution_consistency(&binding(Some(claim)), Some(&execution(state)));
            assert_eq!(assessment.status, "consistent", "{state}");
            assert_eq!(assessment.claimed_success, Some(claim), "{state}");
            assert_eq!(assessment.execution_success, Some(success), "{state}");
            assert_eq!(assessment.recorded_state.as_deref(), Some(state), "{state}");
        }
    }

    #[test]
    fn successful_claim_is_contradicted_by_failed_execution() {
        let assessment =
            assess_execution_consistency(&binding(Some(true)), Some(&execution("failed")));
        assert_eq!(assessment.status, "contradicted");
        assert_eq!(assessment.claimed_success, Some(true));
        assert_eq!(assessment.execution_success, Some(false));
        assert_eq!(assessment.reason, "caller_claim_disagrees_with_execution");
    }

    #[test]
    fn known_terminal_outcome_contradicts_opposite_claim_without_result_digests() {
        for (state, claim, execution_success) in [
            ("failed", true, false),
            ("cancelled", true, false),
            ("succeeded", false, true),
        ] {
            let assessment =
                assess_execution_consistency(&binding(Some(claim)), Some(&execution(state)));
            assert_eq!(assessment.status, "contradicted", "{state}");
            assert_eq!(assessment.claimed_success, Some(claim), "{state}");
            assert_eq!(
                assessment.execution_success,
                Some(execution_success),
                "{state}"
            );
            assert_eq!(
                assessment.reason, "caller_claim_disagrees_with_execution",
                "{state}"
            );
        }
        for (state, claim) in [("failed", Some(false)), ("succeeded", None)] {
            let assessment = assess_execution_consistency(&binding(claim), Some(&execution(state)));
            assert_eq!(
                assessment.status,
                if claim.is_some() {
                    "consistent"
                } else {
                    "unverifiable"
                },
                "{state}"
            );
        }
    }

    #[test]
    fn nonterminal_and_unbound_executions_are_unverifiable() {
        for state in ["prepared", "running", "unknown"] {
            let assessment =
                assess_execution_consistency(&binding(Some(true)), Some(&execution(state)));
            assert_eq!(assessment.status, "unverifiable", "{state}");
            assert_eq!(assessment.execution_success, None, "{state}");
            assert_eq!(assessment.reason, "execution_not_terminal", "{state}");
        }
        let assessment =
            assess_execution_consistency(&binding(Some(true)), Some(&execution("unknown")));
        assert_eq!(assessment.status, "unverifiable");
        assert_eq!(assessment.execution_success, None);
        assert_eq!(assessment.reason, "execution_not_terminal");
        let mut unbound = binding(Some(true));
        unbound.execution_id = None;
        let assessment = assess_execution_consistency(&unbound, Some(&execution("succeeded")));
        assert_eq!(assessment.status, "unverifiable");
        assert_eq!(assessment.execution_success, None);
        assert_eq!(assessment.reason, "no_bound_execution");
        assert!(assessment.to_json()["fact_source"].is_null());
    }

    #[test]
    fn exact_binding_requires_work_scope_contract_and_explicit_input() {
        let mut mismatches = Vec::new();
        let mut wrong_work = execution("succeeded");
        wrong_work.work_id = "other".into();
        mismatches.push((wrong_work, "execution_work_mismatch"));
        let mut wrong_scope = execution("succeeded");
        wrong_scope.scope_id = "other".into();
        mismatches.push((wrong_scope, "execution_scope_mismatch"));
        let mut wrong_contract = execution("succeeded");
        wrong_contract.contract_hash = "other".into();
        mismatches.push((wrong_contract, "execution_contract_mismatch"));
        let mut wrong_input = execution("succeeded");
        wrong_input.input_digest = Some("c".repeat(64));
        mismatches.push((wrong_input, "execution_input_digest_mismatch"));
        for (execution, reason) in mismatches {
            let assessment = assess_execution_consistency(&binding(Some(true)), Some(&execution));
            assert_eq!(assessment.status, "contradicted", "{reason}");
            assert_eq!(assessment.execution_success, None, "{reason}");
            assert_eq!(assessment.reason, reason);
        }
    }

    #[test]
    fn optional_evidence_binding_does_not_hide_opposite_terminal_outcome() {
        let mut without_input = binding(Some(true));
        without_input.input_digest = None;
        let contradicted = assess_execution_consistency(&without_input, Some(&execution("failed")));
        assert_eq!(contradicted.status, "contradicted");
        assert_eq!(contradicted.reason, "caller_claim_disagrees_with_execution");

        let accepted = assess_execution_consistency(&without_input, Some(&execution("succeeded")));
        assert_eq!(accepted.status, "unverifiable");
        assert_eq!(accepted.execution_success, Some(true));
        assert_eq!(accepted.reason, "evidence_input_digest_not_declared");
    }

    #[test]
    fn absent_or_non_boolean_caller_claim_does_not_invent_verification() {
        let assessment =
            assess_execution_consistency(&binding(None), Some(&execution("succeeded")));
        assert_eq!(assessment.status, "unverifiable");
        assert_eq!(assessment.claimed_success, None);
        assert_eq!(assessment.execution_success, Some(true));
        assert_eq!(assessment.reason, "caller_success_not_boolean");
        assert_eq!(assessment.to_json()["independent_verification"], false);
        assert_eq!(assessment.to_json()["fact_source"], "team_execution_record");
    }

    #[test]
    fn caller_claim_is_read_only_after_complete_evidence_digest_replay() {
        let original = json!({"passed":true,"output_digest":RESULT});
        let stored = evidence_digest(
            "work",
            "contract",
            Some(INPUT),
            Some("artifact"),
            Some(RESULT),
            &original,
        )
        .unwrap();
        assert!(evidence_integrity_matches(
            &stored,
            "work",
            "contract",
            Some(INPUT),
            Some("artifact"),
            Some(RESULT),
            &original,
        ));
        let tampered = json!({"passed":false,"output_digest":RESULT});
        assert!(!evidence_integrity_matches(
            &stored,
            "work",
            "contract",
            Some(INPUT),
            Some("artifact"),
            Some(RESULT),
            &tampered,
        ));
    }
}

/// Parse the typed delivery evidence entry during command parsing, before any
/// database transaction. A malformed delivery_payload is a definite dedicated
/// input rejection; other session/authority/business failures keep their own
/// errors and are never masked as payload errors.
fn parse_delivery_evidence(args: Value) -> PgResult<SubmitEvidence> {
    if args.is_object() && args.get("expected_session_version").is_none() {
        return Err(PgError::missing_review_session_version());
    }
    match args.get("delivery_payload") {
        None => {
            return Err(PgError::delivery_payload_invalid(
                "delivery_payload",
                "required",
            ));
        }
        Some(payload) => artifact_input::validate_delivery_payload(payload)?,
    }
    let parsed: SubmitDeliveryEvidence = serde_json::from_value(args).map_err(|_| invalid())?;
    Ok(parsed.into_submit_evidence())
}

#[cfg(test)]
mod input_guidance_tests {
    use super::*;

    #[test]
    fn review_actions_require_an_explicit_session_version() {
        let cases = [
            ("evidence.submit", json!({"payload":{},"dirty_tree":false})),
            (
                "delivery.evidence.submit",
                json!({"delivery_payload":{"delivery_candidate_digest":"a".repeat(64)},"dirty_tree":false}),
            ),
            ("review.open", json!({"evidence_id":"evidence"})),
            (
                "review.accept",
                json!({"round_id":"round","reason":"reviewed"}),
            ),
            (
                "review.return",
                json!({"round_id":"round","reason":"revise"}),
            ),
            (
                "review.decide",
                json!({"round_id":"round","reason":"reviewed","decision":"approve"}),
            ),
            ("work.rework", json!({"round_id":"round","note":"revised"})),
            (
                "work.complete",
                json!({"evidence_id":"evidence","context_complete":true}),
            ),
            (
                "delivery.finalize",
                json!({"evidence_id":"evidence","context_complete":true}),
            ),
            (
                "delivery.submit_and_request_review",
                json!({"evidence_id":"evidence"}),
            ),
            (
                "delivery.register_pr",
                json!({"repository":"example/project","pr_number":1,
                "pr_url":"https://github.com/example/project/pull/1","head_sha":"a".repeat(40),
                "fact_source":"operator_recorded_observation","observed_at":"2026-01-01T00:00:00Z"}),
            ),
            (
                "delivery.observe_pr",
                json!({"delivery_id":"delivery","expected_head_sha":"a".repeat(40),
                "fact_source":"operator_recorded_observation","observed_at":"2026-01-01T00:00:00Z"}),
            ),
        ];
        for (op, mut args) in cases {
            args["session_id"] = json!("private-session-sentinel");
            let error = Action::parse(op, args.clone()).err().unwrap();
            assert!(error.is_missing_review_session_version(), "{op}");
            assert!(!error.to_string().contains("private-session-sentinel"));
            args["expected_session_version"] = json!("2");
            let action = Action::parse(op, args.clone()).ok().unwrap();
            assert_eq!(action.session(), ("private-session-sentinel", "2"));
            for invalid_version in [
                json!(2),
                Value::Null,
                json!("0"),
                json!("02"),
                json!("unknown"),
            ] {
                args["expected_session_version"] = invalid_version;
                let error = Action::parse(op, args.clone()).err().unwrap();
                assert!(error.is_invalid_command_fields(), "{op}");
            }
            args["expected_session_version"] = json!("2");
            args["unexpected"] = json!("private-value-sentinel");
            let error = Action::parse(op, args).err().unwrap();
            assert!(error.is_invalid_command_fields());
            assert!(!error.to_string().contains("private-value-sentinel"));
        }
        assert!(
            Action::parse("unknown", json!({}))
                .err()
                .unwrap()
                .is_invalid_command_fields()
        );
        assert!(
            Action::parse("evidence.submit", Value::Null)
                .err()
                .unwrap()
                .is_invalid_command_fields()
        );
    }

    #[test]
    fn delivery_evidence_submit_rejects_malformed_payloads_before_persistence() {
        let digest = "a".repeat(64);
        let base =
            json!({"session_id":"session","expected_session_version":"1","dirty_tree":false});
        for (delivery_payload, field, constraint) in [
            (
                json!("private-value-sentinel"),
                "/args/delivery_payload",
                "type",
            ),
            (Value::Null, "/args/delivery_payload", "type"),
            (json!([]), "/args/delivery_payload", "type"),
            (
                json!({}),
                "/args/delivery_payload/delivery_candidate_digest",
                "required",
            ),
            (
                json!({"delivery_candidate_digest":"private-value-sentinel"}),
                "/args/delivery_payload/delivery_candidate_digest",
                "pattern",
            ),
            (
                json!({"delivery_candidate_digest":digest,"passed":"yes"}),
                "/args/delivery_payload/passed",
                "type",
            ),
        ] {
            let mut args = base.clone();
            args["delivery_payload"] = delivery_payload;
            let error = Action::parse("delivery.evidence.submit", args)
                .err()
                .unwrap();
            assert!(error.is_delivery_payload_invalid());
            let diagnostic = error.delivery_payload_invalid_diagnostic().unwrap();
            assert_eq!(diagnostic["invalid_field"], field);
            assert_eq!(diagnostic["constraint"], constraint);
            assert!(!diagnostic.to_string().contains("private-value-sentinel"));
        }
        // A missing delivery_payload is a dedicated rejection, never a session,
        // lease, authority or contract failure.
        let error = Action::parse("delivery.evidence.submit", base.clone())
            .err()
            .unwrap();
        assert!(error.is_delivery_payload_invalid());
        // The generic payload alias is not accepted by the typed entry.
        let mut alias = base.clone();
        alias["payload"] = json!({"delivery_candidate_digest":digest});
        assert!(
            Action::parse("delivery.evidence.submit", alias)
                .err()
                .unwrap()
                .is_delivery_payload_invalid()
        );
        // Unknown args fields remain a generic closed-shape rejection.
        let mut unknown = base.clone();
        unknown["delivery_payload"] = json!({"delivery_candidate_digest":digest});
        unknown["unexpected"] = json!("private-value-sentinel");
        let error = Action::parse("delivery.evidence.submit", unknown)
            .err()
            .unwrap();
        assert!(error.is_invalid_command_fields());
        assert!(!error.to_string().contains("private-value-sentinel"));
        // A valid object, including preserved unknown payload keys, parses into
        // the shared evidence submission with the payload unchanged.
        let mut valid = base;
        valid["delivery_payload"] = json!({"delivery_candidate_digest":digest,
            "passed":true,"output_digest":"b".repeat(64),"note":"kept"});
        let action = Action::parse("delivery.evidence.submit", valid)
            .ok()
            .unwrap();
        let Action::Submit(evidence) = action else {
            panic!("delivery.evidence.submit must reuse the shared evidence submission")
        };
        assert_eq!(
            evidence.payload,
            json!({"delivery_candidate_digest":digest,"passed":true,
                "output_digest":"b".repeat(64),"note":"kept"})
        );
        // A missing expected_session_version keeps its own dedicated error.
        let error = Action::parse(
            "delivery.evidence.submit",
            json!({"session_id":"session","dirty_tree":false,"delivery_payload":{}}),
        )
        .err()
        .unwrap();
        assert!(error.is_missing_review_session_version());
    }
}

fn trust(actor_kind: &str, claimed: Option<&str>) -> String {
    match actor_kind {
        "system" => "trusted_executor".into(),
        "human" => "human_review".into(),
        _ => {
            let _ = claimed;
            "caller_asserted".into()
        }
    }
}

pub(super) async fn apply(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    ownership: i64,
    contract: &awr_team::WorkContract,
    action: Action,
) -> PgResult<Applied> {
    let (sid, ever) = action.session();
    session(tx, tenant, project, auth, command, sid, ever, ownership).await?;
    if action.requires_active_stream() {
        let ok: bool = tx
            .query_one(
                "SELECT c.definition_state='enabled' AND s.status='active'
                 FROM awr_team.work_contracts c
                 JOIN awr_team.work_scopes s
                   ON s.tenant_id=c.tenant_id AND s.project_id=c.project_id AND s.id=c.scope_id
                 WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3
                   AND c.scope_id='main' AND c.work_id=$4",
                &[&tenant, &project, &auth.snapshot, &command.work_id],
            )
            .await?
            .get(0);
        if !ok {
            return Err(PgError::PreconditionsChanged);
        }
    }
    let contract_hash = contract
        .hash()
        .map_err(|e| PgError::Protocol(e.to_string()))?;
    match action {
        Action::Submit(a) => submit(tx, tenant, project, auth, command, contract, a).await,
        Action::Open(a) | Action::SubmitAndRequest(a) => {
            open(tx, tenant, project, auth, command, contract, a).await
        }
        Action::Accept(a) => {
            decide(
                tx,
                tenant,
                project,
                auth,
                command,
                &contract_hash,
                contract,
                a,
                "approve",
            )
            .await
        }
        Action::Return(a) => {
            decide(
                tx,
                tenant,
                project,
                auth,
                command,
                &contract_hash,
                contract,
                a,
                "reject",
            )
            .await
        }
        Action::Decide(a) => {
            if !matches!(a.decision.as_str(), "approve" | "reject") {
                return Err(invalid());
            }
            let decision = a.decision.clone();
            let mapped = Decide {
                session_id: a.session_id,
                expected_session_version: a.expected_session_version,
                round_id: a.round_id,
                reason: a.reason,
                findings: a.findings,
                resolutions: a.resolutions,
            };
            decide(
                tx,
                tenant,
                project,
                auth,
                command,
                &contract_hash,
                contract,
                mapped,
                &decision,
            )
            .await
        }
        Action::Reopen(a) => reopen::apply(tx, tenant, project, auth, command, a).await,
        Action::Rework(a) => rework(tx, tenant, project, auth, command, a).await,
        Action::Complete(a) => {
            complete(
                tx,
                tenant,
                project,
                auth,
                command,
                contract,
                &contract_hash,
                a,
            )
            .await
        }
        Action::RegisterPr(a) => {
            register_pr(tx, tenant, project, auth, command, &contract_hash, a).await
        }
        Action::ObservePr(a) => observe_pr(tx, tenant, project, auth, command, a).await,
    }
}

async fn submit(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    contract: &awr_team::WorkContract,
    a: SubmitEvidence,
) -> PgResult<Applied> {
    let contract_hash = contract
        .hash()
        .map_err(|e| PgError::Protocol(e.to_string()))?;
    let member_origins = if contract.completion_policy == simulated_member::POLICY {
        Some(
            simulated_member::evidence_origins(
                tx,
                tenant,
                project,
                auth,
                &command.work_id,
                &contract_hash,
                a.execution_id.as_deref(),
            )
            .await?,
        )
    } else {
        None
    };
    let kind: String = tx
        .query_opt(
            "SELECT kind FROM awr_team.actors WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &auth.actor_id],
        )
        .await?
        .map(|r| r.get(0))
        .ok_or(PgError::Forbidden)?;
    let trust_basis = trust(&kind, a.claimed_trust.as_deref());
    let artifact_bytes =
        artifact_input::decode(a.artifact_hex.as_deref(), a.artifact_text.as_deref())?;
    if a.dirty_tree && a.input_digest.is_none() && artifact_bytes.is_none() {
        return Err(PgError::EvidenceInvalid);
    }
    if a.payload.get("passed").and_then(Value::as_bool) == Some(true)
        && artifact_bytes.is_none()
        && a.payload.get("output_digest").is_none()
    {
        return Err(PgError::EvidenceInvalid);
    }
    if let Some(d) = &a.input_digest {
        if !digest(d) {
            return Err(invalid());
        }
    }
    let execution_result_digest = a
        .payload
        .get("output_digest")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(id) = &a.execution_id {
        if !identity(id) {
            return Err(invalid());
        }
    }
    let execution = load_recorded_execution(tx, tenant, project, a.execution_id.as_deref()).await?;
    if a.execution_id.is_some() && execution.is_none() {
        return Err(PgError::EvidenceInvalid);
    }
    let consistency = assess_execution_consistency(
        &EvidenceExecutionBinding {
            work_id: &command.work_id,
            execution_id: a.execution_id.as_deref(),
            contract_hash: &contract_hash,
            input_digest: a.input_digest.as_deref(),
            claimed_success: a.payload.get("passed").and_then(Value::as_bool),
        },
        execution.as_ref(),
    );
    if consistency.status == "contradicted" {
        return Err(PgError::EvidenceInvalid);
    }
    let output_digest = artifact_bytes.as_deref().map(sha256_hex);
    // Reported, never refused here: one execution can have auxiliary evidence. The round bound to evidence is checked at open.
    let result_binding = result_binding::evaluate(
        tx,
        tenant,
        project,
        &result_binding::Subject {
            policy: &contract.completion_policy,
            execution_id: a.execution_id.as_deref(),
            submitter: &auth.actor_id,
            input: a.input_digest.as_deref(),
            declared: execution_result_digest.as_deref(),
            artifact: output_digest.as_deref(),
        },
    )
    .await?;
    let digest_v = evidence_digest(
        &command.work_id,
        &contract_hash,
        a.input_digest.as_deref(),
        output_digest.as_deref(),
        execution_result_digest.as_deref(),
        &a.payload,
    )?;
    let mut artifact_id = None;
    if let Some(bytes) = artifact_bytes.as_deref() {
        let id = crate::tx::new_id();
        tx.execute(
            "INSERT INTO awr_team.artifacts(
                tenant_id, project_id, id, object_key, sha256, byte_length,
                media_type, state, created_by, content)
             VALUES ($1,$2,$3,$4,$5,$6,'application/octet-stream','finalized',$7,$8)",
            &[
                &tenant,
                &project,
                &id,
                &format!("evidence/{id}"),
                &sha256_hex(bytes),
                &(bytes.len() as i64),
                &auth.actor_id,
                &bytes,
            ],
        )
        .await?;
        artifact_id = Some(id);
    }
    let id = crate::tx::new_id();
    tx.execute(
        "INSERT INTO awr_team.evidence(
            tenant_id, project_id, id, work_id, execution_id, artifact_id,
            contract_hash, input_digest, output_digest, execution_result_digest,
            evidence_kind, trust_basis, digest, payload_json, created_by, member_origins_json)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'report',$11,$12,$13,$14,$15)",
        &[
            &tenant,
            &project,
            &id,
            &command.work_id,
            &a.execution_id,
            &artifact_id,
            &contract_hash,
            &a.input_digest,
            &output_digest,
            &execution_result_digest,
            &trust_basis,
            &digest_v,
            &a.payload,
            &auth.actor_id,
            &member_origins,
        ],
    )
    .await?;
    let mut applied = Applied {
        data: json!({
            "evidence_id": id,
            "digest": digest_v,
            "artifact_id": artifact_id,
            "artifact_digest": output_digest,
            "trust_basis": trust_basis,
            "contract_hash": contract_hash,
            "claimed_success": consistency.claimed_success,
            "execution_success": consistency.execution_success,
            "execution_consistency": consistency.to_json(),
            "author_self_report": trust_basis == "caller_asserted",
            "human_approval": false,
            "task_complete": false,
        }),
        preceding_events: vec![(
            "evidence.recorded",
            json!({
                "evidence_id": id,
                "digest": digest_v,
                "trust_basis": trust_basis,
                "execution_id": a.execution_id,
                "coordinator_epoch": auth.epoch,
            }),
        )],
    };
    // Successful claims can be recorded even if they omit a required check.
    // This receipt only describes the claim. The projection decides coverage.
    if !contract.verification_requirements.is_empty()
        && a.payload.get("passed").and_then(Value::as_bool) == Some(true)
    {
        applied.data["verification_reporting"] = crate::delivery_releases::verification_reporting(
            &a.payload,
            &contract.verification_requirements,
            if command.op == "delivery.evidence.submit" {
                "delivery_payload"
            } else {
                "payload"
            },
        );
    }
    if let Some(binding) = &result_binding {
        applied.data["execution_consistency"]["result_binding"] = binding.report();
    }
    if let Some(origins) = member_origins {
        let submitter = simulated_member::decode_origin(origins["submitter"].clone())?;
        simulated_member::add_summary(&mut applied.data, Some(&submitter));
        simulated_member::add_summary(&mut applied.preceding_events[0].1, Some(&submitter));
    }
    Ok(applied)
}

async fn open(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    contract: &awr_team::WorkContract,
    a: OpenReview,
) -> PgResult<Applied> {
    if !identity(&a.evidence_id) {
        return Err(invalid());
    }
    let requested_reviewer = a.requested_reviewer.unwrap_or(RequestedReviewer::Role {
        role: ReviewerDuty::Reviewer,
    });
    if let RequestedReviewer::Member { person_id } = &requested_reviewer {
        if !identity(person_id) {
            return Err(invalid());
        }
        let reviewers = crate::workstream_read::reviews::reviewers(tx, tenant, project).await?;
        if !reviewers.contains_key(person_id) {
            return Err(PgError::Forbidden);
        }
    }
    let requested_reviewer = json!(requested_reviewer);
    let row = tx
        .query_opt(
            "SELECT e.work_id, e.contract_hash, e.digest, e.execution_id, e.output_digest,
                    e.execution_result_digest, e.member_origins_json, e.created_by, e.input_digest,
                    e.status, e.payload_json, e.revoked_at IS NOT NULL,
                    e.artifact_id, a.state, a.sha256, a.content, a.byte_length
             FROM awr_team.evidence e
             LEFT JOIN awr_team.artifacts a
               ON a.tenant_id=e.tenant_id AND a.project_id=e.project_id AND a.id=e.artifact_id
             WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
            &[&tenant, &project, &a.evidence_id],
        )
        .await?
        .ok_or(PgError::EvidenceInvalid)?;
    let work_id: String = row.get(0);
    let contract_hash: String = row.get(1);
    let digest_v: String = row.get(2);
    let execution_id: Option<String> = row.get(3);
    let artifact_digest: Option<String> = row.get(4);
    let execution_result_digest: Option<String> = row.get(5);
    let ev_input: Option<String> = row.get(8);
    let ev_status: String = row.get(9);
    let ev_payload: Value = row.get(10);
    let ev_revoked: bool = row.get(11);
    let ev_artifact_id: Option<String> = row.get(12);
    let art_state: Option<String> = row.get(13);
    let art_sha: Option<String> = row.get(14);
    let art_content: Option<Vec<u8>> = row.get(15);
    let art_len: Option<i64> = row.get(16);
    if work_id != command.work_id || ev_status != "active" || ev_revoked {
        return Err(PgError::EvidenceInvalid);
    }
    let live_contract_hash = contract
        .hash()
        .map_err(|e| PgError::Protocol(e.to_string()))?;
    if contract_hash != live_contract_hash {
        return Err(PgError::EvidenceInvalid);
    }
    require_after_reopen(
        tx,
        tenant,
        project,
        &command.work_id,
        execution_id.as_deref(),
        &a.evidence_id,
        None,
    )
    .await?;
    // Completion and integration refuse evidence whose digests differ from the settled execution's result; say so
    // before a round is bound to it and before any other round is invalidated.
    let submitter: String = row.get(7);
    result_binding::require(
        tx,
        tenant,
        project,
        &result_binding::Subject {
            policy: &contract.completion_policy,
            execution_id: execution_id.as_deref(),
            submitter: &submitter,
            input: row.get::<_, Option<String>>(8).as_deref(),
            declared: execution_result_digest.as_deref(),
            artifact: artifact_digest.as_deref(),
        },
        BindingStage::Open,
    )
    .await?;
    crate::delivery_sync::review_submission::require(
        tx,
        tenant,
        project,
        auth,
        &command.work_id,
        Some(&a.evidence_id),
        &digest_v,
    )
    .await?;
    let expected_digest = crate::review::evidence_digest(
        &work_id,
        &contract_hash,
        ev_input.as_deref(),
        artifact_digest.as_deref(),
        execution_result_digest.as_deref(),
        &ev_payload,
    )?;
    let artifact_ok = if ev_artifact_id.is_some() {
        art_state.as_deref() == Some("finalized")
            && art_content.as_deref().is_some_and(|bytes| {
                let actual = crate::source::sha256_hex(bytes);
                art_len == Some(bytes.len() as i64)
                    && art_sha.as_deref() == Some(actual.as_str())
                    && artifact_digest.as_deref() == Some(actual.as_str())
            })
    } else {
        artifact_digest.is_none()
    };
    if digest_v != expected_digest || !artifact_ok {
        return Err(PgError::EvidenceInvalid);
    }
    let has_active_selection: bool = tx
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_selections
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3)",
            &[&tenant, &project, &command.work_id],
        )
        .await?
        .get(0);
    let open_agent_policy = contract.completion_policy == crate::review::AGENT_REVIEW_POLICY
        || contract.completion_policy == simulated_member::POLICY;
    let require_execution = has_active_selection
        && (open_agent_policy || contract.completion_policy == "trusted_execution_and_review");
    if require_execution && execution_id.is_none() {
        return Err(PgError::EvidenceInvalid);
    }
    if contract.completion_policy != "ordinary_confirm"
        && crate::delivery_releases::evidence_payload_declares_failure(&ev_payload)
    {
        return Err(PgError::EvidenceInvalid);
    }
    // Resolve to a person for independence checks. Unbound agents get a
    // person row keyed by actor id so the FK holds; that person is not a
    // substitute for a real human owner when judging team independence.
    let member_origins = if contract.completion_policy == simulated_member::POLICY {
        if contract_hash
            != contract
                .hash()
                .map_err(|e| PgError::Protocol(e.to_string()))?
        {
            return Err(PgError::EvidenceInvalid);
        }
        Some(
            simulated_member::round_origins(
                tx,
                tenant,
                project,
                auth,
                row.get::<_, Option<Value>>(6)
                    .ok_or(PgError::EvidenceInvalid)?,
            )
            .await?,
        )
    } else {
        None
    };
    let author_person = if let Some(origins) = &member_origins {
        Some(origins.opener.member_id.clone())
    } else {
        let actor_ids = [auth.actor_id.clone()];
        let resolved = crate::review::resolve_person_ids(tx, tenant, project, &actor_ids).await?;
        let has_conflicting_bindings = resolved
            .get(&auth.actor_id)
            .is_some_and(crate::review::ResolvedPerson::has_conflicting_bindings);
        if has_conflicting_bindings {
            // Never mask conflicting active person_agent_bindings by synthesizing
            // or pinning a raw actor_id self-binding.
            None
        } else {
            match resolve_person_id(tx, tenant, project, &auth.actor_id).await {
                Ok(p) => Some(p),
                Err(_) => {
                    tx.execute(
                        "INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status)
                     SELECT $1,$2,a.id,COALESCE(NULLIF(trim(a.display_name), ''), a.id),'active'
                     FROM awr_team.actors a
                     WHERE a.tenant_id=$1 AND a.id=$3
                     ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
                        &[&tenant, &project, &auth.actor_id],
                    )
                    .await?;
                    if auth.actor_kind == "agent" {
                        tx.execute(
                            "INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
                         VALUES ($1,$2,$3,$4,$4,'active') ON CONFLICT DO NOTHING",
                            &[&tenant, &project, &crate::tx::new_id(), &auth.actor_id],
                        )
                        .await?;
                    }
                    Some(auth.actor_id.clone())
                }
            }
        }
    };
    let member_origins_json = member_origins.as_ref().map(|o| json!(o));
    tx.execute(
        "UPDATE awr_team.review_rounds SET state='invalidated'
         WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
           AND state IN ('open','approved') AND bundle_hash <> $4
           AND NOT EXISTS(SELECT 1 FROM awr_team.completion_receipts accepted
             WHERE accepted.tenant_id=$1 AND accepted.project_id=$2 AND accepted.work_id=$3
               AND accepted.approved_by_json->>'review_round_id'=awr_team.review_rounds.id)",
        &[&tenant, &project, &command.work_id, &digest_v],
    )
    .await?;
    let round_index: i32 = tx
        .query_one(
            "SELECT COALESCE(max(round_index),0)+1 FROM awr_team.review_rounds
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3",
            &[&tenant, &project, &command.work_id],
        )
        .await?
        .get(0);
    let id = crate::tx::new_id();
    let governance =
        crate::governance::current_binding(tx, tenant, project, &auth.snapshot, &command.work_id)
            .await?;
    if governance.is_none() {
        crate::governance::require_ungoverned_rework_within_limit(
            tx,
            tenant,
            project,
            &command.work_id,
            &contract_hash,
        )
        .await?;
    }
    let changed_files_json = compute_changed_files_for_round(
        tx,
        tenant,
        project,
        &command.work_id,
        &contract_hash,
        governance.as_deref(),
        &digest_v,
        execution_id.as_deref(),
        &ev_payload,
        a.changed_files.as_deref(),
    )
    .await?;
    tx.execute(
        "INSERT INTO awr_team.review_rounds(
            tenant_id, project_id, id, work_id, round_index, bundle_hash,
            contract_hash, author_actor_id, state, author_person_id, evidence_id,
            execution_id, artifact_digest, execution_result_digest, author_client_id, member_origins_json,
            governance_binding, requested_reviewer, changed_files_json)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'open',$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)",
        &[
            &tenant,
            &project,
            &id,
            &command.work_id,
            &round_index,
            &digest_v,
            &contract_hash,
            &auth.actor_id,
            &author_person,
            &a.evidence_id,
            &execution_id,
            &artifact_digest,
            &execution_result_digest,
            &auth.client_id,
            &member_origins_json,
            &governance,
            &requested_reviewer,
            &changed_files_json,
        ],
    )
    .await?;
    let re_review =
        crate::review_findings::re_review(tx, tenant, project, &command.work_id, round_index)
            .await?;
    let mut applied = Applied {
        data: json!({
            "round_id": id,
            "round_index": round_index,
            "requested_reviewer": requested_reviewer,
            "bundle_hash": digest_v,
            "contract_hash": contract_hash,
            "evidence_id": a.evidence_id,
            "execution_id": execution_id,
            "author_person_id": author_person,
            "state": "open",
            "binds_exact_contract_artifact_execution_round": true,
        }),
        preceding_events: vec![(
            "review.opened",
            json!({
                "round_id": id,
                "round_index": round_index,
                "bundle_hash": digest_v,
                "evidence_id": a.evidence_id,
                "author_person_id": author_person,
                "requested_reviewer": requested_reviewer,
            }),
        )],
    };
    if let Some(origins) = &member_origins {
        simulated_member::add_summary(&mut applied.data, Some(&origins.opener));
        simulated_member::add_summary(&mut applied.preceding_events[0].1, Some(&origins.opener));
    }
    // Only governed work and later rounds carry these, so other receipts keep their shape.
    if let Some(binding) = &governance {
        applied.data["governance_binding"] = json!(binding);
    }
    if let Some(scope) = re_review {
        applied.data["re_review"] = scope;
    }
    Ok(applied)
}

/// A review covers the governed scope it opened under. When the definition, the examples or the
/// policy of this work moved since, it needs a new review; other work is not touched.
async fn require_governance_current(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    round_binding: Option<String>,
) -> PgResult<()> {
    let now =
        crate::governance::current_binding(tx, tenant, project, &auth.snapshot, &command.work_id)
            .await?;
    if now != round_binding {
        return Err(PgError::ReviewRequired);
    }
    Ok(())
}

async fn decide(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    contract_hash: &str,
    contract: &awr_team::WorkContract,
    a: Decide,
    decision: &str,
) -> PgResult<Applied> {
    if !identity(&a.round_id) || a.reason.trim().is_empty() || a.reason.len() > 4096 {
        return Err(invalid());
    }
    let row = tx
        .query_opt(
            "SELECT work_id, author_actor_id, bundle_hash, state, round_index, contract_hash,
                    author_person_id, evidence_id, author_client_id, member_origins_json,
                    governance_binding, execution_id, artifact_digest, execution_result_digest
             FROM awr_team.review_rounds
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR UPDATE",
            &[&tenant, &project, &a.round_id],
        )
        .await?
        .ok_or_else(|| PgError::Protocol("review round not found".into()))?;
    let work_id: String = row.get(0);
    let author: String = row.get(1);
    let bundle_hash: String = row.get(2);
    let state: String = row.get(3);
    let round_index: i32 = row.get(4);
    let round_contract: String = row.get(5);
    let author_person: Option<String> = row.get(6);
    let evidence_id: Option<String> = row.get(7);
    let author_client: Option<String> = row.get(8);
    let round_exec_id: Option<String> = row.get(11);
    let round_artifact_digest: Option<String> = row.get(12);
    let round_exec_result_digest: Option<String> = row.get(13);
    if work_id != command.work_id {
        return Err(PgError::Forbidden);
    }
    if state != "open" {
        return Err(PgError::ReviewRequired);
    }
    if round_contract != contract_hash {
        return Err(PgError::ReviewRequired);
    }
    if let Some(eid) = evidence_id.as_deref() {
        let ev_active = tx
            .query_opt(
                "SELECT status, revoked_at IS NOT NULL FROM awr_team.evidence
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &eid],
            )
            .await?
            .is_some_and(|r| r.get::<_, String>(0) == "active" && !r.get::<_, bool>(1));
        if !ev_active {
            return Err(PgError::EvidenceInvalid);
        }
    } else {
        let revoked_bundle: bool = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.evidence
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                   AND digest=$4 AND (status='revoked' OR revoked_at IS NOT NULL))",
                &[&tenant, &project, &work_id, &bundle_hash],
            )
            .await?
            .get(0);
        if revoked_bundle {
            return Err(PgError::EvidenceInvalid);
        }
    }
    let round_governance: Option<String> = row.get(10);
    require_governance_current(tx, tenant, project, auth, command, round_governance.clone())
        .await?;
    if round_governance.is_none() {
        crate::governance::require_ungoverned_rework_within_limit(
            tx,
            tenant,
            project,
            &work_id,
            &round_contract,
        )
        .await?;
    }
    let reviewer_kind: String = tx
        .query_opt(
            "SELECT kind FROM awr_team.actors WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &auth.actor_id],
        )
        .await?
        .map(|r| r.get(0))
        .ok_or(PgError::Forbidden)?;
    let author_person_pin = author_person.clone();
    let author_person = match author_person {
        Some(p) => p,
        None => resolve_person_id(tx, tenant, project, &author)
            .await
            .unwrap_or(author.clone()),
    };
    let live_policy: String = tx
        .query_opt(
            "SELECT contract_json->>'completion_policy'
             FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
               AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &auth.snapshot, &command.work_id],
        )
        .await?
        .and_then(|r| r.get::<_, Option<String>>(0))
        .unwrap_or_else(|| "trusted_execution_and_review".into());
    let simulated_policy = live_policy == simulated_member::POLICY;
    let agent_policy = live_policy == crate::review::AGENT_REVIEW_POLICY || simulated_policy;
    let mut member_review_basis = None;
    let reviewer_person = if simulated_policy {
        if reviewer_kind != "agent" || command.op != "review.decide" {
            return Err(PgError::Forbidden);
        }
        crate::tx::require_agent_review_grant(tx, tenant, project, &auth.actor_id).await?;
        let (reviewer, basis) = simulated_member::review_basis(
            tx,
            tenant,
            project,
            auth,
            row.get::<_, Option<Value>>(9)
                .ok_or(PgError::EvidenceInvalid)?,
        )
        .await?;
        member_review_basis = Some(basis);
        reviewer.member_id
    } else {
        resolve_person_id(tx, tenant, project, &auth.actor_id).await?
    };
    let same_person = if simulated_policy {
        author_person == reviewer_person || auth.actor_id == author
    } else {
        crate::review::author_matches_or_ambiguous_readonly(
            tx,
            tenant,
            project,
            &author,
            author_person_pin.as_deref(),
            &auth.actor_id,
            Some(&reviewer_person),
        )
        .await?
    };
    let independence_kind = if simulated_policy {
        simulated_member::INDEPENDENCE
    } else if agent_policy {
        if reviewer_kind != "agent" || command.op != "review.decide" {
            return Err(PgError::Forbidden);
        }
        crate::tx::require_agent_review_grant(tx, tenant, project, &auth.actor_id).await?;
        // Person equality is allowed only because this is explicitly Agent
        // review. Both authenticated execution identities must still differ.
        if auth.actor_id == author || author_client.as_deref().is_none_or(|c| c == auth.client_id) {
            return Err(PgError::AuthorCannotReview);
        }
        // Opening somebody else's bundle cannot hide its actual author or
        // executor from the Agent self-review check.
        let self_authored: bool = tx
            .query_opt(
                "SELECT e.created_by=$4 OR COALESCE(x.executor_actor_id=$4, false)
             FROM awr_team.evidence e LEFT JOIN awr_team.executions x
               ON x.tenant_id=e.tenant_id AND x.project_id=e.project_id AND x.id=e.execution_id
             WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&tenant, &project, &evidence_id, &auth.actor_id],
            )
            .await?
            .ok_or(PgError::EvidenceInvalid)?
            .get(0);
        if self_authored {
            return Err(PgError::AuthorCannotReview);
        }
        "agent_review"
    } else {
        if reviewer_kind == "agent" {
            return Err(PgError::AuthorCannotReview);
        }
        crate::tx::validate_reviewer(tx, tenant, project, &auth.actor_id).await?;
        crate::tx::require_independent_review_grant(tx, tenant, project, &auth.actor_id).await?;
        if same_person {
            if decision == "approve" && !self_review_permitted(&live_policy) {
                return Err(PgError::AuthorCannotReview);
            }
            "personal_self_review"
        } else {
            "team_independent"
        }
    };
    let approval_basis = crate::review::approval_basis(independence_kind);
    let next = if decision == "approve" {
        // After the authority and independence checks, so a caller who may not review learns nothing about the digests.
        // A round opened before the check existed, or whose execution record has drifted, can still be returned.
        let mut bound_row_valid = false;
        let mut bound_payload: Option<Value> = None;
        let has_active_selection: bool = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_selections
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3)",
                &[&tenant, &project, &command.work_id],
            )
            .await?
            .get(0);
        let strict_pins = agent_policy || has_active_selection;
        let require_execution =
            has_active_selection && (agent_policy || live_policy == "trusted_execution_and_review");
        let round_pins_ok =
            |ev_exec_id: Option<&str>, ev_output: Option<&str>, ev_result: Option<&str>| {
                if strict_pins {
                    (!require_execution || (round_exec_id.is_some() && ev_exec_id.is_some()))
                        && round_exec_id.as_deref() == ev_exec_id
                        && round_artifact_digest.as_deref() == ev_output
                        && round_exec_result_digest.as_deref() == ev_result
                } else {
                    round_exec_id
                        .as_deref()
                        .is_none_or(|x| Some(x) == ev_exec_id)
                        && round_artifact_digest
                            .as_deref()
                            .is_none_or(|x| Some(x) == ev_output)
                        && round_exec_result_digest
                            .as_deref()
                            .is_none_or(|x| Some(x) == ev_result)
                }
            };
        let artifact_intact = |ev_artifact_id: Option<&str>,
                               ev_output: Option<&str>,
                               art_state: Option<&str>,
                               art_sha: Option<&str>,
                               art_content: Option<&[u8]>,
                               art_len: Option<i64>| {
            if ev_artifact_id.is_some() {
                art_state == Some("finalized")
                    && art_content.is_some_and(|bytes| {
                        let actual = crate::source::sha256_hex(bytes);
                        art_len == Some(bytes.len() as i64)
                            && art_sha == Some(actual.as_str())
                            && ev_output == Some(actual.as_str())
                    })
            } else {
                ev_output.is_none()
            }
        };
        if let Some(bound) = tx
            .query_opt(
                "SELECT e.execution_id, e.output_digest, e.execution_result_digest, e.created_by,
                        e.input_digest, e.payload_json, e.work_id, e.contract_hash, e.digest,
                        e.status, e.revoked_at IS NOT NULL, e.artifact_id,
                        a.state, a.sha256, a.content, a.byte_length
                 FROM awr_team.evidence e
                 LEFT JOIN awr_team.artifacts a
                   ON a.tenant_id=e.tenant_id AND a.project_id=e.project_id AND a.id=e.artifact_id
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&tenant, &project, &evidence_id],
            )
            .await?
        {
            let b_exec: Option<String> = bound.get(0);
            let b_output: Option<String> = bound.get(1);
            let b_result: Option<String> = bound.get(2);
            let b_input: Option<String> = bound.get(4);
            let b_payload: Value = bound.get(5);
            let b_work: String = bound.get(6);
            let b_contract: String = bound.get(7);
            let b_digest: String = bound.get(8);
            let b_status: String = bound.get(9);
            let b_revoked: bool = bound.get(10);
            let b_artifact_id: Option<String> = bound.get(11);
            let a_state: Option<String> = bound.get(12);
            let a_sha: Option<String> = bound.get(13);
            let a_content: Option<Vec<u8>> = bound.get(14);
            let a_len: Option<i64> = bound.get(15);
            let expected_digest = evidence_digest(
                &b_work,
                &b_contract,
                b_input.as_deref(),
                b_output.as_deref(),
                b_result.as_deref(),
                &b_payload,
            )?;
            bound_row_valid = b_status == "active"
                && !b_revoked
                && b_work == work_id
                && b_contract == round_contract
                && !bundle_hash.is_empty()
                && b_digest == bundle_hash
                && b_digest == expected_digest
                && round_pins_ok(b_exec.as_deref(), b_output.as_deref(), b_result.as_deref())
                && artifact_intact(
                    b_artifact_id.as_deref(),
                    b_output.as_deref(),
                    a_state.as_deref(),
                    a_sha.as_deref(),
                    a_content.as_deref(),
                    a_len,
                );
            bound_payload = Some(b_payload);
            result_binding::require(
                tx,
                tenant,
                project,
                &result_binding::Subject {
                    policy: &live_policy,
                    execution_id: b_exec.as_deref(),
                    submitter: &bound.get::<_, String>(3),
                    input: b_input.as_deref(),
                    declared: b_result.as_deref(),
                    artifact: b_output.as_deref(),
                },
                BindingStage::Decide,
            )
            .await?;
        }
        crate::delivery_sync::review_submission::require(
            tx,
            tenant,
            project,
            auth,
            &command.work_id,
            evidence_id.as_deref(),
            &bundle_hash,
        )
        .await?;
        let invalid_or_failure = if evidence_id.is_some() {
            !bound_row_valid
                || (live_policy != "ordinary_confirm"
                    && bound_payload
                        .as_ref()
                        .is_none_or(crate::delivery_releases::evidence_payload_declares_failure))
        } else if !strict_pins && !bundle_hash.is_empty() {
            let rows = tx
                .query(
                    "SELECT e.status, e.revoked_at IS NOT NULL, e.contract_hash, e.input_digest,
                            e.output_digest, e.execution_result_digest, e.digest, e.payload_json,
                            e.execution_id, e.artifact_id, a.state, a.sha256, a.content, a.byte_length
                     FROM awr_team.evidence e
                     LEFT JOIN awr_team.artifacts a
                       ON a.tenant_id=e.tenant_id AND a.project_id=e.project_id AND a.id=e.artifact_id
                     WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=$3
                       AND e.digest=$4",
                    &[&tenant, &project, &work_id, &bundle_hash],
                )
                .await?;
            let any_revoked = rows
                .iter()
                .any(|r| r.get::<_, String>(0) != "active" || r.get::<_, bool>(1));
            let mut valid_payloads: Vec<Value> = Vec::new();
            for r in rows {
                if r.get::<_, String>(0) != "active" || r.get::<_, bool>(1) {
                    continue;
                }
                let r_contract: String = r.get(2);
                let r_input: Option<String> = r.get(3);
                let r_output: Option<String> = r.get(4);
                let r_result: Option<String> = r.get(5);
                let r_digest: String = r.get(6);
                let r_payload: Value = r.get(7);
                let r_exec: Option<String> = r.get(8);
                let r_artifact_id: Option<String> = r.get(9);
                let a_state: Option<String> = r.get(10);
                let a_sha: Option<String> = r.get(11);
                let a_content: Option<Vec<u8>> = r.get(12);
                let a_len: Option<i64> = r.get(13);
                let recomputed = evidence_digest(
                    &work_id,
                    &r_contract,
                    r_input.as_deref(),
                    r_output.as_deref(),
                    r_result.as_deref(),
                    &r_payload,
                )?;
                if r_contract == round_contract
                    && r_digest == recomputed
                    && round_pins_ok(r_exec.as_deref(), r_output.as_deref(), r_result.as_deref())
                    && artifact_intact(
                        r_artifact_id.as_deref(),
                        r_output.as_deref(),
                        a_state.as_deref(),
                        a_sha.as_deref(),
                        a_content.as_deref(),
                        a_len,
                    )
                {
                    valid_payloads.push(r_payload);
                }
            }
            any_revoked
                || valid_payloads.is_empty()
                || (live_policy != "ordinary_confirm"
                    && valid_payloads
                        .iter()
                        .all(crate::delivery_releases::evidence_payload_declares_failure))
        } else {
            true
        };
        if invalid_or_failure {
            return Err(PgError::EvidenceInvalid);
        }
        "approved"
    } else {
        "rejected"
    };
    let findings = crate::review_findings::record(
        tx,
        tenant,
        project,
        &auth.snapshot,
        &work_id,
        &a.round_id,
        round_index,
        contract,
        decision,
        &auth.actor_id,
        &reviewer_person,
        &a.findings,
        &a.resolutions,
    )
    .await?;
    let decision_id = crate::tx::new_id();
    tx.execute(
        "INSERT INTO awr_team.review_decisions(
            tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
            reviewer_actor_id, decision, reason, reviewer_person_id, independence_kind,
            reviewer_client_id, approval_basis, member_review_basis_json)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
        &[
            &tenant,
            &project,
            &decision_id,
            &a.round_id,
            &work_id,
            &bundle_hash,
            &auth.actor_id,
            &decision,
            &a.reason,
            &reviewer_person,
            &independence_kind,
            &auth.client_id,
            &approval_basis,
            &member_review_basis,
        ],
    )
    .await?;
    tx.execute(
        "UPDATE awr_team.review_rounds SET state=$4
         WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&tenant, &project, &a.round_id, &next],
    )
    .await?;
    let rework_escalation = if decision == "reject" {
        crate::workstream_command::lessons::attribute_rework_outcome(
            tx,
            tenant,
            project,
            &work_id,
            &a.round_id,
            contract_hash,
        )
        .await?;
        crate::governance::ensure_rework_escalation_if_capped(
            tx,
            tenant,
            project,
            &auth.snapshot,
            &work_id,
            contract_hash,
        )
        .await?
    } else {
        None
    };
    let team_independent_acceptance =
        independence_kind == "team_independent" && decision == "approve";
    let mut applied = Applied {
        data: json!({
            "round_id": a.round_id,
            "decision_id": decision_id,
            "round_index": round_index,
            "state": next,
            "decision": decision,
            "independence_kind": independence_kind,
            "approval_basis": approval_basis,
            "author_actor_id": author,
            "author_client_id": author_client,
            "reviewer_actor_id": auth.actor_id,
            "reviewer_client_id": auth.client_id,
            "team_independent_acceptance": team_independent_acceptance,
            "author_person_id": author_person,
            "reviewer_person_id": reviewer_person,
            "evidence_id": evidence_id,
            "human_approval": !agent_policy && decision == "approve",
            "task_complete": false,
        }),
        preceding_events: vec![(
            "review.decided",
            json!({
                "round_id": a.round_id,
                "decision_id": decision_id,
                "decision": decision,
                "independence_kind": independence_kind,
                "approval_basis": approval_basis,
                "author_actor_id": author,
                "author_client_id": author_client,
                "reviewer_actor_id": auth.actor_id,
                "reviewer_client_id": auth.client_id,
                "human_approval": !agent_policy && decision == "approve",
                "team_independent_acceptance": team_independent_acceptance,
            }),
        )],
    };
    if let Some(basis) = &member_review_basis {
        let summary = simulated_member::basis_summary(basis);
        applied.data["member_review_basis"] = summary.clone();
        applied.preceding_events[0].1["member_review_basis"] = summary;
    }
    if !findings.recorded.is_empty() || !findings.resolved.is_empty() {
        applied.data["findings"] = findings.summary();
    }
    if let Some(escalation) = rework_escalation {
        let escalation_json = json!(escalation);
        applied.data["rework_escalation"] = escalation_json.clone();
        applied
            .preceding_events
            .push(("work.rework_escalated", escalation_json));
    }
    Ok(applied)
}

async fn rework(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    a: Rework,
) -> PgResult<Applied> {
    if !identity(&a.round_id) || a.note.trim().is_empty() || a.note.len() > 4096 {
        return Err(invalid());
    }
    let row = tx
        .query_opt(
            "SELECT r.work_id, r.state, r.round_index, r.governance_binding, r.contract_hash,
                    NOT EXISTS (SELECT 1 FROM awr_team.review_rounds later WHERE
                     later.tenant_id=r.tenant_id AND later.project_id=r.project_id
                     AND later.work_id=r.work_id AND later.round_index>r.round_index)
             FROM awr_team.review_rounds r
             WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.id=$3 FOR UPDATE",
            &[&tenant, &project, &a.round_id],
        )
        .await?
        .ok_or(PgError::ReviewUnavailable)?;
    let work_id: String = row.get(0);
    let state: String = row.get(1);
    let round_index: i32 = row.get(2);
    if work_id != command.work_id {
        return Err(PgError::Forbidden);
    }
    let round_contract: String = row.get(4);
    if state != "rejected"
        || !row.get::<_, bool>(5)
        || round_contract != command.expected_contract_hash
    {
        return Err(PgError::ReworkRequiresReturnedReview);
    }
    let round_governance: Option<String> = row.get(3);
    require_governance_current(tx, tenant, project, auth, command, round_governance.clone())
        .await?;
    if round_governance.is_none() {
        crate::governance::require_ungoverned_rework_within_limit(
            tx,
            tenant,
            project,
            &work_id,
            &round_contract,
        )
        .await?;
    }
    let actor_person = resolve_person_id(tx, tenant, project, &auth.actor_id)
        .await
        .unwrap_or_else(|_| auth.actor_id.clone());
    crate::workstream_command::lessons::attribute_rework_outcome(
        tx,
        tenant,
        project,
        &work_id,
        &a.round_id,
        &round_contract,
    )
    .await?;
    Ok(Applied {
        data: json!({
            "round_id": a.round_id,
            "round_index": round_index,
            "state": "rejected",
            "rework_acknowledged": true,
            "note": a.note,
            "actor_person_id": actor_person,
            "history_retained": true,
            "task_complete": false,
        }),
        preceding_events: vec![(
            "work.rework",
            json!({
                "round_id": a.round_id,
                "note": a.note,
                "history_retained": true,
            }),
        )],
    })
}

async fn complete(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    contract: &awr_team::WorkContract,
    contract_hash: &str,
    a: Complete,
) -> PgResult<Applied> {
    if !identity(&a.evidence_id) {
        return Err(invalid());
    }
    if !a.context_complete {
        return Err(PgError::ContextIncomplete);
    }
    let unknown: i64 = tx
        .query_one(
            "SELECT count(*) FROM awr_team.executions
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='unknown'",
            &[&tenant, &project, &command.work_id],
        )
        .await?
        .get(0);
    if unknown > 0 {
        return Err(PgError::RecoveryBlocked);
    }
    let blocked: bool = tx
        .query_opt(
            "SELECT recovery_blocked FROM awr_team.work_runtime
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &command.work_id],
        )
        .await?
        .map(|r| r.get(0))
        .unwrap_or(false);
    if blocked {
        return Err(PgError::RecoveryBlocked);
    }
    crate::workstream_command::executions::require_clear_of_selective_blocks(
        tx,
        tenant,
        project,
        &command.work_id,
    )
    .await?;
    let policy = contract.completion_policy.as_str();
    let simulated_policy = policy == simulated_member::POLICY;
    let agent_policy = policy == crate::review::AGENT_REVIEW_POLICY || simulated_policy;
    if let Some(requested) = a.requested_policy.as_deref() {
        if requested != policy {
            return Err(PgError::PolicyDowngrade);
        }
    }
    crate::review::require_completion_wait_resolved(tx, tenant, project, &command.work_id, policy)
        .await?;
    // Delegate the heavy gates to ReviewStore-equivalent SQL via a nested
    // call pattern: reuse complete by constructing gates inline.
    // For WS-018 mainline, require an approved review round for this evidence
    // unless ordinary_confirm.
    let ev = tx
        .query_opt(
            "SELECT work_id, contract_hash, digest, trust_basis, payload_json, artifact_id,
                    output_digest, execution_result_digest, input_digest, execution_id, created_by,
                    status, revoked_at IS NOT NULL
             FROM awr_team.evidence
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &a.evidence_id],
        )
        .await?
        .ok_or(PgError::EvidenceInvalid)?;
    let ev_work: String = ev.get(0);
    let ev_contract: String = ev.get(1);
    let ev_digest: String = ev.get(2);
    let trust_basis: String = ev.get(3);
    let payload: Value = ev.get(4);
    let artifact_id: Option<String> = ev.get(5);
    let output_digest: Option<String> = ev.get(6);
    let execution_result_digest: Option<String> = ev.get(7);
    let input_digest: Option<String> = ev.get(8);
    let execution_id: Option<String> = ev.get(9);
    let created_by: String = ev.get(10);
    let ev_status: String = ev.get(11);
    let ev_revoked: bool = ev.get(12);
    if ev_work != command.work_id
        || ev_contract != contract_hash
        || ev_status != "active"
        || ev_revoked
    {
        return Err(PgError::EvidenceInvalid);
    }
    let recomputed = evidence_digest(
        &command.work_id,
        contract_hash,
        input_digest.as_deref(),
        output_digest.as_deref(),
        execution_result_digest.as_deref(),
        &payload,
    )?;
    if recomputed != ev_digest {
        return Err(PgError::EvidenceInvalid);
    }
    if let Some(aid) = &artifact_id {
        let row = tx
            .query_opt(
                "SELECT sha256, state, content, byte_length FROM awr_team.artifacts
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, aid],
            )
            .await?
            .ok_or(PgError::EvidenceInvalid)?;
        let sha: String = row.get(0);
        let state: String = row.get(1);
        let content: Option<Vec<u8>> = row.get(2);
        let content = content.ok_or(PgError::EvidenceInvalid)?;
        if state != "finalized"
            || sha256_hex(&content) != sha
            || output_digest.as_deref() != Some(sha.as_str())
            || row.get::<_, i64>(3) != content.len() as i64
        {
            return Err(PgError::EvidenceInvalid);
        }
    } else if output_digest.is_some() {
        return Err(PgError::EvidenceInvalid);
    }
    let grade = match trust_basis.as_str() {
        "trusted_executor" => EvidenceGrade::TrustedExecutionReceipt,
        "human_review" => EvidenceGrade::AuthorizedReview,
        _ => EvidenceGrade::AgentSelfReport,
    };
    let mut caller_execution_binding = Value::Null;
    let mut execution_success = false;
    let mut verified_executor_actor: Option<String> = None;
    if policy == "ordinary_confirm" {
        require_after_reopen(
            tx,
            tenant,
            project,
            &command.work_id,
            execution_id.as_deref(),
            &a.evidence_id,
            None,
        )
        .await?;
        let kind: String = tx
            .query_one(
                "SELECT kind FROM awr_team.actors WHERE tenant_id=$1 AND id=$2",
                &[&tenant, &auth.actor_id],
            )
            .await?
            .get(0);
        if kind != "human" {
            return Err(PgError::Forbidden);
        }
        if !auth.epoch.is_empty() {
            let exec_epoch: Option<String> = if let Some(eid) = execution_id.as_deref() {
                tx.query_opt(
                    "SELECT coordinator_epoch FROM awr_team.executions
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant, &project, &eid],
                )
                .await?
                .and_then(|r| r.get::<_, Option<String>>(0))
                .filter(|s| !s.is_empty())
            } else {
                None
            };
            if let Some(ep) = exec_epoch.as_deref() {
                if ep != auth.epoch {
                    return Err(PgError::EvidenceInvalid);
                }
            } else {
                let event_epoch: Option<String> = tx
                    .query_opt(
                        "SELECT payload_json->>'coordinator_epoch'
                         FROM awr_team.events
                         WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                           AND event_type='evidence.recorded'
                           AND payload_json->>'evidence_id'=$4
                           AND payload_json ? 'coordinator_epoch'
                           AND jsonb_typeof(payload_json->'coordinator_epoch') = 'string'
                           AND COALESCE(payload_json->>'coordinator_epoch', '') <> ''
                         ORDER BY project_revision DESC, event_index DESC
                         LIMIT 1",
                        &[&tenant, &project, &command.work_id, &a.evidence_id],
                    )
                    .await?
                    .and_then(|r| r.get::<_, Option<String>>(0))
                    .filter(|s| !s.is_empty());
                if event_epoch.as_deref().is_some_and(|ep| ep != auth.epoch) {
                    return Err(PgError::EvidenceInvalid);
                }
            }
        }
    } else if if agent_policy {
        trust_basis != "caller_asserted" || artifact_id.is_none() || input_digest.is_none()
    } else {
        grade != EvidenceGrade::TrustedExecutionReceipt
    } {
        return Err(PgError::EvidenceInvalid);
    } else {
        if crate::delivery_releases::evidence_payload_declares_failure(&payload) {
            return Err(PgError::EvidenceInvalid);
        }
        if Box::pin(
            crate::delivery_releases::DeliveryReleaseStore::has_unrecovered_verification_failure_with_contract_in_tx(
                tx,
                tenant,
                project,
                &command.work_id,
                contract,
                contract_hash,
                execution_result_digest
                    .as_deref()
                    .or(output_digest.as_deref()),
                execution_id.as_deref(),
            ),
        )
        .await?
        {
            return Err(PgError::EvidenceInvalid);
        }
        let execution_id = execution_id.as_deref().ok_or(PgError::EvidenceInvalid)?;
        let exec = tx
            .query_opt(
                "SELECT state, contract_hash, input_digest, executor_actor_id, scope_id, result_digest,
                        id, work_id, executor_client_id, session_id, workstream_id, ownership_version,
                        environment_digest, observed_paths_json, coordinator_epoch, execution_version,
                        claim_id,fence,declared_scope_json,settlement_policy_json,admission_mode,
                        admission_lease_version,terminal_reported,workspace_effects_settled
                 FROM awr_team.executions
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &execution_id],
            )
            .await?
            .ok_or(PgError::EvidenceInvalid)?;
        let exec_state: String = exec.get(0);
        let exec_contract: String = exec.get(1);
        let exec_input: Option<String> = exec.get(2);
        let exec_executor: String = exec.get(3);
        let exec_scope: String = exec.get(4);
        let exec_result: Option<String> = exec.get(5);
        let exec_work_id: String = exec.get(7);
        if exec_state != "succeeded"
            || exec_contract != ev_contract
            || exec_work_id != command.work_id
        {
            return Err(PgError::EvidenceInvalid);
        }
        if (!simulated_policy && exec_executor != created_by) || exec_scope != "main" {
            return Err(PgError::EvidenceInvalid);
        }
        if exec_input != input_digest {
            return Err(PgError::EvidenceInvalid);
        }
        let declared = execution_result_digest
            .as_deref()
            .ok_or(PgError::EvidenceInvalid)?;
        let recorded = exec_result.as_deref().ok_or(PgError::EvidenceInvalid)?;
        if declared != recorded {
            return Err(PgError::EvidenceInvalid);
        }
        if agent_policy {
            caller_execution_binding = agent_completion::verify_execution(
                tx,
                tenant,
                project,
                auth,
                command,
                &exec,
                output_digest.as_deref(),
            )
            .await?;
        } else {
            let exec_epoch: Option<String> = exec.get(14);
            crate::delivery_releases::DeliveryReleaseStore::validate_evidence_against_active_selection_in_tx(
                tx,
                tenant,
                project,
                &command.work_id,
                contract_hash,
                &a.evidence_id,
                &payload,
                exec_epoch.as_deref(),
            )
            .await?;
        }
        execution_success = true;
        verified_executor_actor = Some(exec_executor);
    }
    let contract_value =
        serde_json::to_value(contract).map_err(|e| PgError::Protocol(e.to_string()))?;
    let (binding_valid, dependency_links) = required_dependencies_covered(
        tx,
        tenant,
        project,
        &command.work_id,
        "main",
        &contract_value,
    )
    .await?;
    if binding_valid {
        crate::cross_workstream_adoption::require_execution_inputs(
            tx,
            tenant,
            project,
            &command.work_id,
            contract,
            execution_id.as_deref(),
            &dependency_links,
        )
        .await?;
    }
    let mut review = ReviewPolicy {
        required: policy != "ordinary_confirm",
        author_may_self_approve: self_review_permitted(policy),
        approved: false,
        reviewer_is_author: false,
    };
    let mut independence_kind = if policy == "ordinary_confirm" {
        "ordinary_confirm".to_string()
    } else {
        "unspecified".to_string()
    };
    let mut approver_actor: Option<String> = None;
    let mut approver_person: Option<String> = None;
    let mut approver_client: Option<String> = None;
    let mut member_review_basis = None;
    let mut original_review_ids = None;
    crate::review_findings::require_none_open(
        tx,
        tenant,
        project,
        &auth.snapshot,
        &command.work_id,
    )
    .await?;
    if policy != "ordinary_confirm" {
        // Only a still-valid (non-invalidated) approved round may satisfy
        // completion. review.open invalidates prior approved rounds when a
        // different evidence digest is opened; keep their decisions for
        // history but refuse to complete on them.
        let pinned = tx
            .query_opt(
                "SELECT id, contract_hash, state, evidence_id, execution_id, artifact_digest,
                        execution_result_digest, author_actor_id, author_client_id,
                        governance_binding, author_person_id
                 FROM awr_team.review_rounds
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND bundle_hash=$4
                 ORDER BY round_index DESC LIMIT 1",
                &[&tenant, &project, &command.work_id, &ev_digest],
            )
            .await?
            .ok_or(PgError::ReviewRequired)?;
        let round_id: String = pinned.get(0);
        require_after_reopen(
            tx,
            tenant,
            project,
            &command.work_id,
            execution_id.as_deref(),
            &a.evidence_id,
            Some(&round_id),
        )
        .await?;
        let round_contract: String = pinned.get(1);
        let round_state: String = pinned.get(2);
        let pinned_evidence_id: Option<String> = pinned.get(3);
        let pinned_execution_id: Option<String> = pinned.get(4);
        let pinned_artifact_digest: Option<String> = pinned.get(5);
        let pinned_execution_result_digest: Option<String> = pinned.get(6);
        let round_author: String = pinned.get(7);
        let round_author_person: Option<String> = pinned.get(10);
        if round_contract != ev_contract || round_state != "approved" {
            return Err(PgError::ReviewRequired);
        }
        let has_active_selection: bool = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_selections
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3)",
                &[&tenant, &project, &command.work_id],
            )
            .await?
            .get(0);
        let round_pins_ok = if agent_policy || has_active_selection {
            pinned_evidence_id.as_deref() == Some(a.evidence_id.as_str())
                && pinned_execution_id == execution_id
                && pinned_artifact_digest == output_digest
                && pinned_execution_result_digest == execution_result_digest
        } else {
            pinned_execution_id
                .as_deref()
                .is_none_or(|x| Some(x) == execution_id.as_deref())
                && pinned_artifact_digest
                    .as_deref()
                    .is_none_or(|x| Some(x) == output_digest.as_deref())
                && pinned_execution_result_digest
                    .as_deref()
                    .is_none_or(|x| Some(x) == execution_result_digest.as_deref())
        };
        if !round_pins_ok {
            return Err(PgError::ReviewRequired);
        }
        let round_evidence_valid = if let Some(pinned_eid) = pinned_evidence_id.as_deref() {
            pinned_eid == a.evidence_id.as_str()
                && tx
                    .query_opt(
                        "SELECT status, revoked_at IS NOT NULL FROM awr_team.evidence
                         WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                        &[&tenant, &project, &pinned_eid],
                    )
                    .await?
                    .is_some_and(|r| r.get::<_, String>(0) == "active" && !r.get::<_, bool>(1))
        } else {
            !tx.query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.evidence
                   WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                     AND digest=$4 AND (status<>'active' OR revoked_at IS NOT NULL))",
                &[&tenant, &project, &command.work_id, &ev_digest],
            )
            .await?
            .get::<_, bool>(0)
        };
        if !round_evidence_valid {
            return Err(PgError::EvidenceInvalid);
        }
        require_governance_current(tx, tenant, project, auth, command, pinned.get(9)).await?;

        let d = tx
            .query_opt(
                "SELECT decision, reviewer_actor_id, reviewer_person_id, independence_kind,
                        reviewer_client_id, approval_basis, id, work_id, bundle_hash
                 FROM awr_team.review_decisions
                 WHERE tenant_id=$1 AND project_id=$2 AND review_round_id=$3
                 ORDER BY created_at DESC, id DESC LIMIT 1",
                &[&tenant, &project, &round_id],
            )
            .await?
            .ok_or(PgError::ReviewRequired)?;
        let dec: String = d.get(0);
        let dec_basis: String = d.get(5);
        let dec_work: String = d.get(7);
        let dec_bundle: String = d.get(8);
        if dec != "approve" || dec_work != command.work_id || dec_bundle != ev_digest {
            return Err(PgError::ReviewRequired);
        }
        approver_actor = Some(d.get(1));
        approver_person = d.get(2);
        independence_kind = d.get(3);
        approver_client = d.get(4);
        original_review_ids = Some((round_id.clone(), d.get::<_, String>(6)));
        let author_conflict_or_match = crate::review::author_matches_or_ambiguous_readonly(
            tx,
            tenant,
            project,
            &round_author,
            round_author_person.as_deref(),
            approver_actor.as_deref().unwrap_or(""),
            approver_person.as_deref(),
        )
        .await?;
        if simulated_policy {
            let decision_id: String = d.get(6);
            member_review_basis = Some(
                simulated_member::verify_completion(
                    tx,
                    tenant,
                    project,
                    simulated_member::CompletionBind {
                        work: &command.work_id,
                        contract_hash,
                        evidence: &a.evidence_id,
                        round: &round_id,
                        decision: &decision_id,
                        snapshot: &auth.snapshot,
                    },
                )
                .await?,
            );
        } else if agent_policy {
            let author_client: Option<String> = pinned.get(8);
            if independence_kind != "agent_review"
                || dec_basis != "agent_review"
                || pinned_evidence_id.as_deref() != Some(a.evidence_id.as_str())
                || pinned_execution_id != execution_id
                || pinned_artifact_digest != output_digest
                || pinned_execution_result_digest != execution_result_digest
                || approver_actor.as_deref() == Some(created_by.as_str())
                || approver_actor.as_deref() == Some(round_author.as_str())
                || approver_client.as_deref().is_none_or(|c| {
                    Some(c) == author_client.as_deref()
                        || Some(c) == caller_execution_binding["executor_client_id"].as_str()
                })
                || author_client.is_none()
            {
                return Err(PgError::ReviewRequired);
            }
        } else if !matches!(
            independence_kind.as_str(),
            "team_independent" | "personal_self_review"
        ) || dec_basis != crate::review::approval_basis(&independence_kind)
            || (independence_kind == "personal_self_review" && !self_review_permitted(policy))
            || (independence_kind == "team_independent"
                && (approver_person.is_none() || author_conflict_or_match))
        {
            return Err(PgError::ReviewRequired);
        }
        review.approved = dec == "approve";
        review.reviewer_is_author = author_conflict_or_match;
        if !review.approved {
            return Err(PgError::ReviewRequired);
        }
    }
    let bundle = EvidenceBundle {
        grade,
        contract_hash: ev_contract.clone(),
        artifact_digest: output_digest.clone(),
        accessible: true,
    };
    // This explicit policy accepts a reconciled caller report plus the exact
    // Agent review checked above. Do not relabel its evidence grade to pass
    // the legacy trusted/human completion classifier.
    let view = if agent_policy {
        if binding_valid && review.approved && execution_success {
            CompletionView::CurrentlyVerified
        } else {
            CompletionView::NeedsRevalidation
        }
    } else {
        current_completion(
            false,
            true,
            Some(ev_contract.as_str()),
            &ev_contract,
            binding_valid,
            Some(&bundle),
            &review,
        )
    };
    if view != CompletionView::CurrentlyVerified {
        return Err(PgError::CompletionRejected);
    }
    let delivery_candidate_digest = crate::delivery_sync::completion::bind_new_receipt(
        tx,
        tenant,
        project,
        auth,
        command,
        contract,
        crate::delivery_sync::completion::AcceptedEvidence {
            payload: &payload,
            artifact_id: artifact_id.as_deref(),
            output_digest: output_digest.as_deref(),
        },
    )
    .await?;
    // A work that delivers a selected candidate into a repository is complete only after the
    // integration of that candidate was confirmed for the current binding.
    if delivery_candidate_digest.is_some()
        && crate::DeliverySyncStore::delivers_into_repository_in_tx(
            tx,
            tenant,
            project,
            &command.work_id,
            policy,
        )
        .await?
    {
        Box::pin(
            crate::DeliverySyncStore::require_confirmed_integration_in_tx(
                tx,
                tenant,
                project,
                &command.work_id,
            ),
        )
        .await?;
    }
    let team_independent_acceptance = independence_kind == "team_independent";
    let approval_basis = crate::review::approval_basis(&independence_kind);
    let execution_basis = if agent_policy {
        caller_execution_binding["execution_basis"]
            .as_str()
            .ok_or(PgError::EvidenceInvalid)?
            .to_owned()
    } else if execution_success {
        "trusted_execution_receipt".to_owned()
    } else {
        "not_required".to_owned()
    };
    let human_approval = !agent_policy && review.approved;
    let submitter_person = resolve_person_id(tx, tenant, project, &auth.actor_id)
        .await
        .ok();
    // Active PR delivery attribution (TMCP-031); merge never substitutes for acceptance.
    let pr = tx
        .query_opt(
            "SELECT id, contract_hash, author_actor_id, owner_person_id, executor_actor_id, gh_merged
             FROM awr_team.pr_deliveries
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'
             ORDER BY created_at DESC LIMIT 1",
            &[&tenant, &project, &command.work_id],
        )
        .await?;
    let mut pr_delivery_id: Option<String> = None;
    let mut author_actor: Option<String> = None;
    let mut owner_person: Option<String> = None;
    let mut executor_actor: Option<String> = None;
    if let Some(row) = &pr {
        let pr_contract: String = row.get(1);
        if pr_contract != ev_contract {
            return Err(PgError::PreconditionsChanged);
        }
        pr_delivery_id = Some(row.get(0));
        author_actor = row.get(2);
        owner_person = row.get(3);
        executor_actor = row.get(4);
        let _gh_merged: bool = row.get(5);
        let _ = _gh_merged;
    }
    // Prefer PR attribution when present; otherwise carry verified evidence /
    // execution identities. Never substitute the finalizer or an execution object
    // ID for author/executor person-agent namespaces (TMCP-031 CR).
    let author_actor = author_actor.or_else(|| Some(created_by.clone()));
    let executor_actor = executor_actor.or(verified_executor_actor);
    let mut approved_by = json!({
        "approved_by": approver_actor,
        "approved_by_person_id": approver_person,
        "submitted_by": auth.actor_id,
        "submitted_by_person_id": submitter_person,
        "author_actor_id": author_actor,
        "owner_person_id": owner_person,
        "executor_actor_id": executor_actor,
        "reviewer_actor_id": approver_actor,
        "final_submitter_actor_id": auth.actor_id,
        "pr_delivery_id": pr_delivery_id,
        "github_merged_does_not_complete": true,
        "independence_kind": independence_kind,
        "team_independent_acceptance": team_independent_acceptance,
        "execution_success": execution_success,
        "author_self_report": trust_basis == "caller_asserted",
        "human_approval": human_approval,
        "approval_basis": approval_basis,
        "execution_basis": execution_basis,
        "reviewer_client_id": approver_client,
        "caller_execution_binding": caller_execution_binding,
    });
    if let Some((round, decision)) = &original_review_ids {
        approved_by["review_round_id"] = json!(round);
        approved_by["review_decision_id"] = json!(decision);
    }
    if let Some(basis) = &member_review_basis {
        let (round, decision) = original_review_ids
            .as_ref()
            .ok_or(PgError::ReviewRequired)?;
        let accepted: bool = tx.query_one(
            "SELECT EXISTS(SELECT 1 FROM awr_team.completion_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND scope_id='main'
               AND contract_hash=$4 AND evidence_id=$5 AND independence_kind='simulated_member_independent'
               AND approved_by_json->>'review_decision_id'=$6)",
            &[&tenant,&project,&command.work_id,&ev_contract,&a.evidence_id,&decision],
        ).await?.get(0);
        if accepted {
            return Err(PgError::CompletionRejected);
        }
        approved_by["member_review_basis"] = basis.clone();
        approved_by["review_round_id"] = json!(round);
        approved_by["review_decision_id"] = json!(decision);
    }
    // Enforce batch-sharding aggregation verification for batch parent work items
    // inside the completion transaction before committing completion_receipts or
    // marking work_runtime completed. Non-batch work items pass immediately.
    crate::batch_sharding::require_batch_verified_in_tx(tx, tenant, project, &command.work_id)
        .await?;
    let dependency_binding_hash = sha256_hex(json!(&dependency_links).to_string().as_bytes());
    let receipt_id = crate::tx::new_id();
    let independence_for_receipt = if policy == "ordinary_confirm" {
        "ordinary_confirm"
    } else {
        independence_kind.as_str()
    };
    tx.execute(
        "INSERT INTO awr_team.completion_receipts(
            tenant_id, project_id, id, work_id, scope_id, contract_hash,
            result_digest, dependency_binding_hash, evidence_bundle_hash,
            policy, approved_by_json, independence_kind, evidence_id, execution_id,
            approved_by_person_id, submitted_by_person_id,
            author_actor_id, owner_person_id, executor_actor_id,
            final_submitter_actor_id, pr_delivery_id, delivery_candidate_digest)
         VALUES ($1,$2,$3,$4,'main',$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21)",
        &[
            &tenant,
            &project,
            &receipt_id,
            &command.work_id,
            &ev_contract,
            &ev_digest,
            &dependency_binding_hash,
            &ev_digest,
            &policy,
            &approved_by,
            &independence_for_receipt,
            &a.evidence_id,
            &execution_id,
            &approver_person,
            &submitter_person,
            &author_actor,
            &owner_person,
            &executor_actor,
            &auth.actor_id,
            &pr_delivery_id,
            &delivery_candidate_digest,
        ],
    )
    .await?;
    tx.execute(
        "INSERT INTO awr_team.completion_evidence(
            tenant_id, project_id, completion_id, evidence_id, criterion_id)
         VALUES ($1,$2,$3,$4,'contract')",
        &[&tenant, &project, &receipt_id, &a.evidence_id],
    )
    .await?;
    for (upstream_work, upstream_receipt) in &dependency_links {
        tx.execute(
            "INSERT INTO awr_team.completion_dependencies(
                tenant_id, project_id, completion_id, predecessor_work_id,
                predecessor_completion_id)
             VALUES ($1,$2,$3,$4,$5)",
            &[
                &tenant,
                &project,
                &receipt_id,
                upstream_work,
                upstream_receipt,
            ],
        )
        .await?;
    }
    tx.execute(
        "INSERT INTO awr_team.work_runtime(
            tenant_id, project_id, scope_id, work_id, state, work_version, last_fence,
            selected_completion_id)
         VALUES ($1,$2,'main',$3,'completed',1,0,$4)
         ON CONFLICT (tenant_id, project_id, scope_id, work_id)
         DO UPDATE SET state='completed', selected_completion_id=$4,
             work_version = awr_team.work_runtime.work_version + 1",
        &[&tenant, &project, &command.work_id, &receipt_id],
    )
    .await?;
    let selected: Option<String> = tx
        .query_one(
            "SELECT selected_completion_id FROM awr_team.work_runtime
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &command.work_id],
        )
        .await?
        .get(0);
    if selected.as_deref() != Some(receipt_id.as_str()) {
        return Err(PgError::CompletionRejected);
    }
    crate::SourceStore::apply_upstream_selection_change_in_tx(
        tx,
        tenant,
        project,
        &command.work_id,
        &receipt_id,
    )
    .await?;
    crate::workstream_command::lessons::attribute_completion_outcome(
        tx,
        tenant,
        project,
        &command.work_id,
        &receipt_id,
        &ev_contract,
    )
    .await?;
    let source_sync = if let Some(candidate) = &delivery_candidate_digest {
        Some(
            crate::delivery_sync::acceptance::enqueue(
                tx,
                tenant,
                project,
                auth,
                command,
                &receipt_id,
                candidate,
            )
            .await?,
        )
    } else {
        None
    };
    let mut applied = Applied {
        data: json!({
            "receipt_id": receipt_id,
            "selected_completion_id": receipt_id,
            "contract_hash": ev_contract,
            "delivery_candidate_digest": delivery_candidate_digest,
            "policy": policy,
            "independence_kind": independence_for_receipt,
            "team_independent_acceptance": team_independent_acceptance,
            "evidence_id": a.evidence_id,
            "execution_id": execution_id,
            "approved_by_person_id": approver_person,
            "author_actor_id": author_actor,
            "executor_actor_id": executor_actor,
            "reviewer_actor_id": approver_actor,
            "final_submitter_actor_id": auth.actor_id,
            "execution_success": execution_success,
            "author_self_report": trust_basis == "caller_asserted",
            "human_approval": human_approval,
        "approval_basis": approval_basis,
        "execution_basis": execution_basis,
        "reviewer_client_id": approver_client,
        "caller_execution_binding": caller_execution_binding,
            "task_complete": true,
            "provider_private_session": Value::Null,
        }),
        preceding_events: vec![(
            "work.completed",
            json!({
                "receipt_id": receipt_id,
                "evidence_id": a.evidence_id,
                "execution_id": execution_id,
                "independence_kind": independence_for_receipt,
                "approval_basis": approval_basis,
                "execution_basis": execution_basis,
                "human_approval": human_approval,
                "team_independent_acceptance": team_independent_acceptance,
                "approved_by_person_id": approver_person,
            }),
        )],
    };
    if let Some(sync) = source_sync {
        applied.data["source_sync"] = sync.clone();
        applied.preceding_events[0].1["source_sync"] = sync;
    }
    if let Some(basis) = &member_review_basis {
        let summary = simulated_member::basis_summary(basis);
        applied.data["member_review_basis"] = summary.clone();
        applied.preceding_events[0].1["member_review_basis"] = summary;
    }
    Ok(applied)
}

async fn register_pr(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    contract_hash: &str,
    a: RegisterPr,
) -> PgResult<Applied> {
    if a.pr_number <= 0
        || a.repository.trim().is_empty()
        || a.repository.len() > 256
        || !crate::review::valid_pr_url(&a.pr_url)
        || a.head_sha.len() != 40
        || !a
            .head_sha
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || a.merge_sha.as_ref().is_some_and(|s| {
            s.len() != 40
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        || !matches!(
            a.fact_source.as_str(),
            "authorized_human_github_verification" | "operator_recorded_observation"
        )
        || a.observed_at.trim().is_empty()
        || a.observed_at.len() > 64
    {
        return Err(invalid());
    }
    if let Some(eid) = &a.test_evidence_id {
        if !identity(eid) {
            return Err(invalid());
        }
    }
    let mut test_digest: Option<String> = None;
    if let Some(eid) = &a.test_evidence_id {
        let ev = tx
            .query_opt(
                "SELECT work_id, contract_hash, digest, status, revoked_at IS NOT NULL, execution_id FROM awr_team.evidence
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, eid],
            )
            .await?
            .ok_or(PgError::EvidenceInvalid)?;
        let w: String = ev.get(0);
        let c: String = ev.get(1);
        let s: String = ev.get(3);
        let revoked: bool = ev.get(4);
        if w != command.work_id || c != contract_hash || s != "active" || revoked {
            return Err(PgError::EvidenceInvalid);
        }
        require_after_reopen(
            tx,
            tenant,
            project,
            &command.work_id,
            ev.get::<_, Option<String>>(5).as_deref(),
            eid,
            None,
        )
        .await?;
        test_digest = Some(ev.get(2));
    }
    tx.execute(
        "UPDATE awr_team.pr_deliveries
         SET state='invalidated', invalidation_reason='superseded_by_new_registration'
         WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'",
        &[&tenant, &project, &command.work_id],
    )
    .await?;
    let id = crate::tx::new_id();
    let gh_submitted = a.gh_submitted.unwrap_or(true);
    let gh_approved = a.gh_approved.unwrap_or(false);
    let gh_merged = a.gh_merged.unwrap_or(false);
    tx.execute(
        "INSERT INTO awr_team.pr_deliveries(
            tenant_id, project_id, id, work_id, contract_hash, repository, pr_number, pr_url,
            head_sha, merge_sha, test_evidence_id, test_evidence_digest,
            gh_submitted, gh_approved, gh_merged, fact_source, observed_at,
            registered_by_actor_id, author_actor_id, owner_person_id, executor_actor_id, state)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,'active')",
        &[
            &tenant,
            &project,
            &id,
            &command.work_id,
            &contract_hash,
            &a.repository,
            &a.pr_number,
            &a.pr_url,
            &a.head_sha,
            &a.merge_sha,
            &a.test_evidence_id,
            &test_digest,
            &gh_submitted,
            &gh_approved,
            &gh_merged,
            &a.fact_source,
            &a.observed_at,
            &auth.actor_id,
            &a.author_actor_id,
            &a.owner_person_id,
            &a.executor_actor_id,
        ],
    )
    .await?;
    Ok(Applied {
        data: json!({
            "delivery_id": id,
            "work_id": command.work_id,
            "repository": a.repository,
            "pr_number": a.pr_number,
            "pr_url": a.pr_url,
            "head_sha": a.head_sha,
            "merge_sha": a.merge_sha,
            "gh_submitted": gh_submitted,
            "gh_approved": gh_approved,
            "gh_merged": gh_merged,
            "fact_source": a.fact_source,
            "observed_at": a.observed_at,
            "state": "active",
            "awr_acceptance_complete": false,
            "webhook_auto_sync": false,
            "task_complete": false,
        }),
        preceding_events: vec![(
            "delivery.pr_registered",
            json!({
                "delivery_id": id,
                "head_sha": a.head_sha,
                "fact_source": a.fact_source,
                "webhook_auto_sync": false,
            }),
        )],
    })
}

async fn observe_pr(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    _auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    a: ObservePr,
) -> PgResult<Applied> {
    if !identity(&a.delivery_id)
        || a.expected_head_sha.len() != 40
        || !a
            .expected_head_sha
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || !matches!(
            a.fact_source.as_str(),
            "authorized_human_github_verification" | "operator_recorded_observation"
        )
        || a.observed_at.trim().is_empty()
    {
        return Err(invalid());
    }
    let row = tx
        .query_opt(
            "SELECT work_id, contract_hash, head_sha, gh_approved, gh_merged, merge_sha, state
             FROM awr_team.pr_deliveries
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR UPDATE",
            &[&tenant, &project, &a.delivery_id],
        )
        .await?
        .ok_or_else(|| PgError::Protocol("pr delivery not found".into()))?;
    let work_id: String = row.get(0);
    let contract_hash: String = row.get(1);
    let head_sha: String = row.get(2);
    let mut gh_approved: bool = row.get(3);
    let mut gh_merged: bool = row.get(4);
    let mut merge_sha: Option<String> = row.get(5);
    let state: String = row.get(6);
    if work_id != command.work_id {
        return Err(PgError::Forbidden);
    }
    if state != "active" {
        return Err(PgError::PreconditionsChanged);
    }
    if head_sha != a.expected_head_sha {
        // Commit invalidation (do not roll back on mismatch): head change must
        // durably clear mismatched approvals even when the observe is refused.
        tx.execute(
            "UPDATE awr_team.pr_deliveries
             SET state='invalidated', invalidation_reason='head_sha_mismatch'
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &a.delivery_id],
        )
        .await?;
        tx.execute(
            "UPDATE awr_team.review_rounds SET state='invalidated'
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND state IN ('open','approved') AND contract_hash=$4
               AND NOT EXISTS(SELECT 1 FROM awr_team.completion_receipts accepted
                 WHERE accepted.tenant_id=$1 AND accepted.project_id=$2 AND accepted.work_id=$3
                   AND accepted.approved_by_json->>'review_round_id'=awr_team.review_rounds.id)",
            &[&tenant, &project, &work_id, &contract_hash],
        )
        .await?;
        return Ok(Applied {
            data: json!({
                "delivery_id": a.delivery_id,
                "work_id": work_id,
                "state": "invalidated",
                "invalidation_reason": "head_sha_mismatch",
                "expected_head_sha": a.expected_head_sha,
                "recorded_head_sha": head_sha,
                "awr_acceptance_complete": false,
                "webhook_auto_sync": false,
                "task_complete": false,
            }),
            preceding_events: vec![(
                "delivery.pr_invalidated",
                json!({
                    "delivery_id": a.delivery_id,
                    "reason": "head_sha_mismatch",
                }),
            )],
        });
    }
    if let Some(v) = a.gh_approved {
        gh_approved = v;
    }
    if let Some(v) = a.gh_merged {
        gh_merged = v;
    }
    if let Some(m) = &a.merge_sha {
        if m.len() != 40
            || !m
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(invalid());
        }
        merge_sha = Some(m.clone());
    }
    tx.execute(
        "UPDATE awr_team.pr_deliveries
         SET gh_approved=$4, gh_merged=$5, merge_sha=$6, fact_source=$7, observed_at=$8
         WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[
            &tenant,
            &project,
            &a.delivery_id,
            &gh_approved,
            &gh_merged,
            &merge_sha,
            &a.fact_source,
            &a.observed_at,
        ],
    )
    .await?;
    Ok(Applied {
        data: json!({
            "delivery_id": a.delivery_id,
            "work_id": work_id,
            "head_sha": head_sha,
            "gh_approved": gh_approved,
            "gh_merged": gh_merged,
            "merge_sha": merge_sha,
            "fact_source": a.fact_source,
            "observed_at": a.observed_at,
            "awr_acceptance_complete": false,
            "webhook_auto_sync": false,
            "task_complete": false,
        }),
        preceding_events: vec![(
            "delivery.pr_observed",
            json!({
                "delivery_id": a.delivery_id,
                "gh_approved": gh_approved,
                "gh_merged": gh_merged,
                "awr_acceptance_complete": false,
            }),
        )],
    })
}

pub(crate) async fn inspect_delivery(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
) -> PgResult<Value> {
    let pr = tx
        .query_opt(
            "SELECT id, repository, pr_number, pr_url, head_sha, merge_sha,
                    gh_submitted, gh_approved, gh_merged, fact_source, observed_at,
                    contract_hash, state, test_evidence_id
             FROM awr_team.pr_deliveries
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'
             ORDER BY created_at DESC LIMIT 1",
            &[&tenant, &project, &work_id],
        )
        .await?;
    let runtime = tx
        .query_opt(
            "SELECT state, selected_completion_id FROM awr_team.work_runtime
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &work_id],
        )
        .await?;
    let awr_complete = runtime.as_ref().is_some_and(|r| {
        r.get::<_, String>(0) == "completed" && r.get::<_, Option<String>>(1).is_some()
    });
    let pr = pr.as_ref().map(legacy_pr_snapshot);
    Ok(json!({
        "delivery": {
            "work_id": work_id,
            "pr": pr,
            "neutral_observation": pr.as_ref().map(|r| r.incomplete_observation()),
            "github": {
                "submitted": pr.as_ref().is_some_and(|r| r.submitted),
                "approved": pr.as_ref().is_some_and(|r| r.approved),
                "merged": pr.as_ref().is_some_and(|r| r.merged),
            },
            "awr_acceptance": {
                "complete": awr_complete,
                "runtime_state": runtime.as_ref().map(|r| r.get::<_,String>(0)),
                "selected_completion_id": runtime.as_ref().and_then(|r| r.get::<_,Option<String>>(1)),
            },
            "cannot_skip_acceptance_via": ["pr_url_alone","green_ci","admin_role","already_merged"],
            "webhook_auto_sync": false,
        }
    }))
}

pub(crate) async fn inspect_evidence(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    expected_work: &str,
    evidence_id: &str,
) -> PgResult<Value> {
    let (work_binding, ownership_version) =
        crate::workstream_read::work_binding(tx, tenant, project, auth, expected_work).await?;
    let workstream_id = work_binding.workstream_id.to_string();
    let row = tx
        .query_opt(
            "SELECT id, work_id, contract_hash, digest, trust_basis, execution_id,
                    output_digest, execution_result_digest, created_by, artifact_id,
                    input_digest, payload_json, status, revoked_by_actor_id, revoked_reason
             FROM awr_team.evidence
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &evidence_id],
        )
        .await?
        .ok_or_else(|| PgError::Protocol("evidence not found".into()))?;
    let work_id: String = row.get(1);
    if work_id != expected_work {
        return Err(PgError::Forbidden);
    }
    let contract_hash: String = row.get(2);
    let execution_id: Option<String> = row.get(5);
    let output_digest: Option<String> = row.get(6);
    let execution_result_digest: Option<String> = row.get(7);
    let input_digest: Option<String> = row.get(10);
    let payload: Value = row.get(11);
    let stored_digest: String = row.get(3);
    let integrity_valid = evidence_integrity_matches(
        &stored_digest,
        &work_id,
        &contract_hash,
        input_digest.as_deref(),
        output_digest.as_deref(),
        execution_result_digest.as_deref(),
        &payload,
    );
    let consistency = if !integrity_valid {
        ExecutionConsistencyAssessment::not_inspectable("evidence_digest_mismatch")
    } else {
        match execution_id.as_deref() {
            None => assess_execution_consistency(
                &EvidenceExecutionBinding {
                    work_id: &work_id,
                    execution_id: None,
                    contract_hash: &contract_hash,
                    input_digest: input_digest.as_deref(),
                    claimed_success: payload.get("passed").and_then(Value::as_bool),
                },
                None,
            ),
            Some(execution_id) => {
                let execution_inspectable =
                    crate::workstream_command::executions::matches_inspect_binding(
                        tx,
                        tenant,
                        project,
                        &work_id,
                        &workstream_id,
                        ownership_version,
                        execution_id,
                    )
                    .await?;
                if !execution_inspectable {
                    ExecutionConsistencyAssessment::not_inspectable("execution_not_inspectable")
                } else {
                    let execution =
                        load_recorded_execution(tx, tenant, project, Some(execution_id)).await?;
                    assess_execution_consistency(
                        &EvidenceExecutionBinding {
                            work_id: &work_id,
                            execution_id: Some(execution_id),
                            contract_hash: &contract_hash,
                            input_digest: input_digest.as_deref(),
                            claimed_success: payload.get("passed").and_then(Value::as_bool),
                        },
                        execution.as_ref(),
                    )
                }
            }
        }
    };
    let ev_status: String = row.get(12);
    let revoked_by: Option<String> = row.get(13);
    let revoked_reason: Option<String> = row.get(14);
    let mut evidence_obj = json!({
        "evidence_id": row.get::<_,String>(0),
        "work_id": work_id,
        "contract_hash": contract_hash,
        "digest": stored_digest,
        "status": ev_status,
        "trust_basis": row.get::<_,String>(4),
        "execution_id": execution_id,
        "artifact_digest": output_digest,
        "execution_result_digest": execution_result_digest,
        "created_by": row.get::<_,String>(8),
        "artifact_id": row.get::<_,Option<String>>(9),
        "execution_consistency": consistency.to_json(),
    });
    // The work overview examines the latest report. Check this exact evidence
    // instead, without exposing its payload, source locator or artifact list.
    if integrity_valid
        && ev_status == "active"
        && payload.get("delivery_candidate_digest").is_some()
    {
        let submission = crate::delivery_sync::review_submission::inspect(
            tx,
            tenant,
            project,
            auth,
            expected_work,
            Some(evidence_id),
            None,
            false,
        )
        .await?;
        evidence_obj["submission"] = json!({
            "candidate_current":submission["candidate_current"],
            "inspectable":submission["inspectable"],
        });
    }
    if let Some(by) = revoked_by {
        evidence_obj["revoked_by_actor_id"] = json!(by);
    }
    if let Some(reason) = revoked_reason {
        evidence_obj["revoked_reason"] = json!(reason);
    }
    Ok(json!({"evidence": evidence_obj}))
}

pub(crate) const REVIEW_EVIDENCE_SCOPE_UNAVAILABLE: &str = "not_in_review_work_scope";

/// The recorded decision describes a role in this review, not current membership permissions.
pub(crate) fn review_decision_role(approval_basis: &str) -> Option<&'static str> {
    match approval_basis {
        "human_independent_review" => Some("independent_reviewer"),
        "human_author_self_review" => Some("author_reviewer"),
        "agent_review" => Some("agent_reviewer"),
        "simulated_member_independent_review" => Some("simulated_member_reviewer"),
        _ => None,
    }
}

/// A workspace review has no candidate manifest. Offer only the primary
/// evidence pinned by the inspected round, never other files from the run.
async fn workspace_review_artifact(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    evidence: &str,
    expected: &str,
) -> PgResult<Option<Value>> {
    let Some(row) = tx
        .query_opt(
            "SELECT a.id, a.content FROM awr_team.evidence e
             JOIN awr_team.artifacts a ON (a.tenant_id,a.project_id,a.id)
                 =(e.tenant_id,e.project_id,e.artifact_id)
             WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=$3 AND e.id=$4
               AND e.status='active' AND e.revoked_at IS NULL AND e.output_digest=$5
               AND a.state='finalized' AND a.sha256=$5 AND a.byte_length BETWEEN 0 AND $6
               AND octet_length(a.content)=a.byte_length",
            &[
                &tenant,
                &project,
                &work,
                &evidence,
                &expected,
                &(crate::WorkstreamQuery::MAX_ARTIFACT_BYTES as i64),
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    let id: String = row.get(0);
    let bytes: &[u8] = row.get(1);
    if !identity(&id) || sha256_hex(bytes) != expected {
        return Ok(None);
    }
    let mut query = json!({"protocol_version":1,"op":"artifact.content",
        "work_id":work,"artifact_id":id,"expected_sha256":expected});
    if bytes.len() > 65_536 {
        query["max_context_bytes"] = json!(bytes.len());
    }
    let mut reference = json!({"primary_evidence":true,"manifest_artifact_id":null,
        "byte_length":bytes.len().to_string(),"query":query});
    if bytes.len() > 2048 {
        query["op"] = json!("artifact.segment");
        query.as_object_mut().unwrap().remove("max_context_bytes");
        reference["segment_query"] = query;
    }
    Ok(Some(reference))
}

async fn inspect_review_evidence_provenance(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work_id: &str,
    round_contract_hash: &str,
    bundle_hash: &str,
    evidence_id: Option<&str>,
    execution_id: Option<&str>,
    artifact_digest: Option<&str>,
    execution_result_digest: Option<&str>,
    submission: &mut Value,
) -> PgResult<Value> {
    let (work_binding, ownership_version) =
        crate::workstream_read::work_binding(tx, tenant, project, auth, work_id).await?;
    let current_contract_hash: String = tx
        .query_opt(
            "SELECT contract_hash FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
               AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &auth.snapshot, &work_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?
        .get(0);
    let workstream_id = work_binding.workstream_id.to_string();
    let contract_matches_current = current_contract_hash == round_contract_hash;
    let boundary = "Stored trust_basis describes evidence provenance only; caller_asserted is not independent verification, and review.inspect does not execute or verify commands.";
    let unavailable = |reason: &str| json!({"available":false,"reason":reason,"query":Value::Null});
    let Some(evidence_id) = evidence_id else {
        return Ok(json!({
            "binding_status":"not_bound",
            "trust_basis":Value::Null,
            "author_self_report":Value::Null,
            "review_contract_matches_current":contract_matches_current,
            "currentness":if contract_matches_current {"current_contract"} else {"stale_contract"},
            "evidence_inspection":unavailable("no_bound_evidence"),
            "execution_inspection":unavailable("no_exact_bound_evidence"),
            "boundary":boundary,
        }));
    };
    // Scope the evidence lookup before exposing provenance. A malformed or
    // historical cross-work reference must not turn review.inspect into an
    // evidence disclosure path that evidence.inspect itself would refuse.
    let evidence = tx
        .query_opt(
            "SELECT contract_hash, digest, trust_basis, execution_id,
                    output_digest, execution_result_digest, input_digest, payload_json
             FROM awr_team.evidence
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND work_id=$4",
            &[&tenant, &project, &evidence_id, &work_id],
        )
        .await?;
    let evidence_query = json!({
        "protocol_version":1,
        "op":"evidence.inspect",
        "workstream_id":workstream_id,
        "work_id":work_id,
        "evidence_id":evidence_id,
    });
    let Some(evidence) = evidence else {
        return Ok(json!({
            "binding_status":"not_inspectable",
            "trust_basis":Value::Null,
            "author_self_report":Value::Null,
            "review_contract_matches_current":contract_matches_current,
            "currentness":if contract_matches_current {"current_contract"} else {"stale_contract"},
            "evidence_inspection":unavailable(REVIEW_EVIDENCE_SCOPE_UNAVAILABLE),
            "execution_inspection":unavailable("no_exact_bound_evidence"),
            "boundary":boundary,
        }));
    };
    let evidence_execution_id: Option<String> = evidence.get(3);
    let evidence_artifact_digest: Option<String> = evidence.get(4);
    let evidence_execution_result_digest: Option<String> = evidence.get(5);
    let exact = evidence.get::<_, String>(0) == round_contract_hash
        && evidence.get::<_, String>(1) == bundle_hash
        && evidence_execution_id.as_deref() == execution_id
        && evidence_artifact_digest.as_deref() == artifact_digest
        && evidence_execution_result_digest.as_deref() == execution_result_digest;
    if !exact {
        return Ok(json!({
            "binding_status":"mismatched",
            "trust_basis":Value::Null,
            "author_self_report":Value::Null,
            "review_contract_matches_current":contract_matches_current,
            "currentness":if contract_matches_current {"current_contract"} else {"stale_contract"},
            "evidence_inspection":{"available":true,"reason":Value::Null,"query":evidence_query},
            "execution_inspection":unavailable("no_exact_bound_evidence"),
            "boundary":boundary,
        }));
    }
    let trust_basis: String = evidence.get(2);
    let evidence_output_digest: Option<String> = evidence.get(4);
    let evidence_input_digest: Option<String> = evidence.get(6);
    let evidence_payload: Value = evidence.get(7);
    let evidence_integrity_valid = evidence_integrity_matches(
        evidence.get::<_, String>(1).as_str(),
        work_id,
        round_contract_hash,
        evidence_input_digest.as_deref(),
        evidence_output_digest.as_deref(),
        evidence_execution_result_digest.as_deref(),
        &evidence_payload,
    );
    let (execution_inspection, execution_inspectable) = if !evidence_integrity_valid {
        (unavailable("evidence_integrity_invalid"), false)
    } else if !contract_matches_current {
        (unavailable("stale_review_contract"), false)
    } else if let Some(execution_id) = execution_id {
        let inspectable = crate::workstream_command::executions::matches_inspect_binding(
            tx,
            tenant,
            project,
            work_id,
            &workstream_id,
            ownership_version,
            execution_id,
        )
        .await?;
        if inspectable {
            (
                json!({"available":true,"reason":Value::Null,"query":{
                    "protocol_version":1,
                    "op":"execution.inspect",
                    "workstream_id":workstream_id,
                    "work_id":work_id,
                    "execution_id":execution_id,
                }}),
                true,
            )
        } else {
            (
                unavailable("not_inspectable_in_current_work_binding"),
                false,
            )
        }
    } else {
        (unavailable("no_bound_execution"), false)
    };
    let execution_consistency = if !evidence_integrity_valid {
        ExecutionConsistencyAssessment::not_inspectable("evidence_digest_mismatch")
    } else if !contract_matches_current {
        ExecutionConsistencyAssessment::not_inspectable("stale_review_contract")
    } else if evidence_execution_id.is_none() {
        assess_execution_consistency(
            &EvidenceExecutionBinding {
                work_id,
                execution_id: None,
                contract_hash: round_contract_hash,
                input_digest: evidence_input_digest.as_deref(),
                claimed_success: evidence_payload.get("passed").and_then(Value::as_bool),
            },
            None,
        )
    } else if !execution_inspectable {
        ExecutionConsistencyAssessment::not_inspectable("execution_not_inspectable")
    } else {
        let execution =
            load_recorded_execution(tx, tenant, project, evidence_execution_id.as_deref()).await?;
        assess_execution_consistency(
            &EvidenceExecutionBinding {
                work_id,
                execution_id: evidence_execution_id.as_deref(),
                contract_hash: round_contract_hash,
                input_digest: evidence_input_digest.as_deref(),
                claimed_success: evidence_payload.get("passed").and_then(Value::as_bool),
            },
            execution.as_ref(),
        )
    };
    if submission["delivery_required"] == false
        && submission["reason"] == "legacy_evidence_review"
        && evidence_integrity_valid
        && contract_matches_current
        && (execution_id.is_none() || execution_inspectable)
        && execution_consistency.status != "contradicted"
        && let Some(expected) = artifact_digest
        && let Some(reference) =
            workspace_review_artifact(tx, tenant, project, work_id, evidence_id, expected).await?
    {
        let query = reference
            .get("segment_query")
            .unwrap_or(&reference["query"]);
        submission["guidance"] = json!({
            "when":"this round has readable primary evidence",
            "because":["the stored bytes match the artifact digest pinned by this round"],
            "action":{"op":query["op"],"query":query,
                "note":"Read the full primary artifact and check its digest. For Git work, independently check the exact commit through an authorized source. This report alone does not verify the repository."},
            "recheck_on":"evidence, contract, review or permission changes"
        });
        submission["artifacts"] = json!([reference]);
    }
    Ok(json!({
        "binding_status":"exact",
        "trust_basis":trust_basis,
        "author_self_report":trust_basis == "caller_asserted",
        "review_contract_matches_current":contract_matches_current,
        "currentness":if contract_matches_current {"current_contract"} else {"stale_contract"},
        "evidence_inspection":{"available":true,"reason":Value::Null,"query":evidence_query},
        "execution_inspection":execution_inspection,
        "execution_consistency":execution_consistency.to_json(),
        "boundary":boundary,
    }))
}

pub(crate) async fn inspect_review(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    expected_work: &str,
    round_id: &str,
) -> PgResult<Value> {
    let row = tx
        .query_opt(
            "SELECT id, work_id, round_index, bundle_hash, contract_hash, state,
                    author_actor_id, author_person_id, evidence_id, execution_id,
                    artifact_digest, execution_result_digest, author_client_id, member_origins_json,
                    COALESCE(requested_reviewer, jsonb_build_object('kind','role','role','reviewer')),
                    changed_files_json
             FROM awr_team.review_rounds
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &round_id],
        )
        .await?
        .ok_or_else(|| PgError::Protocol("review round not found".into()))?;
    if row.get::<_, String>(1) != expected_work {
        return Err(PgError::Forbidden);
    }
    let decisions = tx
        .query(
            "SELECT decision, reviewer_actor_id, reviewer_person_id, independence_kind, reason,
                    approval_basis, reviewer_client_id, id, member_review_basis_json,
                    (extract(epoch FROM created_at)*1000)::bigint
             FROM awr_team.review_decisions
             WHERE tenant_id=$1 AND project_id=$2 AND review_round_id=$3
               AND work_id=$4 AND bundle_hash=$5
             ORDER BY created_at ASC,id ASC",
            &[
                &tenant,
                &project,
                &round_id,
                &expected_work,
                &row.get::<_, String>(3),
            ],
        )
        .await?;
    let mut data = json!({"review":{
        "round_id": row.get::<_,String>(0),
        "work_id": row.get::<_,String>(1),
        "round_index": row.get::<_,i32>(2),
        "bundle_hash": row.get::<_,String>(3),
        "contract_hash": row.get::<_,String>(4),
        "state": row.get::<_,String>(5),
        "author_actor_id": row.get::<_,String>(6),
        "author_person_id": row.get::<_,Option<String>>(7),
        "evidence_id": row.get::<_,Option<String>>(8),
        "execution_id": row.get::<_,Option<String>>(9),
        "artifact_digest": row.get::<_,Option<String>>(10),
        "execution_result_digest": row.get::<_,Option<String>>(11),
        "author_client_id": row.get::<_,Option<String>>(12),
        "requested_reviewer": row.get::<_,Value>(14),
        "decisions": decisions.iter().map(|d| {
            let mut item = json!({
            "decision": d.get::<_,String>(0),
            "reviewer_actor_id": d.get::<_,String>(1),
            "reviewer_person_id": d.get::<_,Option<String>>(2),
            "independence_kind": d.get::<_,String>(3),
            "reason": d.get::<_,String>(4),
            "approval_basis": d.get::<_,String>(5),
            "reviewer_client_id": d.get::<_,Option<String>>(6),
            "decision_id": d.get::<_,String>(7),
            "decided_at_unix_ms":d.get::<_,i64>(9),
            "reviewer_role":review_decision_role(&d.get::<_,String>(5)),
            "human_approval": matches!(d.get::<_,String>(5).as_str(), "human_independent_review" | "human_author_self_review") && d.get::<_,String>(0)=="approve",
            "team_independent_acceptance": d.get::<_,String>(3)=="team_independent" && d.get::<_,String>(0)=="approve",
            });
            if let Some(basis) = d.get::<_,Option<Value>>(8) {
                item["member_review_basis"] = basis;
            }
            item
        }).collect::<Vec<_>>(),
    }});
    if let Some(origins) = row.get::<_, Option<Value>>(13) {
        data["review"]["member_origins"] = origins;
    }
    if let Some(changed_files) = row.get::<_, Option<Value>>(15) {
        data["review"]["changed_files"] = changed_files;
    }
    let work: String = row.get(1);
    let evidence: Option<String> = row.get(8);
    let decision_due = row.get::<_, String>(5) == "open";
    let mut submission = crate::delivery_sync::review_submission::inspect(
        tx,
        tenant,
        project,
        auth,
        &work,
        evidence.as_deref(),
        Some(row.get::<_, String>(3).as_str()),
        decision_due,
    )
    .await?;
    data["review"]["evidence_provenance"] = inspect_review_evidence_provenance(
        tx,
        tenant,
        project,
        auth,
        &work,
        row.get::<_, String>(4).as_str(),
        row.get::<_, String>(3).as_str(),
        evidence.as_deref(),
        row.get::<_, Option<String>>(9).as_deref(),
        row.get::<_, Option<String>>(10).as_deref(),
        row.get::<_, Option<String>>(11).as_deref(),
        &mut submission,
    )
    .await?;
    data["review"]["submission"] = submission;
    if let Some(findings) = crate::review_findings::block(tx, tenant, project, &work).await? {
        data["review"]["findings"] = findings;
    }
    Ok(data)
}

pub(crate) async fn inspect_completion(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
) -> PgResult<Value> {
    let runtime = tx
        .query_opt(
            "SELECT state, selected_completion_id FROM awr_team.work_runtime
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant, &project, &work_id],
        )
        .await?;
    let Some(rt) = runtime else {
        return Ok(json!({"completion": Value::Null, "runtime_state": Value::Null}));
    };
    let state: String = rt.get(0);
    let selected: Option<String> = rt.get(1);
    let receipt = if let Some(id) = selected.as_deref() {
        tx.query_opt(
            "SELECT id, contract_hash, policy, independence_kind, evidence_id, execution_id,
                    approved_by_person_id, submitted_by_person_id, approved_by_json,
                    author_actor_id, executor_actor_id, final_submitter_actor_id
             FROM awr_team.completion_receipts
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &id],
        )
        .await?
    } else {
        None
    };
    Ok(json!({
        "runtime_state": state,
        "selected_completion_id": selected,
        "completion": receipt.map(|r| json!({
            "receipt_id": r.get::<_,String>(0),
            "contract_hash": r.get::<_,String>(1),
            "policy": r.get::<_,String>(2),
            "independence_kind": r.get::<_,Option<String>>(3),
            "evidence_id": r.get::<_,Option<String>>(4),
            "execution_id": r.get::<_,Option<String>>(5),
            "approved_by_person_id": r.get::<_,Option<String>>(6),
            "submitted_by_person_id": r.get::<_,Option<String>>(7),
            "approved_by": r.get::<_,Value>(8),
            "author_actor_id": r.get::<_,Option<String>>(9),
            "executor_actor_id": r.get::<_,Option<String>>(10),
            "final_submitter_actor_id": r.get::<_,Option<String>>(11),
            "provider_private_session": Value::Null,
        })),
    }))
}

fn parse_path_set_from_value(value: Option<&Value>) -> Option<std::collections::BTreeSet<String>> {
    let arr = value?.as_array()?;
    let mut out = std::collections::BTreeSet::new();
    for entry in arr {
        if let Some(raw) = entry.as_str() {
            if let Ok(norm) = crate::review_findings::normalize_rel_path(raw) {
                out.insert(norm);
            }
        }
    }
    Some(out)
}

fn parse_file_digests(payload: &Value) -> Option<std::collections::BTreeMap<String, String>> {
    let obj = payload.get("file_digests")?.as_object()?;
    let mut out = std::collections::BTreeMap::new();
    for (k, v) in obj {
        if let (Ok(norm), Some(digest)) =
            (crate::review_findings::normalize_rel_path(k), v.as_str())
        {
            out.insert(norm, digest.to_owned());
        }
    }
    Some(out)
}

fn collect_evidence_paths(
    payload: Option<&Value>,
    exec_observed: Option<&Value>,
) -> Option<std::collections::BTreeSet<String>> {
    let mut present = false;
    let mut paths = std::collections::BTreeSet::new();
    if let Some(set) = parse_path_set_from_value(exec_observed) {
        present = true;
        paths.extend(set);
    }
    if let Some(payload) = payload {
        if let Some(set) = parse_path_set_from_value(payload.get("observed_paths")) {
            present = true;
            paths.extend(set);
        }
        if let Some(set) = parse_path_set_from_value(payload.get("changed_files")) {
            present = true;
            paths.extend(set);
        }
        if let Some(digests) = parse_file_digests(payload) {
            present = true;
            paths.extend(digests.into_keys());
        }
    }
    present.then_some(paths)
}

/// Compute the sorted `changed_files_json` array for a re-review round relative
/// to the most recent decided round under the same contract and governance binding.
#[allow(clippy::too_many_arguments)]
async fn compute_changed_files_for_round(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    contract_hash: &str,
    governance_binding: Option<&str>,
    new_bundle_hash: &str,
    new_execution_id: Option<&str>,
    new_payload: &Value,
    declared_changed_files: Option<&[String]>,
) -> PgResult<Option<Value>> {
    let declared_set = match declared_changed_files {
        Some(list) => {
            if list.len() > 256 {
                return Err(invalid());
            }
            let mut set = std::collections::BTreeSet::new();
            for raw in list {
                set.insert(crate::review_findings::normalize_rel_path(raw)?);
            }
            Some(set)
        }
        None => None,
    };
    let prev = tx
        .query_opt(
            "SELECT p.bundle_hash, COALESCE(p.execution_id, pe.execution_id),
                    pe.payload_json, px.observed_paths_json
             FROM awr_team.review_rounds p
             LEFT JOIN awr_team.evidence pe
               ON pe.tenant_id=p.tenant_id AND pe.project_id=p.project_id AND pe.id=p.evidence_id
             LEFT JOIN awr_team.executions px
               ON px.tenant_id=p.tenant_id AND px.project_id=p.project_id
              AND px.id=COALESCE(p.execution_id, pe.execution_id)
             WHERE p.tenant_id=$1 AND p.project_id=$2 AND p.work_id=$3
               AND p.contract_hash=$4
               AND p.governance_binding IS NOT DISTINCT FROM $5
               AND EXISTS(SELECT 1 FROM awr_team.review_decisions d
                 WHERE d.tenant_id=p.tenant_id AND d.project_id=p.project_id AND d.review_round_id=p.id)
             ORDER BY p.round_index DESC LIMIT 1",
            &[&tenant, &project, &work_id, &contract_hash, &governance_binding],
        )
        .await?;
    let Some(prev) = prev else {
        return Ok(None);
    };
    let prev_bundle_hash: String = prev.get(0);
    if prev_bundle_hash == new_bundle_hash {
        return Ok(Some(json!([])));
    }
    let prev_exec_id: Option<String> = prev.get(1);
    let prev_payload: Option<Value> = prev.get(2);
    let prev_exec_observed: Option<Value> = prev.get(3);
    let new_exec_observed: Option<Value> = match new_execution_id {
        Some(eid) => tx
            .query_opt(
                "SELECT observed_paths_json FROM awr_team.executions
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &eid],
            )
            .await?
            .and_then(|r| r.get(0)),
        None => None,
    };
    let evidence_observed = collect_evidence_paths(Some(new_payload), new_exec_observed.as_ref());
    let prev_observed = collect_evidence_paths(prev_payload.as_ref(), prev_exec_observed.as_ref());
    let new_exec_set = parse_path_set_from_value(new_exec_observed.as_ref());
    let new_payload_changed = parse_path_set_from_value(new_payload.get("changed_files"));

    let derived: Option<std::collections::BTreeSet<String>> = if let (Some(prev_d), Some(new_d)) = (
        prev_payload.as_ref().and_then(parse_file_digests),
        parse_file_digests(new_payload),
    ) {
        let mut diff = std::collections::BTreeSet::new();
        for (path, digest) in &new_d {
            if prev_d.get(path) != Some(digest) {
                diff.insert(path.clone());
            }
        }
        for path in prev_d.keys() {
            if !new_d.contains_key(path) {
                diff.insert(path.clone());
            }
        }
        Some(diff)
    } else if let Some(pc) = new_payload_changed {
        match &new_exec_set {
            Some(exec_paths) if !exec_paths.is_empty() => {
                Some(pc.intersection(exec_paths).cloned().collect())
            }
            _ => Some(pc),
        }
    } else if let Some(exec_paths) = &new_exec_set
        && !exec_paths.is_empty()
        && (new_execution_id != prev_exec_id.as_deref() || prev_observed.is_none())
    {
        Some(exec_paths.clone())
    } else if let Some(obs) = &evidence_observed
        && !obs.is_empty()
    {
        if let Some(prev_obs) = prev_observed {
            let sym_diff: std::collections::BTreeSet<String> =
                obs.symmetric_difference(&prev_obs).cloned().collect();
            if sym_diff.is_empty() {
                Some(obs.clone())
            } else {
                Some(sym_diff)
            }
        } else {
            Some(obs.clone())
        }
    } else {
        None
    };

    let final_set = match declared_set {
        Some(declared) => match evidence_observed {
            Some(obs) => Some(declared.intersection(&obs).cloned().collect()),
            None => Some(declared),
        },
        None => derived,
    };
    Ok(final_set.map(|set| json!(set.into_iter().collect::<Vec<_>>())))
}

/// Receipt returned after revoking an evidence record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRevocationReceipt {
    pub evidence_id: String,
    pub work_id: String,
    pub bundle_hash: String,
    pub status: String,
    pub revoked_by_actor_id: String,
    pub revoked_reason: String,
    pub already_revoked: bool,
    pub invalidated_round_ids: Vec<String>,
    pub affected_completion_ids: Vec<String>,
    pub selected_completion_affected: bool,
    pub recovery_blocked: bool,
    pub downstream_risk: bool,
}

/// Transactional first-class evidence revocation.
///
/// Marks the `awr_team.evidence` row `status = 'revoked'` (preserving the immutable row),
/// invalidates all open/approved `review_rounds` referencing it (preserving `review_decisions`),
/// retains any historical `completion_receipts` unchanged, and sets `work_runtime.recovery_blocked = true`
/// whenever the work's `selected_completion_id` depended on the revoked evidence.
pub async fn revoke_evidence_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    evidence_id: &str,
    actor_id: &str,
    reason: &str,
) -> PgResult<EvidenceRevocationReceipt> {
    if !identity(evidence_id)
        || !identity(actor_id)
        || reason.trim().is_empty()
        || reason.len() > 2048
        || reason
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(invalid());
    }
    // Canonical lock order: project row before evidence/rounds/runtime.
    tx.query_opt(
        "SELECT 1 FROM awr_team.projects WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
        &[&tenant, &project],
    )
    .await?
    .ok_or(PgError::Forbidden)?;

    let revoked = tx
        .query_opt(
            "SELECT out_work_id, out_bundle_hash, out_status, out_revoked_by_actor_id,
                    out_revoked_reason, out_already_revoked
             FROM awr_team.revoke_evidence_row($1, $2, $3, $4, $5)",
            &[&tenant, &project, &evidence_id, &actor_id, &reason],
        )
        .await?
        .ok_or(PgError::EvidenceInvalid)?;
    let work_id: String = revoked.get(0);
    let bundle_hash: String = revoked.get(1);
    let status: String = revoked.get(2);
    let revoked_by_actor_id: String = revoked.get(3);
    let revoked_reason: String = revoked.get(4);
    let already_revoked: bool = revoked.get(5);

    let mut invalidated_round_ids: Vec<String> = tx
        .query(
            "UPDATE awr_team.review_rounds
             SET state='invalidated'
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND state IN ('open','approved')
               AND (evidence_id=$4 OR bundle_hash=$5)
             RETURNING id",
            &[&tenant, &project, &work_id, &evidence_id, &bundle_hash],
        )
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    invalidated_round_ids.sort();

    let affected_completion_ids: Vec<String> = tx
        .query(
            "SELECT DISTINCT cr.id
             FROM awr_team.completion_receipts cr
             WHERE cr.tenant_id=$1 AND cr.project_id=$2 AND cr.work_id=$3
               AND (
                   cr.evidence_id=$4
                   OR cr.evidence_bundle_hash=$5
                   OR EXISTS(
                       SELECT 1 FROM awr_team.completion_evidence ce
                       WHERE ce.tenant_id=cr.tenant_id AND ce.project_id=cr.project_id
                         AND ce.completion_id=cr.id AND ce.evidence_id=$4
                   )
               )
             ORDER BY cr.id",
            &[&tenant, &project, &work_id, &evidence_id, &bundle_hash],
        )
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect();

    let runtime = tx
        .query_opt(
            "SELECT selected_completion_id, recovery_blocked
             FROM awr_team.work_runtime
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
             FOR UPDATE",
            &[&tenant, &project, &work_id],
        )
        .await?;
    let mut selected_completion_affected = false;
    let mut recovery_blocked = false;
    if let Some(rt) = runtime {
        let selected: Option<String> = rt.get(0);
        let existing_blocked: bool = rt.get(1);
        recovery_blocked = existing_blocked;
        if selected
            .as_deref()
            .is_some_and(|sel| affected_completion_ids.iter().any(|id| id == sel))
        {
            selected_completion_affected = true;
            recovery_blocked = true;
            tx.execute(
                "UPDATE awr_team.work_runtime
                 SET recovery_blocked=TRUE, work_version=work_version+1
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
                &[&tenant, &project, &work_id],
            )
            .await?;
        }
    }
    let downstream_risk = selected_completion_affected || !affected_completion_ids.is_empty();
    let receipt = EvidenceRevocationReceipt {
        evidence_id: evidence_id.to_owned(),
        work_id: work_id.clone(),
        bundle_hash,
        status,
        revoked_by_actor_id,
        revoked_reason,
        already_revoked,
        invalidated_round_ids,
        affected_completion_ids,
        selected_completion_affected,
        recovery_blocked,
        downstream_risk,
    };
    if !already_revoked {
        crate::tx::emit_event(
            tx,
            tenant,
            project,
            actor_id,
            &work_id,
            "evidence.revoked",
            json!(&receipt),
        )
        .await?;
    }
    Ok(receipt)
}

impl super::WorkstreamCommandStore {
    /// Authenticate the caller and revoke an evidence record, invalidating any bound
    /// open/approved review rounds and flagging affected completions with `recovery_blocked`.
    pub async fn revoke_evidence(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        evidence_id: &str,
        reason: &str,
    ) -> PgResult<EvidenceRevocationReceipt> {
        if !identity(evidence_id) {
            return Err(invalid());
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = authenticate_writer(&tx, tenant, project, bearer).await?;
        if auth.project_status != "active" {
            return Err(PgError::ProjectNotAvailable);
        }
        let work_id: String = tx
            .query_opt(
                "SELECT work_id FROM awr_team.evidence
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &evidence_id],
            )
            .await?
            .ok_or(PgError::EvidenceInvalid)?
            .get(0);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        crate::delegation_auth::resolve_agent_delegation(
            &tx,
            &mut auth,
            project,
            Some(work_id.as_str()),
            None,
            Some(awr_team::Action::DeliverySubmitAndRequestReview),
            now_ms,
        )
        .await?;
        let (binding, _) = work_binding(&tx, tenant, project, &auth, &work_id).await?;
        let stream = binding.workstream_id;
        let has_stream_write = auth
            .access
            .authorize(&auth.catalog, stream, awr_core::WorkstreamAction::Write)
            .is_ok();
        let has_role_power = has_stream_write
            || auth.independent_review
            || matches!(
                auth.role_template,
                awr_team::RoleTemplate::Maintainer | awr_team::RoleTemplate::ProjectAdmin
            );
        if !has_role_power || auth.role == "reader" {
            return Err(PgError::Forbidden);
        }
        if let Some(actions) = &auth.delegated_actions {
            if !actions.contains(&awr_team::Action::DeliverySubmitAndRequestReview)
                && !actions.contains(&awr_team::Action::ReviewDecide)
                && !actions.contains(&awr_team::Action::DeliveryFinalize)
            {
                return Err(PgError::Forbidden);
            }
        }
        let receipt =
            revoke_evidence_in_tx(&tx, tenant, project, evidence_id, &auth.actor_id, reason)
                .await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Resolve an open rework escalation as an authenticated authorized supervisor/admin.
    pub async fn resolve_rework_escalation(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        escalation_id: &str,
        chosen_option: &str,
        decision_note: &str,
    ) -> PgResult<crate::governance::ReworkEscalationRecord> {
        // This compatibility entry has no caller-supplied work or request ID.
        // Derive the read set, then let the command recheck it and own all effects.
        let command = {
            let mut client = self.pool.get().await?;
            crate::check_schema(&client).await?;
            let tx = client.transaction().await?;
            let auth = crate::workstream_auth::authenticate(&tx, tenant, project, bearer).await?;
            if auth.actor_kind != "human" {
                return Err(PgError::Forbidden);
            }
            let row = tx
                .query_opt(
                    "SELECT e.work_id, c.contract_hash FROM awr_team.rework_escalations e
                 JOIN awr_team.work_contracts c USING (tenant_id,project_id,work_id)
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.escalation_id=$3
                   AND c.snapshot_id=$4 AND c.scope_id='main'",
                    &[&tenant, &project, &escalation_id, &auth.snapshot],
                )
                .await?
                .ok_or(PgError::Forbidden)?;
            let work_id: String = row.get(0);
            let (binding, ownership) = work_binding(&tx, tenant, project, &auth, &work_id).await?;
            let stream = binding.workstream_id;
            let authority = auth.catalog.get(stream)?.authority_version;
            tx.rollback().await?;
            WorkstreamCommand {
                protocol_version: 1,
                op: "work.rework.resolve".into(),
                request_id: crate::tx::new_id(),
                work_id,
                workstream_id: stream,
                coordinator_epoch: auth.epoch,
                expected_project_revision: auth.revision.to_string(),
                expected_authority_version: authority.to_string(),
                expected_ownership_version: ownership.to_string(),
                expected_contract_hash: row.get(1),
                args: json!({"escalation_id": escalation_id, "decision": chosen_option, "note": decision_note}),
            }
        };
        let result = Box::pin(self.execute(tenant, project, bearer, command)).await?;
        serde_json::from_value(result["receipt"]["data"]["rework_escalation"].clone())
            .map_err(|_| PgError::SourceDivergence)
    }

    /// List rework escalations for `work_id` as an authenticated project member.
    pub async fn list_rework_escalations(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        work_id: &str,
    ) -> PgResult<Vec<crate::governance::ReworkEscalationRecord>> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = crate::workstream_auth::authenticate(&tx, tenant, project, bearer).await?;
        let _ = work_binding(&tx, tenant, project, &auth, work_id).await?;
        let records =
            crate::governance::list_rework_escalations(&tx, tenant, project, work_id).await?;
        tx.commit().await?;
        Ok(records)
    }
}
