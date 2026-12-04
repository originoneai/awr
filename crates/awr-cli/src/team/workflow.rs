//! High-level Agent workflow facade commands (`AWR-TGA-005`).
//!
//! Wraps multi-step atomic Team query/command sequences (`work.prepare`, `session.start`,
//! `claim.acquire`, `session.checkpoint`, `delivery.*`, `review.decide`, `handoff.propose`,
//! `work.recovery`) behind 6 intent-level CLI commands while preserving all underlying
//! optimistic-concurrency preconditions and audit trails.

use super::binding::load_project_binding;
use super::client::TeamClient;
use super::{print_value, resolve_team_client};
use crate::cli_failure::CliResult;
use crate::git_hooks::git_head_sha;
use crate::remote::remote_name;
use awr_core::{Error, Id};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

const DEFAULT_CLAIM_TTL_SECONDS: i32 = 3600;

#[derive(Debug, Args)]
pub struct PickupArgs {
    /// Target Team work ID. When omitted, selects the first `prepare` candidate from `work.next`.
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
    /// Active reviewer session ID.
    #[arg(long)]
    pub session: String,
    /// Review verdict: approve or return.
    #[arg(long, value_enum)]
    pub decision: ReviewDecisionArg,
    /// Concrete review rationale or required rework note.
    #[arg(long)]
    pub note: String,
    /// Optional review round ID (auto-discovered from `review.rounds` when omitted).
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

pub(crate) struct TeamCheckpointInput<'a> {
    pub request_id: &'a str,
    pub work_id: &'a str,
    pub session_id: Option<&'a str>,
    pub next_action: &'a str,
    pub open_loops: &'a [String],
    pub phase: &'a str,
    pub summary: &'a str,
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
        "progress": progress,
    })
}

pub(crate) fn build_dry_run_checkpoint_command(
    workstream: Option<&str>,
    input: &TeamCheckpointInput<'_>,
) -> Value {
    let session_placeholder = input.session_id.unwrap_or("<from work.recovery>");
    let args = build_checkpoint_args(
        session_placeholder,
        "<from session.inspect>",
        "<from work.prepare>",
        input.next_action,
        input.open_loops,
        input.phase,
        input.summary,
        input.artifacts,
    );
    json!({
        "protocol_version": 1,
        "request_id": input.request_id,
        "op": "session.checkpoint",
        "workstream_id": workstream.unwrap_or("<from work.prepare>"),
        "work_id": input.work_id,
        "coordinator_epoch": "<from work.prepare>",
        "expected_project_revision": "<from work.prepare>",
        "expected_authority_version": "<from work.prepare>",
        "expected_ownership_version": "<from work.prepare>",
        "expected_contract_hash": "<from work.prepare>",
        "args": args,
    })
}

pub(super) fn submit_team_checkpoint(
    client: &TeamClient,
    workstream: Option<&str>,
    input: &TeamCheckpointInput<'_>,
) -> CliResult<(String, Value)> {
    let prepared = PreparedWork::fetch(client, input.work_id, workstream, input.session_id)?;
    let (session_id, session_version) = resolve_session_and_version(
        client,
        input.work_id,
        input.session_id,
        Some(&prepared.workstream_id),
    )?;
    let args = build_checkpoint_args(
        &session_id,
        &session_version,
        &prepared.context_hash,
        input.next_action,
        input.open_loops,
        input.phase,
        input.summary,
        input.artifacts,
    );
    let cmd = prepared.build_command("session.checkpoint", input.request_id, args);
    let response = client.command_raw(&cmd)?;
    Ok((session_id, response))
}

pub fn run_pickup(project: &Path, args: &PickupArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let binding = load_project_binding(&root)?;
    let workstream = args
        .workstream
        .clone()
        .or_else(|| binding.as_ref().and_then(|b| b.workstream_id.clone()));
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

    let work_id = match &args.work {
        Some(w) => w.clone(),
        None => {
            let mut next_q = json!({"protocol_version": 1, "op": "work.next", "limit": 20});
            if let Some(ws) = &workstream {
                next_q["workstream_id"] = json!(ws);
            }
            let next_res = client.query_raw(&next_q)?;
            pick_first_ready_work(&next_res).ok_or_else(|| {
                Error::NotFound(
                    "ready Team work item from work.next; specify WORK_ID explicitly".into(),
                )
            })?
        }
    };

    let mut prepared = PreparedWork::fetch(&client, &work_id, workstream.as_deref(), None)?;
    let req_prefix = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("pickup-{}", Id::new()));
    let conversation_id = bounded_identity(
        args.external_session
            .as_deref()
            .unwrap_or(&format!("cli-pickup-{req_prefix}")),
    );
    let start_cmd = prepared.build_command(
        "session.start",
        &format!("{req_prefix}-session"),
        json!({
            "conversation_id": conversation_id,
        }),
    );

    if args.dry_run {
        let planned_claim = prepared.build_command(
            "claim.acquire",
            &format!("{req_prefix}-claim"),
            json!({
                "session_id": "<from session.start response>",
                "expected_session_version": "<from session.start response>",
                "expected_work_version": prepared.work_version,
                "ttl_seconds": DEFAULT_CLAIM_TTL_SECONDS,
            }),
        );
        let preview = json!({
            "ok": true,
            "dry_run": true,
            "work_id": work_id,
            "workstream_id": prepared.workstream_id,
            "project_revision": prepared.project_revision,
            "planned_commands": [start_cmd, planned_claim],
        });
        print_value(&preview, json_output);
        return Ok(());
    }

    let started = client.command_raw(&start_cmd)?;
    prepared.advance_revision(&started);
    let session_id = extract_session_id(&started).ok_or_else(|| {
        Error::Storage("session.start response did not include session_id".into())
    })?;
    let session_version =
        extract_session_version(&started, Some(&session_id)).unwrap_or_else(|| "1".to_owned());

    let claim_cmd = prepared.build_command(
        "claim.acquire",
        &format!("{req_prefix}-claim"),
        json!({
            "session_id": session_id,
            "expected_session_version": session_version,
            "expected_work_version": prepared.work_version,
            "ttl_seconds": DEFAULT_CLAIM_TTL_SECONDS,
        }),
    );
    let claimed = client.command_raw(&claim_cmd)?;

    let companion_bound = if let (Some(c), Some(ext)) = (&args.client, &args.external_session) {
        let store = awr_store::LocalCompanionStore::open(&root)?;
        store.upsert_binding(c, ext, &work_id, Some(&session_id), "team-pickup")?;
        true
    } else {
        false
    };

    let out = json!({
        "ok": true,
        "work_id": work_id,
        "session_id": session_id,
        "companion_bound": companion_bound,
        "session": started,
        "claim": claimed,
    });
    print_value(&out, json_output);
    Ok(())
}

pub fn run_sync_checkpoint(
    project: &Path,
    args: &SyncCheckpointArgs,
    json_output: bool,
) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = resolve_workstream(&root, args.workstream.as_deref())?;
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;
    let prepared = PreparedWork::fetch(
        &client,
        &args.work,
        workstream.as_deref(),
        Some(&args.session),
    )?;
    let session_version = fetch_session_version(
        &client,
        &args.work,
        &args.session,
        Some(&prepared.workstream_id),
    )?;

    let req_id = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("sync-ckpt-{}", Id::new()));
    let cmd = prepared.build_command(
        "session.checkpoint",
        &req_id,
        build_checkpoint_args(
            &args.session,
            &session_version,
            &prepared.context_hash,
            &args.next_action,
            &args.open_loop,
            "implementing",
            &args.summary,
            &[],
        ),
    );

    if args.dry_run {
        print_value(
            &json!({"ok": true, "dry_run": true, "payload": cmd}),
            json_output,
        );
        return Ok(());
    }
    let response = client.command_raw(&cmd)?;
    print_value(
        &json!({"ok": true, "request_id": req_id, "remote_response": response}),
        json_output,
    );
    Ok(())
}

pub fn run_submit_delivery(
    project: &Path,
    args: &SubmitDeliveryArgs,
    json_output: bool,
) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = resolve_workstream(&root, args.workstream.as_deref())?;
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

    let mut prepared = PreparedWork::fetch(
        &client,
        &args.work,
        workstream.as_deref(),
        Some(&args.session),
    )?;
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

pub fn run_review(project: &Path, args: &ReviewArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = resolve_workstream(&root, args.workstream.as_deref())?;
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

    let prepared = PreparedWork::fetch(
        &client,
        &args.work,
        workstream.as_deref(),
        Some(&args.session),
    )?;
    let session_version = fetch_session_version(
        &client,
        &args.work,
        &args.session,
        Some(&prepared.workstream_id),
    )?;
    let round_id = match &args.review_id {
        Some(id) => id.clone(),
        None => discover_open_review_round(&client, &args.work, &prepared.workstream_id)?,
    };

    let req_id = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("review-{}", Id::new()));
    let cmd = prepared.build_command(
        "review.decide",
        &req_id,
        json!({
            "session_id": args.session,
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
    print_value(
        &json!({"ok": true, "request_id": req_id, "round_id": round_id, "remote_response": response}),
        json_output,
    );
    Ok(())
}

pub fn run_handoff(project: &Path, args: &HandoffArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = resolve_workstream(&root, args.workstream.as_deref())?;
    let to_person_id = args
        .to_actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::InvalidInput(
                "provide --to-person <PERSON_ID> (or --to-actor) for handoff.propose".into(),
            )
        })?;
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

    let mut prepared = PreparedWork::fetch(
        &client,
        &args.work,
        workstream.as_deref(),
        Some(&args.session),
    )?;
    let session_version = fetch_session_version(
        &client,
        &args.work,
        &args.session,
        Some(&prepared.workstream_id),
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
            &[],
            "implementing",
            &args.summary,
            &[],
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
                "to_person_id": to_person_id,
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

    let ckpt_resp = client.command_raw(&ckpt_cmd)?;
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
            "to_person_id": to_person_id,
        }),
    );
    let handoff_resp = client.command_raw(&handoff_cmd)?;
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

pub fn run_recover(project: &Path, args: &RecoverArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = resolve_workstream(&root, args.workstream.as_deref())?;
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;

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

    let has_unknown_exec = observation.to_string().contains("unknown_outcome");
    let has_sessions = recovery
        .pointer("/data/items")
        .or_else(|| recovery.pointer("/data/sessions"))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());

    let (diagnosis, next_action) = if has_unknown_exec {
        (
            "execution_unknown_outcome",
            format!(
                "Inspect recorded execution state (`awr team work observe {}`) and run `execution.reconcile` with an authorized reviewer/admin credential.",
                args.work
            ),
        )
    } else if has_sessions {
        (
            "resumable_sessions_found",
            format!(
                "Review latest checkpoint from `work.recovery` and resume or sync via `awr team sync-checkpoint --work {} --session <SESSION_ID> ...`.",
                args.work
            ),
        )
    } else {
        (
            "ready_for_fresh_pickup",
            format!("awr team pickup {}", args.work),
        )
    };

    let report = json!({
        "ok": true,
        "work_id": args.work,
        "diagnosis": diagnosis,
        "next_action": next_action,
        "recovery": recovery,
        "observation": observation,
    });
    print_value(&report, json_output);
    Ok(())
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

fn resolve_session_and_version(
    client: &TeamClient,
    work_id: &str,
    session_id: Option<&str>,
    workstream: Option<&str>,
) -> CliResult<(String, String)> {
    if let Some(sid) = session_id {
        let ver = fetch_session_version(client, work_id, sid, workstream)?;
        return Ok((sid.to_owned(), ver));
    }
    let mut q = json!({
        "protocol_version": 1,
        "op": "work.recovery",
        "work_id": work_id,
    });
    if let Some(ws) = workstream {
        q["workstream_id"] = json!(ws);
    }
    let recovery = client.query_raw(&q)?;
    let items = recovery
        .pointer("/data/items")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Error::NotFound(format!(
                "no active remote Team session found for `{work_id}`; pass --session <REMOTE_SESSION_ID>"
            ))
        })?;
    let selected = items
        .iter()
        .find(|item| item.get("state").and_then(Value::as_str) == Some("active"))
        .or_else(|| items.first())
        .ok_or_else(|| {
            Error::NotFound(format!(
                "no active remote Team session found for `{work_id}`; pass --session <REMOTE_SESSION_ID>"
            ))
        })?;
    let sid = selected
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Storage("work.recovery item missing session_id".into()))?
        .to_owned();
    let ver = selected
        .get("session_version")
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .ok_or_else(|| Error::Storage("work.recovery item missing session_version".into()))?;
    Ok((sid, ver))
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
        .or_else(|| items.last())
        .and_then(|r| r.get("round_id").and_then(Value::as_str))
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::NotFound(format!(
                "no open review round found for `{work_id}`; pass --review-id <ROUND_ID>"
            ))
            .into()
        })
}

fn pick_first_ready_work(next_response: &Value) -> Option<String> {
    next_response
        .pointer("/data/items")
        .and_then(Value::as_array)?
        .iter()
        .find(|item| item.get("navigation").and_then(Value::as_str) == Some("prepare"))
        .and_then(|item| item.get("work_id").and_then(Value::as_str))
        .map(str::to_owned)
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
        let matched = expected_session_id
            .and_then(|sid| {
                items
                    .iter()
                    .find(|item| item.get("session_id").and_then(Value::as_str) == Some(sid))
            })
            .or_else(|| items.first());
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

fn bounded_identity(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).take(128).collect();
    if cleaned.is_empty() {
        format!("cli-{}", Id::new())
    } else {
        cleaned
    }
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
                received.push(serde_json::from_slice(&req_bytes).unwrap());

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

    #[test]
    fn pickup_emits_strict_workstream_commands_and_binds_companion() {
        let (mcp_url, server) = spawn_mock_team(vec![
            r#"{"project_revision":"42","data":{"items":[{"work_id":"W-WAIT","navigation":"waiting_dependency"},{"work_id":"W-READY","navigation":"prepare"}]}}"#.into(),
            prepare_response("W-READY", "42", None),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"43","data":{"session_id":"SES-1","session_version":"1","state":"active"}}}"#.into(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"44","data":{"claim_id":"CLM-1"}}}"#.into(),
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
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0]["op"], "work.next");
        assert_eq!(reqs[1]["op"], "work.prepare");
        assert_eq!(reqs[1]["work_id"], "W-READY");

        assert_valid_envelope(&reqs[2], "session.start", "W-READY");
        assert_eq!(reqs[2]["expected_project_revision"], "42");
        assert_eq!(reqs[2]["args"], json!({"conversation_id": "thread-1"}));

        assert_valid_envelope(&reqs[3], "claim.acquire", "W-READY");
        assert_eq!(reqs[3]["expected_project_revision"], "43");
        assert_eq!(
            reqs[3]["args"],
            json!({
                "session_id": "SES-1",
                "expected_session_version": "1",
                "expected_work_version": "0",
                "ttl_seconds": DEFAULT_CLAIM_TTL_SECONDS,
            })
        );

        let companion = awr_store::LocalCompanionStore::open(&dir).unwrap();
        let bound = companion.get_binding("codex", "thread-1").unwrap().unwrap();
        assert_eq!(bound.work_ref, "W-READY");
        assert_eq!(bound.remote_session_id.as_deref(), Some("SES-1"));

        let _ = fs::remove_dir_all(&dir);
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
        assert_eq!(
            reqs[2]["args"],
            json!({
                "session_id": "SES-9",
                "expected_session_version": "7",
                "context_hash": CONTEXT_HASH,
                "next_action": "Run integration tests",
                "open_loops": ["Check CI"],
                "progress": {
                    "phase": "implementing",
                    "summary": "Implemented facade",
                }
            })
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn submit_delivery_registers_pr_submits_evidence_and_requests_review() {
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-2", "60", Some("2")),
            session_inspect_response("SES-2", "3", "60"),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"61","data":{"delivery_id":"DLV-1"}}}"#.into(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"62","data":{"evidence_id":"EV-99"}}}"#.into(),
            r#"{"replayed":false,"receipt":{"committed_project_revision":"63","data":{"round_id":"RND-1","state":"open"}}}"#.into(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let args = SubmitDeliveryArgs {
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
        };
        run_submit_delivery(&dir, &args, true).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 5);
        assert_eq!(reqs[0]["op"], "work.prepare");
        assert_eq!(reqs[1]["op"], "session.inspect");

        assert_valid_envelope(&reqs[2], "delivery.register_pr", "W-2");
        assert_eq!(reqs[2]["args"]["repository"], "originoneai/awr");
        assert_eq!(reqs[2]["args"]["pr_number"], 790);
        assert_eq!(reqs[2]["args"]["head_sha"], HEAD_SHA);
        assert_eq!(
            reqs[2]["args"]["fact_source"],
            "operator_recorded_observation"
        );
        assert_eq!(reqs[2]["args"]["expected_session_version"], "3");

        assert_valid_envelope(&reqs[3], "evidence.submit", "W-2");
        assert_eq!(reqs[3]["expected_project_revision"], "61");
        assert_eq!(reqs[3]["args"]["dirty_tree"], false);
        assert!(
            reqs[3]["args"]["artifact_text"]
                .as_str()
                .unwrap()
                .contains("originoneai/awr#790")
        );

        assert_valid_envelope(&reqs[4], "delivery.submit_and_request_review", "W-2");
        assert_eq!(reqs[4]["expected_project_revision"], "62");
        assert_eq!(reqs[4]["args"]["evidence_id"], "EV-99");
        assert_eq!(reqs[4]["args"]["expected_session_version"], "3");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_discovers_open_round_via_review_rounds_and_sends_approve_or_reject() {
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-3", "70", Some("5")),
            session_inspect_response("SES-REV", "2", "70"),
            r#"{"project_revision":"70","data":{"items":[{"round_id":"RND-OLD","state":"rejected"},{"round_id":"RND-OPEN","state":"open"}]}}"#.into(),
            r#"{"project_revision":"71","data":{"round_id":"RND-OPEN","decision":"approve"}}"#.into(),
        ]);
        let dir = setup_bound_project(&mcp_url);
        let args = ReviewArgs {
            work: "W-3".into(),
            session: "SES-REV".into(),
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
    fn handoff_checkpoints_then_proposes_with_incremented_session_version() {
        let (mcp_url, server) = spawn_mock_team(vec![
            prepare_response("W-4", "80", Some("3")),
            session_inspect_response("SES-4", "4", "80"),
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
