//! Authenticated journals, coordination leases and scoped execution operations.
//! Ordinary commands validate work-scoped read sets (epoch, authority, ownership,
//! contract and action tokens). The project revision remains an ordered audit
//! cursor and is not treated as business CAS, so unrelated advances do not force
//! a semantic refresh. Writers still serialize on the project admission lock.
pub(crate) mod action_auth;
mod admission;
pub(crate) mod claims;
pub(crate) mod continuity;
pub(crate) mod decisions;
mod delivery;
pub(crate) mod executions;
pub(crate) mod handoffs;
pub(crate) mod lessons;
pub(crate) mod reopen;
pub(crate) use reopen::require_after_reopen;
pub(crate) mod reviews;
pub(crate) mod task_intake;
mod updates;

pub use updates::UpdateRecordRequest;
pub(crate) use updates::{project_fact_snapshot, valid_date};

use crate::workstream_auth::{
    CommandAuthPhase, ReaderAuthority, authenticate_writer, authorize_command,
};
use crate::workstream_read::{WorkstreamQuery, authenticated_read, work_binding};
use crate::{PgError, PgPool, PgResult};
use awr_core::Id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_postgres::Transaction;

pub(crate) const COMMANDS: &[&str] = &[
    "admission.decide",
    "work.rework.resolve",
    "lesson.propose",
    "lesson.confirm",
    "lesson.revoke",
    "lesson.mark_not_applicable",
    "lesson.adopt",
    "lesson.adjust",
    "lesson.promote",
    "decision.request",
    "decision.respond",
    "decision.cancel",
    "task.assign",
    "task.accept_assignment",
    "task.claim_available",
    "session.start",
    "session.checkpoint",
    "session.end",
    "claim.acquire",
    "claim.renew",
    "claim.release",
    "execution.prepare",
    "execution.cancel",
    "execution.start",
    "execution.report",
    "execution.attest",
    "execution.reconcile",
    "handoff.propose",
    "handoff.inspect",
    "handoff.accept",
    "handoff.reject",
    "handoff.cancel",
    "handoff.timeout",
    "evidence.submit",
    "delivery.evidence.submit",
    "review.open",
    "review.accept",
    "review.return",
    "review.decide",
    "work.rework",
    "work.complete",
    "delivery.submit_and_request_review",
    "delivery.register_pr",
    "delivery.observe_pr",
    "delivery.finalize",
    "delivery.reopen",
    "delivery.release.record",
    "delivery.release.rollback",
    "delivery.export.publish",
    "delivery.export.revoke",
    "delivery.adopt",
    "delivery.connector.configure",
    "delivery.route.configure",
    "delivery.route.reuse",
    "delivery.candidate.select",
    "delivery.inspection.reserve",
    "delivery.facts.ingest",
    "delivery.source.prepare",
    "delivery.source.renew",
    "delivery.source.write",
    "delivery.source.confirm",
    "delivery.source.abandon",
    "delivery.integration.prepare",
    "delivery.integration.reject_prepared",
];

/// Progression and state-advancing command operations blocked whenever an active
/// scoped write freeze covers the target project, workstream, work item, or
/// declared resource path.
pub(crate) const FREEZE_BLOCKED_OPS: &[&str] = &[
    "admission.decide",
    "work.rework.resolve",
    "task.assign",
    "task.accept_assignment",
    "task.claim_available",
    "claim.acquire",
    "claim.renew",
    "execution.prepare",
    "execution.start",
    "handoff.propose",
    "handoff.accept",
    "review.open",
    "review.accept",
    "review.decide",
    "work.rework",
    "work.complete",
    "delivery.submit_and_request_review",
    "delivery.register_pr",
    "delivery.finalize",
    "delivery.reopen",
    "delivery.release.record",
    "delivery.export.publish",
    "delivery.adopt",
    "delivery.connector.configure",
    "delivery.route.configure",
    "delivery.route.reuse",
    "delivery.candidate.select",
    "delivery.inspection.reserve",
    "delivery.facts.ingest",
    "delivery.source.prepare",
    "delivery.source.renew",
    "delivery.source.write",
    "delivery.source.confirm",
    "delivery.integration.prepare",
];

/// Recovery, evidence preservation, cancellation, revocation, observation, and
/// non-executable coordination operations explicitly exempt from write freezes
/// so operators and agents can preserve state, reconcile unknown effects, or
/// revoke/cancel without being trapped by the freeze itself.
pub(crate) const FREEZE_EXEMPT_OPS: &[&str] = &[
    "session.start",
    "session.checkpoint",
    "session.end",
    "claim.release",
    "execution.cancel",
    "execution.report",
    "execution.attest",
    "execution.reconcile",
    "handoff.inspect",
    "handoff.reject",
    "handoff.cancel",
    "handoff.timeout",
    "evidence.submit",
    "delivery.evidence.submit",
    "delivery.observe_pr",
    "delivery.export.revoke",
    "delivery.release.rollback",
    "delivery.source.abandon",
    "delivery.integration.reject_prepared",
    "review.return",
    "lesson.propose",
    "lesson.confirm",
    "lesson.revoke",
    "lesson.mark_not_applicable",
    "lesson.adopt",
    "lesson.adjust",
    "lesson.promote",
    "decision.request",
    "decision.respond",
    "decision.cancel",
];

/// Returns `true` if `op` is a progression/mutation operation blocked by an
/// active write freeze. Defaults fail-closed (`true`) for any unrecognized op
/// not explicitly listed in [`FREEZE_EXEMPT_OPS`].
pub(crate) fn command_blocked_by_write_freeze(op: &str) -> bool {
    if FREEZE_EXEMPT_OPS.contains(&op) {
        return false;
    }
    FREEZE_BLOCKED_OPS.contains(&op) || !FREEZE_EXEMPT_OPS.contains(&op)
}

fn collect_command_resources<'a>(
    contract: Option<&'a awr_team::WorkContract>,
    args: &'a Value,
) -> Vec<&'a str> {
    let mut resources = Vec::new();
    if let Some(contract) = contract {
        for path in &contract.scope_paths {
            if !path.is_empty() {
                resources.push(path.as_str());
            }
        }
    }
    if let Some(arr) = args.get("declared_scope").and_then(Value::as_array) {
        for item in arr.iter().filter_map(Value::as_str) {
            if !item.is_empty() {
                resources.push(item);
            }
        }
    }
    if let Some(arr) = args
        .get("parallel_intent")
        .and_then(|pi| pi.get("declared_scope"))
        .and_then(Value::as_array)
    {
        for item in arr.iter().filter_map(Value::as_str) {
            if !item.is_empty() {
                resources.push(item);
            }
        }
    }
    resources
}

/// Check the same current contract and freeze targets for advisory reads
/// and command effects. A command rechecks under the writer lock after replay.
pub(crate) async fn checked_command_contract(
    tx: &Transaction<'_>,
    auth: &ReaderAuthority,
    stream: Id,
    work: &str,
    expected_contract_hash: &str,
    op: &str,
    args: &Value,
) -> PgResult<(awr_team::WorkContract, String)> {
    let tenant = auth.tenant_id.as_str();
    let project = auth.access.project_id.as_str();
    let stored = tx.query_one("SELECT contract_json::text,contract_hash FROM awr_team.work_contracts
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant,&project,&auth.snapshot,&work]).await?;
    let contract_text: String = stored.get(0);
    let contract: awr_team::WorkContract =
        serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
    let contract_hash: String = stored.get(1);
    if contract.work_id.as_str() != work
        || contract.hash().map_err(|_| PgError::SourceDivergence)? != contract_hash
    {
        return Err(PgError::SourceDivergence);
    }
    if contract_hash != expected_contract_hash {
        return Err(PgError::PreconditionsChanged);
    }
    if command_blocked_by_write_freeze(op) {
        let stream_id_str = stream.to_string();
        let mut ws_targets = vec![stream_id_str.as_str()];
        if let Ok(ws_meta) = auth.catalog.get(stream) {
            if !ws_meta.external_key.is_empty() && ws_meta.external_key != stream_id_str {
                ws_targets.push(ws_meta.external_key.as_str());
            }
        }
        let resources = collect_command_resources(Some(&contract), args);
        crate::write_freeze::WriteFreezeStore::check_write_allowed_for_targets(
            tx,
            tenant,
            project,
            &ws_targets,
            Some(work),
            &resources,
        )
        .await?;
    }
    Ok((contract, contract_hash))
}

pub(crate) const RECEIPT_PROTOCOL: &str = "awr-team-workstream-command-v1";
const PROJECT_UPDATE_PROTOCOL: &str = "awr-team-project-update-v1";
/// Default retention window (7 days) for stored operation and planning receipts.
pub const RECEIPT_RETENTION_SECONDS: i64 = 7 * 86_400;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkstreamCommand {
    pub protocol_version: u32,
    pub request_id: String,
    pub op: String,
    pub workstream_id: Id,
    pub work_id: String,
    pub coordinator_epoch: String,
    pub expected_project_revision: String,
    pub expected_authority_version: String,
    pub expected_ownership_version: String,
    pub expected_contract_hash: String,
    pub args: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    conversation_id: String,
    client_info: Option<crate::feedback::ClientInfo>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    session_id: String,
    expected_session_version: String,
    context_hash: String,
    next_action: String,
    open_loops: Vec<String>,
    client_info: Option<crate::feedback::ClientInfo>,
    progress: Option<crate::feedback::Progress>,
    usage: Option<crate::feedback::Usage>,
    #[serde(default)]
    claim_id: Option<String>,
    #[serde(default)]
    expected_fence: Option<String>,
    #[serde(default)]
    expected_lease_version: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct End {
    session_id: String,
    expected_session_version: String,
}
enum Action {
    Admission(admission::Action),
    Decision(decisions::Action),
    Lesson(Box<lessons::Action>),
    Start(Start),
    Checkpoint(Checkpoint),
    End(End),
    Claim(claims::Action),
    Execution(executions::Action),
    Handoff(handoffs::Action),
    Review(reviews::Action),
    Intake(task_intake::Action),
    Delivery(delivery::Action),
    Export(crate::cross_workstream_exports::Action),
    Adopt(crate::cross_workstream_adoption::Adopt),
    Release(Box<crate::delivery_releases::ReleaseCommandAction>),
}

struct Applied {
    data: Value,
    preceding_events: Vec<(&'static str, Value)>,
}

fn invalid() -> PgError {
    PgError::invalid_command_fields()
}
fn identity(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
}
fn version(s: &str) -> PgResult<i64> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    s.parse::<i64>().map_err(|_| invalid())
}
fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn refresh_prepare_guidance(
    stream: Id,
    work: &str,
    session: &str,
    when: &str,
    because: &str,
) -> Value {
    json!({"code":"refresh_prepare","when":when,"because":[because],
        "action":{"op":"work.prepare","query":{"protocol_version":1,"op":"work.prepare",
            "workstream_id":stream,"work_id":work,"session_id":session},
            "note":"Read fresh work.prepare and use only its current authorized guidance."},
        "recheck_on":"fresh work.prepare facts"})
}

impl WorkstreamCommand {
    pub const OPERATIONS: &'static [&'static str] = COMMANDS;

    fn action(&self) -> PgResult<Action> {
        if self.protocol_version != 1 || !COMMANDS.contains(&self.op.as_str()) {
            return Err(PgError::Unsupported("scoped command".into()));
        }
        if !identity(&self.request_id)
            || !identity(&self.work_id)
            || !identity(&self.coordinator_epoch)
            || !digest(&self.expected_contract_hash)
            || version(&self.expected_authority_version)? == 0
            || version(&self.expected_ownership_version)? == 0
        {
            return Err(invalid());
        }
        version(&self.expected_project_revision)?;
        if self.op == "delivery.adopt" {
            return Ok(Action::Adopt(crate::cross_workstream_adoption::parse(
                self.args.clone(),
            )?));
        }
        if delivery::OPERATIONS.contains(&self.op.as_str()) {
            return Ok(Action::Delivery(delivery::Action::parse(self)?));
        }
        if matches!(
            self.op.as_str(),
            "delivery.export.publish" | "delivery.export.revoke"
        ) {
            return Ok(Action::Export(
                crate::cross_workstream_exports::Action::parse(&self.op, self.args.clone())?,
            ));
        }
        if matches!(
            self.op.as_str(),
            "delivery.release.record" | "delivery.release.rollback"
        ) {
            return Ok(Action::Release(Box::new(
                crate::delivery_releases::ReleaseCommandAction::parse(&self.op, self.args.clone())?,
            )));
        }
        if self.op.starts_with("lesson.") {
            return Ok(Action::Lesson(Box::new(lessons::Action::parse(
                &self.op,
                self.args.clone(),
            )?)));
        }
        match self.op.as_str() {
            "decision.request" | "decision.respond" | "decision.cancel" => Ok(Action::Decision(
                decisions::Action::parse(&self.op, self.args.clone())?,
            )),
            "admission.decide" | "work.rework.resolve" => Ok(Action::Admission(
                admission::Action::parse(&self.op, self.args.clone())?,
            )),
            "task.assign" | "task.accept_assignment" | "task.claim_available" => Ok(
                Action::Intake(task_intake::Action::parse(&self.op, self.args.clone())?),
            ),
            "execution.prepare"
            | "execution.cancel"
            | "execution.start"
            | "execution.report"
            | "execution.attest"
            | "execution.reconcile" => Ok(Action::Execution(executions::Action::parse(
                &self.op,
                self.args.clone(),
            )?)),
            "claim.acquire" | "claim.renew" | "claim.release" => Ok(Action::Claim(
                claims::Action::parse(&self.op, self.args.clone())?,
            )),
            "handoff.propose" | "handoff.inspect" | "handoff.accept" | "handoff.reject"
            | "handoff.cancel" | "handoff.timeout" => Ok(Action::Handoff(handoffs::Action::parse(
                &self.op,
                self.args.clone(),
            )?)),
            "evidence.submit"
            | "delivery.evidence.submit"
            | "review.open"
            | "review.accept"
            | "review.return"
            | "review.decide"
            | "work.rework"
            | "work.complete"
            | "delivery.submit_and_request_review"
            | "delivery.register_pr"
            | "delivery.observe_pr"
            | "delivery.reopen"
            | "delivery.finalize" => Ok(Action::Review(reviews::Action::parse(
                &self.op,
                self.args.clone(),
            )?)),
            "session.start" => {
                if let Some(args) = self.args.as_object() {
                    if !args.contains_key("conversation_id")
                        && args.keys().all(|key| key == "client_info")
                    {
                        if let Some(value) = args.get("client_info") {
                            let info: Option<crate::feedback::ClientInfo> =
                                serde_json::from_value(value.clone()).map_err(|_| invalid())?;
                            if let Some(info) = &info {
                                info.validate()?;
                            }
                        }
                        return Err(PgError::missing_session_start_conversation_id());
                    }
                }
                let a: Start = serde_json::from_value(self.args.clone()).map_err(|_| invalid())?;
                if !identity(&a.conversation_id) {
                    return Err(invalid());
                }
                if let Some(info) = &a.client_info {
                    info.validate()?;
                }
                Ok(Action::Start(a))
            }
            "session.checkpoint" => {
                let a: Checkpoint =
                    serde_json::from_value(self.args.clone()).map_err(|_| invalid())?;
                if !identity(&a.session_id)
                    || version(&a.expected_session_version)? == 0
                    || !digest(&a.context_hash)
                    || a.next_action.trim().is_empty()
                    || a.next_action.len() > 8192
                    || a.next_action.contains('\0')
                    || a.open_loops.len() > 32
                    || a.open_loops
                        .iter()
                        .any(|s| s.trim().is_empty() || s.len() > 4096 || s.contains('\0'))
                {
                    return Err(invalid());
                }
                if let Some(info) = &a.client_info {
                    info.validate()?;
                }
                if let Some(progress) = &a.progress {
                    progress.validate()?;
                }
                if let Some(usage) = &a.usage {
                    usage.validate()?;
                }
                if a.claim_id.as_deref().is_some_and(|id| !identity(id)) {
                    return Err(invalid());
                }
                if let Some(fence) = &a.expected_fence {
                    if version(fence)? == 0 {
                        return Err(invalid());
                    }
                }
                if let Some(lease) = &a.expected_lease_version {
                    if version(lease)? == 0 {
                        return Err(invalid());
                    }
                }
                Ok(Action::Checkpoint(a))
            }
            "session.end" => {
                let a: End = serde_json::from_value(self.args.clone()).map_err(|_| invalid())?;
                if !identity(&a.session_id) || version(&a.expected_session_version)? == 0 {
                    return Err(invalid());
                }
                Ok(Action::End(a))
            }
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(op: &str, args: Value) -> WorkstreamCommand {
        WorkstreamCommand {
            protocol_version: 1,
            request_id: "request-1".into(),
            op: op.into(),
            workstream_id: Id::from(1),
            work_id: "work-1".into(),
            coordinator_epoch: "epoch-1".into(),
            expected_project_revision: "1".into(),
            expected_authority_version: "1".into(),
            expected_ownership_version: "1".into(),
            expected_contract_hash: "a".repeat(64),
            args,
        }
    }

    fn session_start(args: Value) -> WorkstreamCommand {
        command("session.start", args)
    }

    #[test]
    fn prepared_dispatch_stays_small_on_nested_command_stacks() {
        let store = WorkstreamCommandStore::new("");
        let command = session_start(json!({"conversation_id":"thread-1"}));
        let pending = store
            .prepare_dispatch("tenant", "project", "bearer", command)
            .unwrap();
        let bytes = std::mem::size_of_val(&pending);
        assert!(
            bytes <= 2 * std::mem::size_of::<usize>(),
            "prepared command future occupies {bytes} bytes on the caller's stack"
        );
    }

    #[test]
    fn session_start_action_distinguishes_a_missing_conversation_id() {
        let missing = session_start(json!({})).action().err().unwrap();
        assert!(missing.is_missing_session_start_conversation_id());

        for malformed in [
            json!({"conversation_id":null}),
            json!({"conversation_id":7}),
            json!({"conversation_id":""}),
            json!({"conversation_id":"a".repeat(129)}),
            json!({"conversation_id":"control\ncharacter"}),
            json!({"conversation_id":"valid","unknown":true}),
            json!({"unknown":true}),
        ] {
            let error = session_start(malformed).action().err().unwrap();
            assert!(error.is_invalid_command_fields(), "{error}");
        }

        assert!(
            session_start(json!({"conversation_id":"stable-thread-1"}))
                .action()
                .is_ok()
        );
    }

    #[test]
    fn strict_command_options_accept_explicit_null_without_relaxing_pair_conditions() {
        let facts = json!({
            "outcome":"failed","input_digest":"a".repeat(64),"output_digest":null,
            "environment_digest":"b".repeat(64),"observed_paths":[],"note":"failed",
            "executor_stopped":null
        });
        let candidate = json!({
            "binding":{
                "tenant_id":"tenant","project_id":"project","scope_id":"main",
                "workstream_id":"00000000000000000000000001","work_id":"work-1",
                "candidate_id":"candidate","candidate_version":"1",
                "contract_hash":"a".repeat(64),"manifest_digest":"b".repeat(64),
                "source_revision":null,"required_checks":[],
                "target":{"resource":"repo","reference":null,
                    "precondition":{"kind":"missing"}}
            },
            "manifest":{"entries":[{"artifact_id":"report","sha256":"c".repeat(64),
                "byte_length":"0","locator":"artifact://report"}]}
        });
        let accepted = [
            (
                "task.assign",
                json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                    "session_id":null,"expected_session_version":null}),
            ),
            (
                "task.assign",
                json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                    "session_id":null}),
            ),
            (
                "task.assign",
                json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                    "expected_session_version":null}),
            ),
            (
                "execution.attest",
                json!({"session_id":"session","expected_session_version":"1",
                    "execution_id":"execution","expected_execution_version":"1",
                    "reviewed_receipt_id":null,"facts":facts}),
            ),
            (
                "execution.reconcile",
                json!({"session_id":"session","expected_session_version":"1",
                    "execution_id":"execution","expected_execution_version":"1",
                    "expected_work_version":"1","reviewed_receipt_id":null,
                    "clear_recovery_block":false,"previous_epoch_recovery":null,"facts":facts}),
            ),
            (
                "handoff.propose",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","kind":"execution","to_person_id":"person",
                    "package":null,"proposed_successor":null,"proposer_execution_id":null,
                    "proposer_fence":null,"expires_at_ms":null,"now_ms":null}),
            ),
            (
                "handoff.inspect",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "inspector_person_id":"person","now_ms":null}),
            ),
            (
                "handoff.accept",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "acceptor_person_id":"person",
                    "successor_execution":{"kind":"person","person_id":"person"},
                    "inspection_request_id":"inspect-request","prior_execution_stopped":null,
                    "prior_reconciled":null,"context_reprepared":null,
                    "expected_current_fence":null,"now_ms":null}),
            ),
            (
                "handoff.reject",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "by_person_id":"person","reason":"rejected","now_ms":null}),
            ),
            (
                "handoff.cancel",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "by_person_id":"person","reason":"cancelled","now_ms":null}),
            ),
            (
                "handoff.timeout",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1","now_ms":null}),
            ),
            (
                "delivery.register_pr",
                json!({"session_id":"session","expected_session_version":"1",
                    "repository":"owner/repo","pr_number":1,"pr_url":"https://example.test/pr/1",
                    "head_sha":"a".repeat(40),"fact_source":"operator_recorded_observation",
                    "observed_at":"2026-01-01T00:00:00Z","merge_sha":null,
                    "test_evidence_id":null,"author_actor_id":null,"owner_person_id":null,
                    "executor_actor_id":null,"gh_submitted":null,"gh_approved":null,"gh_merged":null}),
            ),
            (
                "delivery.observe_pr",
                json!({"session_id":"session","expected_session_version":"1",
                    "delivery_id":"delivery","expected_head_sha":"a".repeat(40),
                    "fact_source":"operator_recorded_observation","observed_at":"x".repeat(65),
                    "gh_approved":null,"gh_merged":null,"merge_sha":null}),
            ),
            (
                "delivery.connector.configure",
                json!({"source_snapshot_id":"snapshot","expected_connector_version":"0",
                    "mapping":{"connector_id":"connector","provider":"git","resource":"repo",
                        "principal_actor_id":"actor","principal_client_id":"client",
                        "fact_source":"caller_declared","enabled":true,"source_locator":null}}),
            ),
            (
                "delivery.candidate.select",
                json!({"source_snapshot_id":"snapshot","session_id":"session","claim_id":"claim",
                    "fence":"1","lease_version":"1","expected_selected_digest":null,
                    "candidate":candidate}),
            ),
            (
                "delivery.source.prepare",
                json!({"source_snapshot_id":"snapshot","candidate_digest":"a".repeat(64),
                    "expected_selection_version":"1","expected_metadata_revision":"1",
                    "expected_source_fingerprint":format!("sha256:{}", "b".repeat(64)),
                    "completion_receipt_id":null,"lease_seconds":5}),
            ),
        ];
        for (op, args) in accepted {
            assert!(command(op, args).action().is_ok(), "{op}");
        }

        for args in [
            json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                "session_id":"session","expected_session_version":null}),
            json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                "session_id":null,"expected_session_version":"1"}),
        ] {
            assert!(
                command("task.assign", args)
                    .action()
                    .err()
                    .unwrap()
                    .is_invalid_command_fields()
            );
        }
        let succeeded_without_output = json!({"session_id":"session","expected_session_version":"1",
            "execution_id":"execution","expected_execution_version":"1",
            "facts":{"outcome":"succeeded","input_digest":"a".repeat(64),
                "environment_digest":"b".repeat(64),"observed_paths":[],"note":"done"}});
        assert!(
            command("execution.attest", succeeded_without_output)
                .action()
                .err()
                .unwrap()
                .is_invalid_command_fields()
        );
    }
}

pub struct WorkstreamCommandStore {
    pool: Arc<PgPool>,
}
impl WorkstreamCommandStore {
    pub fn new(url: impl Into<String>) -> Self {
        Self::from_pool(Arc::new(PgPool::new(url)))
    }
    pub fn from_config(config: tokio_postgres::Config) -> Self {
        Self::from_pool(Arc::new(PgPool::from_config(config)))
    }
    pub(crate) fn from_pool(pool: Arc<PgPool>) -> Self {
        Self { pool }
    }

    /// Pre-check scoped write freezes for `Action::Delivery` progression commands
    /// while preserving exact idempotent replay for already-committed requests.
    async fn enforce_write_freeze_for_delivery_op(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        command: &WorkstreamCommand,
    ) -> PgResult<()> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = authenticate_writer(&tx, tenant, project, bearer).await?;
        // Preserve idempotent replay for already-committed delivery sync requests.
        let already_committed: bool = tx
            .query_one(
                "SELECT EXISTS(
                    SELECT 1 FROM awr_team.delivery_sync_requests
                    WHERE tenant_id=$1 AND project_id=$2
                      AND actor_id=$3 AND client_id=$4 AND request_id=$5
                )",
                &[
                    &tenant,
                    &project,
                    &auth.actor_id,
                    &auth.client_id,
                    &command.request_id,
                ],
            )
            .await?
            .get(0);
        if already_committed {
            tx.rollback().await?;
            return Ok(());
        }
        let contract: Option<awr_team::WorkContract> = tx
            .query_opt(
                "SELECT contract_json::text FROM awr_team.work_contracts
                 WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
                   AND scope_id='main' AND work_id=$4",
                &[&tenant, &project, &auth.snapshot, &command.work_id],
            )
            .await?
            .and_then(|row| {
                let text: String = row.get(0);
                serde_json::from_str(&text).ok()
            });
        let stream_id_str = command.workstream_id.to_string();
        let mut ws_targets = vec![stream_id_str.as_str()];
        if let Ok(ws_meta) = auth.catalog.get(command.workstream_id) {
            if !ws_meta.external_key.is_empty() && ws_meta.external_key != stream_id_str {
                ws_targets.push(ws_meta.external_key.as_str());
            }
        }
        let resources = collect_command_resources(contract.as_ref(), &command.args);
        crate::write_freeze::WriteFreezeStore::check_write_allowed_for_targets(
            &tx,
            tenant,
            project,
            &ws_targets,
            Some(command.work_id.as_str()),
            &resources,
        )
        .await?;
        tx.rollback().await?;
        Ok(())
    }

    pub async fn execute(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        command: WorkstreamCommand,
    ) -> PgResult<Value> {
        self.prepare_dispatch(tenant, project, bearer, command)?
            .await
    }

    /// Validate the wire input before any operation lookup or reservation.
    /// Only a synchronous error here rules out a reservation by this attempt.
    /// Polling the returned future performs the normal authorization and execution.
    pub fn prepare_dispatch<'a>(
        &'a self,
        tenant: &'a str,
        project: &'a str,
        bearer: &'a str,
        command: WorkstreamCommand,
    ) -> PgResult<impl Future<Output = PgResult<Value>> + 'a> {
        let action = command.action()?;
        if serde_json::to_vec(&command).map_err(|_| invalid())?.len() > 65536 {
            return Err(invalid());
        }
        // Keep the large dispatch state out of Result and the callers' async frames.
        Ok(Box::pin(
            self.dispatch(tenant, project, bearer, command, action),
        ))
    }

    async fn dispatch(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        command: WorkstreamCommand,
        action: Action,
    ) -> PgResult<Value> {
        let action =
            match action {
                Action::Delivery(action) => {
                    if command_blocked_by_write_freeze(&command.op) {
                        Box::pin(self.enforce_write_freeze_for_delivery_op(
                            tenant, project, bearer, &command,
                        ))
                        .await?;
                    }
                    return action
                        .execute(
                            crate::DeliverySyncStore::from_pool(self.pool.clone()),
                            tenant,
                            project,
                            bearer,
                        )
                        .await;
                }
                other => other,
            };
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = authenticate_writer(&tx, tenant, project, bearer).await?;
        let mut auth = auth;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        crate::delegation_auth::resolve_agent_delegation(
            &tx,
            &mut auth,
            project,
            Some(command.work_id.as_str()),
            // `action()` already validated this operation's argument shape.
            // Domain execution still verifies session owner, work and version.
            command.args.get("session_id").and_then(Value::as_str),
            crate::workstream_auth::command_business_action(&command.op),
            now_ms,
        )
        .await?;
        let (binding, ownership) =
            work_binding(&tx, tenant, project, &auth, &command.work_id).await?;
        let stream = binding.workstream_id;
        if stream != command.workstream_id {
            return Err(PgError::Forbidden);
        }
        // Shared domain-entry write boundary (HTTP/MCP/PG). Saving recovery notes
        // or ending a session may preserve work while its stream is paused; that
        // still requires a current explicit write grant at admission. Effect-phase
        // active-stream / attest / reconcile checks run after idempotent replay.
        // Project freeze/import/restore barriers remain stricter for all writes.
        authorize_command(
            &auth,
            stream,
            &command.work_id,
            &command.op,
            CommandAuthPhase::Admission,
        )?;
        // Check idempotent replay BEFORE failing on epoch or ownership drift so
        // an exact retry after disconnect recovers the original committed receipt
        // instead of spuriously failing with stale preconditions.
        let request_hash = awr_team::request_hash(&json!({"protocol":RECEIPT_PROTOCOL,
            "tenant":tenant,"project":project,"actor":auth.actor_id,"client":auth.client_id,"command":command}))
            .map_err(|_| invalid())?;
        if let Some(row) = operation(&tx, tenant, project, &auth, &command.request_id).await? {
            if row.get::<_, String>(0) != request_hash || row.get::<_, String>(2) != "committed" {
                return Err(PgError::IdempotencyConflict);
            }
            let result: Value = row.get(1);
            check_receipt_scope(&result, &command.work_id, &stream.to_string())?;
            let epoch_matches_current = result["coordinator_epoch"] == auth.epoch;
            let ownership_matches_current = result["ownership_version"] == ownership.to_string();
            let responsibility = task_intake::view(
                &crate::responsibility::current(&tx, tenant, project, &command.work_id).await?,
            );
            tx.commit().await?;
            let mut response = json!({
                "replayed": true,
                "receipt": result,
                "epoch_matches_current": epoch_matches_current,
                "ownership_matches_current": ownership_matches_current,
                "current_responsibility": responsibility,
                "execution_authorized": false
            });
            if matches!(
                command.op.as_str(),
                "task.accept_assignment" | "task.claim_available"
            ) {
                let session_id = result["data"]["session_id"]
                    .as_str()
                    .or_else(|| command.args["session_id"].as_str())
                    .ok_or(PgError::SourceDivergence)?;
                response["guidance"] = refresh_prepare_guidance(
                    stream,
                    &command.work_id,
                    session_id,
                    "this intake request is an exact replay",
                    "the stored receipt is historical and cannot supply a current command base",
                );
            }
            return Ok(response);
        }
        if auth.epoch != command.coordinator_epoch {
            return Err(PgError::EpochChanged);
        }
        if ownership != version(&command.expected_ownership_version)? {
            return Err(PgError::PreconditionsChanged);
        }
        if auth.project_status != "active" {
            return Err(PgError::ProjectNotAvailable);
        }
        // expected_project_revision remains on the wire for legacy clients and is
        // validated as a decimal, but it is an audit cursor — not a business CAS.
        // Authority/ownership/contract/epoch (and action tokens) form the read set.
        let _audit_cursor = version(&command.expected_project_revision)?;
        if auth.catalog.get(stream)?.authority_version
            != version(&command.expected_authority_version)? as u64
        {
            return Err(PgError::PreconditionsChanged);
        }
        authorize_command(
            &auth,
            stream,
            &command.work_id,
            &command.op,
            CommandAuthPhase::Effect,
        )?;
        // An exact replay can recover a receipt even after a later freeze.
        let (contract, contract_hash) = checked_command_contract(
            &tx,
            &auth,
            stream,
            &command.work_id,
            &command.expected_contract_hash,
            &command.op,
            &command.args,
        )
        .await?;
        if ["task.", "claim.", "execution.", "handoff.", "decision."]
            .iter()
            .any(|prefix| command.op.starts_with(prefix))
            || matches!(command.op.as_str(), "delivery.adopt" | "delivery.reopen")
        {
            task_intake::lock_task(&tx, tenant, project, &auth, &command).await?;
        }
        if matches!(command.op.as_str(), "execution.prepare" | "execution.start") {
            continuity::require_clear_for_execution(&tx, tenant, project, &auth, &command.work_id)
                .await?;
        }
        let applied = match action {
            Action::Adopt(a) => {
                let data = crate::cross_workstream_adoption::apply(
                    &tx, tenant, project, &auth, &command, ownership, a,
                )
                .await?;
                Applied {
                    preceding_events: vec![("artifact.adopted", data.clone())],
                    data,
                }
            }
            Action::Export(a) => {
                let data = crate::cross_workstream_exports::apply(
                    &tx, tenant, project, &auth, &command, ownership, a,
                )
                .await?;
                Applied {
                    preceding_events: vec![(
                        if command.op == "delivery.export.publish" {
                            "artifact.export_published"
                        } else {
                            "artifact.export_revoked"
                        },
                        data.clone(),
                    )],
                    data,
                }
            }
            Action::Release(a) => {
                let (data, event) = Box::pin(crate::delivery_releases::apply_release_command(
                    &tx, tenant, project, &auth, &command, ownership, *a,
                ))
                .await?;
                Applied {
                    preceding_events: vec![event],
                    data,
                }
            }
            Action::Delivery(_) => {
                unreachable!("neutral dispatch precedes the generic transaction")
            }
            Action::Intake(a) => {
                Box::pin(task_intake::apply(
                    &tx, tenant, project, &auth, &command, ownership, a,
                ))
                .await?
            }
            Action::Admission(a) => {
                Box::pin(admission::apply(&tx, tenant, project, &auth, &command, a)).await?
            }
            Action::Lesson(a) => {
                Box::pin(lessons::apply(
                    &tx, tenant, project, &auth, &command, ownership, *a,
                ))
                .await?
            }
            Action::Decision(a) => {
                Box::pin(decisions::apply(
                    &tx, tenant, project, &auth, &command, ownership, a,
                ))
                .await?
            }
            Action::Execution(a) => {
                if command.op == "execution.prepare"
                    && contract.dependency_acceptance.values().any(|mode| {
                        matches!(mode, awr_team::DependencyAcceptanceMode::CrossWorkstream(_))
                    })
                    && !Box::pin(task_intake::dependencies_ready(
                        &tx,
                        tenant,
                        project,
                        &auth,
                        &command.work_id,
                        &command.workstream_id.to_string(),
                    ))
                    .await?
                {
                    return Err(PgError::MissingDependency);
                }
                Box::pin(executions::apply(
                    &tx, tenant, project, &auth, &command, ownership, &contract, a,
                ))
                .await?
            }
            Action::Claim(a) => {
                Box::pin(claims::apply(
                    &tx, tenant, project, &auth, &command, ownership, a,
                ))
                .await?
            }
            Action::Handoff(a) => {
                Box::pin(handoffs::apply(
                    &tx, tenant, project, bearer, &auth, &command, ownership, a,
                ))
                .await?
            }
            Action::Review(a) => {
                Box::pin(reviews::apply(
                    &tx, tenant, project, &auth, &command, ownership, &contract, a,
                ))
                .await?
            }
            a => Applied {
                data: Box::pin(apply(
                    &tx, tenant, project, bearer, &auth, &command, ownership, a,
                ))
                .await?,
                preceding_events: Vec::new(),
            },
        };
        let mut data = applied.data;
        if command.op.starts_with("task.") {
            data["responsibility_state_basis"] = json!("at_commit");
        }
        if command.op.starts_with("claim.") {
            data["lease_state_basis"] = json!("at_commit");
        }
        if command.op.starts_with("execution.") {
            data["execution_state_basis"] = json!("at_commit");
        }
        if command.op.starts_with("handoff.") {
            data["handoff_state_basis"] = json!("at_commit");
        }
        if command.op.starts_with("evidence.")
            || command.op.starts_with("review.")
            || matches!(
                command.op.as_str(),
                "work.rework" | "work.rework.resolve" | "work.complete"
            )
            || command.op == "delivery.evidence.submit"
        {
            data["review_state_basis"] = json!("at_commit");
        }
        // Project writers still take an exclusive admission lock (SQLite single-writer
        // compatible serialization). The audit cursor advances here without treating
        // the caller's expected_project_revision as business CAS.
        let next = auth
            .revision
            .checked_add(1)
            .ok_or(PgError::PreconditionsChanged)?;
        tx.execute(
            "UPDATE awr_team.projects SET project_revision=$3 WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &project, &next],
        )
        .await?;
        let receipt = json!({"protocol":RECEIPT_PROTOCOL,"request_id":command.request_id,"op":command.op,
            "request_hash":request_hash,
            "work_id":command.work_id,"workstream_id":stream,"scope_id":"main","ownership_version":ownership.to_string(),
            "authority_version":auth.catalog.get(stream)?.authority_version.to_string(),
            "coordinator_epoch":auth.epoch,"source_snapshot_id":auth.snapshot,"contract_hash":contract_hash,
            "committed_project_revision":next.to_string(),"data":data,"execution_authorized":false});
        let intake_guidance = if matches!(
            command.op.as_str(),
            "task.accept_assignment" | "task.claim_available"
        ) && data["state"] == "active"
        {
            data["session_id"]
                .as_str()
                .map(|session_id| {
                    refresh_prepare_guidance(
                        stream,
                        &command.work_id,
                        session_id,
                        "task intake committed",
                        "fresh work.prepare must select current protective guidance before any execution request",
                    )
                })
        } else {
            None
        };
        // State, attribution, monotonically ordered event and replay receipt are
        // one transaction. No network work or source scan occurs under this lock.
        for (index, (kind, payload)) in applied
            .preceding_events
            .iter()
            .map(|(kind, payload)| (*kind, payload))
            .chain(std::iter::once((command.op.as_str(), &data)))
            .enumerate()
        {
            tx.execute("INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json,workstream_id)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
                &[&tenant,&project,&crate::tx::new_id(),&next,&(index as i32),&kind,&auth.actor_id,&command.work_id,&payload,&stream.to_string()]).await?;
        }
        let author_person_id =
            crate::delegation_auth::resolve_verified_person_id(&tx, tenant, project, &auth).await?;
        tx.execute(
            "INSERT INTO awr_team.operations(tenant_id,project_id,id,actor_id,client_id,request_id,op,request_hash,state,committed_project_revision,result_json,expires_at,author_person_id)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,'committed',$9,$10,clock_timestamp() + ($11::bigint * interval '1 second'),$12)",
            &[
                &tenant,
                &project,
                &crate::tx::new_id(),
                &auth.actor_id,
                &auth.client_id,
                &command.request_id,
                &command.op,
                &request_hash,
                &next,
                &receipt,
                &RECEIPT_RETENTION_SECONDS,
                &author_person_id,
            ],
        )
        .await?;
        // Delivery/review ops audit belongs in THIS transaction (authenticated MCP
        // path), not only ReviewStore entrypoints — TMCP-040 CR on PR #134.
        record_command_delivery_ops_audit(&tx, tenant, project, &auth, &command, stream, &data)
            .await?;
        let responsibility = task_intake::view(
            &crate::responsibility::current(&tx, tenant, project, &command.work_id).await?,
        );
        tx.commit().await?;
        // Only the original committed start response permits one caller-managed
        // execution. Stored/replayed receipts are historical, never a new grant.
        let mut response = json!({"replayed":false,"receipt":receipt,
            "current_responsibility":responsibility,
            "execution_authorized":command.op == "execution.start"});
        if let Some(guidance) = intake_guidance {
            response["guidance"] = guidance;
        }
        Ok(response)
    }
}

/// Bind delivery/review ops-audit to the authenticated command transaction.
/// Covers MCP `review.decide` / `delivery.register_pr` / `delivery.finalize`
/// (and siblings) so audit.history by request_id sees the real path.
async fn record_command_delivery_ops_audit(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    stream: Id,
    data: &Value,
) -> PgResult<()> {
    let (audit_action, target_kind, target_id_key) = match command.op.as_str() {
        "review.decide" | "review.accept" | "review.return" => {
            ("review.decide", "review", "round_id")
        }
        "delivery.reopen" => ("delivery.reopen", "completion", "previous_completion_id"),
        "work.rework.resolve" => ("work.rework.resolve", "work", "work_id"),
        "delivery.register_pr" => ("delivery.register_pr", "delivery", "delivery_id"),
        "delivery.observe_pr" => ("delivery.observe_pr", "delivery", "delivery_id"),
        "delivery.release.record" => ("delivery.release.record", "delivery", "release_id"),
        "delivery.release.rollback" => ("delivery.release.rollback", "delivery", "release_id"),
        "work.complete" | "delivery.finalize" => ("delivery.finalize", "completion", "receipt_id"),
        _ => return Ok(()),
    };
    #[cfg(feature = "pg-tests")]
    if command.request_id == "inject-ops-audit-abort" {
        return Err(PgError::Protocol("injected ops audit abort".into()));
    }
    let mut summary = if command.op == "work.rework.resolve" {
        let record = &data["rework_escalation"];
        json!({"work_id": command.work_id, "escalation_id": record["escalation_id"],
               "decision": record["chosen_option"]})
    } else {
        data.clone()
    };
    if let Some(obj) = summary.as_object_mut() {
        obj.insert("op".into(), json!(command.op.clone()));
        obj.insert("request_id".into(), json!(command.request_id.clone()));
        obj.insert(
            "expected_contract_hash".into(),
            json!(command.expected_contract_hash.clone()),
        );
        obj.insert(
            "coordinator_epoch".into(),
            json!(command.coordinator_epoch.clone()),
        );
        obj.insert(
            "expected_ownership_version".into(),
            json!(command.expected_ownership_version.clone()),
        );
        obj.insert(
            "expected_authority_version".into(),
            json!(command.expected_authority_version.clone()),
        );
    }
    let mut audit = crate::ops_audit::write_from_auth(
        auth,
        crate::ops_audit::OpsCategory::Delivery,
        audit_action,
        target_kind,
    );
    audit.target_id = summary
        .get(target_id_key)
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    audit.work_id = Some(command.work_id.clone());
    audit.request_id = Some(command.request_id.clone());
    audit.authority_version = auth
        .catalog
        .get(stream)
        .ok()
        .map(|entry| entry.authority_version as i64);
    audit.person_id = data
        .get("reviewer_person_id")
        .or_else(|| data.get("approved_by_person_id"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    audit.digest = Some(crate::ops_audit::digest_of(&summary));
    audit.summary = summary;
    crate::ops_audit::record_in_tx(tx, tenant, project, &audit).await?;
    Ok(())
}

async fn apply(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    bearer: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    ownership: i64,
    action: Action,
) -> PgResult<Value> {
    match action {
        Action::Claim(_)
        | Action::Execution(_)
        | Action::Handoff(_)
        | Action::Review(_)
        | Action::Intake(_)
        | Action::Admission(_)
        | Action::Lesson(_)
        | Action::Decision(_)
        | Action::Delivery(_)
        | Action::Export(_)
        | Action::Adopt(_)
        | Action::Release(_) => Err(invalid()), // Specialized dispatch only.
        Action::Start(a) => {
            let active: bool = tx.query_one("SELECT EXISTS(SELECT 1 FROM awr_team.sessions
                WHERE tenant_id=$1 AND project_id=$2 AND actor_id=$3 AND client_id=$4 AND conversation_id=$5 AND work_id=$6 AND state='active')",
                &[&tenant,&project,&auth.actor_id,&auth.client_id,&a.conversation_id,&command.work_id]).await?.get(0);
            if active {
                return Err(PgError::PreconditionsChanged);
            }
            let session = crate::tx::new_id();
            tx.execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
                VALUES($1,$2,$3,'main',$4,$5,$6,$7,'active',$8,$9)",
                &[&tenant,&project,&session,&command.work_id,&auth.actor_id,&auth.client_id,&a.conversation_id,&command.workstream_id.to_string(),&ownership]).await?;
            if let Some(info) = &a.client_info {
                tx.execute("UPDATE awr_team.sessions SET client_info_json=$4,client_info_at=clock_timestamp()
                    WHERE tenant_id=$1 AND project_id=$2 AND id=$3", &[&tenant,&project,&session,&json!(info)]).await?;
            }
            Ok(json!({"session_id":session,"session_version":"1","state":"active"}))
        }
        Action::Checkpoint(a) => {
            let current = session(
                tx,
                tenant,
                project,
                auth,
                command,
                &a.session_id,
                &a.expected_session_version,
                ownership,
            )
            .await?;
            // Enforce monotonic fencing on checkpoints: explicit fence/claim checks
            // when supplied, and implicit eviction guard whenever a newer fence
            // superseded this session's bound claim (via handoff or reclaim).
            let runtime_fence: Option<i64> = tx
                .query_opt(
                    "SELECT last_fence FROM awr_team.work_runtime
                     WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
                    &[&tenant, &project, &command.work_id],
                )
                .await?
                .map(|r| r.get(0));
            if a.claim_id.is_some()
                || a.expected_fence.is_some()
                || a.expected_lease_version.is_some()
            {
                if let Some(claim_id) = &a.claim_id {
                    let row = tx
                        .query_opt(
                            "SELECT work_id, session_id, actor_id, fence, lease_version, state
                             FROM awr_team.claims
                             WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND scope_id='main'",
                            &[&tenant, &project, claim_id],
                        )
                        .await?
                        .ok_or(PgError::Forbidden)?;
                    if row.get::<_, String>(0) != command.work_id
                        || row.get::<_, String>(1) != a.session_id
                        || row.get::<_, String>(2) != auth.actor_id
                    {
                        return Err(PgError::Forbidden);
                    }
                    let claim_fence: i64 = row.get(3);
                    let claim_lease_version: i64 = row.get(4);
                    let claim_state: String = row.get(5);
                    if runtime_fence != Some(claim_fence)
                        || a.expected_fence
                            .as_deref()
                            .is_some_and(|f| version(f).ok() != Some(claim_fence))
                    {
                        return Err(PgError::StaleFence);
                    }
                    if a.expected_lease_version
                        .as_deref()
                        .is_some_and(|l| version(l).ok() != Some(claim_lease_version))
                    {
                        return Err(PgError::PreconditionsChanged);
                    }
                    if claim_state == "handed_off" {
                        return Err(PgError::StaleFence);
                    }
                    if claim_state != "active" {
                        return Err(PgError::LeaseExpired);
                    }
                } else {
                    if let Some(expected_fence) = &a.expected_fence {
                        if runtime_fence != Some(version(expected_fence)?) {
                            return Err(PgError::StaleFence);
                        }
                    }
                    if let Some(expected_lease) = &a.expected_lease_version {
                        let latest = tx
                            .query_opt(
                                "SELECT fence, lease_version, state FROM awr_team.claims
                                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main'
                                   AND work_id=$3 AND session_id=$4
                                 ORDER BY fence DESC LIMIT 1",
                                &[&tenant, &project, &command.work_id, &a.session_id],
                            )
                            .await?
                            .ok_or(PgError::PreconditionsChanged)?;
                        let claim_fence: i64 = latest.get(0);
                        if runtime_fence != Some(claim_fence) {
                            return Err(PgError::StaleFence);
                        }
                        if latest.get::<_, i64>(1) != version(expected_lease)? {
                            return Err(PgError::PreconditionsChanged);
                        }
                        if latest.get::<_, String>(2) != "active" {
                            return Err(PgError::LeaseExpired);
                        }
                    }
                }
            } else if let Some(last_fence) = runtime_fence {
                let session_claim = tx
                    .query_opt(
                        "SELECT fence, state FROM awr_team.claims
                         WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main'
                           AND work_id=$3 AND session_id=$4
                         ORDER BY fence DESC LIMIT 1",
                        &[&tenant, &project, &command.work_id, &a.session_id],
                    )
                    .await?;
                if let Some(row) = session_claim {
                    let session_fence: i64 = row.get(0);
                    let session_claim_state: String = row.get(1);
                    if last_fence > session_fence || session_claim_state == "handed_off" {
                        return Err(PgError::StaleFence);
                    }
                }
            }
            let query: WorkstreamQuery = serde_json::from_value(
                json!({"protocol_version":1,"op":"work.prepare","work_id":command.work_id,
                "session_id":a.session_id,"max_context_bytes":262144}),
            )
            .map_err(|_| invalid())?;
            let context = authenticated_read(tx, tenant, project, bearer, &query).await?;
            if context["data"]["context_hash"] != a.context_hash {
                return Err(PgError::PreconditionsChanged);
            }
            crate::feedback::validate_support(
                tx,
                tenant,
                project,
                &a.session_id,
                a.client_info.as_ref(),
                a.progress.is_some(),
                a.usage.is_some(),
            )
            .await?;
            if let Some(progress) = &a.progress {
                progress.check_wait_timestamps(tx).await?;
            }
            if let Some(usage) = &a.usage {
                usage
                    .check_order(tx, tenant, project, &a.session_id)
                    .await?;
            }
            if current >= executions::settlement::MAX_RECEIPT_VERSION {
                let run_depends_on_session: bool = tx
                    .query_one(
                        "SELECT EXISTS(SELECT 1 FROM awr_team.executions
                         WHERE tenant_id=$1 AND project_id=$2 AND session_id=$3
                           AND state NOT IN ('succeeded','failed','cancelled'))",
                        &[&tenant, &project, &a.session_id],
                    )
                    .await?
                    .get(0);
                if run_depends_on_session {
                    return Err(PgError::PreconditionsChanged);
                }
            }
            let checkpoint = crate::tx::new_id();
            tx.execute("INSERT INTO awr_team.checkpoints(tenant_id,project_id,id,session_id,context_hash,contract_hash,observed_revision,next_action,open_loops_json,progress_json,usage_json)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
                &[&tenant,&project,&checkpoint,&a.session_id,&a.context_hash,&command.expected_contract_hash,&auth.revision,&a.next_action,&json!(a.open_loops),&a.progress.as_ref().map(|v|json!(v)),&a.usage.as_ref().map(|v|json!(v))]).await?;
            if let Some(info) = &a.client_info {
                tx.execute("UPDATE awr_team.sessions SET client_info_json=$4,client_info_at=clock_timestamp()
                    WHERE tenant_id=$1 AND project_id=$2 AND id=$3", &[&tenant,&project,&a.session_id,&json!(info)]).await?;
            }
            tx.execute("UPDATE awr_team.sessions SET latest_checkpoint_id=$4,session_version=session_version+1
                WHERE tenant_id=$1 AND project_id=$2 AND id=$3",&[&tenant,&project,&a.session_id,&checkpoint]).await?;
            Ok(
                json!({"session_id":a.session_id,"session_version":(current+1).to_string(),"checkpoint_id":checkpoint,
                "context_hash":a.context_hash,"context_hash_basis":"recomputed_scoped_context","state":"active"}),
            )
        }
        Action::End(a) => {
            let current = session(
                tx,
                tenant,
                project,
                auth,
                command,
                &a.session_id,
                &a.expected_session_version,
                ownership,
            )
            .await?;
            let blockers = tx.query_one("SELECT
                EXISTS(SELECT 1 FROM awr_team.claims WHERE tenant_id=$1 AND project_id=$2 AND session_id=$3 AND state='active'),
                EXISTS(SELECT 1 FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2 AND work_id=$4 AND state NOT IN ('succeeded','failed','cancelled')),
                EXISTS(SELECT 1 FROM awr_team.wait_items WHERE tenant_id=$1 AND project_id=$2 AND session_id=$3 AND state='open')",
                &[&tenant,&project,&a.session_id,&command.work_id]).await?;
            let active_claim = blockers.get::<_, bool>(0);
            let nonterminal_execution = blockers.get::<_, bool>(1);
            let open_wait = blockers.get::<_, bool>(2);
            if nonterminal_execution {
                return Err(PgError::RecoveryBlocked);
            }
            // An active claim or open wait already blocks closure. Before naming
            // either next action, apply the existing release readiness check so
            // unresolved effects retain priority without adding a session.end guard.
            if active_claim || open_wait {
                claims::require_resolved_effects(tx, tenant, project, &command.work_id).await?;
            }
            if open_wait {
                return Err(PgError::WaitOpen);
            }
            if active_claim {
                return Err(PgError::ClaimHeld);
            }
            tx.execute(
                "UPDATE awr_team.sessions SET state='ended',session_version=session_version+1
                WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &a.session_id],
            )
            .await?;
            Ok(
                json!({"session_id":a.session_id,"session_version":(current+1).to_string(),"state":"ended"}),
            )
        }
    }
}

pub(crate) async fn session(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    id: &str,
    expected: &str,
    ownership: i64,
) -> PgResult<i64> {
    let r = tx.query_opt("SELECT work_id,workstream_id,ownership_version,actor_id,client_id,session_version,state
        FROM awr_team.sessions WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND scope_id='main' FOR UPDATE",
        &[&tenant,&project,&id]).await?.ok_or(PgError::Forbidden)?;
    if r.get::<_, String>(0) != command.work_id
        || r.get::<_, Option<String>>(1) != Some(command.workstream_id.to_string())
        || r.get::<_, Option<i64>>(2) != Some(ownership)
        || r.get::<_, String>(3) != auth.actor_id
        || r.get::<_, String>(4) != auth.client_id
    {
        return Err(PgError::Forbidden);
    }
    let current: i64 = r.get(5);
    if current != version(expected)? || current == i64::MAX || r.get::<_, String>(6) != "active" {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(current)
}

async fn operation(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request: &str,
) -> PgResult<Option<tokio_postgres::Row>> {
    Ok(tx
        .query_opt(
            "SELECT request_hash,result_json,state,
                    (expires_at IS NOT NULL AND expires_at <= clock_timestamp()),
                    CASE WHEN expires_at IS NOT NULL
                         THEN (extract(epoch FROM expires_at) * 1000)::bigint
                         ELSE NULL
                    END
             FROM awr_team.operations
             WHERE tenant_id=$1 AND project_id=$2
               AND actor_id=$3 AND client_id=$4 AND request_id=$5",
            &[&tenant, &project, &auth.actor_id, &auth.client_id, &request],
        )
        .await?)
}

fn check_receipt_scope(result: &Value, work: &str, stream: &str) -> PgResult<()> {
    if result["protocol"] != RECEIPT_PROTOCOL
        || result["work_id"] != work
        || result["workstream_id"] != stream
    {
        return Err(PgError::Forbidden);
    }
    Ok(())
}

fn expired_inspect_response(request: &str, expired_at_unix_ms: i64) -> Value {
    json!({
        "state": "expired",
        "request_id": request,
        "expired_at_unix_ms": expired_at_unix_ms,
        "retry": "manual_verification_required",
        "action_guidance": {
            "when": "The stored receipt has passed its retention expiry window.",
            "because": "Expired receipts cannot establish whether a blind replay is still safe.",
            "action": "Verify the current authoritative project or work state manually (for example via work.prepare, work.snapshot, or updates.list) instead of replaying blindly.",
            "recheck_on": "Manual inspection of current authoritative state."
        }
    })
}

fn unknown_inspect_response(request: &str) -> Value {
    // Absence is not proof that a timed-out concurrent command cannot commit.
    json!({
        "state": "unknown",
        "request_id": request,
        "retry": "conditional",
        "action_guidance": {
            "when": "The original response is missing or uncertain; a known rejection does not qualify.",
            "because": "No committed receipt is visible, but an in-flight command may still commit.",
            "action": "Retry only the same request_id and payload. For an explicit input rejection, inspect current state and correct the request instead. Never repeat external effects.",
            "recheck_on": "Original command result, contract or authority changes."
        }
    })
}

pub(crate) async fn inspect(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request: &str,
    work: &str,
    stream: &str,
    ownership: i64,
) -> PgResult<Value> {
    if let Some(row) = operation(tx, tenant, project, auth, request).await? {
        if row.get::<_, String>(2) != "committed" {
            return Err(PgError::Forbidden);
        }
        let receipt: Value = row.get(1);
        check_receipt_scope(&receipt, work, stream)?;
        let expired: bool = row.get(3);
        if expired {
            let expired_at_unix_ms = row.get::<_, Option<i64>>(4).unwrap_or(0);
            return Ok(expired_inspect_response(request, expired_at_unix_ms));
        }
        let epoch_matches_current = receipt["coordinator_epoch"] == auth.epoch;
        let ownership_matches_current = receipt["ownership_version"] == ownership.to_string();
        return Ok(json!({
            "state": "committed",
            "receipt": receipt,
            "epoch_matches_current": epoch_matches_current,
            "ownership_matches_current": ownership_matches_current,
            "replayable_by_caller": true
        }));
    }
    // Same-member cross-client minimal inspection: only when the authenticated
    // caller resolves to an active verified person_id and already holds live read
    // authority on the workstream. Never disclose private payloads or cross-person rows.
    if let Some(person_id) =
        crate::delegation_auth::resolve_verified_person_id(tx, tenant, project, auth).await?
    {
        if let Some(row) = tx
            .query_opt(
                "SELECT op, committed_project_revision, result_json,
                        (expires_at IS NOT NULL AND expires_at <= clock_timestamp()),
                        CASE WHEN expires_at IS NOT NULL
                             THEN (extract(epoch FROM expires_at) * 1000)::bigint
                             ELSE NULL
                        END
                 FROM awr_team.operations
                 WHERE tenant_id=$1 AND project_id=$2
                   AND author_person_id=$3 AND request_id=$4
                   AND state='committed'
                   AND result_json->>'protocol'=$5
                   AND result_json->>'work_id'=$6
                   AND result_json->>'workstream_id'=$7
                 ORDER BY created_at DESC, id DESC
                 LIMIT 1",
                &[
                    &tenant,
                    &project,
                    &person_id,
                    &request,
                    &RECEIPT_PROTOCOL,
                    &work,
                    &stream,
                ],
            )
            .await?
        {
            let expired: bool = row.get(3);
            if expired {
                let expired_at_unix_ms = row.get::<_, Option<i64>>(4).unwrap_or(0);
                return Ok(expired_inspect_response(request, expired_at_unix_ms));
            }
            let op: String = row.get(0);
            let committed_project_revision: Option<i64> = row.get(1);
            let result: Value = row.get(2);
            let epoch_matches_current = result["coordinator_epoch"] == auth.epoch;
            let ownership_matches_current = result["ownership_version"] == ownership.to_string();
            return Ok(json!({
                "state": "committed_by_other_client",
                "request_id": request,
                "op": op,
                "work_id": work,
                "committed_project_revision": committed_project_revision.map(|r| r.to_string()),
                "epoch_matches_current": epoch_matches_current,
                "ownership_matches_current": ownership_matches_current,
                "replayable_by_caller": false
            }));
        }
    }
    Ok(unknown_inspect_response(request))
}

/// Inspect a project-level command receipt (such as `update.record`) without a
/// `work_id` selector. Strictly confined to the originating `(actor_id, client_id)`
/// and refuses work-scoped receipts so omitting `work_id` cannot bypass work auth.
pub(crate) async fn inspect_project_command(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    request: &str,
) -> PgResult<Value> {
    if let Some(row) = operation(tx, tenant, project, auth, request).await? {
        if row.get::<_, String>(2) != "committed" {
            return Err(PgError::Forbidden);
        }
        let receipt: Value = row.get(1);
        let is_project_command = receipt["protocol"] == PROJECT_UPDATE_PROTOCOL
            || (receipt["protocol"] == RECEIPT_PROTOCOL
                && receipt
                    .get("work_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .is_empty());
        if !is_project_command {
            return Err(PgError::Forbidden);
        }
        let expired: bool = row.get(3);
        if expired {
            let expired_at_unix_ms = row.get::<_, Option<i64>>(4).unwrap_or(0);
            return Ok(expired_inspect_response(request, expired_at_unix_ms));
        }
        let epoch_matches_current = receipt
            .get("coordinator_epoch")
            .and_then(Value::as_str)
            .map(|epoch| epoch == auth.epoch)
            .unwrap_or(true);
        return Ok(json!({
            "state": "committed",
            "receipt": receipt,
            "epoch_matches_current": epoch_matches_current,
            "ownership_matches_current": true,
            "replayable_by_caller": true
        }));
    }
    Ok(unknown_inspect_response(request))
}

#[cfg(test)]
mod freeze_policy_tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn write_freeze_classification_exhaustively_partitions_commands() {
        let all: BTreeSet<&str> = COMMANDS.iter().copied().collect();
        let blocked: BTreeSet<&str> = FREEZE_BLOCKED_OPS.iter().copied().collect();
        let exempt: BTreeSet<&str> = FREEZE_EXEMPT_OPS.iter().copied().collect();
        assert!(
            blocked.is_disjoint(&exempt),
            "ops must not be both blocked and exempt: {:?}",
            blocked.intersection(&exempt).collect::<Vec<_>>()
        );
        let union: BTreeSet<&str> = blocked.union(&exempt).copied().collect();
        assert_eq!(
            all,
            union,
            "write-freeze policy must classify every command in COMMANDS (missing={:?}, extra={:?})",
            all.difference(&union).collect::<Vec<_>>(),
            union.difference(&all).collect::<Vec<_>>(),
        );
        assert!(command_blocked_by_write_freeze("claim.acquire"));
        assert!(command_blocked_by_write_freeze("task.claim_available"));
        assert!(command_blocked_by_write_freeze("execution.start"));
        assert!(command_blocked_by_write_freeze("handoff.accept"));
        assert!(command_blocked_by_write_freeze("work.complete"));
        assert!(command_blocked_by_write_freeze("delivery.export.publish"));
        assert!(command_blocked_by_write_freeze("delivery.release.record"));
        assert!(!command_blocked_by_write_freeze("session.checkpoint"));
        assert!(!command_blocked_by_write_freeze("session.end"));
        assert!(!command_blocked_by_write_freeze("claim.release"));
        assert!(!command_blocked_by_write_freeze("execution.cancel"));
        assert!(!command_blocked_by_write_freeze("execution.reconcile"));
        assert!(!command_blocked_by_write_freeze("delivery.export.revoke"));
        assert!(!command_blocked_by_write_freeze(
            "delivery.release.rollback"
        ));
        assert!(!command_blocked_by_write_freeze("lesson.revoke"));
        assert!(!command_blocked_by_write_freeze("lesson.adopt"));
        assert!(!command_blocked_by_write_freeze("lesson.adjust"));
        // Fail-closed default for unknown future operations.
        assert!(command_blocked_by_write_freeze("unknown.future.mutation"));
    }
}
