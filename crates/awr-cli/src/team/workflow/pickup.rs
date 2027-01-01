//! Resolve responsibility before starting a session. Navigation is advisory;
//! re-read the selected contract and let the server arbitrate each write.
use super::*;
use crate::team::binding::{TeamBinding, open_companion};
use crate::team::output;
use awr_store::LocalCompanionStore;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Intake {
    Continuation,
    Assignment,
    Pool,
}
impl Intake {
    fn from_responsibility(r: &Value) -> Option<Self> {
        if r["coordination_allowed_advisory"] != true {
            return None;
        }
        if can_continue_execution(r) {
            return Some(Self::Continuation);
        }
        match r["relation"].as_str()? {
            "assigned_to_me"
                if r["pending"]["person_id"].is_string()
                    && r["pending"]["person_id"] == r["member_person_id"]
                    && string_at(r, "/pending/transfer_request_key").is_some() =>
            {
                Some(Self::Assignment)
            }
            "pool"
                if r["member_person_id"].is_string()
                    && r["independent_reviewer"] != r["member_person_id"] =>
            {
                Some(Self::Pool)
            }
            _ => None,
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::Continuation => "claim.acquire",
            Self::Assignment => "task.accept_assignment",
            Self::Pool => "task.claim_available",
        }
    }

    fn candidate(item: &Value) -> Option<Self> {
        if item["navigation"] != "prepare" || item["dependency_blocked"] == true {
            return None;
        }
        let kind = Self::from_responsibility(&item["responsibility"])?;
        // Older coordinators return responsibility but no suggested_action.
        let expected = match kind {
            Self::Continuation => "resume",
            Self::Assignment => "accept_assignment",
            Self::Pool => "try_claim",
        };
        if item.get("suggested_action").is_some_and(|v| v != expected) {
            return None;
        }
        Some(kind)
    }
}

fn conflict() -> Error {
    Error::SourceConflict(
        "Team work changed or is incomplete. Refresh your work before taking responsibility."
            .into(),
    )
}

struct Selection {
    work: String,
    stream: String,
    session: Option<(String, String)>,
    responsibility: Option<Value>,
}

fn select(
    client: &TeamClient,
    stream: Option<&str>,
    work: Option<&str>,
    bound: Option<&str>,
    binding: Option<&TeamBinding>,
    occupied: &BTreeSet<String>,
) -> CliResult<Selection> {
    let default_stream = stream.or_else(|| binding?.workstream_id.as_deref());
    let matches = |row: &Value, scope: Option<&str>| {
        scope.is_none_or(|s| row["workstream_id"] == s) && work.is_none_or(|w| row["work_id"] == w)
    };
    let mut query = json!({"protocol_version":1,"op":"work.next","limit":100});
    let mut seen = BTreeSet::new();
    let mut best: Option<(Intake, Selection)> = None;
    let mut baseline = None;
    loop {
        let page = client.query_raw(&query)?;
        output::validate("work.next", &page)?;
        let data = &page["data"];
        let identity = (
            &data["identity"],
            string_or_u64_at(&page, "/project_revision").ok_or_else(conflict)?,
        );
        if let Some(binding) = binding
            && (binding
                .actor_id
                .as_ref()
                .is_some_and(|a| identity.0["actor_id"] != *a)
                || binding
                    .client_id
                    .as_ref()
                    .is_some_and(|c| identity.0["client_id"] != *c))
        {
            return Err(Error::SourceConflict(
                "The signed-in assistant differs from this project's connection. Reconnect with your own account.".into()
            ).into());
        }
        if let Some((first, rev)) = &baseline {
            if first != identity.0 || rev != &identity.1 {
                return Err(conflict().into());
            }
        } else {
            baseline = Some((identity.0.clone(), identity.1));
        }

        // The default stream limits new work. A prior lease or unsettled run
        // remains the first stop across streams, before any session is created.
        let resume = data["resume"].as_array().unwrap();
        let pending = resume.iter().any(|row| row["prior_work_pending"] == true);
        let selected_session = |row: &Value| {
            let scope = if bound.is_some() || row["prior_work_pending"] != false {
                stream
            } else {
                default_stream
            };
            (!pending || row["prior_work_pending"] == true)
                && matches(row, scope)
                && bound.is_none_or(|s| row["session_id"] == s)
        };
        if pending && !resume.iter().any(selected_session) {
            return Err(Error::SourceConflict(
                "Your earlier work still needs attention. Run `awr team work next`, report any outstanding execution and release or hand off the claim before switching tasks.".into()
            ).into());
        }
        // Another live conversation is not an invitation to take over, even
        // if both conversations are using the same Team client identity.
        if resume.iter().any(|row| {
            selected_session(row)
                && row["session_id"]
                    .as_str()
                    .is_some_and(|s| occupied.contains(s))
        }) {
            return Err(Error::SourceConflict(
                "This work is open in another conversation. Continue there or hand off the work before switching.".into()
            ).into());
        }
        let mut sessions = resume.iter().filter(|row| selected_session(row));
        let first = sessions.next();
        if sessions.next().is_some() || (bound.is_none() && data["resume_truncated"] == true) {
            return Err(Error::SourceConflict("Several sessions may be active. Select the task or use its original conversation before continuing.".into()).into());
        }
        if let Some(row) = first {
            return Ok(Selection {
                work: string_at(row, "/work_id").ok_or_else(conflict)?,
                stream: string_at(row, "/workstream_id").ok_or_else(conflict)?,
                session: Some((
                    string_at(row, "/session_id").ok_or_else(conflict)?,
                    string_or_u64_at(row, "/session_version").ok_or_else(conflict)?,
                )),
                responsibility: None,
            });
        }
        if bound.is_some() {
            return Err(Error::SourceConflict("The original session is no longer available to this client. Check the handoff before continuing.".into()).into());
        }
        for row in data["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| matches(item, default_stream))
        {
            let Some(kind) = Intake::candidate(row) else {
                continue;
            };
            if best.as_ref().is_none_or(|(rank, _)| kind < *rank) {
                best = Some((
                    kind,
                    Selection {
                        work: string_at(row, "/work_id").ok_or_else(conflict)?,
                        stream: string_at(row, "/workstream_id").ok_or_else(conflict)?,
                        session: None,
                        responsibility: Some(row["responsibility"].clone()),
                    },
                ));
            }
        }
        let Some(cursor) = data["next_cursor"].as_str() else {
            break;
        };
        if cursor.is_empty()
            || cursor.len() > 4096
            || seen.len() >= 256
            || !seen.insert(cursor.to_owned())
        {
            return Err(conflict().into());
        }
        query["cursor"] = json!(cursor);
    }
    best.map(|(_,item)| item).ok_or_else(|| Error::NotFound(
        "No eligible Team task in this selection. Check assignments, permissions, dependencies or handoff status with your assistant.".into()
    ).into())
}

impl Selection {
    fn prepare(
        &self,
        client: &TeamClient,
        session: Option<&str>,
    ) -> CliResult<(PreparedWork, Value)> {
        // Read the prior checkpoint with the current contract in one consistent
        // snapshot. A newly started session has no history to recover.
        let op = if self.session.is_some() {
            "work.snapshot"
        } else {
            "work.prepare"
        };
        let mut q =
            json!({"protocol_version":1,"op":op,"workstream_id":self.stream,"work_id":self.work});
        if let Some(id) = session {
            q["session_id"] = json!(id);
        }
        let p = client.query_raw(&q)?;
        output::validate(op, &p)?;
        let mut d = p["data"].clone();
        if let Some((id, _)) = &self.session {
            let observed = &d["observation"];
            if observed["session"]["id"] != *id || observed["session"]["state"] != "active" {
                return Err(conflict().into());
            }
            // Only work.prepare supplies a version-bound command base. The
            // snapshot is historical context, never a substitute for it.
            q["op"] = json!("work.prepare");
            let current = client.query_raw(&q)?;
            output::validate("work.prepare", &current)?;
            for field in [
                "project_revision",
                "coordinator_epoch",
                "authority_version",
                "workstream_id",
            ] {
                if current[field] != p[field] {
                    return Err(conflict().into());
                }
            }
            for field in [
                "work_id",
                "ownership_version",
                "contract_hash",
                "context_hash",
                "responsibility",
                "context_complete",
            ] {
                if current["data"][field] != d[field] {
                    return Err(conflict().into());
                }
            }
            d["guidance"] = current["data"]["guidance"].clone();
        }
        if d["work_id"] != self.work
            || p["workstream_id"] != self.stream
            || d["context_complete"] != true
            || d["definition_state"] != "enabled"
            || !d["guidance"]["action"]["op"].is_string()
        {
            return Err(conflict().into());
        }
        let r = &d["responsibility"];
        if let Some(prev) = &self.responsibility {
            for key in ["relation", "version", "member_person_id", "pending"] {
                if prev[key] != r[key] {
                    return Err(conflict().into());
                }
            }
        }
        let prepared = PreparedWork::from_prepare_response(&p, &self.work, None)?;
        Ok((prepared, d))
    }
}

fn take_command(
    kind: Intake,
    prepared: &PreparedWork,
    data: &Value,
    sid: &str,
    version: &str,
    prefix: &str,
) -> CliResult<Value> {
    let mut args = json!({"session_id":sid,"expected_session_version":version,
        "expected_work_version":prepared.work_version, "ttl_seconds":DEFAULT_CLAIM_TTL_SECONDS});
    let r = &data["responsibility"];
    if kind != Intake::Continuation {
        args["expected_responsibility_version"] =
            json!(string_or_u64_at(r, "/version").ok_or_else(conflict)?);
    }
    if kind == Intake::Assignment {
        args["assignment_request_key"] = r["pending"]["transfer_request_key"].clone();
    }
    let cmd = prepared.build_command(kind.command(), &format!("{prefix}-claim"), args);
    if let Some(base) = data.pointer("/guidance/action/command_base")
        && base["op"] == kind.command()
    {
        let mut supplied = base.clone();
        supplied["request_id"] = cmd["request_id"].clone();
        supplied["args"]["ttl_seconds"] = json!(DEFAULT_CLAIM_TTL_SECONDS);
        if supplied != cmd {
            return Err(conflict().into());
        }
    }
    Ok(cmd)
}

pub(super) fn confirm(
    client: &TeamClient,
    cmd: &Value,
    outbox: Option<&OutboxContext<'_>>,
) -> CliResult<Value> {
    let response = client
        .execute_command_with_outbox(cmd, outbox)
        .map_err(|mut error| {
            if let CliFailure::TeamRemote {
                report,
                status: None,
            } = &mut error
            {
                report["details"]["request_id"] = cmd["request_id"].clone();
                report["details"]["work"] = cmd["work_id"].clone();
                report["details"]["next_action"] =
                    json!("Inspect the original request before retrying.");
            }
            error
        })?;
    let r = &response["receipt"];
    if response["ok"] == false
        || r["ok"] == false
        || r["request_id"] != cmd["request_id"]
        || r["op"] != cmd["op"]
        || r.get("work_id").is_some_and(|v| v != &cmd["work_id"])
        || r.get("workstream_id")
            .is_some_and(|v| v != &cmd["workstream_id"])
        || cmd["args"]
            .get("session_id")
            .is_some_and(|v| v != &r["data"]["session_id"])
        || string_at(r, "/data/session_id").is_none()
        || (cmd["op"] != "session.start" && string_at(r, "/data/claim_id").is_none())
    {
        if let (Some(ctx), Some(req_id)) = (outbox, cmd["request_id"].as_str()) {
            let _ = ctx.store.mark_outbox_manual_check(
                req_id,
                "Team response receipt did not match pickup command",
            );
        }
        return Err(CliFailure::client(
            "TeamResponseInvalid",
            "Team did not confirm this request. Check the original request before retrying.",
            json!({"request_id":cmd["request_id"],"work":cmd["work_id"]}),
        ));
    }
    Ok(response)
}

pub fn run_pickup(project: &Path, args: &PickupArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let host = args.client.as_deref().zip(args.external_session.as_deref());
    if let Some((name, conversation)) = host {
        crate::client::validate_identity(name, conversation)?;
    }
    let (client, binding) = if let Some(remote) = &args.remote {
        if host.is_some() {
            return Err(Error::InvalidInput(
                "Use the project's verified Team binding to attach a local conversation.".into(),
            )
            .into());
        }
        (resolve_team_client(&root, Some(remote))?.0, None)
    } else {
        let binding = load_project_binding(&root)?.ok_or_else(|| {
            Error::InvalidInput("Connect this project to Team before asking for work.".into())
        })?;
        (TeamClient::from_binding(&root, &binding)?, Some(binding))
    };
    let mut occupied = BTreeSet::new();
    let mut local = None;
    let mut outbox_reconciliation = Value::Null;
    if let Some(b) = binding.as_ref()
        && LocalCompanionStore::db_path(&root).is_file()
    {
        let store = open_companion(&root, Some(b))?;
        if !args.dry_run && !store.list_pending_outbox()?.is_empty() {
            outbox_reconciliation = reconcile_pending_outbox(&client, &store, b, false)?;
        }
        if let Some((name, conversation)) = host {
            local = store.get_binding(name, conversation)?;
        }
        for link in store.list_active_bindings()? {
            if Some((link.client.as_str(), link.external_session.as_str())) != host
                && let Some(id) = link.remote_session_id
            {
                occupied.insert(id);
            }
        }
    }
    if let Some(link) = &local
        && (link.status != "active"
            || args
                .work
                .as_ref()
                .is_some_and(|work| work != &link.work_ref))
    {
        return Err(Error::SourceConflict("This conversation already belongs to another or closed task. Continue in the original conversation or start a new one.".into()).into());
    }
    let work = args
        .work
        .as_deref()
        .or_else(|| local.as_ref().map(|b| b.work_ref.as_str()));
    let bound = local.as_ref().and_then(|b| b.remote_session_id.as_deref());
    let selected = select(
        &client,
        args.workstream.as_deref(),
        work,
        bound,
        binding.as_ref(),
        &occupied,
    )?;
    let (mut prepared, mut data) = selected.prepare(
        &client,
        selected.session.as_ref().map(|(id, _)| id.as_str()),
    )?;
    let prefix = args
        .request_id
        .clone()
        .unwrap_or_else(|| format!("pickup-{}", Id::new()));
    let mut result = json!({"ok":true,"work_id":selected.work,"workstream_id":selected.stream,
        "title":data["title"],"project_revision":prepared.project_revision,"dry_run":args.dry_run,
        "execution_authorized":false,"companion_bound":false,"resumed":selected.session.is_some()});
    if selected.session.is_some() {
        let saved = &data["observation"]["checkpoint"];
        if saved["contract_matches_current"] == true {
            result["last_checkpoint"] = json!({
                "next_action":saved["next_action"], "open_loops":saved["open_loops"],
                "recorded_at_unix_ms":saved["created_at_unix_ms"], "historical":true
            });
        } else if !saved.is_null() {
            result["previous_contract_changed"] = json!(true);
        }
    }
    let mut planned = Vec::new();
    let (sid, version) = if let Some((id, version)) = &selected.session {
        (id.clone(), version.clone())
    } else {
        if data["guidance"]["action"]["op"] != "session.start"
            || Intake::from_responsibility(&data["responsibility"]).is_none()
        {
            return Err(conflict().into());
        }
        // Native conversation identifiers can contain a host path or private
        // names. Only send an opaque, stable reference within this request.
        let seed = serde_json::to_vec(&(host, &prefix, &selected.stream, &selected.work))
            .expect("pickup identity consists only of strings");
        let conversation = format!("cli-{:x}", Sha256::digest(seed));
        let cmd = prepared.build_command(
            "session.start",
            &format!("{prefix}-session"),
            json!({"conversation_id": conversation,
                "client_info": detected_client_info(args.client.as_deref())}),
        );
        if args.dry_run {
            planned.push(cmd);
            (
                "<from session.start response>".into(),
                "<from session.start response>".into(),
            )
        } else {
            let started = if let Some(b) = binding.as_ref() {
                let store = open_companion(&root, Some(b))?;
                let summary = format!("session.start for {}", selected.work);
                let ctx = OutboxContext {
                    store: &store,
                    project_key: &b.project_key,
                    actor_id: b.actor_id.as_deref(),
                    client_id: b.client_id.as_deref(),
                    work_id: &selected.work,
                    workstream_id: Some(&selected.stream),
                    session_id: None,
                    semantic_summary: &summary,
                };
                confirm(&client, &cmd, Some(&ctx))?
            } else {
                confirm(&client, &cmd, None)?
            };
            let id = extract_session_id(&started).ok_or_else(conflict)?;
            let version = extract_session_version(&started, Some(&id)).ok_or_else(conflict)?;
            result["session"] = started;
            let (fresh, current) = selected.prepare(&client, Some(&id))?;
            if fresh.contract_hash != prepared.contract_hash
                || fresh.ownership_version != prepared.ownership_version
                || fresh.coordinator_epoch != prepared.coordinator_epoch
                || fresh.authority_version != prepared.authority_version
            {
                return Err(conflict().into());
            }
            prepared = fresh;
            data = current;
            (id, version)
        }
    };
    let op = &data["guidance"]["action"]["op"];
    let mut acquired_claim_id: Option<String> = None;
    let mut acquired_claim_expires_at: Option<i64> = None;
    if !planned.is_empty()
        || matches!(
            op.as_str(),
            Some("claim.acquire" | "task.accept_assignment" | "task.claim_available")
        )
    {
        let kind = Intake::from_responsibility(&data["responsibility"]).ok_or_else(conflict)?;
        if planned.is_empty() && op != kind.command() {
            return Err(conflict().into());
        }
        let cmd = take_command(kind, &prepared, &data, &sid, &version, &prefix)?;
        result["action"] = json!(kind.command());
        if args.dry_run {
            planned.push(cmd);
        } else {
            let claim_resp = if let Some(b) = binding.as_ref() {
                let store = open_companion(&root, Some(b))?;
                let summary = format!("{} for {}", kind.command(), selected.work);
                let ctx = OutboxContext {
                    store: &store,
                    project_key: &b.project_key,
                    actor_id: b.actor_id.as_deref(),
                    client_id: b.client_id.as_deref(),
                    work_id: &selected.work,
                    workstream_id: Some(&selected.stream),
                    session_id: Some(&sid),
                    semantic_summary: &summary,
                };
                confirm(&client, &cmd, Some(&ctx))?
            } else {
                confirm(&client, &cmd, None)?
            };
            acquired_claim_id = string_at(&claim_resp, "/receipt/data/claim_id")
                .or_else(|| string_at(&claim_resp, "/data/claim_id"));
            acquired_claim_expires_at = claim_resp
                .pointer("/receipt/data/expires_at_unix_ms")
                .or_else(|| claim_resp.pointer("/data/expires_at_unix_ms"))
                .and_then(Value::as_i64)
                .or_else(|| {
                    now_millis()
                        .ok()
                        .map(|n| n.saturating_add(i64::from(DEFAULT_CLAIM_TTL_SECONDS) * 1000))
                });
            result["claim"] = claim_resp;
        }
    } else {
        result["action"] = json!("inspect_session");
        result["guidance"] = data["guidance"].clone();
    }
    if !args.dry_run || selected.session.is_some() {
        result["session_id"] = json!(sid);
        result["next_query"] = json!({"protocol_version":1,"op":"work.snapshot","work_id":selected.work,
            "workstream_id":selected.stream,"session_id":sid});
    }
    let existing_companion = if binding.is_some() && LocalCompanionStore::db_path(&root).is_file() {
        open_companion(&root, binding.as_ref()).ok()
    } else {
        None
    };
    let workspace_provenance = inspect_workspace_sync(
        &root,
        existing_companion.as_ref(),
        &selected.work,
        selected.session.as_ref().map(|(id, _)| id.as_str()),
        Some(&json!({"data": data})),
        local.as_ref(),
    );
    result["workspace_sync_status"] = workspace_provenance["workspace_sync_status"].clone();
    result["workspace_provenance"] = workspace_provenance;
    if !outbox_reconciliation.is_null() {
        result["outbox_reconciliation"] = outbox_reconciliation;
    }
    if args.dry_run {
        result["planned_commands"] = json!(planned);
    } else if let Some((name, conversation)) = host {
        let store = open_companion(&root, binding.as_ref())?;
        let ws_id = workstation_id(&root);
        store.attach_binding(
            name,
            conversation,
            &selected.work,
            Some(&sid),
            "team-pickup",
        )?;
        let _ = store.set_binding_workstation(name, conversation, &ws_id);
        let _ = store.set_meta("workstation_id", &ws_id);
        let _ = store.set_meta(&format!("session_workstation:{sid}"), &ws_id);
        let _ = store.set_meta(&format!("work_workstation:{}", selected.work), &ws_id);
        if let Some(claim_id) = acquired_claim_id.as_deref() {
            let _ = store.record_binding_claim(
                name,
                conversation,
                claim_id,
                acquired_claim_expires_at,
                Some(&ws_id),
            );
        }
        result["companion_bound"] = json!(true);
    } else if let Some(b) = binding.as_ref()
        && LocalCompanionStore::db_path(&root).is_file()
    {
        if let Ok(store) = open_companion(&root, Some(b)) {
            let ws_id = workstation_id(&root);
            let _ = store.set_meta("workstation_id", &ws_id);
            let _ = store.set_meta(&format!("session_workstation:{sid}"), &ws_id);
            let _ = store.set_meta(&format!("work_workstation:{}", selected.work), &ws_id);
        }
    }
    if json_output {
        print_value(&result, true);
    } else {
        let outcome = match result["action"].as_str() {
            _ if args.dry_run => "Preview only",
            Some("task.accept_assignment") => "Accepted assignment",
            Some("task.claim_available") => "Claimed available work",
            Some("claim.acquire")
                if data["responsibility"]["relation"] == "executing_for_other" =>
            {
                "Resumed the handed-off work"
            }
            Some("claim.acquire") => "Reclaimed your work",
            _ => "Found your previous session",
        };
        let title = if result["title"].is_string() {
            &result["title"]
        } else {
            &result["work_id"]
        };
        println!(
            "{outcome} · {}",
            crate::cli_failure::terminal_json(title, false)
        );
        if let Some(items) = result["last_checkpoint"]["open_loops"].as_array() {
            for item in items {
                println!(
                    "Previously open · {}",
                    crate::cli_failure::terminal_json(item, false)
                );
            }
        } else if result["previous_contract_changed"] == true {
            println!("The requirements changed since the last checkpoint.");
        }
        if !args.dry_run {
            println!(
                "Check the latest handoff, dependencies and permissions before starting work."
            );
        }
    }
    Ok(())
}
