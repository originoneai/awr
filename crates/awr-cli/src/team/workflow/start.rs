//! Prepare a caller-managed run and obtain a single, original admission response.
use super::*;
use crate::team::{output, selector};
use awr_store::companion::OutboxState;
use std::time::Instant;

#[derive(Debug, Args)]
pub struct ExecutionStartArgs {
    /// Task you have picked up in this Team project.
    #[arg(long, value_parser = selector)]
    work: String,
    /// Confirm the session. Defaults to the session holding your live claim.
    #[arg(long, value_parser = selector)]
    session: Option<String>,
    /// Measured SHA-256 of the actual execution input, in lowercase hexadecimal.
    #[arg(long, value_name = "HEX")]
    input_digest: String,
    /// Project-relative path covered by your contract. Repeat for multiple paths.
    #[arg(long, required = true, value_name = "PATH")]
    scope: Vec<String>,
    /// Retire this exact unstarted preparation when inputs changed. Requires a confirmed stop.
    #[arg(long, value_parser = selector, value_name="EXECUTION_ID")]
    replace_prepared: Option<String>,
    /// Preview the next request without preparing, starting or claiming work.
    #[arg(long)]
    dry_run: bool,
}

fn changed() -> Error {
    Error::SourceConflict("The current owner, claim or execution could not be confirmed. Check `awr team work snapshot` for this task and follow its guidance. Do not begin effects.".into())
}

fn positive(value: &Value) -> awr_core::Result<&str> {
    value
        .as_str()
        .filter(|s| {
            !s.starts_with('0')
                && s.bytes().all(|b| b.is_ascii_digit())
                && s.parse::<i64>().is_ok_and(|n| n > 0)
        })
        .ok_or_else(changed)
}

fn check_scope(args: &ExecutionStartArgs) -> awr_core::Result<()> {
    if args.input_digest.len() != 64
        || !args
            .input_digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::InvalidInput(
            "Measure the input and pass --input-digest as 64 lowercase hexadecimal digits.".into(),
        ));
    }
    if args.scope.is_empty()
        || args.scope.len() > 128
        || args
            .scope
            .iter()
            .enumerate()
            .any(|(i, p)| args.scope[..i].contains(p) || !valid_execution_path(p))
    {
        return Err(Error::InvalidInput(
            "Supply up to 128 distinct, canonical project-relative paths with --scope.".into(),
        ));
    }
    Ok(())
}

// Bind the cancellation to the unique preparation. A later process can look up
// its original receipt even if the response never reached this workspace.
fn retire_request(id: &str) -> String {
    format!("retire-{id}")
}

fn same_revision(a: &Value, b: &Value) -> bool {
    [
        "project_revision",
        "coordinator_epoch",
        "workstream_id",
        "authority_version",
    ]
    .iter()
    .all(|key| a[*key] == b[*key])
}

fn confirmed_stop(
    client: &TeamClient,
    snapshot: &Value,
    stopped: Option<&Value>,
) -> CliResult<bool> {
    let data = &snapshot["data"];
    let run = &data["observation"]["execution"];
    let id = string_at(run, "/execution_id").ok_or_else(changed)?;
    let request = retire_request(&id);
    let inspection;
    let receipt = if let Some(receipt) = stopped {
        receipt
    } else {
        inspection = client.inspect_command(
            &request,
            data["work_id"].as_str().ok_or_else(changed)?,
            snapshot["workstream_id"].as_str(),
        )?;
        output::validate("command.inspect", &inspection)?;
        let result = &inspection["data"];
        if inspection["ok"] == false
            || result["state"] != "committed"
            || result["epoch_matches_current"] != true
            || result["ownership_matches_current"] != true
            || result["replayable_by_caller"] != true
            || !same_revision(&inspection, snapshot)
        {
            return Ok(false);
        }
        &result["receipt"]
    };
    // Only a never-dispatched preparation can receive stop_confirmed.
    let stop = &receipt["data"];
    Ok(receipt["ok"] != false
        && receipt["op"] == "execution.cancel"
        && receipt["request_id"] == request
        && receipt["work_id"] == data["work_id"]
        && receipt["workstream_id"] == snapshot["workstream_id"]
        && receipt["contract_hash"] == data["contract_hash"]
        && receipt["ownership_version"] == data["ownership_version"]
        && receipt["coordinator_epoch"] == snapshot["coordinator_epoch"]
        && receipt["authority_version"] == snapshot["authority_version"]
        && stop["session_id"] == run["session_id"]
        && stop["execution_id"] == id
        && stop["execution_version"] == positive(&run["execution_version"])?
        && stop["state"] == "cancelled"
        && stop["cancel_requested"] == true
        && stop["stop_confirmed"] == true)
}

fn plan(
    client: &TeamClient,
    args: &ExecutionStartArgs,
    session: Option<&str>,
    replace: Option<&str>,
    stopped: Option<&Value>,
) -> CliResult<Value> {
    let mut q = json!({"protocol_version":1,"op":"work.snapshot","work_id":args.work,"max_context_bytes":262144});
    if let Some(sid) = session {
        q["session_id"] = json!(sid);
    }
    let snapshot = client.query_raw(&q)?;
    output::validate("work.snapshot", &snapshot)?;
    let data = &snapshot["data"];
    let obs = &data["observation"];
    let owner = &data["responsibility"];
    if obs["waiting_user"] == true
        || matches!(
            obs["progress"]["phase"].as_str(),
            Some("blocked" | "waiting_user" | "waiting_dependency")
        )
        || obs["structured_waits"]["items"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    {
        return Err(Error::RuleViolation("A wait or blocker is still recorded. Resolve it and update progress with `awr team sync-checkpoint` before starting.".into()).into());
    }
    let sid = string_at(obs, "/session/id").ok_or_else(changed)?;
    let claim_id = string_at(obs, "/claim/id").ok_or_else(changed)?;
    let stream = string_at(&snapshot, "/workstream_id").ok_or_else(changed)?;
    if data["work_id"] != args.work
        || data["context_complete"] != true
        || data["definition_state"] != "enabled"
        || owner["relation"] != "owned_by_me"
        || owner["current_executor_matches_client"] != true
        || owner["coordination_allowed_advisory"] != true
        || session.is_some_and(|id| id != sid)
        || obs["session"]["state"] != "active"
        || obs["claim"]["lease_live"] != true
        || obs["claim"]["state"] != "active"
        || obs["claim"]["epoch_matches_current"] != true
        || data["runtime"]["recovery_blocked"] != false
        || !data["runtime"]["selected_completion_id"].is_null()
        || matches!(
            data["runtime"]["state"].as_str(),
            Some("completed" | "archived" | "cancelled")
        )
        || obs["dependencies_ready_advisory"] == false
    {
        return Err(changed().into());
    }
    let run = &obs["execution"];
    let prepared = run["state"] == "prepared";
    if replace.is_some_and(|id| run["execution_id"] != id) {
        return Err(changed().into());
    }
    let bound = run["session_id"] == sid
        && run["claim_id"] == claim_id
        && run["owned_by_client"] == true
        && run["epoch_matches_current"] == true
        && run["contract_matches_current"] == true
        && run["lease_live"] == true
        && run["fence"] == data["runtime"]["last_fence"];
    let retired = bound
        && run["state"] == "cancelled"
        && run["cancel_requested"] == true
        && run["effects_settled"] == false
        && run["recovery_blocked"] == false
        && run["receipt_details_available"] == true
        && run.get("latest_receipt") == Some(&Value::Null)
        && run["terminal_reported"] == false
        && confirmed_stop(client, &snapshot, stopped)?;
    if !retired && (stopped.is_some() || (replace.is_some() && !prepared)) {
        return Err(changed().into());
    }
    let settled = matches!(
        run["state"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    ) && run["effects_settled"] == true
        && run["recovery_blocked"] == false;
    if !run.is_null() && !prepared && !settled && !retired {
        return Err(CliFailure::client(
            "ExecutionPending",
            "An execution still needs attention. No new run was started.",
            json!({"execution_id":run["execution_id"],"state":run["state"],"next_action":"Inspect the original execution. Report its actual outcome or follow authorized recovery before starting another."}),
        ));
    }
    if prepared && (!bound || run["cancel_requested"] != false) {
        return Err(changed().into());
    }
    if prepared && replace.is_none() && run["input_digest"] != args.input_digest {
        return Err(CliFailure::client(
            "PreparedInputChanged",
            "The measured input differs from the unstarted preparation. Do not reuse an old digest for new input.",
            json!({"execution_id":run["execution_id"],"next_action":"Check the new inputs. To replace only this preparation, repeat execution start with --replace-prepared EXECUTION_ID and the newly measured input and scope."}),
        ));
    }
    q["op"] = json!("work.prepare");
    q["session_id"] = json!(sid);
    q["workstream_id"] = json!(stream);
    let current = client.query_raw(&q)?;
    output::validate("work.prepare", &current)?;
    let work = PreparedWork::from_prepare_response(&current, &args.work, None)?;
    for key in [
        "work_id",
        "contract_hash",
        "ownership_version",
        "runtime",
        "responsibility",
        "context_complete",
        "definition_state",
    ] {
        if data[key] != current["data"][key] {
            return Err(changed().into());
        }
    }
    let guidance = &current["data"]["guidance"];
    let op = if prepared {
        "execution.start"
    } else {
        "execution.prepare"
    };
    // Older coordinators also surface an earlier PR while a later run
    // is prepared. The original local receipt and live admission remain required.
    let prior_pr = (prepared || retired)
        && guidance["code"] == "inspect_delivery"
        && guidance["action"]["op"] == "delivery.inspect";
    // Review feedback remains visible while the owner starts a revision.
    // It is advisory. Admission still needs the live claim and exact versions.
    let review = &obs["collaboration"]["review"];
    let returned = (settled || prepared || retired)
        && guidance["code"] == "rework"
        && guidance["action"]["op"] == "review.inspect"
        && review["state"] == "rejected"
        && review["current_candidate"] == true
        && review["repeated_return"] == false
        && string_at(review, "/id").is_some();
    if guidance["action"]["op"] != op
        && !returned
        && !prior_pr
        && !((settled || retired)
            && ((guidance["code"] == "report_at_boundary"
                && guidance["action"]["op"] == "session.checkpoint")
                || (guidance["code"] == "submission"
                    && guidance["action"]["op"] == "delivery.neutral.inspect")))
    {
        return Err(CliFailure::client(
            "ExecutionNotReady",
            "Follow the current Team guidance before starting.",
            json!({"work_id":args.work,"next_action":guidance["action"]["note"]}),
        ));
    }
    let sessions = inspect_session(client, &sid, &args.work, Some(&stream))?;
    output::validate("session.inspect", &sessions)?;
    let active = active_session(&work, &sessions, &sid)?;
    let claimed = client.query_raw(
        &json!({"protocol_version":1,"op":"claim.inspect","work_id":args.work,
        "session_id":sid,"workstream_id":stream,"claim_id":claim_id}),
    )?;
    output::validate("claim.inspect", &claimed)?;
    if [&snapshot, &sessions, &claimed]
        .iter()
        .any(|r| !same_revision(r, &current))
    {
        return Err(changed().into());
    }
    let claim = &claimed["data"];
    if claim["claim_id"] != claim_id
        || claim["session_id"] != sid
        || claim["state"] != "active"
        || claim["owned_by_client"] != true
        || claim["lease_live"] != true
        || claim["current_fence"] != true
        || claim["epoch_matches_current"] != true
        || claim["fence"] != data["runtime"]["last_fence"]
        || claim["execution_eligibility_advisory"] == false
    {
        return Err(changed().into());
    }
    let mut fields = json!({"session_id":sid,"expected_session_version":positive(&active["session_version"])?,
        "claim_id":claim_id,"expected_fence":positive(&claim["fence"])?,
        "expected_lease_version":positive(&claim["lease_version"])?,
        "expected_work_version":positive(&data["runtime"]["work_version"])?});
    if let Some(id) = replace.filter(|_| prepared) {
        return Ok(work.build_command("execution.cancel",&retire_request(id),json!({
            "session_id":sid, "expected_session_version":fields["expected_session_version"],
            "execution_id":run["execution_id"],"expected_execution_version":positive(&run["execution_version"])?
        })));
    }
    if prepared {
        fields["execution_id"] = json!(string_at(run, "/execution_id").ok_or_else(changed)?);
        fields["expected_execution_version"] = json!(positive(&run["execution_version"])?);
        fields["expected_input_digest"] = json!(args.input_digest);
    }
    let mut cmd = work.build_command(op, &format!("run-{}", Id::new()), fields);
    if guidance["action"]["op"] == op
        && let Some(base) = guidance["action"].get("command_base")
    {
        let mut supplied = base.clone();
        if !supplied.is_object() {
            return Err(changed().into());
        }
        supplied["request_id"] = cmd["request_id"].clone();
        if supplied != cmd {
            return Err(changed().into());
        }
    }
    if prepared {
        cmd["args"]["execution_mode"] = json!("caller_managed");
    } else {
        cmd["args"]["input_digest"] = json!(args.input_digest);
        cmd["args"]["declared_scope"] = json!(args.scope);
    }
    Ok(cmd)
}

fn matching_receipt(cmd: &Value, receipt: &Value) -> bool {
    let data = &receipt["data"];
    receipt["ok"] != false
        && [
            "op",
            "request_id",
            "work_id",
            "workstream_id",
            "coordinator_epoch",
        ]
        .iter()
        .all(|k| receipt[*k] == cmd[*k])
        && receipt["contract_hash"] == cmd["expected_contract_hash"]
        && receipt["ownership_version"] == cmd["expected_ownership_version"]
        && receipt["authority_version"] == cmd["expected_authority_version"]
        && data["session_id"] == cmd["args"]["session_id"]
        && data["claim_id"] == cmd["args"]["claim_id"]
        && data["fence"] == cmd["args"]["expected_fence"]
        && data["dispatched"] == false
        && string_at(data, "/execution_id").is_some()
}

fn verify_prepare(cmd: &Value, receipt: &Value, start: &Value, args: &ExecutionStartArgs) -> bool {
    let data = &receipt["data"];
    matching_receipt(cmd, receipt)
        && data["state"] == "prepared"
        && cmd["args"]["declared_scope"] == json!(args.scope)
        && cmd["args"]["input_digest"] == args.input_digest
        && data["input_digest"] == args.input_digest
        && data["execution_id"] == start["args"]["execution_id"]
        && data["execution_version"] == start["args"]["expected_execution_version"]
        && [
            "work_id",
            "workstream_id",
            "coordinator_epoch",
            "expected_contract_hash",
            "expected_ownership_version",
            "expected_authority_version",
        ]
        .iter()
        .all(|k| cmd[*k] == start[*k])
        && ["session_id", "claim_id", "expected_fence"]
            .iter()
            .all(|k| cmd["args"][*k] == start["args"][*k])
}

fn unconfirmed(cmd: &Value) -> CliFailure {
    CliFailure::client(
        "ExecutionUnconfirmed",
        "No execution authority confirmed. Do not begin or repeat the run.",
        json!({"request_id":cmd["request_id"],"work_id":cmd["work_id"],"execution_id":cmd["args"]["execution_id"],
        "next_action":"Check the original request with `awr team command inspect REQUEST_ID --work WORK`. A historical receipt cannot authorize execution."}),
    )
}

pub fn run_execution_start(
    project: &Path,
    args: &ExecutionStartArgs,
    json_output: bool,
) -> CliResult<()> {
    check_scope(args)?;
    let root = canonical_root(project);
    let binding = load_project_binding(&root)?.ok_or_else(|| {
        Error::InvalidInput("Open the bound Team project where you picked up the task.".into())
    })?;
    let client = TeamClient::from_binding(&root, &binding)?;
    let mut cmd = plan(
        &client,
        args,
        args.session.as_deref(),
        args.replace_prepared.as_deref(),
        None,
    )?;
    if args.dry_run {
        print_value(
            &json!({"ok":true,"dry_run":true,"execution_authorized":false,"payload":cmd}),
            json_output,
        );
        return Ok(());
    }
    let store = open_companion(&root, Some(&binding))?;
    let mut original = None;
    for entry in store.list_outbox(None)? {
        if entry.work_id != args.work {
            continue;
        }
        if matches!(
            entry.state,
            OutboxState::Pending
                | OutboxState::InFlight
                | OutboxState::ManualCheck
                | OutboxState::Expired
        ) {
            return Err(CliFailure::client(
                "TeamCommandPending",
                "A previous request for this task needs checking before a new run.",
                json!({"request_id":entry.request_id,"work_id":args.work,"next_action":"Inspect this request and reconcile outstanding commands before starting."}),
            ));
        }
        if cmd["op"] == "execution.start"
            && entry.op == "execution.prepare"
            && entry.state == OutboxState::Committed
            && let Some(cached) = store.get_cached_receipt(&entry.request_id)?
        {
            let receipt: Value =
                serde_json::from_str(&cached.receipt_json).map_err(|_| changed())?;
            if receipt["data"]["execution_id"] == cmd["args"]["execution_id"] {
                original = Some((
                    serde_json::from_str(&entry.payload_json).map_err(|_| changed())?,
                    receipt,
                ));
            }
        }
    }
    if cmd["op"] == "execution.cancel" {
        let id = cmd["args"]["execution_id"].as_str().ok_or_else(changed)?;
        let sid = cmd["args"]["session_id"].as_str().ok_or_else(changed)?;
        let response = client.command_raw(&cmd)?;
        let rcpt = &response["receipt"];
        let data = &rcpt["data"];
        if response["ok"] == false
            || rcpt["ok"] == false
            || rcpt["request_id"] != cmd["request_id"]
            || rcpt["op"] != "execution.cancel"
            || rcpt["work_id"] != args.work
            || rcpt["contract_hash"] != cmd["expected_contract_hash"]
            || data["session_id"] != sid
            || data["execution_id"] != id
            || data["execution_version"]
                != increment_version(positive(&cmd["args"]["expected_execution_version"])?)
            || data["state"] != "cancelled"
            || data["stop_confirmed"] != true
        {
            return Err(unconfirmed(&cmd));
        }
        cmd = plan(&client, args, Some(sid), None, Some(rcpt))?;
    }
    if cmd["op"] == "execution.prepare" {
        let sid = cmd["args"]["session_id"].as_str().ok_or_else(changed)?;
        let ctx = OutboxContext {
            store: &store,
            project_key: &binding.project_key,
            actor_id: binding.actor_id.as_deref(),
            client_id: binding.client_id.as_deref(),
            work_id: &args.work,
            workstream_id: cmd["workstream_id"].as_str(),
            session_id: Some(sid),
            semantic_summary: "Prepare a caller-managed execution",
        };
        let response = client.execute_command_with_outbox(&cmd, Some(&ctx))?;
        let receipt = &response["receipt"];
        if response["ok"] == false
            || !matching_receipt(&cmd, receipt)
            || receipt["data"]["state"] != "prepared"
            || receipt["data"]["input_digest"] != args.input_digest
        {
            store.mark_outbox_manual_check(
                cmd["request_id"].as_str().unwrap(),
                "Unconfirmed execution preparation",
            )?;
            return Err(unconfirmed(&cmd));
        }
        let start = plan(&client, args, Some(sid), None, None)?;
        original = Some((cmd, receipt.clone()));
        cmd = start;
    }
    if cmd["op"] != "execution.start"
        || !original
            .is_some_and(|(prepare, receipt)| verify_prepare(&prepare, &receipt, &cmd, args))
    {
        return Err(Error::SourceConflict("The original preparation and exact input and paths could not be verified. Inspect the prepared execution in its original workspace before continuing.".into()).into());
    }
    let id = cmd["args"]["execution_id"].as_str().ok_or_else(changed)?;
    // Never enqueue or replay a start. Only its original live response may grant a run.
    let key = format!("execution_start:{id}");
    if let Some(previous) = store.get_meta(&key)? {
        cmd["request_id"] = json!(previous);
        return Err(unconfirmed(&cmd));
    }
    store.set_meta(&key, cmd["request_id"].as_str().unwrap())?;
    let sent = Instant::now();
    let response = client.command_raw(&cmd).map_err(|failure| match failure {
        CliFailure::TeamRemote {
            status: Some(400..=499),
            ..
        } => failure,
        _ => unconfirmed(&cmd),
    })?;
    let receipt = &response["receipt"];
    let data = &receipt["data"];
    if response["ok"] == false
        || response["replayed"] != false
        || response["execution_authorized"] != true
        || !matching_receipt(&cmd, receipt)
        || data["execution_id"] != id
        || data["state"] != "running"
        || data["execution_mode"] != "caller_managed"
        || data["admission"] != "granted_at_commit"
        || data["input_digest"] != args.input_digest
        || data["declared_scope"] != json!(args.scope)
        || !data["lease_remaining_ms"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .is_some_and(|ms| ms > sent.elapsed().as_millis())
    {
        return Err(unconfirmed(&cmd));
    }
    if json_output {
        print_value(
            &json!({"ok":true,"execution_authorized":true,"execution_id":id,"session_id":data["session_id"],
            "request_id":cmd["request_id"],"work_id":args.work,"next_action":data["next_action"],"remote_response":response}),
            true,
        );
    } else {
        println!(
            "Execution {id} admitted once under the current lease. Stop and report with `awr team execution report` before publishing or requesting review."
        );
    }
    Ok(())
}
