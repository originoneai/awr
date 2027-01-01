//! High-level Agent workflow facade commands (`AWR-TGA-005`).
//!
//! Wraps multi-step atomic Team query/command sequences (`work.prepare`, `session.start`,
//! `claim.acquire`, `session.checkpoint`, `delivery.*`, `review.decide`, `handoff.propose`,
//! `work.recovery`) behind intent-level CLI commands while preserving all underlying
//! optimistic-concurrency preconditions and audit trails.

use super::binding::{TeamBinding, load_project_binding, open_companion, workstation_id};
use super::client::{OutboxContext, TeamClient};
use super::{print_value, resolve_team_client};
use crate::cli_failure::{CliFailure, CliResult};
use crate::git_hooks::git_head_sha;
use crate::remote::remote_name;
use awr_core::{Error, Id, now_millis};
use awr_store::{CompanionClientBinding, LocalCompanionStore};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

const DEFAULT_CLAIM_TTL_SECONDS: i32 = 3600;

pub const PROGRESS_PHASES: &[&str] = &[
    "starting",
    "implementing",
    "testing",
    "waiting_user",
    "blocked",
    "ready_for_review",
    "waiting_dependency",
    "reviewing",
    "reworking",
    "integrating",
    "delivered",
];

pub(crate) fn parse_progress_phase(raw: &str) -> std::result::Result<String, String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if PROGRESS_PHASES.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(format!(
            "unsupported phase `{raw}`; expected one of: {}",
            PROGRESS_PHASES.join(", ")
        ))
    }
}

pub(crate) fn infer_checkpoint_phase(summary: &str, next_action: &str) -> &'static str {
    let text = summary.trim().to_ascii_lowercase();
    let _ = next_action;
    if ["blocked", "blocker:", "stuck", "cannot proceed"]
        .iter()
        .any(|m| text.contains(m))
    {
        "blocked"
    } else if [
        "waiting_user",
        "waiting on user",
        "awaiting user",
        "need user",
    ]
    .iter()
    .any(|m| text.contains(m))
    {
        "waiting_user"
    } else if [
        "waiting_dependency",
        "waiting on dependency",
        "awaiting dependency",
    ]
    .iter()
    .any(|m| text.contains(m))
    {
        "waiting_dependency"
    } else if [
        "ready for review",
        "ready_for_review",
        "submitted for review",
    ]
    .iter()
    .any(|m| text.contains(m))
    {
        "ready_for_review"
    } else if ["verifying", "verification", "running tests", "testing"]
        .iter()
        .any(|m| text.contains(m))
    {
        "testing"
    } else {
        "implementing"
    }
}

pub(crate) fn detected_client_info(host_client: Option<&str>) -> Value {
    let client_key = host_client.unwrap_or("generic");
    awr_runtime::host_adapter::probe_host_capabilities(client_key)
        .to_client_info(env!("CARGO_PKG_VERSION"))
}

#[derive(Debug, Args)]
pub struct PickupArgs {
    /// Optional task. Otherwise check this client’s sessions, owned work, assignments, then the pool.
    pub work: Option<String>,
    /// Optional workstream ULID (falls back to .awr/team-binding.json workstream_id).
    #[arg(long)]
    pub workstream: Option<String>,
    /// Optional local client name to bind in .awr/local-companion.db after pickup.
    #[arg(long, requires = "external_session")]
    pub client: Option<String>,
    /// Optional local external session ID to bind in .awr/local-companion.db after pickup.
    #[arg(long, requires = "client")]
    pub external_session: Option<String>,
    /// Stable request ID prefix for idempotent Team submission.
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Preview the resolved pickup plan and command payloads without writing to the Team service.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct SyncCheckpointArgs {
    /// Target Team work ID.
    #[arg(long)]
    pub work: String,
    /// Remote Team session ID to checkpoint.
    #[arg(long)]
    pub session: String,
    /// Progress summary for the checkpoint.
    #[arg(long)]
    pub summary: String,
    /// Concrete next action for continuing this work.
    #[arg(long)]
    pub next_action: String,
    /// Open loops to retain; repeat for multiple entries.
    #[arg(long)]
    pub open_loop: Vec<String>,
    /// Explicitly clear previously reported open items. Omission retains them.
    #[arg(long, conflicts_with = "open_loop")]
    pub clear_open_loops: bool,
    /// Optional declared progress phase (e.g. implementing, testing, blocked, ready_for_review).
    #[arg(long, value_parser = parse_progress_phase)]
    pub phase: Option<String>,
    /// Optional coding-agent host name for client_info capability probing.
    #[arg(long)]
    pub client: Option<String>,
    /// Optional workstream ULID.
    #[arg(long)]
    pub workstream: Option<String>,
    /// Stable request ID for idempotent Team submission.
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Preview the resolved checkpoint payload without writing to the Team service.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct SubmitDeliveryArgs {
    /// Target Team work ID.
    #[arg(long)]
    pub work: String,
    /// Active remote Team session ID.
    #[arg(long)]
    pub session: String,
    /// Pull request URL to register and submit for review.
    #[arg(long)]
    pub pr_url: String,
    /// Optional delivery summary included with evidence and the review request.
    #[arg(long)]
    pub summary: Option<String>,
    /// Optional repository slug (e.g. `owner/repo`); inferred from `--pr-url` when omitted.
    #[arg(long)]
    pub repository: Option<String>,
    /// Optional pull request number; inferred from `--pr-url` when omitted.
    #[arg(long)]
    pub pr_number: Option<i32>,
    /// Optional 40-char lowercase Git commit SHA; inferred from local `git rev-parse HEAD` when omitted.
    #[arg(long)]
    pub head_sha: Option<String>,
    /// Optional existing Team evidence ID; when omitted, submits delivery evidence automatically.
    #[arg(long)]
    pub evidence_id: Option<String>,
    /// Optional workstream ULID.
    #[arg(long)]
    pub workstream: Option<String>,
    /// Stable request ID prefix for idempotent Team submission.
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Preview the PR registration, evidence, and review-request payloads without writing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ReviewDecisionArg {
    Approve,
    Return,
}

impl ReviewDecisionArg {
    fn as_wire(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Return => "reject",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HandoffKindArg {
    Execution,
    Responsibility,
}

impl HandoffKindArg {
    fn as_wire(self) -> &'static str {
        match self {
            Self::Execution => "execution",
            Self::Responsibility => "responsibility",
        }
    }
}

#[derive(Debug, Args)]
pub struct ReviewArgs {
    /// Target Team work ID.
    #[arg(long)]
    pub work: String,
    /// Existing reviewer session. Omit with --review-id to open a review session.
    #[arg(long, required_unless_present = "review_id")]
    pub session: Option<String>,
    /// Review verdict: approve or return.
    #[arg(long, value_enum)]
    pub decision: ReviewDecisionArg,
    /// Concrete review rationale or required rework note.
    #[arg(long)]
    pub note: String,
    /// The exact round you inspected. Required when opening a new session.
    #[arg(long)]
    pub review_id: Option<String>,
    /// Optional workstream ULID.
    #[arg(long)]
    pub workstream: Option<String>,
    /// Stable request ID for idempotent Team submission.
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Preview the review.decide payload without writing to the Team service.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct HandoffArgs {
    /// Target Team work ID.
    #[arg(long)]
    pub work: String,
    /// Current active remote Team session ID.
    #[arg(long)]
    pub session: String,
    /// Handoff summary saved into the pre-handoff checkpoint.
    #[arg(long)]
    pub summary: String,
    /// Concrete next action for the successor.
    #[arg(long)]
    pub next_action: String,
    /// Target person ID to propose handoff to (alias `--to-actor`).
    #[arg(long = "to-person", alias = "to-actor")]
    pub to_actor: Option<String>,
    /// Exact display name of one eligible recipient in this project and workstream.
    #[arg(long = "to-name", conflicts_with = "to_actor")]
    pub to_name: Option<String>,
    /// Handoff kind (`execution` or `responsibility`).
    #[arg(long, value_enum, default_value_t = HandoffKindArg::Execution)]
    pub kind: HandoffKindArg,
    /// Optional workstream ULID.
    #[arg(long)]
    pub workstream: Option<String>,
    /// Stable request ID prefix for idempotent Team submission.
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Preview the checkpoint and handoff.propose payloads without writing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct RecoverArgs {
    /// Target Team work ID to diagnose.
    pub work: String,
    /// Optional workstream ULID.
    #[arg(long)]
    pub workstream: Option<String>,
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
}

/// All optimistic-concurrency preconditions returned by `work.prepare` for
/// constructing strict `awr-server` `WorkstreamCommand` envelopes.
#[derive(Debug, Clone)]
pub(crate) struct PreparedWork {
    pub workstream_id: String,
    pub work_id: String,
    pub coordinator_epoch: String,
    pub project_revision: String,
    pub authority_version: String,
    pub ownership_version: String,
    pub contract_hash: String,
    pub context_hash: String,
    pub work_version: String,
}

impl PreparedWork {
    pub(super) fn fetch(
        client: &TeamClient,
        work_id: &str,
        workstream: Option<&str>,
        session_id: Option<&str>,
    ) -> CliResult<Self> {
        let mut query = json!({
            "protocol_version": 1,
            "op": "work.prepare",
            "work_id": work_id,
        });
        if let Some(ws) = workstream {
            query["workstream_id"] = json!(ws);
        }
        if let Some(sid) = session_id {
            query["session_id"] = json!(sid);
        }
        let prepared = client.query_raw(&query)?;
        Self::from_prepare_response(&prepared, work_id, workstream)
    }

    pub(crate) fn from_prepare_response(
        prepared: &Value,
        work_id: &str,
        fallback_workstream: Option<&str>,
    ) -> CliResult<Self> {
        let workstream_id = string_at(prepared, "/workstream_id")
            .or_else(|| fallback_workstream.map(str::to_owned))
            .ok_or_else(|| missing_prepare_field("workstream_id"))?;
        let coordinator_epoch = string_at(prepared, "/coordinator_epoch")
            .ok_or_else(|| missing_prepare_field("coordinator_epoch"))?;
        let project_revision = string_or_u64_at(prepared, "/project_revision")
            .ok_or_else(|| missing_prepare_field("project_revision"))?;
        let authority_version = string_or_u64_at(prepared, "/authority_version")
            .ok_or_else(|| missing_prepare_field("authority_version"))?;
        let ownership_version = string_or_u64_at(prepared, "/data/ownership_version")
            .ok_or_else(|| missing_prepare_field("data.ownership_version"))?;
        let contract_hash = string_at(prepared, "/data/contract_hash")
            .ok_or_else(|| missing_prepare_field("data.contract_hash"))?;
        let context_hash = string_at(prepared, "/data/context_hash")
            .ok_or_else(|| missing_prepare_field("data.context_hash"))?;
        let work_version = string_or_u64_at(prepared, "/data/runtime/work_version")
            .unwrap_or_else(|| "0".to_owned());

        Ok(Self {
            workstream_id,
            work_id: work_id.to_owned(),
            coordinator_epoch,
            project_revision,
            authority_version,
            ownership_version,
            contract_hash,
            context_hash,
            work_version,
        })
    }

    pub(crate) fn build_command(&self, op: &str, request_id: &str, args: Value) -> Value {
        json!({
            "protocol_version": 1,
            "request_id": request_id,
            "op": op,
            "workstream_id": self.workstream_id,
            "work_id": self.work_id,
            "coordinator_epoch": self.coordinator_epoch,
            "expected_project_revision": self.project_revision,
            "expected_authority_version": self.authority_version,
            "expected_ownership_version": self.ownership_version,
            "expected_contract_hash": self.contract_hash,
            "args": args,
        })
    }

    pub(crate) fn advance_revision(&mut self, response: &Value) {
        if let Some(rev) = extract_revision(response) {
            self.project_revision = rev;
        }
    }
}

mod checkpoint_cache;

pub(crate) struct TeamCheckpointInput<'a> {
    pub local: Option<CompanionClientBinding>,
    pub request_id: &'a str,
    pub work_id: &'a str,
    pub session_id: &'a str,
    pub next_action: Option<String>,
    pub open_loops: Option<Vec<String>>,
    pub phase: Option<&'a str>,
    pub host_client: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub artifacts: &'a [(&'a str, &'a str)],
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_checkpoint_args(
    session_id: &str,
    expected_session_version: &str,
    context_hash: &str,
    next_action: &str,
    open_loops: &[String],
    phase: &str,
    summary: &str,
    artifacts: &[(&str, &str)],
    client_info: Value,
) -> Value {
    let summary_text = if summary.trim().is_empty() {
        next_action.trim()
    } else {
        summary.trim()
    };
    let next_action_text = if next_action.trim().is_empty() {
        summary_text
    } else {
        next_action.trim()
    };
    let clean_loops: Vec<&str> = open_loops
        .iter()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .collect();
    let mut progress = json!({
        "phase": phase,
        "summary": summary_text,
    });
    if !artifacts.is_empty() {
        let refs: Vec<Value> = artifacts
            .iter()
            .filter(|(label, reference)| !label.trim().is_empty() && !reference.trim().is_empty())
            .map(|(label, reference)| {
                json!({
                    "label": label.trim(),
                    "reference": reference.trim(),
                })
            })
            .collect();
        if !refs.is_empty() {
            progress["artifacts"] = Value::Array(refs);
        }
    }
    json!({
        "session_id": session_id,
        "expected_session_version": expected_session_version,
        "context_hash": context_hash,
        "next_action": next_action_text,
        "open_loops": clean_loops,
        "client_info": client_info,
        "progress": progress,
    })
}

fn active_session<'a>(
    prepared: &PreparedWork,
    inspected: &'a Value,
    session_id: &str,
) -> awr_core::Result<&'a Value> {
    let data = &inspected["data"];
    let [session] = data["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    else {
        return Err(Error::SourceConflict(
            "Team did not return a unique session. Check --work and --session.".into(),
        ));
    };
    if session["session_id"] != session_id
        || session["state"] != "active"
        || session
            .get("work_id")
            .is_some_and(|id| id != &prepared.work_id)
        || data
            .get("work_id")
            .is_some_and(|id| id != &prepared.work_id)
        || inspected
            .get("workstream_id")
            .is_some_and(|id| id != &prepared.workstream_id)
        || data
            .get("current_contract_hash")
            .is_some_and(|hash| hash != &prepared.contract_hash)
    {
        return Err(Error::SourceConflict(
            "The selected Team session or work contract changed. Refresh the task before publishing.".into(),
        ));
    }
    Ok(session)
}

// Use the very same session version for reading continuity and for the checkpoint write.
// Re-inspecting only to refresh the version would allow an intervening update to be lost.
fn inspect_checkpoint_progress(
    prepared: &PreparedWork,
    inspected: &Value,
    session_id: &str,
    next_action: &mut Option<String>,
    open_loops: &mut Option<Vec<String>>,
) -> awr_core::Result<String> {
    let session = active_session(prepared, inspected, session_id)?;
    let version = &session["session_version"];
    let version = version
        .as_u64()
        .or_else(|| version.as_str()?.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| Error::Storage("Team did not return a valid session version".into()))?;
    let has_checkpoint = !session["checkpoint_id"].is_null()
        || !session["next_action"].is_null()
        || !session["open_loops"].is_null();
    if has_checkpoint && (next_action.is_none() || open_loops.is_none()) {
        if session["contract_matches_current"] != true
            || session["contract_hash"] != prepared.contract_hash
        {
            return Err(Error::SourceConflict(
                "The saved checkpoint does not match the current work contract. Review the task and set the next action and open items before publishing.".into()
            ));
        }
        // Reopening can keep the session and contract while retiring its saved instructions.
        if session["checkpoint_predates_reopen"] == true {
            return Ok(version.to_string());
        }
        if next_action.is_none() {
            let next = session["next_action"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    Error::Storage("The Team checkpoint is missing its next action".into())
                })?;
            *next_action = Some(next.to_owned());
        }
        if open_loops.is_none() {
            let items: Vec<String> = serde_json::from_value(session["open_loops"].clone())
                .map_err(|_| {
                    Error::Storage("The Team checkpoint is missing its open items".into())
                })?;
            if items.iter().any(|item| item.trim().is_empty()) {
                return Err(Error::Storage(
                    "The Team checkpoint contains a blank open item".into(),
                ));
            }
            *open_loops = Some(items);
        }
    }
    Ok(version.to_string())
}

impl TeamCheckpointInput<'_> {
    // Apply local defaults only after checking which delivery they belong to.
    fn local_defaults(&mut self) -> String {
        if let Some(local) = &self.local {
            if self.next_action.is_none() {
                self.next_action = local
                    .next_action
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            if local.open_loops_explicit || !local.open_loops.is_empty() {
                self.open_loops = Some(local.open_loops.clone());
            }
        }
        self.summary
            .map(str::to_owned)
            .or_else(|| self.local.as_ref()?.digest.clone())
            .or_else(|| self.next_action.clone())
            .unwrap_or_else(|| format!("Local companion checkpoint for {}", self.work_id))
    }

    pub(crate) fn preview(&mut self) -> Value {
        let summary = self.local_defaults();
        let pending = "<from current Team checkpoint if available>";
        let next_action = self
            .next_action
            .get_or_insert_with(|| pending.to_owned())
            .clone();
        let phase = self
            .phase
            .unwrap_or_else(|| infer_checkpoint_phase(&summary, &next_action));
        let args = build_checkpoint_args(
            self.session_id,
            "<from session.inspect>",
            "<from work.prepare>",
            &next_action,
            self.open_loops
                .get_or_insert_with(|| vec![pending.to_owned()]),
            phase,
            &summary,
            self.artifacts,
            detected_client_info(self.host_client),
        );
        json!({
            "protocol_version": 1,
            "request_id": self.request_id,
            "op": "session.checkpoint",
            "workstream_id": "<from work.prepare>",
            "work_id": self.work_id,
            "coordinator_epoch": "<from work.prepare>",
            "expected_project_revision": "<from work.prepare>",
            "expected_authority_version": "<from work.prepare>",
            "expected_ownership_version": "<from work.prepare>",
            "expected_contract_hash": "<from work.prepare>",
            "args": args,
        })
    }
}

pub(super) fn submit_team_checkpoint(
    client: &TeamClient,
    input: &mut TeamCheckpointInput<'_>,
    store: &LocalCompanionStore,
    binding: &TeamBinding,
    before_submit: impl FnOnce() -> awr_core::Result<()>,
) -> CliResult<Value> {
    let req_id = input.request_id;
    let work_ref = input.work_id;
    let target_session = input.session_id;
    // Resolve the actual stream from the exact task and session, even when the
    // project's default stream has changed since pickup.
    let prepared = PreparedWork::fetch(client, work_ref, None, Some(target_session))?;
    let inspected = inspect_session(
        client,
        target_session,
        work_ref,
        Some(&prepared.workstream_id),
    )?;
    if let Some(local) = input.local.as_mut() {
        checkpoint_cache::refresh_defaults(
            store,
            binding,
            &prepared,
            &inspected,
            target_session,
            local,
        )?;
    }
    let summary = input.local_defaults();
    let version = inspect_checkpoint_progress(
        &prepared,
        &inspected,
        target_session,
        &mut input.next_action,
        &mut input.open_loops,
    )?;
    let resolved_next = input
        .next_action
        .get_or_insert_with(|| {
            "Check the remaining acceptance criteria before requesting review.".into()
        })
        .clone();
    let phase = input
        .phase
        .unwrap_or_else(|| infer_checkpoint_phase(&summary, &resolved_next));
    let args = build_checkpoint_args(
        target_session,
        &version,
        &prepared.context_hash,
        &resolved_next,
        input.open_loops.get_or_insert_with(Vec::new),
        phase,
        &summary,
        input.artifacts,
        detected_client_info(input.host_client),
    );
    let command = prepared.build_command("session.checkpoint", req_id, args);
    let recovery =
        format!("Check request {req_id} with `awr team command inspect` before retrying.");
    before_submit()?;
    let scoped_outbox = OutboxContext {
        store,
        project_key: &binding.project_key,
        actor_id: binding.actor_id.as_deref(),
        client_id: binding.client_id.as_deref(),
        work_id: work_ref,
        workstream_id: Some(&prepared.workstream_id),
        session_id: Some(target_session),
        semantic_summary: &summary,
    };
    let remote_response = client
        .execute_command_with_outbox(&command, Some(&scoped_outbox))
        .map_err(|mut failure| {
            if let CliFailure::TeamRemote {
                report,
                status: None,
            } = &mut failure
            {
                // A lost response may hide a committed checkpoint.
                report["details"]["request_id"] = json!(req_id);
                report["details"]["work"] = json!(work_ref);
                report["details"]["session_id"] = json!(target_session);
                report["details"]["next_action"] = json!(recovery);
            }
            failure
        })?;
    let receipt = remote_response.get("receipt").unwrap_or(&remote_response);
    if remote_response["ok"] == false
        || receipt["ok"] == false
        || receipt["op"] != "session.checkpoint"
        || receipt["request_id"] != req_id
        || receipt["data"]["session_id"] != target_session
        || receipt["data"]
            .get("state")
            .is_some_and(|state| state != "active")
        || receipt.get("work_id").is_some_and(|id| id != work_ref)
    {
        let _ = store.mark_outbox_manual_check(
            req_id,
            "Team checkpoint receipt did not match expected request/session",
        );
        return Err(CliFailure::client(
            "TeamResponseInvalid",
            "Team did not confirm this progress update. Check the request before retrying.",
            json!({"request_id": req_id, "work": work_ref, "session_id": target_session, "next_action": recovery}),
        ));
    }
    Ok(remote_response)
}

fn can_continue_execution(r: &Value) -> bool {
    if r["current_executor_matches_client"] != true {
        return false;
    }
    match r["relation"].as_str() {
        Some("owned_by_me") => true,
        Some("executing_for_other") => {
            let (Some(member), Some(owner)) = (r["member_person_id"].as_str(), r["owner"].as_str())
            else {
                return false;
            };
            !member.trim().is_empty()
                && !owner.trim().is_empty()
                && owner != member
                && r["current_executor"]["person_id"] == member
                && r["pending"].is_null()
        }
        _ => false,
    }
}

fn valid_execution_path(path: &str) -> bool {
    path.len() <= 4096
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

mod git_submission;
mod pickup;
mod report;
mod start;
pub use git_submission::{SubmitGitArgs, run_submit_git};
pub use pickup::run_pickup;
pub(super) use report::confirm_receipt as confirm_execution_report;
pub use report::{ExecutionReportArgs, run_execution_report};
pub use start::{ExecutionStartArgs, run_execution_start};

pub fn run_sync_checkpoint(
    project: &Path,
    args: &SyncCheckpointArgs,
    json_output: bool,
) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = &args.workstream;
    let binding = if args.remote.is_none() {
        load_project_binding(&root)?
    } else {
        None
    };
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;
    let prepared = PreparedWork::fetch(
        &client,
        &args.work,
        workstream.as_deref(),
        Some(&args.session),
    )?;
    let inspected = inspect_session(
        &client,
        &args.session,
        &args.work,
        Some(&prepared.workstream_id),
    )?;
    let mut open_loops =
        (args.clear_open_loops || !args.open_loop.is_empty()).then(|| args.open_loop.clone());
    let session_version = inspect_checkpoint_progress(
        &prepared,
        &inspected,
        &args.session,
        &mut Some(args.next_action.clone()),
        &mut open_loops,
    )?;
    let req_id = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("sync-ckpt-{}", Id::new()));
    let phase = args
        .phase
        .as_deref()
        .unwrap_or_else(|| infer_checkpoint_phase(&args.summary, &args.next_action));
    let cmd = prepared.build_command(
        "session.checkpoint",
        &req_id,
        build_checkpoint_args(
            &args.session,
            &session_version,
            &prepared.context_hash,
            &args.next_action,
            open_loops.as_deref().unwrap_or_default(),
            phase,
            &args.summary,
            &[],
            detected_client_info(args.client.as_deref()),
        ),
    );

    if args.dry_run {
        print_value(
            &json!({"ok": true, "dry_run": true, "payload": cmd}),
            json_output,
        );
        return Ok(());
    }
    let response = if let Some(b) = &binding {
        let store = open_companion(&root, Some(b))?;
        let ws_id = workstation_id(&root);
        let _ = store.set_meta("workstation_id", &ws_id);
        let _ = store.set_meta(&format!("session_workstation:{}", args.session), &ws_id);
        let ctx = OutboxContext {
            store: &store,
            project_key: &b.project_key,
            actor_id: b.actor_id.as_deref(),
            client_id: b.client_id.as_deref(),
            work_id: &args.work,
            workstream_id: Some(&prepared.workstream_id),
            session_id: Some(&args.session),
            semantic_summary: &args.summary,
        };
        client.execute_command_with_outbox(&cmd, Some(&ctx))?
    } else {
        client.execute_command_with_outbox(&cmd, None)?
    };
    print_value(
        &json!({"ok": true, "request_id": req_id, "phase": phase, "remote_response": response}),
        json_output,
    );
    Ok(())
}

// Registering a PR supersedes the previous active registration. Check the
// delivery requirements before that first write, including for a preview.
fn prepare_pr_delivery(
    client: &TeamClient,
    args: &SubmitDeliveryArgs,
    head: &str,
) -> CliResult<PreparedWork> {
    let mut query = json!({"protocol_version":1,"op":"work.prepare","work_id":args.work,"session_id":args.session});
    if let Some(stream) = &args.workstream {
        query["workstream_id"] = json!(stream);
    }
    let current = client.query_raw(&query)?;
    let prepared = PreparedWork::from_prepare_response(&current, &args.work, None)?;
    let changed = || {
        Error::SourceConflict("Could not confirm the current delivery requirements. Refresh the task before registering a pull request.".into())
    };
    if current["protocol_version"] != 1
        || current["data"]["work_id"] != args.work
        || args
            .workstream
            .as_ref()
            .is_some_and(|ws| ws != &prepared.workstream_id)
    {
        return Err(changed().into());
    }
    let inspect = |op: &str, evidence: Option<&str>| -> CliResult<Value> {
        let mut query = json!({"protocol_version":1,"op":op,"work_id":args.work,"workstream_id":prepared.workstream_id});
        if let Some(id) = evidence {
            query["evidence_id"] = json!(id);
        }
        let result = client.query_raw(&query)?;
        if result["protocol_version"] != 1
            || result["workstream_id"] != prepared.workstream_id
            || result["project_revision"] != prepared.project_revision
            || result["coordinator_epoch"] != prepared.coordinator_epoch
        {
            return Err(changed().into());
        }
        Ok(result)
    };
    let neutral = inspect("delivery.neutral.inspect", None)?;
    let facts = &neutral["data"];
    if facts["work_id"] != args.work || facts["workstream_id"] != prepared.workstream_id {
        return Err(changed().into());
    }
    let required = facts["submission"]["delivery_required"]
        .as_bool()
        .ok_or_else(changed)?;
    let simulated = current["data"]["published_contract"]["completion_policy"]
        == awr_team::ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY;
    if !required && !simulated && args.evidence_id.is_none() {
        return Ok(prepared);
    }
    if required {
        let revision = &facts["candidate"]["binding"]["source_revision"];
        let connectors = facts["connectors"].as_array().ok_or_else(changed)?;
        let relevant = connectors.iter().filter(|c| {
            c["enabled"] == true
                && c["current_epoch"] == true
                && (revision["resource"].is_null() || c["resource"] == revision["resource"])
        });
        if relevant.clone().any(|c| c["provider"] == "local_git")
            && !relevant.clone().any(|c| {
                matches!(
                    c["provider"].as_str(),
                    Some("github" | "gitlab" | "gitea" | "forgejo")
                )
            })
        {
            return Err(Error::RuleViolation("This task uses local Git. No pull request was registered. Use `awr team submit-git --help` to submit the published commit and its files for review.".into()).into());
        }
        if facts["connectors_truncated"] != false
            || facts["selected_current"] != true
            || (revision["format"] == "git_sha1" && revision["value"] != head)
        {
            return Err(Error::RuleViolation("Select the current delivery candidate for this revision and submit its files before requesting PR review. Check delivery.submission.describe for this task.".into()).into());
        }
    }
    let id = args.evidence_id.as_deref().filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        Error::RuleViolation("This task requires bound evidence. Submit the actual evidence first, then use --evidence-id with the pull request.".into())
    })?;
    let inspected = inspect("evidence.inspect", Some(id))?;
    let evidence = &inspected["data"]["evidence"];
    if evidence["evidence_id"] != id
        || evidence["work_id"] != args.work
        || evidence["status"] != "active"
        || evidence["contract_hash"] != prepared.contract_hash
        || (simulated && !evidence["execution_id"].is_string())
    {
        return Err(Error::RuleViolation("Supply current evidence for this task and its execution before registering a pull request.".into()).into());
    }
    // The work-level submission may describe a different, newer evidence ID.
    let submission = &evidence["submission"];
    if (required || evidence.get("submission").is_some())
        && (submission["candidate_current"] != true || submission["inspectable"] != true)
    {
        return Err(Error::RuleViolation("No pull request was registered. Team could not verify the selected version and files for this evidence. Use --evidence-id from the current delivery on a Team server that supports this check.".into()).into());
    }
    Ok(prepared)
}

pub fn run_submit_delivery(
    project: &Path,
    args: &SubmitDeliveryArgs,
    json_output: bool,
) -> CliResult<()> {
    let root = canonical_root(project);
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

    let parsed_pr = parse_pr_url(&args.pr_url);
    let repository = args
        .repository
        .clone()
        .or_else(|| parsed_pr.as_ref().map(|(repo, _)| repo.clone()))
        .ok_or_else(|| {
            Error::InvalidInput(
                "could not infer repository from --pr-url; pass --repository <owner/repo>".into(),
            )
        })?;
    let pr_number = args
        .pr_number
        .or_else(|| parsed_pr.map(|(_, num)| num))
        .ok_or_else(|| {
            Error::InvalidInput(
                "could not infer PR number from --pr-url; pass --pr-number <N>".into(),
            )
        })?;
    if pr_number <= 0 {
        return Err(Error::InvalidInput("--pr-number must be positive".into()).into());
    }
    let head_sha = args
        .head_sha
        .clone()
        .or_else(|| git_head_sha(&root))
        .map(|sha| sha.trim().to_ascii_lowercase())
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            Error::InvalidInput(
                "40-character lowercase Git commit SHA required; pass --head-sha <SHA> or run inside a Git repository".into(),
            )
        })?;
    let summary = args
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Ready for independent review");
    let observed_at = rfc3339_now_utc();

    let mut prepared = prepare_pr_delivery(&client, args, &head_sha)?;
    let mut session_version = fetch_session_version(
        &client,
        &args.work,
        &args.session,
        Some(&prepared.workstream_id),
    )?;
    let req_prefix = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("submit-{}", Id::new()));

    let register_cmd = prepared.build_command(
        "delivery.register_pr",
        &format!("{req_prefix}-pr"),
        json!({
            "session_id": args.session,
            "expected_session_version": session_version,
            "repository": repository,
            "pr_number": pr_number,
            "pr_url": args.pr_url,
            "head_sha": head_sha,
            "fact_source": "operator_recorded_observation",
            "observed_at": observed_at,
            "gh_submitted": true,
        }),
    );

    let evidence_cmd = if args.evidence_id.is_none() {
        Some(prepared.build_command(
            "evidence.submit",
            &format!("{req_prefix}-evidence"),
            json!({
                "session_id": args.session,
                "expected_session_version": session_version,
                "payload": {
                    "pr_url": args.pr_url,
                    "repository": repository,
                    "pr_number": pr_number,
                    "head_sha": head_sha,
                    "summary": summary,
                },
                "artifact_text": format!("PR {repository}#{pr_number} ({head_sha}): {summary}"),
                "dirty_tree": false,
            }),
        ))
    } else {
        None
    };

    if args.dry_run {
        let mut planned = vec![register_cmd];
        if let Some(ev_cmd) = evidence_cmd {
            planned.push(ev_cmd);
        }
        planned.push(prepared.build_command(
            "delivery.submit_and_request_review",
            &format!("{req_prefix}-review"),
            json!({
                "session_id": args.session,
                "expected_session_version": session_version,
                "evidence_id": args.evidence_id.as_deref().unwrap_or("<from evidence.submit response>"),
            }),
        ));
        print_value(
            &json!({
                "ok": true,
                "dry_run": true,
                "planned_commands": planned,
            }),
            json_output,
        );
        return Ok(());
    }

    let pr_resp = client.command_raw(&register_cmd)?;
    prepared.advance_revision(&pr_resp);
    if let Some(next_ver) = extract_session_version(&pr_resp, Some(&args.session)) {
        session_version = next_ver;
    }

    let (evidence_id, evidence_resp) = match &args.evidence_id {
        Some(existing) => (existing.clone(), Value::Null),
        None => {
            let mut ev_cmd = evidence_cmd.expect("evidence command built when evidence_id absent");
            ev_cmd["expected_project_revision"] = json!(prepared.project_revision);
            ev_cmd["args"]["expected_session_version"] = json!(session_version);
            let resp = client.command_raw(&ev_cmd)?;
            prepared.advance_revision(&resp);
            if let Some(next_ver) = extract_session_version(&resp, Some(&args.session)) {
                session_version = next_ver;
            }
            let eid = resp
                .pointer("/receipt/data/evidence_id")
                .or_else(|| resp.pointer("/data/evidence_id"))
                .or_else(|| resp.get("evidence_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| {
                    Error::Storage(
                        "evidence.submit response did not include receipt.data.evidence_id".into(),
                    )
                })?;
            (eid, resp)
        }
    };

    let review_cmd = prepared.build_command(
        "delivery.submit_and_request_review",
        &format!("{req_prefix}-review"),
        json!({
            "session_id": args.session,
            "expected_session_version": session_version,
            "evidence_id": evidence_id,
        }),
    );
    let review_resp = client.command_raw(&review_cmd)?;
    print_value(
        &json!({
            "ok": true,
            "evidence_id": evidence_id,
            "pr_registration": pr_resp,
            "evidence_submission": evidence_resp,
            "review_request": review_resp,
        }),
        json_output,
    );
    Ok(())
}

fn review_changed() -> Error {
    Error::SourceConflict("Refresh the open review, check your permissions and inspect your sessions with `awr team work next`. If a session already exists, use --session with its ID.".into())
}

fn review_evidence_available(work: &PreparedWork, review: &Value) -> bool {
    let submission = &review["submission"];
    if submission["inspectable"] == true {
        return true;
    }
    // Report-only rounds have no candidate manifest. Require the server's
    // exact, readable evidence binding for this round and current contract.
    let provenance = &review["evidence_provenance"];
    let inspection = &provenance["evidence_inspection"];
    let query = &inspection["query"];
    submission["inspectable"] == false
        && submission["delivery_required"] == false
        && submission["reason"] == "legacy_evidence_review"
        && provenance["binding_status"] == "exact"
        && provenance["review_contract_matches_current"] == true
        && provenance["execution_consistency"]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty() && reason != "evidence_digest_mismatch")
        && inspection["available"] == true
        && query["protocol_version"] == 1
        && query["op"] == "evidence.inspect"
        && query["work_id"] == work.work_id
        && query["workstream_id"] == work.workstream_id
        && query["evidence_id"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty())
        && query["evidence_id"] == review["evidence_id"]
}

fn review_session_start(
    client: &TeamClient,
    work: &PreparedWork,
    round: &str,
    request: &str,
    note: &str,
) -> CliResult<Value> {
    use sha2::{Digest, Sha256};
    if note.trim().is_empty() || note.len() > 4096 || round.trim().is_empty() {
        return Err(Error::InvalidInput(
            "Supply the reviewed round and a concrete note up to 4096 bytes.".into(),
        )
        .into());
    }
    // Never claim the author's task or borrow an active conversation.
    let next = client.query_raw(&json!({"protocol_version":1,"op":"work.next","limit":100}))?;
    crate::team::output::validate("work.next", &next)?;
    let data = &next["data"];
    let identity = &data["identity"];
    if next["project_revision"] != work.project_revision
        || data["resume_truncated"] != false
        || !identity["membership_action_ceiling"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "review.decide"))
        || data["resume"].as_array().is_none_or(|rows| {
            rows.iter().any(|r| {
                r["prior_work_pending"] != false
                    || (r["work_id"] == work.work_id && r["workstream_id"] == work.workstream_id)
            })
        })
    {
        return Err(review_changed().into());
    }
    let inspected = client.query_raw(
        &json!({"protocol_version":1,"op":"review.inspect","work_id":work.work_id,
        "workstream_id":work.workstream_id,"review_round_id":round}),
    )?;
    let review = &inspected["data"]["review"];
    if inspected["project_revision"] != work.project_revision
        || review["work_id"] != work.work_id
        || review["contract_hash"] != work.contract_hash
        || review["round_id"] != round
        || review["state"] != "open"
        || review["author_actor_id"] == identity["actor_id"]
        || review["author_person_id"] == identity["person_id"]
        || !review_evidence_available(work, review)
    {
        return Err(review_changed().into());
    }
    let id = format!("review-{:x}", Sha256::digest(round.as_bytes()));
    Ok(work.build_command(
        "session.start",
        &format!("{request}-session"),
        json!({"conversation_id":id,"client_info":detected_client_info(None)}),
    ))
}

pub fn run_review(project: &Path, args: &ReviewArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = &args.workstream;
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

    let mut prepared = PreparedWork::fetch(
        &client,
        &args.work,
        workstream.as_deref(),
        args.session.as_deref(),
    )?;
    let req_id = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("review-{}", Id::new()));
    let sid = if let Some(session) = &args.session {
        session.clone()
    } else {
        let round = args.review_id.as_deref().ok_or_else(|| {
            Error::InvalidInput("Supply the reviewed round with --review-id.".into())
        })?;
        let command = review_session_start(&client, &prepared, round, &req_id, &args.note)?;
        if args.dry_run {
            print_value(
                &json!({"ok":true,"dry_run":true,"next_request":command,"round_id":round,"decision":args.decision.as_wire()}),
                json_output,
            );
            return Ok(());
        }
        let response = pickup::confirm(&client, &command, None)?;
        let sid = extract_session_id(&response).ok_or_else(review_changed)?;
        let current = PreparedWork::fetch(
            &client,
            &args.work,
            Some(&prepared.workstream_id),
            Some(&sid),
        )?;
        if current.contract_hash != prepared.contract_hash
            || current.authority_version != prepared.authority_version
            || current.coordinator_epoch != prepared.coordinator_epoch
            || current.ownership_version != prepared.ownership_version
            || current.workstream_id != prepared.workstream_id
            || extract_revision(&response).as_ref() != Some(&current.project_revision)
        {
            return Err(review_changed().into());
        }
        prepared = current;
        sid
    };
    let inspected = inspect_session(&client, &sid, &args.work, Some(&prepared.workstream_id))?;
    if inspected["project_revision"] != prepared.project_revision {
        return Err(review_changed().into());
    }
    let session_version = string_or_u64_at(
        active_session(&prepared, &inspected, &sid)?,
        "/session_version",
    )
    .ok_or_else(review_changed)?;
    let round_id = match &args.review_id {
        Some(id) => id.clone(),
        None => discover_open_review_round(&client, &args.work, &prepared.workstream_id)?,
    };
    let cmd = prepared.build_command(
        "review.decide",
        &req_id,
        json!({
            "session_id": sid,
            "expected_session_version": session_version,
            "round_id": round_id,
            "decision": args.decision.as_wire(),
            "reason": args.note,
        }),
    );

    if args.dry_run {
        print_value(
            &json!({"ok": true, "dry_run": true, "payload": cmd}),
            json_output,
        );
        return Ok(());
    }
    let response = client.command_raw(&cmd)?;
    let receipt = &response["receipt"];
    if response["ok"] == false
        || receipt["ok"] == false
        || receipt["op"] != "review.decide"
        || receipt["request_id"] != req_id
        || receipt["work_id"] != args.work
        || receipt["contract_hash"] != prepared.contract_hash
        || receipt["data"]["round_id"] != round_id
        || receipt["data"]["decision"] != args.decision.as_wire()
        || string_at(receipt, "/data/decision_id").is_none()
    {
        return Err(CliFailure::client(
            "ReviewUnconfirmed",
            "Inspect the original request before retrying.",
            json!({"request_id":req_id,"session_id":sid}),
        ));
    }
    print_value(
        &json!({"ok": true, "request_id": req_id, "session_id":sid,"round_id": round_id, "remote_response": response}),
        json_output,
    );
    Ok(())
}

pub fn run_handoff(project: &Path, args: &HandoffArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = &args.workstream;
    let (selector, target) = match (args.to_actor.as_deref(), args.to_name.as_deref()) {
        (Some(id), None) if !id.trim().is_empty() => ("to_person_id", id.trim()),
        (None, Some(name))
            if !name.trim().is_empty()
                && name.len() <= 512
                && !name.chars().any(char::is_control) =>
        {
            ("to_person_name", name)
        }
        _ => {
            return Err(Error::InvalidInput(
                "provide an exact --to-name or a known --to-person ID for the handoff".into(),
            )
            .into());
        }
    };
    let binding = if args.remote.is_none() {
        load_project_binding(&root)?
    } else {
        None
    };
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

    let mut prepared = PreparedWork::fetch(
        &client,
        &args.work,
        workstream.as_deref(),
        Some(&args.session),
    )?;
    let inspected = inspect_session(
        &client,
        &args.session,
        &args.work,
        Some(&prepared.workstream_id),
    )?;
    let mut open_loops = None;
    let session_version = inspect_checkpoint_progress(
        &prepared,
        &inspected,
        &args.session,
        &mut Some(args.next_action.clone()),
        &mut open_loops,
    )?;
    let req_prefix = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("handoff-{}", Id::new()));
    let handoff_id = format!("HO-{}", Id::new());

    let ckpt_cmd = prepared.build_command(
        "session.checkpoint",
        &format!("{req_prefix}-ckpt"),
        build_checkpoint_args(
            &args.session,
            &session_version,
            &prepared.context_hash,
            &args.next_action,
            open_loops.as_deref().unwrap_or_default(),
            infer_checkpoint_phase(&args.summary, &args.next_action),
            &args.summary,
            &[],
            detected_client_info(None),
        ),
    );
    let next_ver_estimate = increment_version(&session_version);

    if args.dry_run {
        let planned_handoff = prepared.build_command(
            "handoff.propose",
            &format!("{req_prefix}-propose"),
            json!({
                "session_id": args.session,
                "expected_session_version": next_ver_estimate,
                "handoff_id": handoff_id,
                "kind": args.kind.as_wire(),
                (selector): target,
            }),
        );
        print_value(
            &json!({
                "ok": true,
                "dry_run": true,
                "planned_commands": [ckpt_cmd, planned_handoff],
            }),
            json_output,
        );
        return Ok(());
    }

    let companion = binding
        .as_ref()
        .map(|b| open_companion(&root, Some(b)))
        .transpose()?;
    let ckpt_ctx = binding
        .as_ref()
        .zip(companion.as_ref())
        .map(|(b, store)| OutboxContext {
            store,
            project_key: &b.project_key,
            actor_id: b.actor_id.as_deref(),
            client_id: b.client_id.as_deref(),
            work_id: &args.work,
            workstream_id: Some(&prepared.workstream_id),
            session_id: Some(&args.session),
            semantic_summary: &args.summary,
        });
    let ckpt_resp = client.execute_command_with_outbox(&ckpt_cmd, ckpt_ctx.as_ref())?;
    prepared.advance_revision(&ckpt_resp);
    let next_ver =
        extract_session_version(&ckpt_resp, Some(&args.session)).unwrap_or(next_ver_estimate);
    let handoff_cmd = prepared.build_command(
        "handoff.propose",
        &format!("{req_prefix}-propose"),
        json!({
            "session_id": args.session,
            "expected_session_version": next_ver,
            "handoff_id": handoff_id,
            "kind": args.kind.as_wire(),
            (selector): target,
        }),
    );
    let handoff_summary = format!("handoff.propose {handoff_id}");
    let ho_ctx = binding
        .as_ref()
        .zip(companion.as_ref())
        .map(|(b, store)| OutboxContext {
            store,
            project_key: &b.project_key,
            actor_id: b.actor_id.as_deref(),
            client_id: b.client_id.as_deref(),
            work_id: &args.work,
            workstream_id: Some(&prepared.workstream_id),
            session_id: Some(&args.session),
            semantic_summary: &handoff_summary,
        });
    let handoff_resp = client.execute_command_with_outbox(&handoff_cmd, ho_ctx.as_ref())?;
    print_value(
        &json!({
            "ok": true,
            "handoff_id": handoff_id,
            "checkpoint": ckpt_resp,
            "handoff": handoff_resp,
        }),
        json_output,
    );
    Ok(())
}

// History may include other clients, closed sessions and superseded actions.
// Only current server guidance can describe the next step.
fn recovery_advice(observation: &Value) -> (&str, &str) {
    let hint = &observation["data"]["guidance"];
    if let (Some(code), Some(note)) = (hint["code"].as_str(), hint["action"]["note"].as_str())
        && !code.trim().is_empty()
        && !note.trim().is_empty()
    {
        return (code, note);
    }
    (
        "inspect_current_work",
        "Check current responsibility and the latest handoff with your assistant before resuming.",
    )
}

pub fn run_recover(project: &Path, args: &RecoverArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let binding = if args.remote.is_none() {
        load_project_binding(&root)?
    } else {
        None
    };
    let workstream = if args.remote.is_some() {
        args.workstream.clone()
    } else {
        resolve_workstream(&root, args.workstream.as_deref())?
    };
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

    let mut outbox_reconciliation = Value::Null;
    let companion_store = if let Some(b) = &binding
        && LocalCompanionStore::db_path(&root).is_file()
    {
        let store = open_companion(&root, Some(b))?;
        if !store.list_pending_outbox()?.is_empty() {
            outbox_reconciliation = reconcile_pending_outbox(&client, &store, b, false)?;
        }
        Some(store)
    } else {
        None
    };

    let mut rec_q = json!({
        "protocol_version": 1,
        "op": "work.recovery",
        "work_id": args.work,
    });
    let mut obs_q = json!({
        "protocol_version": 1,
        "op": "work.observe",
        "work_id": args.work,
    });
    if let Some(ws) = &workstream {
        rec_q["workstream_id"] = json!(ws);
        obs_q["workstream_id"] = json!(ws);
    }
    let recovery = client.query_raw(&rec_q)?;
    let observation = client.query_raw(&obs_q)?;

    let remote_session_id =
        extract_session_id(&observation).or_else(|| extract_session_id(&recovery));
    let local_binding = companion_store.as_ref().and_then(|s| {
        s.list_active_bindings().ok().and_then(|list| {
            list.into_iter().find(|b| {
                b.work_ref == args.work
                    && remote_session_id
                        .as_deref()
                        .is_none_or(|sid| b.remote_session_id.as_deref() == Some(sid))
            })
        })
    });
    let workspace_provenance = inspect_workspace_sync(
        &root,
        companion_store.as_ref(),
        &args.work,
        remote_session_id.as_deref(),
        Some(&observation),
        local_binding.as_ref(),
    );
    let workspace_sync_status = workspace_provenance["workspace_sync_status"]
        .as_str()
        .unwrap_or("clean_remote_commit_unknown");

    let (diagnosis, next_action) = recovery_advice(&observation);
    let mut report = json!({
        "ok": true,
        "work_id": args.work,
        "diagnosis": diagnosis,
        "execution_authorized": false,
        "next_action": next_action,
        "workspace_sync_status": workspace_sync_status,
        "workspace_provenance": workspace_provenance,
        "recovery": recovery,
        "observation": observation,
    });
    if !outbox_reconciliation.is_null() {
        report["outbox_reconciliation"] = outbox_reconciliation;
    }
    if json_output {
        print_value(&report, true);
    } else {
        println!(
            "{} (workspace: {})",
            crate::cli_failure::terminal_json(&json!(next_action), false),
            workspace_sync_status
        );
    }
    Ok(())
}

pub(super) fn reconcile_pending_outbox(
    client: &TeamClient,
    store: &LocalCompanionStore,
    binding: &TeamBinding,
    dry_run: bool,
) -> CliResult<Value> {
    let pending = store.list_pending_outbox()?;
    if dry_run {
        let items: Vec<Value> = pending
            .iter()
            .map(|e| {
                json!({
                    "request_id": e.request_id,
                    "op": e.op,
                    "work_id": e.work_id,
                    "state": e.state,
                    "attempts": e.attempts,
                    "expires_at": e.expires_at,
                })
            })
            .collect();
        return Ok(json!({
            "ok": true,
            "dry_run": true,
            "project_key": binding.project_key,
            "pending_count": items.len(),
            "items": items,
        }));
    }

    let mut committed = 0usize;
    let mut manual_check = 0usize;
    let mut conflict = 0usize;
    let mut revoked = 0usize;
    let mut still_pending = 0usize;
    let mut access_revoked = false;
    let mut items = Vec::with_capacity(pending.len());

    for entry in &pending {
        let result = client
            .reconcile_outbox_entry(entry, store)
            .and_then(|response| {
                if response["ok"] == false || response["receipt"]["ok"] == false {
                    store.mark_outbox_manual_check(
                        &entry.request_id,
                        "Team did not confirm this command",
                    )?;
                    return Err(CliFailure::invalid_team_response(
                        "unconfirmed command",
                        200,
                    ));
                }
                Ok(response)
            });
        match result {
            Ok(resp) => {
                committed += 1;
                items.push(json!({
                    "request_id": entry.request_id,
                    "op": entry.op,
                    "work_id": entry.work_id,
                    "outcome": "committed",
                    "reconciled": resp.get("reconciled").and_then(Value::as_bool).unwrap_or(false),
                }));
            }
            Err(err) => {
                let code = match &err {
                    CliFailure::TeamRemote { report, .. } => report
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("TeamRemoteError"),
                    CliFailure::Local(e) => e.code(),
                };
                if code == "TeamAccessRevoked" {
                    access_revoked = true;
                    revoked += 1;
                    items.push(json!({
                        "request_id": entry.request_id,
                        "op": entry.op,
                        "work_id": entry.work_id,
                        "outcome": "revoked",
                        "code": code,
                    }));
                    break;
                }
                let updated_state = store
                    .get_outbox_entry(&entry.request_id)?
                    .map(|e| e.state.as_str())
                    .unwrap_or("pending");
                match updated_state {
                    "manual_check" | "expired" => manual_check += 1,
                    "conflict" => conflict += 1,
                    "revoked" => revoked += 1,
                    _ => still_pending += 1,
                }
                items.push(json!({
                    "request_id": entry.request_id,
                    "op": entry.op,
                    "work_id": entry.work_id,
                    "outcome": updated_state,
                    "code": code,
                }));
            }
        }
    }

    Ok(json!({
        "ok": !access_revoked,
        "dry_run": false,
        "project_key": binding.project_key,
        "checked": pending.len(),
        "committed": committed,
        "manual_check": manual_check,
        "conflict": conflict,
        "revoked": revoked,
        "still_pending": still_pending,
        "access_revoked": access_revoked,
        "items": items,
    }))
}

pub fn run_sync_outbox(
    project: &Path,
    remote: Option<&str>,
    dry_run: bool,
    json_output: bool,
) -> CliResult<()> {
    let root = canonical_root(project);
    let binding = load_project_binding(&root)?
        .filter(|_| remote.is_none())
        .ok_or_else(|| {
            Error::InvalidInput(
                "Local outbox reconciliation requires a project `.awr/team-binding.json` (omit --remote)."
                    .into(),
            )
        })?;
    let store = open_companion(&root, Some(&binding))?;
    let client = TeamClient::from_binding(&root, &binding)?;
    let report = reconcile_pending_outbox(&client, &store, &binding, dry_run)?;
    if json_output {
        print_value(&report, true);
    } else if dry_run {
        println!(
            "Dry run outbox sync ({}): {} pending command(s).",
            binding.project_key,
            report["pending_count"].as_u64().unwrap_or(0)
        );
    } else {
        println!(
            "Outbox sync ({}): checked={}, committed={}, manual_check={}, conflict={}, revoked={}, still_pending={}",
            binding.project_key,
            report["checked"].as_u64().unwrap_or(0),
            report["committed"].as_u64().unwrap_or(0),
            report["manual_check"].as_u64().unwrap_or(0),
            report["conflict"].as_u64().unwrap_or(0),
            report["revoked"].as_u64().unwrap_or(0),
            report["still_pending"].as_u64().unwrap_or(0),
        );
    }
    Ok(())
}

/// Evaluates same-machine vs cross-machine provenance and local working tree diff without
/// leaking raw OS paths or falsely claiming uncommitted/diverged/unverified code is synced.
pub(super) fn inspect_workspace_sync(
    root: &Path,
    store: Option<&LocalCompanionStore>,
    work_id: &str,
    session_id: Option<&str>,
    remote_payload: Option<&Value>,
    local_binding: Option<&CompanionClientBinding>,
) -> Value {
    let current_ws = workstation_id(root);
    let local_head_sha = git_head_sha(root).and_then(|s| normalize_git_commit_sha(&s));
    let local_dirty = git_has_user_uncommitted_changes(root);

    let obs_root = remote_payload.and_then(observation_root);
    let remote_checkpoint = obs_root
        .and_then(|v| v.get("checkpoint"))
        .filter(|c| !c.is_null());
    let remote_progress = obs_root
        .and_then(|v| v.get("progress"))
        .filter(|p| !p.is_null());

    let remote_workstation_id = remote_progress
        .and_then(extract_workstation_id)
        .or_else(|| remote_checkpoint.and_then(extract_workstation_id))
        .or_else(|| {
            obs_root
                .and_then(|v| v.get("workstation_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        });

    let remote_commit = extract_remote_commit_sha(remote_payload, work_id, session_id);
    let (checkpoint_commit_sha, remote_commit_source, conflicting_remote_commits) =
        match &remote_commit {
            RemoteCommitResolution::Resolved { sha, source } => {
                (Some(sha.clone()), Some(*source), Vec::new())
            }
            RemoteCommitResolution::Conflicting { candidates } => {
                (None, Some("conflicting"), candidates.clone())
            }
            RemoteCommitResolution::Missing => (None, None, Vec::new()),
        };

    let recorded_session_ws = store.and_then(|s| {
        session_id
            .and_then(|sid| {
                s.get_meta(&format!("session_workstation:{sid}"))
                    .ok()
                    .flatten()
            })
            .or_else(|| {
                s.get_meta(&format!("work_workstation:{work_id}"))
                    .ok()
                    .flatten()
            })
    });

    let remote_has_prior_activity = remote_checkpoint.is_some()
        || remote_progress.is_some()
        || session_id.is_some()
        || remote_payload.is_some_and(|v| {
            v.pointer("/data/items")
                .and_then(Value::as_array)
                .is_some_and(|arr| !arr.is_empty())
        });

    let same_machine = if let Some(ref remote_ws) = remote_workstation_id {
        remote_ws == &current_ws
    } else if let Some(binding) = local_binding {
        binding
            .workstation_id
            .as_deref()
            .is_none_or(|ws| ws == current_ws)
    } else if let Some(ref recorded_ws) = recorded_session_ws {
        recorded_ws == &current_ws
    } else {
        !remote_has_prior_activity
    };

    let head_matches_checkpoint = match (&local_head_sha, &remote_commit) {
        (Some(local), RemoteCommitResolution::Resolved { sha, .. }) => {
            Some(git_commits_match(local, sha))
        }
        (None, RemoteCommitResolution::Resolved { .. }) => Some(false),
        (_, RemoteCommitResolution::Conflicting { .. }) => Some(false),
        (_, RemoteCommitResolution::Missing) => None,
    };

    let (workspace_sync_status, remote_code_synced, note) = if !same_machine {
        (
            "cross_machine_remote_only",
            false,
            "Prior Team session or checkpoint originated on another workstation or checkout. Remote state does not include unpushed/uncommitted local edits from the origin machine; fetch/pull and verify commits before editing.".to_owned(),
        )
    } else if local_dirty {
        (
            "same_machine_local_changes_present",
            false,
            "Same workstation detected, but the local working tree has uncommitted edits not yet reflected in the remote checkpoint.".to_owned(),
        )
    } else {
        match (&local_head_sha, &remote_commit) {
            (_, RemoteCommitResolution::Conflicting { candidates }) => {
                let summary = candidates
                    .iter()
                    .map(|(sha, src)| format!("{sha} ({src})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    "clean_remote_commit_conflict",
                    false,
                    format!(
                        "Remote observation contains conflicting commit signals ({summary}); verify the authoritative commit manually before editing."
                    ),
                )
            }
            (Some(local), RemoteCommitResolution::Resolved { sha: remote, .. })
                if git_commits_match(local, remote) =>
            {
                (
                    "clean_matches_checkpoint",
                    true,
                    format!(
                        "Same workstation with a clean working tree matching the current-contract remote commit ({remote})."
                    ),
                )
            }
            (Some(local), RemoteCommitResolution::Resolved { sha: remote, .. }) => (
                "clean_diverged_from_checkpoint",
                false,
                format!(
                    "Same workstation with a clean working tree, but local HEAD ({local}) differs from the remote checkpoint commit ({remote}); fetch, pull, or verify commits before editing."
                ),
            ),
            (None, RemoteCommitResolution::Resolved { sha: remote, .. }) => (
                "clean_diverged_from_checkpoint",
                false,
                format!(
                    "Remote checkpoint records commit ({remote}), but local git HEAD could not be determined; verify checkout state before editing."
                ),
            ),
            (_, RemoteCommitResolution::Missing) => (
                "clean_remote_commit_unknown",
                false,
                "Working tree is clean, but no current-contract remote commit SHA was present in the remote observation; remote code sync cannot be verified.".to_owned(),
            ),
        }
    };

    let mut provenance = json!({
        "workspace_sync_status": workspace_sync_status,
        "workstation_id": current_ws,
        "same_machine": same_machine,
        "local_head_sha": local_head_sha,
        "checkpoint_commit_sha": checkpoint_commit_sha,
        "remote_commit_sha": checkpoint_commit_sha,
        "remote_commit_source": remote_commit_source,
        "head_matches_checkpoint": head_matches_checkpoint,
        "local_uncommitted_changes": local_dirty,
        "remote_code_synced": remote_code_synced,
        "note": note,
    });
    if !conflicting_remote_commits.is_empty() {
        provenance["conflicting_remote_commits"] = json!(
            conflicting_remote_commits
                .iter()
                .map(|(sha, src)| json!({"sha": sha, "source": src}))
                .collect::<Vec<_>>()
        );
    }
    provenance
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteCommitResolution {
    Missing,
    Resolved {
        sha: String,
        source: &'static str,
    },
    Conflicting {
        candidates: Vec<(String, &'static str)>,
    },
}

fn observation_root(payload: &Value) -> Option<&Value> {
    payload
        .pointer("/data/observation")
        .filter(|v| v.is_object())
        .or_else(|| payload.pointer("/observation").filter(|v| v.is_object()))
        .or_else(|| payload.pointer("/data").filter(|v| v.is_object()))
        .or_else(|| payload.is_object().then_some(payload))
}

fn extract_remote_commit_sha(
    remote_payload: Option<&Value>,
    work_id: &str,
    session_id: Option<&str>,
) -> RemoteCommitResolution {
    let Some(obs) = remote_payload.and_then(observation_root) else {
        return RemoteCommitResolution::Missing;
    };

    // Strict binding to requested work_id and active session_id.
    if let Some(obs_work) = obs
        .get("work_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        && obs_work != work_id
    {
        return RemoteCommitResolution::Missing;
    }
    if let Some(expected_sid) = session_id
        && let Some(obs_sid) = obs
            .pointer("/session/id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        && obs_sid != expected_sid
    {
        return RemoteCommitResolution::Missing;
    }

    let checkpoint = obs.get("checkpoint").filter(|c| c.is_object());
    let checkpoint_stale = checkpoint
        .and_then(|c| c.get("contract_matches_current"))
        .and_then(Value::as_bool)
        == Some(false);

    let mut candidates: Vec<(String, &'static str)> = Vec::new();

    // 1. Real Team server progress report (`data.progress.artifacts` / fields / summary).
    if let Some(progress) = obs.get("progress").filter(|p| p.is_object()) {
        let progress_contract = progress
            .get("contract_matches_current")
            .and_then(Value::as_bool);
        let progress_matches_contract = match progress_contract {
            Some(false) => false,
            Some(true) => true,
            None => !checkpoint_stale,
        };
        let progress_matches_session = match (
            session_id,
            progress
                .pointer("/origin/session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty()),
        ) {
            (Some(want), Some(got)) => want == got,
            _ => true,
        };
        if progress_matches_contract && progress_matches_session {
            collect_commits_from_progress_like(progress, "progress", &mut candidates);
        }
    }

    // 2. Checkpoint object (only when bound to the current contract).
    if let Some(ckpt) = checkpoint
        && !checkpoint_stale
    {
        collect_commits_from_checkpoint(ckpt, &mut candidates);
    }

    // 3. Delivery / delivery_candidate / pr_deliveries commit refs when bound to current contract.
    // Evaluate each record's own `contract_matches_current` flag independently of an unrelated
    // stale checkpoint (falling back to `!checkpoint_stale` only when the flag is absent).
    for (key, src) in [
        ("delivery", "delivery"),
        ("delivery_candidate", "delivery_candidate"),
    ] {
        if let Some(obj) = obs.get(key).filter(|v| v.is_object()) {
            let state = obj.get("state").and_then(Value::as_str);
            let active = state.is_none() || state == Some("active");
            let matches_contract =
                match obj.get("contract_matches_current").and_then(Value::as_bool) {
                    Some(false) => false,
                    Some(true) => true,
                    None => !checkpoint_stale,
                };
            if active && matches_contract {
                collect_commits_from_delivery_obj(obj, src, &mut candidates);
            }
        }
    }
    if let Some(arr) = obs.get("pr_deliveries").and_then(Value::as_array) {
        for item in arr {
            let state = item.get("state").and_then(Value::as_str);
            let pr_active = state.is_none() || state == Some("active");
            let matches_contract = match item
                .get("contract_matches_current")
                .and_then(Value::as_bool)
            {
                Some(false) => false,
                Some(true) => true,
                None => !checkpoint_stale,
            };
            if item.is_object() && pr_active && matches_contract {
                collect_commits_from_delivery_obj(item, "pr_deliveries", &mut candidates);
            }
        }
    }

    resolve_commit_candidates(candidates)
}

fn resolve_commit_candidates(candidates: Vec<(String, &'static str)>) -> RemoteCommitResolution {
    if candidates.is_empty() {
        return RemoteCommitResolution::Missing;
    }
    let mut deduped: Vec<(String, &'static str)> = Vec::new();
    for entry in candidates {
        if !deduped.iter().any(|existing| existing == &entry) {
            deduped.push(entry);
        }
    }
    for i in 0..deduped.len() {
        for j in (i + 1)..deduped.len() {
            if !git_commits_match(&deduped[i].0, &deduped[j].0) {
                return RemoteCommitResolution::Conflicting {
                    candidates: deduped,
                };
            }
        }
    }
    // All signals agree: select the most specific (longest) SHA, preferring earliest source on tie.
    let mut best = &deduped[0];
    for cand in &deduped[1..] {
        if cand.0.len() > best.0.len() {
            best = cand;
        }
    }
    RemoteCommitResolution::Resolved {
        sha: best.0.clone(),
        source: best.1,
    }
}

fn collect_commits_from_progress_like(
    obj: &Value,
    prefix: &'static str,
    out: &mut Vec<(String, &'static str)>,
) {
    let art_src = if prefix == "progress" {
        "progress.artifacts"
    } else {
        "checkpoint.artifacts"
    };
    if let Some(arr) = obj.get("artifacts").and_then(Value::as_array) {
        collect_commits_from_artifacts(arr, art_src, out);
    }
    let field_src = if prefix == "progress" {
        "progress.field"
    } else {
        "checkpoint.field"
    };
    collect_direct_commit_fields(
        obj,
        &["git_commit", "commit_sha", "head_commit", "head_sha"],
        field_src,
        out,
    );
    let summary_src = if prefix == "progress" {
        "progress.summary"
    } else {
        "checkpoint.summary"
    };
    for key in ["summary", "digest"] {
        if let Some(text) = obj.get(key).and_then(Value::as_str) {
            collect_commits_from_text(text, summary_src, out);
        }
    }
}

fn collect_commits_from_checkpoint(checkpoint: &Value, out: &mut Vec<(String, &'static str)>) {
    collect_direct_commit_fields(
        checkpoint,
        &["git_commit", "commit_sha", "head_commit", "head_sha"],
        "checkpoint.field",
        out,
    );
    if let Some(arr) = checkpoint
        .pointer("/progress/artifacts")
        .and_then(Value::as_array)
    {
        collect_commits_from_artifacts(arr, "checkpoint.artifacts", out);
    }
    if let Some(arr) = checkpoint.get("artifacts").and_then(Value::as_array) {
        collect_commits_from_artifacts(arr, "checkpoint.artifacts", out);
    }
    for ptr in ["/progress/summary", "/summary", "/digest"] {
        if let Some(text) = checkpoint.pointer(ptr).and_then(Value::as_str) {
            collect_commits_from_text(text, "checkpoint.summary", out);
        }
    }
}

fn collect_commits_from_delivery_obj(
    obj: &Value,
    source: &'static str,
    out: &mut Vec<(String, &'static str)>,
) {
    collect_direct_commit_fields(
        obj,
        &[
            "head_sha",
            "commit_sha",
            "git_commit",
            "head_commit",
            "head_commit_sha",
            "head_ref_sha",
        ],
        source,
        out,
    );
    if let Some(arr) = obj.get("artifacts").and_then(Value::as_array) {
        collect_commits_from_artifacts(arr, source, out);
    }
}

fn collect_direct_commit_fields(
    obj: &Value,
    fields: &[&str],
    source: &'static str,
    out: &mut Vec<(String, &'static str)>,
) {
    for field in fields {
        if let Some(raw) = obj.get(*field).and_then(Value::as_str)
            && let Some(sha) = normalize_git_commit_sha(raw)
        {
            out.push((sha, source));
        }
    }
}

/// Only explicitly final/head/deliverable commit artifact labels qualify.
/// Non-final labels such as `base_commit`, `parent_commit`, `merge_base`, `target_base`,
/// `start_commit`, `initial_commit`, `from_commit`, or unlabeled artifacts are ignored.
fn is_commit_artifact_label(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "git_commit"
            | "commit"
            | "commit_sha"
            | "head_commit"
            | "head_sha"
            | "git_head"
            | "deliverable_commit"
            | "final_commit"
    )
}

fn collect_commits_from_artifacts(
    artifacts: &[Value],
    source: &'static str,
    out: &mut Vec<(String, &'static str)>,
) {
    for item in artifacts {
        let Some(label) = item.get("label").and_then(Value::as_str) else {
            continue;
        };
        if !is_commit_artifact_label(label) {
            continue;
        }
        if let Some(sha) = item
            .get("reference")
            .and_then(Value::as_str)
            .and_then(normalize_git_commit_sha)
        {
            out.push((sha, source));
        }
    }
}

fn collect_commits_from_text(
    mut text: &str,
    source: &'static str,
    out: &mut Vec<(String, &'static str)>,
) {
    while let Some(pos) = text.find("(commit: ") {
        let rest = &text[pos + 9..];
        let next_open = rest.find("(commit: ");
        let Some(end) = rest.find(')') else {
            break;
        };
        if let Some(open_pos) = next_open
            && open_pos < end
        {
            text = &rest[open_pos..];
            continue;
        }
        let cand = rest[..end].trim();
        if let Some(sha) = normalize_git_commit_sha(cand) {
            out.push((sha, source));
        }
        text = &rest[end + 1..];
    }
}

fn normalize_git_commit_sha(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(7..=40).contains(&trimmed.len()) {
        return None;
    }
    if !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn git_commits_match(local: &str, remote: &str) -> bool {
    let (Some(l), Some(r)) = (
        normalize_git_commit_sha(local),
        normalize_git_commit_sha(remote),
    ) else {
        return false;
    };
    if l.len() == r.len() {
        l == r
    } else if l.len() >= 7 && r.len() >= 7 {
        l.starts_with(&r) || r.starts_with(&l)
    } else {
        false
    }
}

fn extract_workstation_id(container: &Value) -> Option<String> {
    if let Some(ws) = container
        .get("workstation_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return Some(ws.to_owned());
    }
    container
        .pointer("/progress/artifacts")
        .or_else(|| container.get("artifacts"))
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|item| {
                (item.get("label").and_then(Value::as_str) == Some("workstation_id"))
                    .then(|| item.get("reference").and_then(Value::as_str))
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
            })
        })
}

fn git_has_user_uncommitted_changes(root: &Path) -> bool {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        if line.len() < 4 {
            return false;
        }
        let path = line[3..].trim().trim_matches('"');
        !is_local_awr_runtime_path(path)
    })
}

fn is_local_awr_runtime_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    normalized == ".awr"
        || normalized.starts_with(".awr/local-companion.db")
        || normalized.starts_with(".awr/state.db")
        || normalized.starts_with(".awr/team/")
        || normalized == ".awr/team-binding.json"
        || normalized == ".awr/team.toml"
        || normalized == ".awr/runtime-binding.json"
        || normalized == ".awr/gates.toml"
        || normalized.starts_with(".awr/cache/")
        || normalized.starts_with(".awr/mutations/")
        || normalized.starts_with(".awr/artifacts/")
        || normalized.starts_with(".awr/logs/")
        || normalized.starts_with(".awr/locks/")
}

fn canonical_root(project: &Path) -> std::path::PathBuf {
    project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf())
}

fn resolve_workstream(root: &Path, explicit: Option<&str>) -> Result<Option<String>, Error> {
    if let Some(ws) = explicit {
        return Ok(Some(ws.to_owned()));
    }
    Ok(load_project_binding(root)?.and_then(|b| b.workstream_id))
}

fn missing_prepare_field(field: &str) -> Error {
    Error::Storage(format!(
        "work.prepare response missing required precondition field `{field}`"
    ))
}

fn string_at(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn string_or_u64_at(value: &Value, pointer: &str) -> Option<String> {
    value.pointer(pointer).and_then(|v| {
        v.as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    })
}

fn inspect_session(
    client: &TeamClient,
    session_id: &str,
    work_id: &str,
    workstream: Option<&str>,
) -> CliResult<Value> {
    let mut q = json!({
        "protocol_version": 1,
        "op": "session.inspect",
        "session_id": session_id,
        "work_id": work_id,
    });
    if let Some(ws) = workstream {
        q["workstream_id"] = json!(ws);
    }
    client.query_raw(&q)
}

pub(super) fn fetch_session_version(
    client: &TeamClient,
    work_id: &str,
    session_id: &str,
    workstream: Option<&str>,
) -> CliResult<String> {
    let inspected = inspect_session(client, session_id, work_id, workstream)?;
    extract_session_version(&inspected, Some(session_id)).ok_or_else(|| {
        Error::NotFound(format!(
            "active Team session `{session_id}` on work `{work_id}` (missing session_version from session.inspect)"
        ))
        .into()
    })
}

fn discover_open_review_round(
    client: &TeamClient,
    work_id: &str,
    workstream: &str,
) -> CliResult<String> {
    let q = json!({
        "protocol_version": 1,
        "op": "review.rounds",
        "work_id": work_id,
        "workstream_id": workstream,
        "limit": 20,
    });
    let rounds = client.query_raw(&q)?;
    let items = rounds
        .pointer("/data/items")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Error::NotFound(format!(
                "no review rounds returned for `{work_id}`; pass --review-id <ROUND_ID>"
            ))
        })?;
    items
        .iter()
        .rev()
        .find(|r| r.get("state").and_then(Value::as_str) == Some("open"))
        .and_then(|r| r.get("round_id").and_then(Value::as_str))
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::NotFound(format!(
                "no open review round found for `{work_id}`; pass --review-id <ROUND_ID>"
            ))
            .into()
        })
}

fn extract_revision(value: &Value) -> Option<String> {
    string_or_u64_at(value, "/receipt/committed_project_revision")
        .or_else(|| string_or_u64_at(value, "/committed_project_revision"))
        .or_else(|| string_or_u64_at(value, "/receipt/project_revision"))
        .or_else(|| string_or_u64_at(value, "/project_revision"))
}

fn extract_session_id(value: &Value) -> Option<String> {
    string_at(value, "/receipt/data/session_id")
        .or_else(|| string_at(value, "/data/session_id"))
        .or_else(|| string_at(value, "/data/items/0/session_id"))
        .or_else(|| string_at(value, "/data/session/session_id"))
        .or_else(|| string_at(value, "/data/session/id"))
        .or_else(|| string_at(value, "/session/id"))
}

fn extract_session_version(value: &Value, expected_session_id: Option<&str>) -> Option<String> {
    if let Some(items) = value.pointer("/data/items").and_then(Value::as_array) {
        let matched = match expected_session_id {
            Some(sid) => Some(
                items
                    .iter()
                    .find(|item| item["session_id"] == sid && item["state"] == "active")?,
            ),
            None => items.first(),
        };
        if let Some(ver) = matched.and_then(|item| {
            item.get("session_version").and_then(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
        }) {
            return Some(ver);
        }
    }
    string_or_u64_at(value, "/receipt/data/session_version")
        .or_else(|| string_or_u64_at(value, "/data/session_version"))
        .or_else(|| string_or_u64_at(value, "/data/session/session_version"))
        .or_else(|| string_or_u64_at(value, "/data/session/version"))
        .or_else(|| string_or_u64_at(value, "/data/version"))
        .or_else(|| string_or_u64_at(value, "/session/version"))
}

fn increment_version(version: &str) -> String {
    version
        .parse::<u64>()
        .map(|n| (n + 1).to_string())
        .unwrap_or_else(|_| version.to_owned())
}

pub(crate) fn parse_pr_url(raw: &str) -> Option<(String, i32)> {
    let url = Url::parse(raw).ok()?;
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    // GitHub / Gitea / Bitbucket: /{owner}/{repo}/pull/{number} or /pulls/{number}
    for idx in 2..segments.len().saturating_sub(1) {
        if matches!(segments[idx], "pull" | "pulls")
            && let Ok(num) = segments[idx + 1].parse::<i32>()
            && num > 0
        {
            let repo = format!("{}/{}", segments[idx - 2], segments[idx - 1]);
            return Some((repo, num));
        }
    }
    // GitLab: /{group...}/{repo}/-/merge_requests/{number}
    for idx in 2..segments.len().saturating_sub(2) {
        if segments[idx] == "-"
            && segments[idx + 1] == "merge_requests"
            && let Ok(num) = segments[idx + 2].parse::<i32>()
            && num > 0
        {
            let repo = segments[..idx].join("/");
            return Some((repo, num));
        }
    }
    None
}

fn rfc3339_now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's civil-from-days algorithm (UTC Gregorian calendar).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    const WS_ID: &str = "01J00000000000000000000001";
    const CONTRACT_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CONTEXT_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HEAD_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn prepare_response(work_id: &str, rev: &str, work_version: Option<&str>) -> String {
        let runtime = match work_version {
            Some(v) => json!({ "state": "open", "work_version": v }),
            None => Value::Null,
        };
        json!({
            "protocol_version": 1,
            "workstream_id": WS_ID,
            "authority_version": "3",
            "coordinator_epoch": "epoch-1",
            "project_revision": rev,
            "data": {
                "work_id": work_id,
                "contract_hash": CONTRACT_HASH,
                "ownership_version": "2",
                "context_hash": CONTEXT_HASH,
                "runtime": runtime,
            }
        })
        .to_string()
    }

    fn session_inspect_response(session_id: &str, version: &str, rev: &str) -> String {
        json!({
            "protocol_version": 1,
            "project_revision": rev,
            "data": {
                "items": [{
                    "session_id": session_id,
                    "state": "active",
                    "session_version": version,
                }]
            }
        })
        .to_string()
    }

    fn assert_valid_envelope(cmd: &Value, expected_op: &str, expected_work: &str) {
        let obj = cmd.as_object().expect("command must be a JSON object");
        let allowed = [
            "protocol_version",
            "request_id",
            "op",
            "workstream_id",
            "work_id",
            "coordinator_epoch",
            "expected_project_revision",
            "expected_authority_version",
            "expected_ownership_version",
            "expected_contract_hash",
            "args",
        ];
        for key in obj.keys() {
            assert!(
                allowed.contains(&key.as_str()),
                "unexpected top-level WorkstreamCommand key `{key}` in {cmd}"
            );
        }
        assert_eq!(cmd["protocol_version"], 1);
        assert_eq!(cmd["op"], expected_op);
        assert_eq!(cmd["workstream_id"], WS_ID);
        assert_eq!(cmd["work_id"], expected_work);
        assert_eq!(cmd["coordinator_epoch"], "epoch-1");
        assert_eq!(cmd["expected_authority_version"], "3");
        assert_eq!(cmd["expected_ownership_version"], "2");
        assert_eq!(cmd["expected_contract_hash"], CONTRACT_HASH);
        assert!(cmd["args"].is_object(), "args must be an object: {cmd}");
    }

    fn spawn_mock_team(responses: Vec<String>) -> (String, thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut received = Vec::new();
            for body_resp in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.to_ascii_lowercase().starts_with("content-length:") {
                        content_len = line.split(':').nth(1).unwrap().trim().parse().unwrap_or(0);
                    }
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                let mut req_bytes = vec![0u8; content_len];
                reader.read_exact(&mut req_bytes).unwrap();
                let request: Value = serde_json::from_slice(&req_bytes).unwrap();
                let body_resp = body_resp.replace(
                    "__REQUEST_ID__",
                    request["request_id"].as_str().unwrap_or_default(),
                );
                received.push(request);

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_resp.len(),
                    body_resp
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
            received
        });
        (format!("http://{addr}/v1/projects/demo/mcp"), handle)
    }

    fn setup_bound_project(mcp_url: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("awr-wf-{}", Id::new()));
        fs::create_dir_all(dir.join(".awr/team")).unwrap();
        fs::write(dir.join(".awr/team/dev.token"), "tok-wf-123\n").unwrap();
        fs::write(
            dir.join(".awr/team-binding.json"),
            serde_json::to_string_pretty(&json!({
                "version": 1,
                "authority_mode": "team_server",
                "project_key": "demo",
                "mcp_url": mcp_url,
                "actor_id": "dev",
                "credential_file": ".awr/team/dev.token",
                "workstream_id": WS_ID
            }))
            .unwrap(),
        )
        .unwrap();
        dir
    }

    mod execution_start;

    mod execution_report;
    mod git_submission_test;

    fn responsibility(relation: &str) -> Value {
        let mut r = json!({"relation":relation, "version":"4","member_person_id":"alice",
            "current_executor_matches_client":true,"coordination_allowed_advisory":true});
        if relation == "assigned_to_me" {
            r["pending"] = json!({"person_id":"alice","transfer_request_key":"reservation"});
        }
        r
    }

    fn execution_handoff() -> Value {
        let mut r = responsibility("executing_for_other");
        r["owner"] = json!("bob");
        r["current_executor"] = json!({"kind":"agent_run","person_id":"alice",
            "agent_id":"dev","binding_id":"binding-a"});
        r
    }

    fn invalid_execution_handoffs() -> impl Iterator<Item = Value> {
        [
            ("relation", json!("owned_by_other")),
            ("current_executor", Value::Null),
            (
                "current_executor",
                json!({"kind":"person","person_id":"bob"}),
            ),
            ("member_person_id", Value::Null),
            ("owner", Value::Null),
            ("owner", json!(" ")),
            ("owner", json!("alice")),
            ("pending", json!({"person_id":"alice"})),
            ("current_executor_matches_client", json!(false)),
            ("coordination_allowed_advisory", json!(false)),
        ]
        .into_iter()
        .map(|(key, value)| {
            let mut r = execution_handoff();
            r[key] = value;
            r
        })
    }

    fn candidate(work: &str, relation: &str) -> Value {
        json!({"work_id":work,"workstream_id":WS_ID,"navigation":"prepare",
            "responsibility":responsibility(relation)})
    }

    fn navigation(items: Vec<Value>, cursor: Option<&str>) -> Value {
        json!({"protocol_version":1,"project_revision":"42","data":{
            "items":items,"next_cursor":cursor,"resume":[],"resume_truncated":false,
            "identity":{"actor_id":"dev","client_id":"cli-a"},"execution_authorized":false}})
    }

    fn intake_prepare(work: &str, relation: &str, op: &str) -> String {
        let mut p: Value = serde_json::from_str(&prepare_response(work, "42", None)).unwrap();
        let d = &mut p["data"];
        d["responsibility"] = responsibility(relation);
        d["context_complete"] = json!(true);
        d["completeness_reasons"] = json!([]);
        d["definition_state"] = json!("enabled");
        d["guidance"] = json!({"code":"task_intake","action":{"op":op}});
        if op != "session.start" {
            p["project_revision"] = json!("43");
        }
        p.to_string()
    }

    fn resume_snapshot() -> Value {
        let mut prepared: Value = serde_json::from_str(&intake_prepare(
            "previous",
            "owned_by_me",
            "execution.prepare",
        ))
        .unwrap();
        prepared["data"]["snapshot"] = json!({"version":1});
        prepared["data"]["observation"] = json!({"session":{"id":"mine","state":"active"}});
        prepared
    }

    fn pickup_args() -> PickupArgs {
        PickupArgs {
            work: None,
            workstream: None,
            client: None,
            external_session: None,
            request_id: Some("req-pick".into()),
            remote: None,
            dry_run: false,
        }
    }

    #[test]
    fn pickup_ranks_assignment_above_pool_across_pages_and_uses_reservation() {
        let mut foreign = candidate("outside", "owned_by_me");
        foreign["workstream_id"] = json!("other");
        let (url, server) = spawn_mock_team(vec![
            navigation(vec![foreign, candidate("pool", "pool")], Some("after")).to_string(),
            navigation(vec![candidate("assigned", "assigned_to_me")], None).to_string(),
            intake_prepare("assigned", "assigned_to_me", "session.start"),
            json!({"receipt":{"op":"session.start","request_id":"req-pick-session","data":{"session_id":"S","session_version":"1"}}}).to_string(),
            intake_prepare("assigned", "assigned_to_me", "task.accept_assignment"),
            json!({"receipt":{"op":"task.accept_assignment","request_id":"req-pick-claim","data":{"claim_id":"claim","session_id":"S"}}}).to_string(),
        ]);
        let dir = setup_bound_project(&url);
        run_pickup(&dir, &pickup_args(), true).unwrap();
        let requests = server.join().unwrap();
        assert_eq!(requests[1]["cursor"], "after");
        assert_eq!(requests[2]["work_id"], "assigned");
        assert_eq!(requests[4]["session_id"], "S");
        assert_eq!(requests[5]["op"], "task.accept_assignment");
        assert_eq!(requests[5]["args"]["assignment_request_key"], "reservation");
        assert_eq!(requests[5]["args"]["expected_responsibility_version"], "4");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickup_respects_waits_and_stops_on_changed_or_incomplete_navigation() {
        let mut blocked = candidate("held", "pool");
        blocked["suggested_action"] = json!("waiting_admission");
        let mut changed = navigation(vec![candidate("other", "pool")], None);
        changed["project_revision"] = json!("43");
        let mut cut = navigation(vec![candidate("available", "pool")], None);
        cut["data"]["resume_truncated"] = json!(true);
        let mut incomplete: Value =
            serde_json::from_str(&intake_prepare("available", "pool", "session.start")).unwrap();
        incomplete["data"]["context_complete"] = json!(false);
        let page = navigation(vec![candidate("available", "pool")], Some("after"));
        let fresh = navigation(vec![candidate("available", "pool")], None);
        let mut ambiguous = fresh.clone();
        ambiguous["data"]["resume"] = json!([{"workstream_id":WS_ID,"session_id":"one"},{"workstream_id":WS_ID,"session_id":"two"}]);
        for pages in [
            vec![navigation(
                vec![blocked, candidate("other", "handoff_required")],
                None,
            )],
            vec![page.clone(), changed],
            vec![page.clone(), page],
            vec![cut],
            vec![ambiguous],
            vec![fresh.clone(), incomplete],
            vec![
                fresh,
                serde_json::from_str(&intake_prepare(
                    "available",
                    "assigned_to_me",
                    "session.start",
                ))
                .unwrap(),
            ],
        ] {
            let (url, server) = spawn_mock_team(pages.iter().map(Value::to_string).collect());
            let dir = setup_bound_project(&url);
            assert!(run_pickup(&dir, &pickup_args(), true).is_err());
            assert!(
                server
                    .join()
                    .unwrap()
                    .iter()
                    .all(|q| matches!(q["op"].as_str(), Some("work.next" | "work.prepare")))
            );
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn recovery_does_not_treat_history_or_missing_sessions_as_permission() {
        let history =
            json!({"data":{"items":[{"session_id":"other","summary":"unknown_outcome"}]}});
        assert_eq!(recovery_advice(&history).0, "inspect_current_work");
        let wait = json!({"data":{"items":[],"guidance":{"code":"wait","action":{"note":"Await review."}}}});
        assert_eq!(recovery_advice(&wait), ("wait", "Await review."));
    }

    #[test]
    fn pickup_rejects_an_unusable_conversation_before_connecting() {
        let dir = setup_bound_project("http://127.0.0.1:9/v1/projects/demo/mcp");
        let mut args = pickup_args();
        args.client = Some("unsupported".into());
        args.external_session = Some("chat".into());
        let failure = run_pickup(&dir, &args, true).unwrap_err();
        assert!(format!("{failure:?}").contains("generic"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickup_inspects_own_active_session_before_taking_new_work() {
        let mut page = navigation(vec![candidate("assigned", "assigned_to_me")], None);
        page["data"]["resume"] = json!([{"work_id":"previous","workstream_id":WS_ID,"session_id":"mine","session_version":"9"}]);
        let (url, server) = spawn_mock_team(vec![
            page.to_string(),
            resume_snapshot().to_string(),
            intake_prepare("previous", "owned_by_me", "execution.prepare"),
        ]);
        let dir = setup_bound_project(&url);
        run_pickup(&dir, &pickup_args(), true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[1]["op"], "work.snapshot");
        assert_eq!(reqs[2]["op"], "work.prepare");
        assert_eq!(reqs[1]["session_id"], "mine");
        assert_eq!(reqs[1]["work_id"], "previous");
        assert!(extract_session_version(&json!({"data":{"items":[{"session_id":"other","state":"active","session_version":"7"}]}}),Some("mine")).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickup_reclaims_a_handoff_only_for_the_current_executor() {
        let mut page = navigation(vec![], None);
        page["data"]["resume"] = json!([{"work_id":"previous","workstream_id":WS_ID,
            "session_id":"mine","session_version":"9"}]);
        let mut snapshot = resume_snapshot();
        snapshot["data"]["guidance"]["action"]["op"] = json!("claim.acquire");
        snapshot["data"]["runtime"] = json!({"state":"unclaimed","work_version":"8"});
        for responsibility in
            std::iter::once(execution_handoff()).chain(invalid_execution_handoffs())
        {
            let valid = responsibility == execution_handoff();
            snapshot["data"]["responsibility"] = responsibility;
            let mut prepare = snapshot.clone();
            let data = prepare["data"].as_object_mut().unwrap();
            data.remove("snapshot");
            data.remove("observation");
            let mut replies = vec![page.to_string(), snapshot.to_string(), prepare.to_string()];
            if valid {
                replies.push(
                    json!({"receipt":{"op":"claim.acquire","request_id":"req-pick-claim",
                    "data":{"claim_id":"next-claim","session_id":"mine"}}})
                    .to_string(),
                );
            }
            let (url, server) = spawn_mock_team(replies);
            let dir = setup_bound_project(&url);
            let result = run_pickup(&dir, &pickup_args(), true);
            if valid {
                result.unwrap();
                let sent = server.join().unwrap();
                assert_valid_envelope(&sent[3], "claim.acquire", "previous");
                assert_eq!(
                    sent[3]["args"],
                    json!({"session_id":"mine","expected_session_version":"9",
                    "expected_work_version":"8","ttl_seconds":DEFAULT_CLAIM_TTL_SECONDS})
                );
            } else {
                assert!(matches!(
                    result,
                    Err(CliFailure::Local(Error::SourceConflict(_)))
                ));
                assert_eq!(server.join().unwrap().len(), 3);
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn pickup_prioritizes_pending_work_across_streams_before_opening_a_session() {
        let mut page = navigation(vec![candidate("available", "pool")], None);
        page["data"]["resume"] = json!([
            {"work_id":"inspection","workstream_id":WS_ID,"session_id":"review",
                "session_version":"1","prior_work_pending":false},
            {"work_id":"previous","workstream_id":"other","session_id":"mine",
                "session_version":"9","prior_work_pending":true}
        ]);
        let mut snapshot = resume_snapshot();
        snapshot["workstream_id"] = json!("other");
        let (url, server) = spawn_mock_team(vec![
            page.to_string(),
            page.to_string(),
            page.to_string(),
            snapshot.to_string(),
            snapshot.to_string(),
        ]);
        let dir = setup_bound_project(&url);
        let mut args = pickup_args();
        args.work = Some("available".into());
        let error = run_pickup(&dir, &args, true).unwrap_err();
        assert!(format!("{error:?}").contains("earlier work"));
        args.work = None;
        args.workstream = Some(WS_ID.into());
        assert!(run_pickup(&dir, &args, true).is_err());
        run_pickup(&dir, &pickup_args(), true).unwrap();
        let reqs = server.join().unwrap();
        assert!(reqs[..3].iter().all(|r| r["op"] == "work.next"));
        assert_eq!(reqs[3]["op"], "work.snapshot");
        assert_eq!(reqs[3]["session_id"], "mine");
        assert_eq!(reqs[4]["op"], "work.prepare");
        assert_eq!(reqs[4]["workstream_id"], "other");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickup_allows_an_explicit_task_after_another_session_is_parked() {
        let mut page = navigation(vec![candidate("available", "pool")], None);
        page["data"]["resume"] = json!([{"work_id":"previous","workstream_id":"other",
            "session_id":"mine","session_version":"9","prior_work_pending":false}]);
        let (url, server) = spawn_mock_team(vec![
            page.to_string(),
            intake_prepare("available", "pool", "session.start"),
        ]);
        let dir = setup_bound_project(&url);
        let mut args = pickup_args();
        args.work = Some("available".into());
        args.dry_run = true;
        run_pickup(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs[1]["op"], "work.prepare");
        assert_eq!(reqs[1]["work_id"], "available");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickup_protects_live_conversations_and_resolves_a_bound_nondefault_stream() {
        let mut page = navigation(vec![], None);
        page["data"]["resume"] = json!([{"work_id":"previous","workstream_id":WS_ID,"session_id":"mine","session_version":"9"}]);
        let mut alternate = page.clone();
        alternate["data"]["resume"][0]["workstream_id"] = json!("alternate");
        let mut prepared = resume_snapshot();
        prepared["workstream_id"] = json!("alternate");
        let mut wrong_identity = page.clone();
        wrong_identity["data"]["identity"]["actor_id"] = json!("a-different-member");
        let (url, server) = spawn_mock_team(vec![
            page.to_string(),
            wrong_identity.to_string(),
            alternate.to_string(),
            prepared.to_string(),
            prepared.to_string(),
        ]);
        let dir = setup_bound_project(&url);
        let binding = load_project_binding(&dir).unwrap();
        let store = crate::team::binding::open_companion(&dir, binding.as_ref()).unwrap();
        store
            .upsert_binding("generic", "first", "previous", Some("mine"), "agent")
            .unwrap();
        let mut args = pickup_args();
        args.client = Some("generic".into());
        args.external_session = Some("second".into());
        assert!(run_pickup(&dir, &args, true).is_err());
        assert!(store.get_binding("generic", "second").unwrap().is_none());
        args.external_session = Some("first".into());
        assert!(run_pickup(&dir, &args, true).is_err());
        run_pickup(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs[3]["workstream_id"], "alternate");
        assert_eq!(reqs[3]["session_id"], "mine");
        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickup_does_not_attach_a_claim_acknowledged_for_another_session() {
        let (url, server) = spawn_mock_team(vec![
            navigation(vec![candidate("work", "pool")], None).to_string(),
            intake_prepare("work", "pool", "session.start"),
            json!({"receipt":{"op":"session.start","request_id":"req-pick-session",
                "data":{"session_id":"mine","session_version":"1"}}})
            .to_string(),
            intake_prepare("work", "pool", "task.claim_available"),
            json!({"receipt":{"op":"task.claim_available","request_id":"req-pick-claim",
                "data":{"claim_id":"claim","session_id":"someone-else"}}})
            .to_string(),
        ]);
        let dir = setup_bound_project(&url);
        let mut args = pickup_args();
        args.client = Some("generic".into());
        args.external_session = Some("host:one".into());
        let error = run_pickup(&dir, &args, true).unwrap_err();
        assert!(format!("{error:?}").contains("TeamResponseInvalid"));
        assert_eq!(server.join().unwrap().len(), 5);
        let binding = load_project_binding(&dir).unwrap();
        let companion = crate::team::binding::open_companion(&dir, binding.as_ref()).unwrap();
        assert!(
            companion
                .get_binding("generic", "host:one")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            companion
                .get_outbox_entry("req-pick-claim")
                .unwrap()
                .unwrap()
                .state,
            awr_store::companion::OutboxState::ManualCheck
        );
        drop(companion);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickup_emits_strict_workstream_commands_and_binds_companion() {
        let (mcp_url, server) = spawn_mock_team(vec![
            navigation(vec![candidate("W-READY","pool")],None).to_string(),
            intake_prepare("W-READY","pool","session.start"),
            r#"{"replayed":false,"receipt":{"op":"session.start","request_id":"req-pick-session","committed_project_revision":"43","data":{"session_id":"SES-1","session_version":"1","state":"active"}}}"#.into(),
            intake_prepare("W-READY","pool","task.claim_available"),
            r#"{"replayed":false,"receipt":{"op":"task.claim_available","request_id":"req-pick-claim","committed_project_revision":"44","data":{"session_id":"SES-1","claim_id":"CLM-1"}}}"#.into(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let args = PickupArgs {
            work: None,
            workstream: None,
            client: Some("codex".into()),
            external_session: Some("thread-1".into()),
            request_id: Some("req-pick".into()),
            remote: None,
            dry_run: false,
        };
        run_pickup(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 5);
        assert!(reqs[0].get("workstream_id").is_none());
        assert_eq!(reqs[0]["op"], "work.next");
        assert_eq!(reqs[1]["op"], "work.prepare");
        assert_eq!(reqs[1]["work_id"], "W-READY");

        assert_valid_envelope(&reqs[2], "session.start", "W-READY");
        assert_eq!(reqs[2]["expected_project_revision"], "42");
        let remote_id = reqs[2]["args"]["conversation_id"].as_str().unwrap();
        assert!(remote_id.starts_with("cli-"));
        assert!(!reqs[2].to_string().contains("thread-1"));
        assert_eq!(reqs[2]["args"]["client_info"]["product"], "Codex CLI");
        assert!(reqs[2]["args"]["client_info"]["version"].is_string());
        assert_eq!(
            reqs[2]["args"]["client_info"]["capabilities"]["progress"],
            "supported"
        );
        assert_eq!(reqs[3]["op"], "work.prepare");
        assert_valid_envelope(&reqs[4], "task.claim_available", "W-READY");
        assert_eq!(reqs[4]["expected_project_revision"], "43");
        assert_eq!(
            reqs[4]["args"],
            json!({
                "expected_responsibility_version":"4",
                "session_id": "SES-1",
                "expected_session_version": "1",
                "expected_work_version": "0",
                "ttl_seconds": DEFAULT_CLAIM_TTL_SECONDS,
            })
        );

        let binding = load_project_binding(&dir).unwrap();
        let companion = crate::team::binding::open_companion(&dir, binding.as_ref()).unwrap();
        let bound = companion.get_binding("codex", "thread-1").unwrap().unwrap();
        assert_eq!(bound.work_ref, "W-READY");
        assert_eq!(bound.remote_session_id.as_deref(), Some("SES-1"));

        drop(companion);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn checkpoint_inheritance_stops_at_reopen_even_with_the_same_contract() {
        let response = serde_json::from_str(&prepare_response("W", "50", Some("4"))).unwrap();
        let prepared = PreparedWork::from_prepare_response(&response, "W", None).unwrap();
        let mut inspected = json!({"data":{"items":[{
            "session_id":"S", "state":"active", "session_version":"7",
            "checkpoint_id":"C", "contract_matches_current":true, "contract_hash":CONTRACT_HASH,
            "next_action":"Send the invoice", "open_loops":["Verify the address"],
            "checkpoint_predates_reopen":true
        }]}});

        for (mut action, mut loops) in [
            (None, None),
            (Some("Recalculate the balance".to_owned()), None),
            (None, Some(Vec::new())),
        ] {
            let explicit = (action.clone(), loops.clone());
            let version =
                inspect_checkpoint_progress(&prepared, &inspected, "S", &mut action, &mut loops)
                    .unwrap();
            assert_eq!(version, "7");
            assert_eq!((action, loops), explicit);
        }

        inspected["data"]["items"][0]["contract_matches_current"] = json!(false);
        assert!(matches!(
            inspect_checkpoint_progress(&prepared, &inspected, "S", &mut None, &mut None),
            Err(Error::SourceConflict(_))
        ));

        inspected["data"]["items"][0]["contract_matches_current"] = json!(true);
        inspected["data"]["items"][0]["checkpoint_predates_reopen"] = json!(false);
        let mut legacy = inspected.clone();
        legacy["data"]["items"][0]
            .as_object_mut()
            .unwrap()
            .remove("checkpoint_predates_reopen");
        for current in [&inspected, &legacy] {
            let (mut action, mut loops) = (None, None);
            inspect_checkpoint_progress(&prepared, current, "S", &mut action, &mut loops).unwrap();
            assert_eq!(action.as_deref(), Some("Send the invoice"));
            assert_eq!(loops.unwrap(), ["Verify the address"]);
        }
    }

    #[test]
    fn sync_checkpoint_reads_prepare_and_session_inspect_items() {
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-1", "50", Some("4")),
            session_inspect_response("SES-9", "7", "50"),
            r#"{"project_revision":"51","data":{"session_id":"SES-9","session_version":"8","checkpoint_id":"CK-1"}}"#.into(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let args = SyncCheckpointArgs {
            work: "W-1".into(),
            session: "SES-9".into(),
            summary: "Implemented facade".into(),
            next_action: "Run integration tests".into(),
            open_loop: vec!["Check CI".into()],
            clear_open_loops: false,
            phase: None,
            client: None,
            workstream: None,
            request_id: Some("req-ck".into()),
            remote: None,
            dry_run: false,
        };
        run_sync_checkpoint(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0]["op"], "work.prepare");
        assert_eq!(reqs[1]["op"], "session.inspect");
        assert_valid_envelope(&reqs[2], "session.checkpoint", "W-1");
        assert_eq!(reqs[2]["expected_project_revision"], "50");
        assert_eq!(reqs[2]["args"]["session_id"], "SES-9");
        assert_eq!(reqs[2]["args"]["expected_session_version"], "7");
        assert_eq!(reqs[2]["args"]["context_hash"], CONTEXT_HASH);
        assert_eq!(reqs[2]["args"]["next_action"], "Run integration tests");
        assert_eq!(reqs[2]["args"]["open_loops"], json!(["Check CI"]));
        assert_eq!(
            reqs[2]["args"]["progress"],
            json!({
                "phase": "implementing",
                "summary": "Implemented facade",
            })
        );
        assert_eq!(reqs[2]["args"]["client_info"]["product"], "AWR CLI");
        assert_eq!(
            reqs[2]["args"]["client_info"]["capabilities"]["progress"],
            "supported"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn pr_args() -> SubmitDeliveryArgs {
        SubmitDeliveryArgs {
            work: "W-2".into(),
            session: "SES-2".into(),
            pr_url: "https://github.com/originoneai/awr/pull/790".into(),
            summary: Some("Fixed Team CLI protocol".into()),
            repository: None,
            pr_number: None,
            head_sha: Some(HEAD_SHA.into()),
            evidence_id: None,
            workstream: None,
            request_id: Some("req-del".into()),
            remote: None,
            dry_run: false,
        }
    }

    fn delivery_read(data: Value) -> Value {
        json!({"protocol_version":1,"project_revision":"60","coordinator_epoch":"epoch-1","workstream_id":WS_ID,"data":data})
    }

    fn pr_route(provider: Option<&str>) -> Value {
        delivery_read(json!({"work_id":"W-2","workstream_id":WS_ID,
            "submission":{"delivery_required":provider.is_some()},
            "connectors":provider.map(|name| vec![json!({"provider":name,"current_epoch":true,"enabled":true,"resource":"repo"})]).unwrap_or_default(),
            "connectors_truncated":false,"selected_current":provider.is_some(),
            "candidate":provider.map(|_|json!({"binding":{"source_revision":{"resource":"repo","format":"git_sha1","value":HEAD_SHA}}}))}))
    }

    #[test]
    fn submit_delivery_rejects_local_git_and_ambiguous_reads_before_any_write() {
        for case in [
            "local",
            "preview",
            "with_evidence",
            "stale",
            "missing",
            "unbound_summary",
        ] {
            let mut args = pr_args();
            args.dry_run = case == "preview";
            if case == "with_evidence" {
                args.evidence_id = Some("EV-99".into());
            }
            let mut route = pr_route(Some(if case == "unbound_summary" {
                "github"
            } else {
                "local_git"
            }));
            if case == "local" {
                route["data"]["candidate"] = Value::Null;
                route["data"]["selected_current"] = json!(false);
            }
            if case == "stale" {
                route["project_revision"] = json!("61");
            }
            if case == "missing" {
                route["data"]["submission"] = Value::Null;
            }
            let (url, handle) = spawn_mock_team(vec![
                prepare_response("W-2", "60", Some("2")),
                route.to_string(),
            ]);
            let root = setup_bound_project(&url);
            let failure = run_submit_delivery(&root, &args, true).unwrap_err();
            if matches!(case, "local" | "preview" | "with_evidence") {
                assert!(
                    matches!(failure,CliFailure::Local(Error::RuleViolation(ref note)) if note.contains("submit-git"))
                );
            } else {
                assert!(matches!(
                    failure,
                    CliFailure::Local(Error::RuleViolation(_) | Error::SourceConflict(_))
                ));
            }
            let reads = handle.join().unwrap();
            assert_eq!(reads[0]["op"], "work.prepare");
            assert_eq!(reads[1]["op"], "delivery.neutral.inspect");
            assert!(reads[1].get("session_id").is_none());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn submit_delivery_requires_execution_evidence_for_simulated_members() {
        let mut current: Value =
            serde_json::from_str(&prepare_response("W-2", "60", Some("2"))).unwrap();
        current["data"]["published_contract"] = json!({
            "completion_policy": awr_team::ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY
        });
        let (url, handle) = spawn_mock_team(vec![current.to_string(), pr_route(None).to_string()]);
        let root = setup_bound_project(&url);
        let failure = run_submit_delivery(&root, &pr_args(), true).unwrap_err();
        assert!(
            matches!(failure, CliFailure::Local(Error::RuleViolation(note)) if note.contains("--evidence-id"))
        );
        assert_eq!(handle.join().unwrap().len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn submit_delivery_checks_the_requested_evidence_before_replacing_a_registration() {
        for submission in [
            json!({"inspectable":true,"candidate_current":false}),
            json!({"inspectable":false,"candidate_current":true}),
            Value::Null,
        ] {
            let mut args = pr_args();
            args.evidence_id = Some("EV-99".into());
            let mut route = pr_route(Some("github"));
            // The latest evidence may be valid while the supplied ID refers to an older candidate.
            route["data"]["submission"] = json!({"delivery_required":true,
                "inspectable":true,"candidate_current":true});
            let mut evidence = delivery_read(
                json!({"evidence":{"work_id":"W-2","contract_hash":CONTRACT_HASH,
                "evidence_id":"EV-99","status":"active"}}),
            );
            if !submission.is_null() {
                evidence["data"]["evidence"]["submission"] = submission;
            }
            let (url, handle) = spawn_mock_team(vec![
                prepare_response("W-2", "60", Some("2")),
                route.to_string(),
                evidence.to_string(),
            ]);
            let root = setup_bound_project(&url);
            let failure = run_submit_delivery(&root, &args, true).unwrap_err();
            let sent = handle.join().unwrap();
            fs::remove_dir_all(root).unwrap();
            assert!(
                matches!(failure, CliFailure::Local(Error::RuleViolation(_))),
                "{failure:?}"
            );
            assert_eq!(sent[2]["op"], "evidence.inspect");
            assert_eq!(sent[2]["evidence_id"], "EV-99");
            assert!(
                sent.iter()
                    .all(|request| request.get("request_id").is_none())
            );
        }
    }

    #[test]
    fn submit_delivery_accepts_ordinary_evidence_without_candidate_metadata() {
        let mut args = pr_args();
        args.evidence_id = Some("EV-99".into());
        args.dry_run = true;
        let (url, handle) = spawn_mock_team(vec![
            prepare_response("W-2", "60", Some("2")),
            pr_route(None).to_string(),
            delivery_read(
                json!({"evidence":{"work_id":"W-2","contract_hash":CONTRACT_HASH,
                "evidence_id":"EV-99","status":"active"}}),
            )
            .to_string(),
            session_inspect_response("SES-2", "3", "60"),
        ]);
        let root = setup_bound_project(&url);
        run_submit_delivery(&root, &args, true).unwrap();
        let sent = handle.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(sent[2]["op"], "evidence.inspect");
        assert_eq!(sent[3]["op"], "session.inspect");
    }

    #[test]
    fn submit_delivery_keeps_hosted_pr_with_existing_evidence() {
        let mut args = pr_args();
        args.evidence_id = Some("EV-99".into());
        let mut route = pr_route(Some("github"));
        route["data"]["connectors"]
            .as_array_mut()
            .unwrap()
            .push(json!({
            "provider":"local_git","enabled":true,"current_epoch":true,"resource":"other"}));
        let evidence = delivery_read(
            json!({"evidence":{"work_id":"W-2","contract_hash":CONTRACT_HASH,
            "evidence_id":"EV-99","status":"active",
            "submission":{"candidate_current":true,"inspectable":true}}}),
        );
        let (url, handle) = spawn_mock_team(vec![
            prepare_response("W-2", "60", Some("2")),
            route.to_string(),
            evidence.to_string(),
            session_inspect_response("SES-2", "3", "60"),
            r#"{"receipt":{"committed_project_revision":"61","data":{"delivery_id":"PR-1"}}}"#.into(),
            r#"{"receipt":{"committed_project_revision":"62","data":{"round_id":"round","state":"open"}}}"#.into(),
        ]);
        let root = setup_bound_project(&url);
        run_submit_delivery(&root, &args, true).unwrap();
        let sent = handle.join().unwrap();
        assert_eq!(sent[2]["op"], "evidence.inspect");
        assert_eq!(sent[2]["evidence_id"], "EV-99");
        assert_eq!(sent[4]["op"], "delivery.register_pr");
        assert_eq!(sent[5]["op"], "delivery.submit_and_request_review");
        assert_eq!(sent[5]["args"]["evidence_id"], "EV-99");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn submit_delivery_registers_pr_submits_evidence_and_requests_review() {
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-2", "60", Some("2")),
            pr_route(None).to_string(),
            session_inspect_response("SES-2", "3", "60"),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"61","data":{"delivery_id":"DLV-1"}}}"#.into(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"62","data":{"evidence_id":"EV-99"}}}"#.into(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"63","data":{"round_id":"RND-1","state":"open"}}}"#.into(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let args = pr_args();
        run_submit_delivery(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 6);
        assert_eq!(reqs[0]["op"], "work.prepare");
        assert_eq!(reqs[1]["op"], "delivery.neutral.inspect");
        assert_eq!(reqs[2]["op"], "session.inspect");

        assert_valid_envelope(&reqs[3], "delivery.register_pr", "W-2");
        assert_eq!(reqs[3]["args"]["repository"], "originoneai/awr");
        assert_eq!(reqs[3]["args"]["pr_number"], 790);
        assert_eq!(reqs[3]["args"]["head_sha"], HEAD_SHA);
        assert_eq!(
            reqs[3]["args"]["fact_source"],
            "operator_recorded_observation"
        );
        assert_eq!(reqs[3]["args"]["expected_session_version"], "3");

        assert_valid_envelope(&reqs[4], "evidence.submit", "W-2");
        assert_eq!(reqs[4]["expected_project_revision"], "61");
        assert_eq!(reqs[4]["args"]["dirty_tree"], false);
        assert!(
            reqs[4]["args"]["artifact_text"]
                .as_str()
                .unwrap()
                .contains("originoneai/awr#790")
        );

        assert_valid_envelope(&reqs[5], "delivery.submit_and_request_review", "W-2");
        assert_eq!(reqs[5]["expected_project_revision"], "62");
        assert_eq!(reqs[5]["args"]["evidence_id"], "EV-99");
        assert_eq!(reqs[5]["args"]["expected_session_version"], "3");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_opens_only_a_fresh_reviewer_session_and_checks_the_decision() {
        for mode in [
            "preview",
            "closed",
            "self",
            "busy",
            "legacy",
            "legacy_missing",
            "legacy_mismatched",
            "legacy_tampered",
            "legacy_stale",
            "legacy_other_id",
            "legacy_required",
            "fresh",
            "changed",
            "unconfirmed",
        ] {
            let mut page = navigation(vec![], None);
            page["data"]["identity"]["person_id"] = json!("reviewer");
            page["data"]["identity"]["membership_action_ceiling"] = json!(["review.decide"]);
            if mode == "busy" {
                page["data"]["resume"] =
                    json!([{"work_id":"W","workstream_id":WS_ID,"prior_work_pending":false}]);
            }
            let mut reviewed = json!({"project_revision":"42","data":{"review":{
                "round_id":"round","work_id":"W","contract_hash":CONTRACT_HASH,
                "state":if mode=="closed"{"approved"}else{"open"},"author_actor_id":"author-agent",
                "author_person_id":if mode=="self"{"reviewer"}else{"author"},"submission":{"inspectable":true}
            }}});
            if mode.starts_with("legacy") {
                let review = &mut reviewed["data"]["review"];
                review["submission"] = json!({"inspectable":false,"delivery_required":mode=="legacy_required",
                    "reason":"legacy_evidence_review"});
                review["evidence_id"] = json!(if mode == "legacy_other_id" {
                    "other"
                } else {
                    "report"
                });
                review["evidence_provenance"] = json!({
                    "binding_status":if mode=="legacy_mismatched"{"mismatched"}else{"exact"},
                    "review_contract_matches_current":mode!="legacy_stale",
                    "execution_consistency":{"reason":if mode=="legacy_tampered"{"evidence_digest_mismatch"}else{"no_bound_execution"}},
                    "evidence_inspection":{"available":mode!="legacy_missing",
                        "query":{"protocol_version":1,"op":"evidence.inspect","work_id":"W","workstream_id":WS_ID,"evidence_id":"report"}}
                });
            }
            let mut responses = vec![prepare_response("W", "42", Some("2")), page.to_string()];
            if mode != "busy" {
                responses.push(reviewed.to_string());
            }
            if matches!(mode, "fresh" | "legacy" | "changed" | "unconfirmed") {
                responses.push(json!({"ok":true,"receipt":{"op":"session.start","request_id":"rev-session",
                    "committed_project_revision":"43","data":{"session_id":"S","session_version":"1"}}}).to_string());
                responses.push(prepare_response(
                    "W",
                    if mode == "changed" { "44" } else { "43" },
                    Some("2"),
                ));
                if mode != "changed" {
                    responses.push(session_inspect_response("S", "1", "43"));
                    responses.push(json!({"receipt":{"op":"review.decide","request_id":"rev",
                        "work_id":"W","contract_hash":CONTRACT_HASH,"data":{"decision_id":"D",
                        "round_id":if mode=="unconfirmed"{"different"}else{"round"},"decision":"reject"}}}).to_string());
                }
            }
            let (url, server) = spawn_mock_team(responses);
            let dir = setup_bound_project(&url);
            let args = ReviewArgs {
                work: "W".into(),
                session: None,
                decision: ReviewDecisionArg::Return,
                note: "The totals do not match the original records.".into(),
                review_id: Some("round".into()),
                workstream: None,
                request_id: Some("rev".into()),
                remote: None,
                dry_run: mode == "preview",
            };
            let result = run_review(&dir, &args, true);
            if mode.starts_with("legacy_") {
                assert!(
                    matches!(result, Err(CliFailure::Local(Error::SourceConflict(_)))),
                    "{mode}: {result:?}"
                );
            }
            assert_eq!(
                result.is_ok(),
                matches!(mode, "preview" | "fresh" | "legacy"),
                "{mode}"
            );
            let seen = server.join().unwrap();
            let writes = seen
                .iter()
                .filter(|v| v.get("request_id").is_some())
                .map(|v| v["op"].as_str().unwrap())
                .collect::<Vec<_>>();
            match mode {
                "fresh" | "legacy" | "unconfirmed" => {
                    assert_eq!(writes, ["session.start", "review.decide"]);
                    assert_eq!(seen[6]["args"]["session_id"], "S");
                }
                "changed" => assert_eq!(writes, ["session.start"]),
                _ => assert!(writes.is_empty()),
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn review_discovers_open_round_via_review_rounds_and_sends_approve_or_reject() {
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-3", "70", Some("5")),
            session_inspect_response("SES-REV", "2", "70"),
            r#"{"project_revision":"70","data":{"items":[{"round_id":"RND-OLD","state":"rejected"},{"round_id":"RND-OPEN","state":"open"}]}}"#.into(),
            json!({"receipt":{"request_id":"req-rev","op":"review.decide","work_id":"W-3","contract_hash":CONTRACT_HASH,"data":{"round_id":"RND-OPEN","decision_id":"D","decision":"approve"}}}).to_string(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let args = ReviewArgs {
            work: "W-3".into(),
            session: Some("SES-REV".into()),
            decision: ReviewDecisionArg::Approve,
            note: "Verified all acceptance criteria".into(),
            review_id: None,
            workstream: None,
            request_id: Some("req-rev".into()),
            remote: None,
            dry_run: false,
        };
        run_review(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[2]["op"], "review.rounds");
        assert_valid_envelope(&reqs[3], "review.decide", "W-3");
        assert_eq!(
            reqs[3]["args"],
            json!({
                "session_id": "SES-REV",
                "expected_session_version": "2",
                "round_id": "RND-OPEN",
                "decision": "approve",
                "reason": "Verified all acceptance criteria",
            })
        );
        assert_eq!(ReviewDecisionArg::Return.as_wire(), "reject");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn named_handoff_sends_only_the_exact_display_name_after_checkpointing() {
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-4", "80", Some("3")),
            session_inspect_response("SES-4", "4", "80"),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"81","data":{"session_id":"SES-4","session_version":"5","checkpoint_id":"CK-4"}}}"#.into(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"82","data":{"handoff_id":"HO-1","status":"proposed"}}}"#.into(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let mut args = HandoffArgs {
            work: "W-4".into(),
            session: "SES-4".into(),
            summary: "Reviewed the invoices".into(),
            next_action: "Confirm the balance".into(),
            to_actor: Some("other".into()),
            to_name: Some("林 青".into()),
            kind: HandoffKindArg::Execution,
            workstream: None,
            request_id: Some("req-named".into()),
            remote: None,
            dry_run: false,
        };
        assert!(run_handoff(&dir, &args, true).is_err());
        args.to_actor = None;
        run_handoff(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_valid_envelope(&reqs[2], "session.checkpoint", "W-4");
        assert_valid_envelope(&reqs[3], "handoff.propose", "W-4");
        assert_eq!(reqs[3]["args"]["to_person_name"], "林 青");
        assert!(reqs[3]["args"].get("to_person_id").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_checkpoints_then_proposes_with_incremented_session_version() {
        let mut previous: Value =
            serde_json::from_str(&session_inspect_response("SES-4", "4", "80")).unwrap();
        previous["data"]["items"][0]["contract_matches_current"] = json!(true);
        previous["data"]["items"][0]["contract_hash"] = json!(CONTRACT_HASH);
        previous["data"]["items"][0]["open_loops"] = json!(["Verify rollback"]);
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-4", "80", Some("3")),
            previous.to_string(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"81","data":{"session_id":"SES-4","session_version":"5","checkpoint_id":"CK-4"}}}"#.into(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"82","data":{"handoff_id":"HO-1","status":"proposed"}}}"#.into(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let args = HandoffArgs {
            work: "W-4".into(),
            session: "SES-4".into(),
            summary: "Completed schema migration".into(),
            next_action: "Run end-to-end tests".into(),
            to_actor: Some("person-bob".into()),
            to_name: None,
            kind: HandoffKindArg::Execution,
            workstream: None,
            request_id: Some("req-ho".into()),
            remote: None,
            dry_run: false,
        };
        run_handoff(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 4);
        assert_valid_envelope(&reqs[2], "session.checkpoint", "W-4");
        assert_eq!(reqs[2]["args"]["expected_session_version"], "4");
        assert_eq!(reqs[2]["args"]["open_loops"], json!(["Verify rollback"]));
        assert_valid_envelope(&reqs[3], "handoff.propose", "W-4");
        assert_eq!(reqs[3]["expected_project_revision"], "81");
        assert_eq!(reqs[3]["args"]["expected_session_version"], "5");
        assert_eq!(reqs[3]["args"]["kind"], "execution");
        assert_eq!(reqs[3]["args"]["to_person_id"], "person-bob");
        assert!(
            reqs[3]["args"]["handoff_id"]
                .as_str()
                .unwrap()
                .starts_with("HO-")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_github_and_gitlab_pr_urls() {
        assert_eq!(
            parse_pr_url("https://github.com/originoneai/awr/pull/789"),
            Some(("originoneai/awr".into(), 789))
        );
        assert_eq!(
            parse_pr_url("https://github.com/originoneai/awr/pull/789/files"),
            Some(("originoneai/awr".into(), 789))
        );
        assert_eq!(
            parse_pr_url("https://gitlab.example.com/team/sub/repo/-/merge_requests/42"),
            Some(("team/sub/repo".into(), 42))
        );
        assert_eq!(parse_pr_url("https://example.com/not-a-pr"), None);
    }
}
