//! High-level Agent workflow facade commands (`AWR-TGA-005`).
//!
//! Wraps multi-step atomic Team query/command sequences (`work.prepare`, `session.start`,
//! `claim.acquire`, `session.checkpoint`, `delivery.*`, `review.decide`, `handoff.propose`,
//! `work.recovery`) behind 6 intent-level CLI commands while preserving all underlying
//! optimistic-concurrency preconditions and audit trails.

use super::binding::load_project_binding;
use super::{print_value, resolve_team_client};
use crate::cli_failure::CliResult;
use crate::remote::remote_name;
use awr_core::{Error, Id};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};
use std::path::Path;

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
    /// Optional delivery summary included with the review request.
    #[arg(long)]
    pub summary: Option<String>,
    /// Optional workstream ULID.
    #[arg(long)]
    pub workstream: Option<String>,
    /// Stable request ID prefix for idempotent Team submission.
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Preview the PR registration and review-request payloads without writing.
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
            Self::Approve => "accept",
            Self::Return => "return",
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
    /// Optional review round ID (auto-discovered from `review.inspect` when omitted).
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
    /// Optional target actor ID to propose handoff to.
    #[arg(long)]
    pub to_actor: Option<String>,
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

    let mut prep_q = json!({
        "protocol_version": 1,
        "op": "work.prepare",
        "work_id": work_id,
    });
    if let Some(ws) = &workstream {
        prep_q["workstream_id"] = json!(ws);
    }
    let prepared = client.query_raw(&prep_q)?;
    let project_revision = extract_revision(&prepared);
    let req_prefix = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("pickup-{}", Id::new()));

    let mut start_cmd = json!({
        "protocol_version": 1,
        "request_id": format!("{req_prefix}-session"),
        "op": "session.start",
        "work_id": work_id,
    });
    if let Some(ws) = &workstream {
        start_cmd["workstream_id"] = json!(ws);
    }
    if let Some(rev) = &project_revision {
        start_cmd["expected_project_revision"] = json!(rev);
    }

    if args.dry_run {
        let preview = json!({
            "ok": true,
            "dry_run": true,
            "work_id": work_id,
            "workstream_id": workstream,
            "project_revision": project_revision,
            "planned_commands": [
                start_cmd,
                {
                    "protocol_version": 1,
                    "request_id": format!("{req_prefix}-claim"),
                    "op": "claim.acquire",
                    "work_id": work_id,
                    "session_id": "<from session.start response>",
                }
            ]
        });
        print_value(&preview, json_output);
        return Ok(());
    }

    let started = client.command_raw(&start_cmd)?;
    let session_id = extract_session_id(&started).ok_or_else(|| {
        Error::Storage("session.start response did not include session_id".into())
    })?;
    let session_version = extract_session_version(&started);

    let mut claim_cmd = json!({
        "protocol_version": 1,
        "request_id": format!("{req_prefix}-claim"),
        "op": "claim.acquire",
        "work_id": work_id,
        "session_id": session_id,
    });
    if let Some(ws) = &workstream {
        claim_cmd["workstream_id"] = json!(ws);
    }
    if let Some(ver) = &session_version {
        claim_cmd["expected_session_version"] = json!(ver);
    }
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
    let inspected = inspect_session(&client, &args.session, &args.work, workstream.as_deref())?;
    let session_version = extract_session_version(&inspected);
    let project_revision = extract_revision(&inspected);

    let req_id = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("sync-ckpt-{}", Id::new()));
    let mut cmd = json!({
        "protocol_version": 1,
        "request_id": req_id,
        "op": "session.checkpoint",
        "work_id": args.work,
        "session_id": args.session,
        "summary": args.summary,
        "next_action": args.next_action,
        "open_loops": args.open_loop,
    });
    if let Some(ws) = &workstream {
        cmd["workstream_id"] = json!(ws);
    }
    if let Some(ver) = &session_version {
        cmd["expected_session_version"] = json!(ver);
    }
    if let Some(rev) = &project_revision {
        cmd["expected_project_revision"] = json!(rev);
    }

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
    let inspected = inspect_session(&client, &args.session, &args.work, workstream.as_deref())?;
    let session_version = extract_session_version(&inspected);
    let req_prefix = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("submit-{}", Id::new()));

    let mut register_cmd = json!({
        "protocol_version": 1,
        "request_id": format!("{req_prefix}-pr"),
        "op": "delivery.register_pr",
        "work_id": args.work,
        "session_id": args.session,
        "pr_url": args.pr_url,
    });
    let mut review_cmd = json!({
        "protocol_version": 1,
        "request_id": format!("{req_prefix}-review"),
        "op": "delivery.submit_and_request_review",
        "work_id": args.work,
        "session_id": args.session,
        "summary": args.summary.as_deref().unwrap_or("Ready for independent review"),
    });
    if let Some(ws) = &workstream {
        register_cmd["workstream_id"] = json!(ws);
        review_cmd["workstream_id"] = json!(ws);
    }
    if let Some(ver) = &session_version {
        register_cmd["expected_session_version"] = json!(ver);
    }

    if args.dry_run {
        print_value(
            &json!({
                "ok": true,
                "dry_run": true,
                "planned_commands": [register_cmd, review_cmd],
            }),
            json_output,
        );
        return Ok(());
    }
    let pr_resp = client.command_raw(&register_cmd)?;
    if let Some(next_ver) = extract_session_version(&pr_resp) {
        review_cmd["expected_session_version"] = json!(next_ver);
    }
    let review_resp = client.command_raw(&review_cmd)?;
    print_value(
        &json!({
            "ok": true,
            "pr_registration": pr_resp,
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

    let mut inspect_q = json!({
        "protocol_version": 1,
        "op": "review.inspect",
        "work_id": args.work,
    });
    if let Some(ws) = &workstream {
        inspect_q["workstream_id"] = json!(ws);
    }
    let inspected = client.query_raw(&inspect_q)?;
    let review_id = args.review_id.clone().or_else(|| {
        inspected
            .pointer("/data/review/review_id")
            .or_else(|| inspected.pointer("/data/review_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let req_id = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("review-{}", Id::new()));

    let mut cmd = json!({
        "protocol_version": 1,
        "request_id": req_id,
        "op": "review.decide",
        "work_id": args.work,
        "session_id": args.session,
        "decision": args.decision.as_wire(),
        "note": args.note,
    });
    if let Some(ws) = &workstream {
        cmd["workstream_id"] = json!(ws);
    }
    if let Some(rid) = &review_id {
        cmd["review_id"] = json!(rid);
    }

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

pub fn run_handoff(project: &Path, args: &HandoffArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let workstream = resolve_workstream(&root, args.workstream.as_deref())?;
    let (client, _) = resolve_team_client(&root, args.remote.as_deref())?;
    let inspected = inspect_session(&client, &args.session, &args.work, workstream.as_deref())?;
    let session_version = extract_session_version(&inspected);
    let req_prefix = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("handoff-{}", Id::new()));

    let mut ckpt_cmd = json!({
        "protocol_version": 1,
        "request_id": format!("{req_prefix}-ckpt"),
        "op": "session.checkpoint",
        "work_id": args.work,
        "session_id": args.session,
        "summary": args.summary,
        "next_action": args.next_action,
    });
    let mut handoff_cmd = json!({
        "protocol_version": 1,
        "request_id": format!("{req_prefix}-propose"),
        "op": "handoff.propose",
        "work_id": args.work,
        "session_id": args.session,
        "summary": args.summary,
    });
    if let Some(to) = &args.to_actor {
        handoff_cmd["to_actor_id"] = json!(to);
    }
    if let Some(ws) = &workstream {
        ckpt_cmd["workstream_id"] = json!(ws);
        handoff_cmd["workstream_id"] = json!(ws);
    }
    if let Some(ver) = &session_version {
        ckpt_cmd["expected_session_version"] = json!(ver);
    }

    if args.dry_run {
        print_value(
            &json!({
                "ok": true,
                "dry_run": true,
                "planned_commands": [ckpt_cmd, handoff_cmd],
            }),
            json_output,
        );
        return Ok(());
    }
    let ckpt_resp = client.command_raw(&ckpt_cmd)?;
    if let Some(next_ver) = extract_session_version(&ckpt_resp) {
        handoff_cmd["expected_session_version"] = json!(next_ver);
    }
    let handoff_resp = client.command_raw(&handoff_cmd)?;
    print_value(
        &json!({
            "ok": true,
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
        .pointer("/data/sessions")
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

fn inspect_session(
    client: &super::client::TeamClient,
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
    value.get("project_revision").and_then(|v| {
        v.as_str()
            .map(str::to_owned)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    })
}

fn extract_session_id(value: &Value) -> Option<String> {
    value
        .pointer("/data/session/session_id")
        .or_else(|| value.pointer("/data/session/id"))
        .or_else(|| value.pointer("/data/session_id"))
        .or_else(|| value.pointer("/session/id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn extract_session_version(value: &Value) -> Option<String> {
    value
        .pointer("/data/session/version")
        .or_else(|| value.pointer("/data/version"))
        .or_else(|| value.pointer("/session/version"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_mock_team(responses: Vec<&'static str>) -> (String, thread::JoinHandle<Vec<Value>>) {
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
                "workstream_id": "WS-MAIN"
            }))
            .unwrap(),
        )
        .unwrap();
        dir
    }

    #[test]
    fn pickup_auto_selects_ready_work_starts_session_claims_and_binds_companion() {
        let (mcp_url, server) = spawn_mock_team(vec![
            r#"{"project_revision":"42","data":{"items":[{"work_id":"W-WAIT","navigation":"waiting_dependency"},{"work_id":"W-READY","navigation":"prepare"}]}}"#,
            r#"{"project_revision":"42","data":{"work_id":"W-READY"}}"#,
            r#"{"project_revision":"43","data":{"session":{"session_id":"SES-1","version":"1"}}}"#,
            r#"{"project_revision":"44","data":{"claim":{"claim_id":"CLM-1"}}}"#,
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
        assert_eq!(reqs[2]["op"], "session.start");
        assert_eq!(reqs[2]["expected_project_revision"], "42");
        assert_eq!(reqs[3]["op"], "claim.acquire");
        assert_eq!(reqs[3]["session_id"], "SES-1");
        assert_eq!(reqs[3]["expected_session_version"], "1");

        let companion = awr_store::LocalCompanionStore::open(&dir).unwrap();
        let bound = companion.get_binding("codex", "thread-1").unwrap().unwrap();
        assert_eq!(bound.work_ref, "W-READY");
        assert_eq!(bound.remote_session_id.as_deref(), Some("SES-1"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_checkpoint_reads_latest_session_version_and_submits_checkpoint() {
        let (mcp_url, server) = spawn_mock_team(vec![
            r#"{"project_revision":"50","data":{"session":{"session_id":"SES-9","version":"7"}}}"#,
            r#"{"project_revision":"51","data":{"checkpoint_id":"CK-1"}}"#,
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
        assert_eq!(reqs[0]["op"], "session.inspect");
        assert_eq!(reqs[1]["op"], "session.checkpoint");
        assert_eq!(reqs[1]["expected_session_version"], "7");
        assert_eq!(reqs[1]["expected_project_revision"], "50");

        let _ = fs::remove_dir_all(&dir);
    }
}
