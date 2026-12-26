//! Report effects against a specific execution. Only the caller can say what
//! changed, whether the executor stopped and whether external effects occurred.
use super::*;
use crate::team::{QueryRequest, RecordWorkSelection, output, selector};
use awr_store::companion::OutboxState;
use awr_team::{ExecutionSettlementMode, ExecutionSettlementPolicy};
use cap_std::fs::Dir;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Debug, Args)]
pub struct ExecutionReportArgs {
    /// Exact execution returned when the run started.
    #[arg(value_name = "EXECUTION_ID", value_parser = selector)]
    execution: String,
    #[command(flatten)]
    selection: RecordWorkSelection,
    /// Optional confirming workstream ULID.
    #[arg(long)]
    workstream: Option<Id>,
    /// What actually happened. Use unknown when the outcome is uncertain.
    #[arg(long, value_parser = ["succeeded", "failed", "cancelled", "unknown"])]
    outcome: String,
    /// Describe the result and any unresolved effects. Omit secrets.
    #[arg(long)]
    note: String,
    /// Required for success. Hash a project file's exact bytes locally for later evidence submission.
    #[arg(long, required_if_eq("outcome", "succeeded"), value_name = "PATH")]
    output_file: Option<PathBuf>,
    /// Changed paths only, including imports and deletions. Exclude files only read by tests.
    #[arg(long, required_unless_present = "no_changes", value_name = "PATH")]
    observed_path: Vec<String>,
    /// Confirm a genuine change outside the admitted scope. It will require recovery.
    #[arg(long, requires = "observed_path")]
    confirm_out_of_scope: bool,
    /// Explicitly declare that the run changed no workspace paths.
    #[arg(long, conflicts_with = "observed_path")]
    no_changes: bool,
    /// Have all processes for this run stopped, including tests and local servers?
    #[arg(long, requires = "no_external_effects")]
    executor_stopped: Option<bool>,
    /// Did all effects stay in the workspace? Use false for prior or uncertain external effects.
    #[arg(long, requires = "executor_stopped")]
    no_external_effects: Option<bool>,
    /// Stable request ID for this exact report. Defaults to a new ID.
    #[arg(long, value_parser = selector)]
    request_id: Option<String>,
    /// Read live bindings and preview the report without sending or queuing it.
    #[arg(long)]
    dry_run: bool,
}

fn output_digest(root: &Path, path: &Path) -> awr_core::Result<String> {
    let invalid = || {
        Error::InvalidInput("Select a readable, regular --output-file inside this project.".into())
    };
    let dir = Dir::open_ambient_dir(root, cap_std::ambient_authority()).map_err(|_| invalid())?;
    let path = path.strip_prefix(root).unwrap_or(path);
    if !dir.is_file(path) {
        return Err(invalid());
    }
    let mut file = dir.open(path).map_err(|_| invalid())?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).map_err(|_| invalid())?;
    Ok(format!("{:x}", digest.finalize()))
}

fn environment_digest() -> String {
    // This describes the reporting host only. Never read a process environment dump.
    let description = format!(
        "awr-cli/{} {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    format!("{:x}", Sha256::digest(description))
}

fn stale() -> Error {
    Error::SourceConflict(
        "The execution, current claim, session or contract could not be confirmed. Inspect the original run with `awr team execution inspect` and check `awr team recover` before reporting. Do not restart it.".into()
    )
}

fn version(v: &Value) -> awr_core::Result<&str> {
    v.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 18
                && !s.starts_with('0')
                && s.bytes().all(|b| b.is_ascii_digit())
        })
        .ok_or_else(stale)
}

impl ExecutionReportArgs {
    fn validate(&self) -> awr_core::Result<()> {
        if self.note.trim().is_empty() || self.note.len() > 4096 || self.note.contains('\0') {
            return Err(Error::InvalidInput(
                "Provide a nonblank --note of at most 4096 UTF-8 bytes.".into(),
            ));
        }
        if self.observed_path.is_empty() != self.no_changes
            || self.observed_path.len() > 128
            || self.observed_path.iter().any(|p| !valid_execution_path(p))
        {
            return Err(Error::InvalidInput("Use --no-changes or repeat --observed-path for up to 128 project-relative paths with no empty, dot or parent components, backslashes, colons or control characters.".into()));
        }
        Ok(())
    }

    fn settlement(&self, run: &Value, contract: &Value) -> awr_core::Result<Option<Value>> {
        let hint = &run["terminal_reporting"];
        let policy = &contract["execution_settlement"];
        if policy.is_null() && hint.is_null() {
            if self.executor_stopped.is_some() || self.no_external_effects.is_some() {
                return Err(Error::InvalidInput("This task has no workspace settlement policy. Omit both workspace declarations to record a report for authorized recovery.".into()));
            }
            return Ok(None);
        }
        let policy: ExecutionSettlementPolicy =
            serde_json::from_value(policy.clone()).map_err(|_| stale())?;
        policy.validate().map_err(|_| stale())?;
        let action = &hint["action"];
        let binding = &action["workspace_settlement"];
        if action["op"] != "execution.report"
            || binding["workspace_id"] != policy.workspace_id
            || binding["claim_id"] != run["claim_id"]
            || string_at(binding, "/claim_id").is_none()
            || binding["input_digest"] != run["input_digest"]
            || !binding["input_digest"].as_str().is_some_and(|v| {
                v.len() == 64
                    && v.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            || version(&binding["expected_fence"])? != run["fence"]
            || (policy.mode == ExecutionSettlementMode::IndependentWorkspaceV1
                && run["lease_live"] != true)
        {
            return Err(stale());
        }
        let (Some(stopped), Some(local)) = (self.executor_stopped, self.no_external_effects) else {
            if self.outcome == "unknown" {
                return Ok(None);
            }
            return Err(Error::InvalidInput("State --executor-stopped true|false and --no-external-effects true|false separately. Use false for anything you cannot confirm. False requires authorized recovery.".into()));
        };
        let environment = environment_digest();
        if !binding["environment_digest"].is_null() && binding["environment_digest"] != environment
        {
            return Err(stale());
        }
        // Select only the admitted fields. Guidance text and null declarations
        // are never part of the command, nor is optional Git provenance.
        Ok(Some(json!({
            "workspace_id": policy.workspace_id, "claim_id": binding["claim_id"],
            "expected_fence": binding["expected_fence"],
            "expected_lease_version": version(&binding["expected_lease_version"])?,
            "input_digest": binding["input_digest"], "environment_digest": environment,
            "executor_stopped": stopped, "no_external_effects": local,
        })))
    }

    pub(super) fn prepare(&self, root: &Path, client: &TeamClient) -> CliResult<Value> {
        self.validate()?;
        let output = self
            .output_file
            .as_deref()
            .map(|path| output_digest(root, path))
            .transpose()?;
        let mut q = QueryRequest::new("execution.inspect").scope(
            self.selection.work.as_deref(),
            self.selection.session.as_deref(),
            self.workstream,
        );
        q.execution_id = Some(self.execution.clone());
        let inspected = client.query(&q)?;
        output::validate(q.op, &inspected)?;
        let run = &inspected["data"];
        let work = string_at(run, "/work_id").ok_or_else(stale)?;
        let sid = string_at(run, "/session_id").ok_or_else(stale)?;
        let stream = string_at(&inspected, "/workstream_id").ok_or_else(stale)?;
        if run["execution_id"] != self.execution
            || q.work_id.as_ref().is_some_and(|id| id != &work)
            || q.session_id.as_ref().is_some_and(|id| id != &sid)
            || q.workstream_id.is_some_and(|id| id.to_string() != stream)
            || run["owned_by_client"] != true
            || run["contract_matches_current"] != true
            || run["epoch_matches_current"] != true
        {
            return Err(stale().into());
        }
        if run["state"] != "running"
            || run["recovery_blocked"] != false
            || run["terminal_reported"] != false
        {
            return Err(CliFailure::client(
                "ExecutionReportUnavailable",
                "This execution cannot take another report. No report was sent.",
                json!({"work_id":work, "execution_id":self.execution, "state":run["state"],
                "receipt_id":run["latest_receipt"]["receipt_id"], "terminal_reported":run["terminal_reported"],
                "effects_settled":run["effects_settled"], "recovery_blocked":run["recovery_blocked"],
                "next_action":if run["recovery_blocked"] == true {
                    "Have an authorized recovery operator inspect the execution and reconcile its effects."
                } else {
                    "Inspect the execution and any existing receipt before continuing. Do not restart the run."
                }}),
            ));
        }
        let prepared = client.query_raw(&json!({
            "protocol_version":1, "op":"work.prepare", "work_id":work,
            "session_id":sid, "workstream_id":stream, "max_context_bytes":262144
        }))?;
        output::validate("work.prepare", &prepared)?;
        let data = &prepared["data"];
        let current = PreparedWork::from_prepare_response(&prepared, &work, None)?;
        if data["work_id"] != work
            || data["contract_hash"] != run["contract_hash"]
            || data["definition_state"] != "enabled"
            || !data["published_contract"].is_object()
            || data["runtime"]["last_fence"] != run["fence"]
            || data["runtime"]["recovery_blocked"] != false
        {
            return Err(stale().into());
        }
        // An accepted out-of-scope report puts the task into recovery. Let
        // callers correct read-only test inputs before the first write. Never
        // silently discard a path, even when it falls outside this contract.
        let contract_scope = &data["published_contract"]["scope_paths"];
        let admitted_scope = &run["terminal_reporting"]["action"]["declared_scope"];
        let outside: Vec<usize> = self
            .observed_path
            .iter()
            .enumerate()
            .filter_map(|(index, path)| {
                let path = path.to_lowercase();
                let exceeds = [contract_scope, admitted_scope].into_iter().any(|scope| {
                    scope.as_array().is_some_and(|paths| {
                        !paths.is_empty()
                            && !paths.iter().filter_map(Value::as_str).any(|p| {
                                let p = p.to_lowercase();
                                path == p
                                    || path
                                        .strip_prefix(&p)
                                        .is_some_and(|suffix| suffix.starts_with('/'))
                            })
                    })
                });
                exceeds.then_some(index + 1)
            })
            .collect();
        if !outside.is_empty() && !self.confirm_out_of_scope {
            return Err(CliFailure::client(
                "ExecutionScopeMismatch",
                "Some paths are outside this run. No report was sent. Exclude files that were only read. If you changed them, keep every changed path and report with --confirm-out-of-scope for recovery.",
                json!({"execution_id":self.execution,"observed_path_positions":outside,"positions_start_at":1}),
            ));
        }
        let settlement = self.settlement(run, &data["published_contract"])?;
        let sessions = inspect_session(client, &sid, &work, Some(&stream))?;
        output::validate("session.inspect", &sessions)?;
        for field in [
            "workstream_id",
            "coordinator_epoch",
            "authority_version",
            "project_revision",
        ] {
            if inspected[field] != prepared[field] || sessions[field] != prepared[field] {
                return Err(stale().into());
            }
        }
        let session = active_session(&current, &sessions, &sid)?;
        let mut args = json!({
            "session_id":sid, "expected_session_version":version(&session["session_version"])?,
            "execution_id":self.execution, "expected_execution_version":version(&run["execution_version"])?,
            "outcome":self.outcome, "note":self.note, "observed_paths":self.observed_path,
        });
        if let Some(digest) = output {
            args["output_digest"] = json!(digest);
        }
        if let Some(declaration) = settlement {
            args["workspace_settlement"] = declaration;
        }
        let request = self
            .request_id
            .clone()
            .unwrap_or_else(|| format!("report-{}", Id::new()));
        Ok(current.build_command("execution.report", &request, args))
    }
}

const RECOVER: &str = "Check the original request with `awr team command inspect REQUEST_ID --work WORK` before retrying. For a pending request use `awr team sync-outbox`. Never restart the execution to resend its report.";

fn recovery(cmd: &Value) -> Value {
    json!({"request_id":cmd["request_id"], "work_id":cmd["work_id"],
           "execution_id":cmd["args"]["execution_id"], "session_id":cmd["args"]["session_id"],
           "next_action": RECOVER})
}

// This check also applies when a queued report is confirmed after a disconnect.
pub(in crate::team) fn confirm_receipt(
    store: &LocalCompanionStore,
    cmd: &Value,
    response: &Value,
) -> CliResult<()> {
    let receipt = &response["receipt"];
    let data = &receipt["data"];
    let args = &cmd["args"];
    let settled = data["effects_settled"] == true;
    let valid_state = if settled {
        args["outcome"] != "unknown"
            && data["state"] == args["outcome"]
            && args["workspace_settlement"]["executor_stopped"] == true
            && args["workspace_settlement"]["no_external_effects"] == true
            && data["scope_violation"] == false
    } else {
        data["state"] == "unknown" && data["effects_settled"] == false
    };
    let req = cmd["request_id"].as_str().ok_or_else(stale)?;
    if response["ok"] == false
        || receipt["ok"] == false
        || receipt["op"] != "execution.report"
        || receipt["request_id"] != req
        || receipt["work_id"] != cmd["work_id"]
        || receipt["workstream_id"] != cmd["workstream_id"]
        || receipt["contract_hash"] != cmd["expected_contract_hash"]
        || receipt["coordinator_epoch"] != cmd["coordinator_epoch"]
        || receipt["ownership_version"] != cmd["expected_ownership_version"]
        || receipt["authority_version"] != cmd["expected_authority_version"]
        || data["session_id"] != args["session_id"]
        || data["execution_id"] != args["execution_id"]
        || data["execution_version"]
            != increment_version(version(&args["expected_execution_version"])?)
        || data["reported_outcome"] != args["outcome"]
        || !valid_state
        || data["recovery_blocked"] != !settled
        || data["work_completed"] != false
        || data["artifact_verified"] != false
        || data["terminal_reported"] != (args["outcome"] != "unknown")
        || string_at(data, "/receipt_id").is_none()
        || string_at(data, "/next_action").is_none()
    {
        store.mark_outbox_manual_check(req, "Unconfirmed execution report receipt")?;
        return Err(CliFailure::client(
            "TeamResponseInvalid",
            "Team did not confirm this execution report. Check its status before continuing.",
            recovery(cmd),
        ));
    }
    Ok(())
}

fn submit(client: &TeamClient, ctx: &OutboxContext<'_>, cmd: &Value) -> CliResult<Value> {
    for entry in ctx.store.list_outbox(Some(&[
        OutboxState::Pending,
        OutboxState::InFlight,
        OutboxState::ManualCheck,
        OutboxState::Expired,
    ]))? {
        if entry.op == "execution.report" && entry.work_id == ctx.work_id {
            let draft: Value = serde_json::from_str(&entry.payload_json)
                .map_err(|_| Error::Storage("Invalid queued execution report".into()))?;
            if draft["args"]["execution_id"] == cmd["args"]["execution_id"] {
                return Err(CliFailure::client(
                    "ExecutionReportUnconfirmed",
                    "A previous report for this execution still needs checking.",
                    recovery(&draft),
                ));
            }
        }
    }
    let response = client
        .execute_command_with_outbox(cmd, Some(ctx))
        .map_err(|mut failure| {
            if let CliFailure::TeamRemote { report, .. } = &mut failure {
                if !report["details"].is_object() {
                    report["details"] = json!({});
                }
                for (field, value) in recovery(cmd).as_object().unwrap() {
                    if report["details"][field].is_null() {
                        report["details"][field] = value.clone();
                    }
                }
            }
            failure
        })?;
    confirm_receipt(ctx.store, cmd, &response)?;
    Ok(response)
}

pub fn run_execution_report(
    project: &Path,
    args: &ExecutionReportArgs,
    json_output: bool,
) -> CliResult<()> {
    let root = canonical_root(project);
    let binding = load_project_binding(&root)?.ok_or_else(|| Error::InvalidInput(
        "Open the Team project you used to start the execution. Reporting requires its local Team binding.".into()
    ))?;
    let client = TeamClient::from_binding(&root, &binding)?;
    let cmd = args.prepare(&root, &client)?;
    if args.dry_run {
        print_value(
            &json!({"ok":true, "dry_run":true, "recorded":false, "payload":cmd}),
            json_output,
        );
        return Ok(());
    }
    let store = open_companion(&root, Some(&binding))?;
    let ctx = OutboxContext {
        store: &store,
        project_key: &binding.project_key,
        actor_id: binding.actor_id.as_deref(),
        client_id: binding.client_id.as_deref(),
        work_id: cmd["work_id"].as_str().ok_or_else(stale)?,
        workstream_id: cmd["workstream_id"].as_str(),
        session_id: cmd["args"]["session_id"].as_str(),
        semantic_summary: "Report execution outcome",
    };
    let response = submit(&client, &ctx, &cmd)?;
    let data = &response["receipt"]["data"];
    if json_output {
        print_value(
            &json!({
                "ok":true, "recorded":true, "request_id":cmd["request_id"],
                "work_id":cmd["work_id"], "execution_id":args.execution, "receipt_id":data["receipt_id"],
                "state":data["state"], "effects_settled":data["effects_settled"],
                "recovery_blocked":data["recovery_blocked"], "work_completed":false,
                "output_digest":cmd["args"]["output_digest"], "next_action":data["next_action"],
                "remote_response":response
            }),
            true,
        );
    } else {
        let status = if data["effects_settled"] == true {
            "Workspace effects settled."
        } else {
            "Effects unresolved. Authorized recovery required."
        };
        println!("Recorded {}. {status} The task remains open.", args.outcome);
        println!(
            "Receipt {}. Request {}.",
            data["receipt_id"], cmd["request_id"]
        );
        println!(
            "Next: {}",
            awr_core::safe_diagnostic(data["next_action"].as_str().unwrap())
                .replace(char::is_control, " ")
        );
    }
    Ok(())
}
