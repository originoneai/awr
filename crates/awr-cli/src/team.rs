use awr_core::{Error, Id, Result};
use awr_team::{AuthContext, authorize, execute, parse_envelope};
use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::Path;

use crate::cli_failure::CliResult;
use crate::remote::{load_profile, remote_name, team_err};

pub mod binding;
mod client;
pub mod export_personal;
pub mod join;
pub mod leave;
pub mod migrate;
mod output;
pub mod project;
pub mod push;
pub mod workflow;

#[derive(Debug, Subcommand)]
pub enum TeamCommand {
    /// Join a remote Team project: verify access, write binding/credential, and init local companion.
    Join(join::JoinArgs),
    /// Safely unbind this local workspace from its Team project without touching remote Team data.
    Leave(leave::LeaveArgs),
    /// Export an audited, non-split-brain Personal AWR source directory from Team state.
    ExportPersonal(export_personal::ExportPersonalArgs),
    /// Manage dynamic Team projects on a Team coordinator.
    Project {
        #[command(subcommand)]
        command: project::ProjectCommand,
    },
    /// Continue current work, accept an assignment, or claim available work.
    Pickup(workflow::PickupArgs),
    /// Inspect latest session version and publish a Team checkpoint in one step.
    SyncCheckpoint(workflow::SyncCheckpointArgs),
    /// Submit a published local Git branch and its primary file for review without a PR.
    SubmitGit(workflow::SubmitGitArgs),
    /// Register a PR and submit Team work for independent review in one step.
    SubmitDelivery(workflow::SubmitDeliveryArgs),
    /// Inspect the active review round and submit a Team review decision.
    Review(workflow::ReviewArgs),
    /// Save a checkpoint and propose a Team handoff in one step.
    Handoff(workflow::HandoffArgs),
    /// Diagnose Team work recovery/observation state and suggest the exact next action.
    Recover(workflow::RecoverArgs),
    /// Reconcile pending local outbox commands via `command.inspect` and bounded retry.
    #[command(hide = true)]
    SyncOutbox {
        #[arg(long, value_parser = remote_name)]
        remote: Option<String>,
        /// Preview pending outbox commands without contacting the Team service.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show project Team binding mode and optionally verify live service connectivity.
    Status {
        #[arg(long, value_parser = remote_name)]
        remote: Option<String>,
        /// Inspect local binding configuration without contacting the remote service.
        #[arg(long)]
        offline: bool,
        /// Reconcile pending local outbox commands against the remote Team service.
        #[arg(long)]
        reconcile: bool,
    },
    /// Send a raw JSON read query to the bound Team service (or --remote).
    Query {
        #[arg(long, value_parser = remote_name)]
        remote: Option<String>,
        /// JSON query body, or '-' to read from stdin.
        #[arg(long)]
        body: String,
    },
    /// Publish local companion progress explicitly to a remote Team session checkpoint.
    PublishCheckpoint {
        #[arg(long)]
        client: String,
        #[arg(long)]
        external_session: String,
        /// Remote Team session ID to checkpoint (falls back to saved binding.remote_session_id).
        #[arg(long)]
        session: Option<String>,
        /// Stable request ID for idempotent Team submission.
        #[arg(long)]
        request_id: Option<String>,
        #[arg(long, value_parser = remote_name)]
        remote: Option<String>,
        /// Preview the remote checkpoint payload without contacting the Team service.
        #[arg(long)]
        dry_run: bool,
    },
    /// Promote a private local personal item into a remote Team planning suggestion.
    Promote {
        /// Local personal item ID from `awr personal list`.
        id: String,
        /// Optional target Team workstream ID.
        #[arg(long)]
        workstream: Option<String>,
        /// Stable request ID for idempotent Team submission.
        #[arg(long)]
        request_id: Option<String>,
        #[arg(long, value_parser = remote_name)]
        remote: Option<String>,
        /// Preview the remote planning suggestion without contacting the Team service.
        #[arg(long)]
        dry_run: bool,
    },
    /// Push and initialize a Personal AWR project into Team in one step (Strategy A).
    Push(push::PushArgs),
    /// Preview or migrate a Personal AWR project into Team with SHA-256 provenance.
    Migrate(migrate::MigrateArgs),
    /// Show local capabilities, or authenticated service capabilities with --remote or .awr/team-binding.json.
    Capabilities {
        #[arg(long, value_parser = remote_name)]
        remote: Option<String>,
    },
    /// Discover workstreams visible to the authenticated caller.
    Workstream {
        #[command(subcommand)]
        command: WorkstreamCommand,
    },
    /// Navigate and read authoritative Team work. Queries do not grant execution authority.
    Work {
        #[command(subcommand)]
        command: WorkCommand,
    },
    /// Inspect a session and its historical checkpoint.
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Inspect a coordination claim without renewing it.
    Claim {
        #[command(subcommand)]
        command: ClaimCommand,
    },
    /// Start a caller-managed execution, inspect its status or report the outcome.
    Execution {
        #[command(subcommand)]
        command: ExecutionCommand,
    },
    /// Inspect a request or submit a command with --body. On a bound project this can write to Team.
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Command {
        #[command(subcommand)]
        read: Option<CommandRead>,
        #[arg(long)]
        remote: Option<String>,
        /// Submit this JSON command to the bound project. Use execution start or report for guided commands.
        #[arg(long, required = true)]
        body: Option<String>,
        /// Local legacy validation only. Nothing is sent to Team.
        #[arg(long)]
        offline: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum WorkstreamCommand {
    List(NavigationArgs),
}

#[derive(Debug, Subcommand)]
pub enum WorkCommand {
    /// Suggest work and current-client sessions. Does not claim or reserve work.
    Next(NavigationArgs),
    /// Read one page of coordination items; an empty page may still have a cursor.
    Inbox {
        #[command(flatten)]
        navigation: NavigationArgs,
        #[command(flatten)]
        budget: BudgetArgs,
    },
    /// List contracts in one workstream; runtime state is not included.
    List(ListArgs),
    /// Case-insensitive literal substring search of titles in one workstream.
    Search {
        #[arg(value_name = "TEXT", value_parser = search_text)]
        text: String,
        #[command(flatten)]
        list: ListArgs,
    },
    /// Read required context. Exit 0 means read success; check context_complete separately.
    Prepare(DetailArgs),
    /// Read context and observations in one transaction; does not grant execution authority.
    Snapshot(DetailArgs),
    /// Read recorded progress; a running record does not prove a live process.
    Observe(DetailArgs),
    /// Read up to two current-ownership sessions/checkpoints; does not resume work.
    Recovery(RecoveryArgs),
}

#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    Inspect {
        #[arg(value_name = "SESSION_ID", value_parser = selector)]
        session: String,
        #[command(flatten)]
        remote: RemoteArgs,
        /// Optional confirming task selector.
        #[arg(long, value_name = "WORK", value_parser = selector)]
        work: Option<String>,
        #[arg(long, value_name = "ID")]
        workstream: Option<Id>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClaimCommand {
    Inspect {
        #[arg(value_name = "CLAIM_ID", value_parser = selector)]
        claim: String,
        #[command(flatten)]
        scope: RecordScopeArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum ExecutionCommand {
    /// Prepare and start one caller-managed execution under your live claim.
    Start(workflow::ExecutionStartArgs),
    /// Report a terminal outcome for your own execution through the project binding.
    #[command(
        after_help = "Report before pushing, publishing, requesting external review or deploying.
For workspace settlement, explicitly state both --executor-stopped and --no-external-effects.
awr team execution report RUN --work TASK --outcome succeeded --note 'Tests passed' --output-file src/result.txt --observed-path src/result.txt --executor-stopped true --no-external-effects true"
    )]
    Report(workflow::ExecutionReportArgs),
    /// Inspect a recorded execution without starting or retrying it.
    Inspect {
        #[arg(value_name = "EXECUTION_ID", value_parser = selector)]
        execution: String,
        #[command(flatten)]
        scope: RecordScopeArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum CommandRead {
    /// Inspect the original request ID; an unknown result does not prove failure.
    Inspect {
        #[arg(value_name = "REQUEST_ID", value_parser = selector)]
        request: String,
        #[command(flatten)]
        scope: RecordScopeArgs,
    },
}

#[derive(Debug, Args)]
pub struct RemoteArgs {
    /// Named remote profile; omit to use the project's .awr/team-binding.json.
    #[arg(long, value_name = "NAME", value_parser = remote_name)]
    remote: Option<String>,
}

#[derive(Debug, Default, Args)]
pub struct PageArgs {
    /// Page size, 1..100. Omit to use the service default.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=100))]
    limit: Option<u16>,
    /// Opaque service cursor; retain the same operation and filters when continuing.
    #[arg(long, value_parser = cursor_text)]
    cursor: Option<String>,
}

#[derive(Debug, Args)]
pub struct NavigationArgs {
    #[command(flatten)]
    remote: RemoteArgs,
    #[command(flatten)]
    page: PageArgs,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    #[command(flatten)]
    navigation: NavigationArgs,
    /// Workstream ULID, not its title or external key.
    #[arg(long, value_name = "ID")]
    workstream: Option<Id>,
}

#[derive(Debug, Args)]
#[group(id = "work_selection", required = true, multiple = true)]
pub struct WorkSelection {
    #[arg(value_name = "WORK", value_parser = selector)]
    work: Option<String>,
    /// Select by session; may accompany WORK if both identify the same work.
    #[arg(long, value_name = "ID", value_parser = selector)]
    session: Option<String>,
}

#[derive(Debug, Args)]
#[group(id = "record_work_selection", required = true, multiple = true)]
pub struct RecordWorkSelection {
    /// Task that owns this record.
    #[arg(long, value_name = "WORK", value_parser = selector)]
    work: Option<String>,
    /// Select by session; may accompany --work if both identify the same work.
    #[arg(long, value_name = "ID", value_parser = selector)]
    session: Option<String>,
}

#[derive(Debug, Args)]
pub struct RecordScopeArgs {
    #[command(flatten)]
    remote: RemoteArgs,
    #[command(flatten)]
    selection: RecordWorkSelection,
    /// Optional confirming workstream ULID; alone it does not select a task.
    #[arg(long, value_name = "ID")]
    workstream: Option<Id>,
}

#[derive(Debug, Args)]
pub struct RecoveryArgs {
    #[command(flatten)]
    remote: RemoteArgs,
    #[command(flatten)]
    selection: WorkSelection,
    #[arg(long, value_name = "ID")]
    workstream: Option<Id>,
}

#[derive(Debug, Default, Args)]
pub struct BudgetArgs {
    /// Context byte budget, 1..262144; not a token count. Service default: 65536.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=262144))]
    max_context_bytes: Option<u32>,
}

#[derive(Debug, Args)]
pub struct DetailArgs {
    #[command(flatten)]
    remote: RemoteArgs,
    #[command(flatten)]
    selection: WorkSelection,
    /// Optional confirming workstream ULID; alone it does not select a task.
    #[arg(long, value_name = "ID")]
    workstream: Option<Id>,
    #[command(flatten)]
    budget: BudgetArgs,
}

// Only the selected read operations need a CLI adapter. The service owns validation
// of identity, selection consistency, permission and current business facts.
#[derive(Serialize)]
struct QueryRequest {
    protocol_version: u32,
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    workstream_id: Option<Id>,
    #[serde(skip_serializing_if = "Option::is_none")]
    work_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    search: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_context_bytes: Option<u32>,
}

impl QueryRequest {
    fn new(op: &'static str) -> Self {
        Self {
            protocol_version: 1,
            op,
            workstream_id: None,
            work_id: None,
            session_id: None,
            claim_id: None,
            execution_id: None,
            request_id: None,
            search: None,
            limit: None,
            cursor: None,
            max_context_bytes: None,
        }
    }

    fn page(mut self, args: &PageArgs) -> Self {
        self.limit = args.limit;
        self.cursor = args.cursor.clone();
        self
    }

    fn list(self, args: &ListArgs) -> Self {
        let mut query = self.page(&args.navigation.page);
        query.workstream_id = args.workstream;
        query
    }

    fn scope(mut self, work: Option<&str>, session: Option<&str>, stream: Option<Id>) -> Self {
        self.work_id = work.map(str::to_owned);
        self.session_id = session.map(str::to_owned);
        self.workstream_id = stream;
        self
    }

    fn detail(self, args: &DetailArgs) -> Self {
        let mut query = self.scope(
            args.selection.work.as_deref(),
            args.selection.session.as_deref(),
            args.workstream,
        );
        query.max_context_bytes = args.budget.max_context_bytes;
        query
    }

    fn record(self, args: &RecordScopeArgs) -> Self {
        self.scope(
            args.selection.work.as_deref(),
            args.selection.session.as_deref(),
            args.workstream,
        )
    }
}

pub fn run(project: &Path, command: &TeamCommand, json: bool) -> CliResult<()> {
    let (remote, query) = match command {
        TeamCommand::Join(args) => return join::run(project, args, json),
        TeamCommand::Leave(args) => return leave::run(project, args, json),
        TeamCommand::ExportPersonal(args) => return export_personal::run(project, args, json),
        TeamCommand::Project { command } => return project::run(project, command, json),
        TeamCommand::Pickup(args) => return workflow::run_pickup(project, args, json),
        TeamCommand::SyncCheckpoint(args) => {
            return workflow::run_sync_checkpoint(project, args, json);
        }
        TeamCommand::SubmitGit(args) => return workflow::run_submit_git(project, args, json),
        TeamCommand::SubmitDelivery(args) => {
            return workflow::run_submit_delivery(project, args, json);
        }
        TeamCommand::Review(args) => return workflow::run_review(project, args, json),
        TeamCommand::Handoff(args) => return workflow::run_handoff(project, args, json),
        TeamCommand::Recover(args) => return workflow::run_recover(project, args, json),
        TeamCommand::SyncOutbox { remote, dry_run } => {
            return workflow::run_sync_outbox(project, remote.as_deref(), *dry_run, json);
        }
        TeamCommand::Status {
            remote,
            offline,
            reconcile,
        } => {
            return run_status(project, remote.as_deref(), *offline, *reconcile, json);
        }
        TeamCommand::Query { remote, body } => {
            let payload = parse_json_body(body)?;
            let (client, _) = resolve_team_client(project, remote.as_deref())?;
            let value = client.query_raw(&payload)?;
            print_value(&value, json);
            return Ok(());
        }
        TeamCommand::PublishCheckpoint {
            client,
            external_session,
            session,
            request_id,
            remote,
            dry_run,
        } => {
            return run_publish_checkpoint(
                project,
                client,
                external_session,
                session.as_deref(),
                request_id.as_deref(),
                remote.as_deref(),
                *dry_run,
                json,
            );
        }
        TeamCommand::Promote {
            id,
            workstream,
            request_id,
            remote,
            dry_run,
        } => {
            return run_promote(
                project,
                id,
                workstream.as_deref(),
                request_id.as_deref(),
                remote.as_deref(),
                *dry_run,
                json,
            );
        }
        TeamCommand::Push(args) => return push::run(project, args, json),
        TeamCommand::Migrate(args) => return migrate::run(project, args, json),
        TeamCommand::Capabilities { remote: None } => {
            if let Some(binding) = binding::load_project_binding(project)? {
                let client = client::TeamClient::from_binding(project, &binding)?;
                let query = QueryRequest::new("capabilities");
                let value = client.query(&query)?;
                output::validate(query.op, &value)?;
                output::print(query.op, &binding.project_key, &value, json);
                return Ok(());
            }
            let auth = auth_from_profile(None)?;
            let value = execute(
                "cli",
                parse_envelope(&json!({
                    "protocol_version":1,"request_id":"capabilities","op":"capabilities"
                }))
                .map_err(team_err)?,
                &auth,
                None,
                true,
            )
            .map_err(team_err)?;
            print_value(&value, json);
            return Ok(());
        }
        TeamCommand::Capabilities { remote: Some(name) } => {
            (Some(name.as_str()), QueryRequest::new("capabilities"))
        }
        TeamCommand::Workstream {
            command: WorkstreamCommand::List(args),
        } => (
            args.remote.remote.as_deref(),
            QueryRequest::new("workstreams.list").page(&args.page),
        ),
        TeamCommand::Work { command } => match command {
            WorkCommand::Next(args) => (
                args.remote.remote.as_deref(),
                QueryRequest::new("work.next").page(&args.page),
            ),
            WorkCommand::Inbox { navigation, budget } => {
                let mut query = QueryRequest::new("work.inbox").page(&navigation.page);
                query.max_context_bytes = budget.max_context_bytes;
                (navigation.remote.remote.as_deref(), query)
            }
            WorkCommand::List(args) => (
                args.navigation.remote.remote.as_deref(),
                QueryRequest::new("work.list").list(args),
            ),
            WorkCommand::Search { text, list } => {
                let mut query = QueryRequest::new("work.search").list(list);
                query.search = Some(text.clone());
                (list.navigation.remote.remote.as_deref(), query)
            }
            WorkCommand::Prepare(args) => (
                args.remote.remote.as_deref(),
                QueryRequest::new("work.prepare").detail(args),
            ),
            WorkCommand::Snapshot(args) => (
                args.remote.remote.as_deref(),
                QueryRequest::new("work.snapshot").detail(args),
            ),
            WorkCommand::Observe(args) => (
                args.remote.remote.as_deref(),
                QueryRequest::new("work.observe").detail(args),
            ),
            WorkCommand::Recovery(args) => (
                args.remote.remote.as_deref(),
                QueryRequest::new("work.recovery").scope(
                    args.selection.work.as_deref(),
                    args.selection.session.as_deref(),
                    args.workstream,
                ),
            ),
        },
        TeamCommand::Session {
            command:
                SessionCommand::Inspect {
                    session,
                    remote,
                    work,
                    workstream,
                },
        } => (
            remote.remote.as_deref(),
            QueryRequest::new("session.inspect").scope(work.as_deref(), Some(session), *workstream),
        ),
        TeamCommand::Claim {
            command: ClaimCommand::Inspect { claim, scope },
        } => {
            let mut query = QueryRequest::new("claim.inspect").record(scope);
            query.claim_id = Some(claim.clone());
            (scope.remote.remote.as_deref(), query)
        }
        TeamCommand::Execution {
            command: ExecutionCommand::Start(args),
        } => return workflow::run_execution_start(project, args, json),
        TeamCommand::Execution {
            command: ExecutionCommand::Report(args),
        } => return workflow::run_execution_report(project, args, json),
        TeamCommand::Execution {
            command: ExecutionCommand::Inspect { execution, scope },
        } => {
            let mut query = QueryRequest::new("execution.inspect").record(scope);
            query.execution_id = Some(execution.clone());
            (scope.remote.remote.as_deref(), query)
        }
        TeamCommand::Command {
            read: Some(CommandRead::Inspect { request, scope }),
            ..
        } => {
            let mut query = QueryRequest::new("command.inspect").record(scope);
            query.request_id = Some(request.clone());
            (scope.remote.remote.as_deref(), query)
        }
        TeamCommand::Command {
            read: None,
            remote,
            body,
            offline,
        } => {
            let parsed = parse_json_body(body.as_deref().expect("clap requires legacy body"))?;
            if *offline
                && remote.is_none()
                && matches!(
                    parsed["op"].as_str(),
                    Some("execution.prepare" | "execution.start" | "execution.report")
                )
            {
                return Err(Error::InvalidInput(
                    "Offline mode cannot start or report a Team execution. Nothing was sent. From the connected project, use `awr team execution start --help` or `awr team execution report --help`. Use --dry-run to preview without writing.".into()
                ).into());
            }
            if !offline && remote.is_none() {
                if let Some(binding) = binding::load_project_binding(project)? {
                    let client = client::TeamClient::from_binding(project, &binding)?;
                    let value = client.command_raw(&parsed)?;
                    print_value(&value, json);
                    return Ok(());
                }
            }
            let profile = remote
                .as_deref()
                .map(|name| load_profile(project, name))
                .transpose()?;
            let auth = auth_from_profile(profile.as_ref())?;
            if profile.is_some() {
                authorize(&auth, &parsed).map_err(team_err)?;
            }
            let envelope = parse_envelope(&parsed).map_err(team_err)?;
            let value =
                execute("cli", envelope, &auth, profile.as_ref(), !offline).map_err(team_err)?;
            print_value(&value, json);
            return Ok(());
        }
    };
    let (client, label) = resolve_team_client(project, remote)?;
    let value = client.query(&query)?;
    output::validate(query.op, &value)?;
    output::print(query.op, &label, &value, json);
    Ok(())
}

pub(crate) fn submit_binding_checkpoint(
    project: &Path,
    binding: &binding::TeamBinding,
    input: &mut workflow::TeamCheckpointInput<'_>,
    before_submit: impl FnOnce() -> Result<()>,
) -> CliResult<Value> {
    let client = client::TeamClient::from_binding(project, binding)?;
    let store = binding::open_companion(project, Some(binding))?;
    let ws_id = binding::workstation_id(project);
    let _ = store.set_meta("workstation_id", &ws_id);
    let _ = store.set_meta(&format!("session_workstation:{}", input.session_id), &ws_id);
    let _ = store.set_meta(&format!("work_workstation:{}", input.work_id), &ws_id);
    let outbox = client::OutboxContext {
        store: &store,
        project_key: &binding.project_key,
        actor_id: binding.actor_id.as_deref(),
        client_id: binding.client_id.as_deref(),
        work_id: input.work_id,
        workstream_id: binding.workstream_id.as_deref(),
        session_id: Some(input.session_id),
        semantic_summary: input.summary,
    };
    workflow::submit_team_checkpoint(&client, input, Some(&outbox), before_submit)
}

fn resolve_team_client(
    project: &Path,
    remote: Option<&str>,
) -> CliResult<(client::TeamClient, String)> {
    if let Some(name) = remote {
        let profile = load_profile(project, name)?;
        return Ok((client::TeamClient::new(&profile)?, name.to_owned()));
    }
    if let Some(binding) = binding::load_project_binding(project)? {
        let label = binding.project_key.clone();
        return Ok((client::TeamClient::from_binding(project, &binding)?, label));
    }
    Err(Error::InvalidInput(
        "no Team remote specified and no .awr/team-binding.json found; pass --remote <NAME> or bind this project to a Team service".into(),
    )
    .into())
}

fn parse_json_body(raw: &str) -> Result<Value> {
    let text = if raw == "-" {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf).map_err(|e| {
            Error::InvalidInput(format!("failed to read JSON body from stdin: {e}"))
        })?;
        buf
    } else {
        raw.to_owned()
    };
    serde_json::from_str(&text).map_err(|e| Error::InvalidInput(e.to_string()))
}

fn run_status(
    project: &Path,
    remote: Option<&str>,
    offline: bool,
    reconcile: bool,
    json_output: bool,
) -> CliResult<()> {
    let root = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let binding = binding::load_project_binding(&root)?;
    let mode = if binding.is_some() || remote.is_some() {
        "team_connected"
    } else {
        "personal"
    };
    let mut outbox_reconciliation = Value::Null;
    if reconcile
        && !offline
        && let Some(b) = binding.as_ref()
        && remote.is_none()
    {
        let store = binding::open_companion(&root, Some(b))?;
        let client = client::TeamClient::from_binding(&root, b)?;
        outbox_reconciliation = workflow::reconcile_pending_outbox(&client, &store, b, false)?;
    }
    let companion = awr_store::LocalCompanionStore::summary_if_exists(&root).ok();
    let live = if offline || mode == "personal" {
        None
    } else {
        match resolve_team_client(&root, remote)
            .and_then(|(client, _)| client.query(&QueryRequest::new("capabilities")))
        {
            Ok(caps) => Some(json!({
                "connected": true,
                "offline_fallback": false,
                "identity": caps.get("identity").cloned().unwrap_or(Value::Null),
                "protocol_version": caps.get("protocol_version").cloned().unwrap_or(Value::Null),
                "query_count": caps.get("queries").and_then(Value::as_array).map(|a| a.len()),
                "command_count": caps.get("commands").and_then(Value::as_array).map(|a| a.len()),
            })),
            Err(_) => Some(json!({
                "connected": false,
                "offline_fallback": true,
                "note": "Remote Team service is currently unreachable; local companion (`awr personal`, `awr client`) remains fully usable.",
            })),
        }
    };
    let mut payload = json!({
        "ok": true,
        "authority_mode": mode,
        "remote": remote,
        "team_binding": binding.as_ref().map(|b| b.summary_json()),
        "local_companion": companion,
        "live": live,
    });
    if !outbox_reconciliation.is_null() {
        payload["outbox_reconciliation"] = outbox_reconciliation;
    }
    if json_output {
        println!("{payload}");
    } else if mode == "personal" {
        println!("Authority mode: personal (no active .awr/team-binding.json)");
    } else {
        println!("Authority mode: team_connected");
        if let Some(b) = &binding {
            println!("  Project: {} ({})", b.project_key, b.mcp_url);
            if let Some(web) = &b.web_url {
                println!("  Web:     {web}");
            }
            if let Some(actor) = &b.actor_id {
                println!("  Actor:   {actor}");
            }
        }
        if let Some(l) = &live {
            if l["connected"] == true {
                println!(
                    "  Service: connected (queries={}, commands={})",
                    l["query_count"].as_u64().unwrap_or(0),
                    l["command_count"].as_u64().unwrap_or(0)
                );
            } else {
                println!("  Service: offline (degraded cleanly to local companion)");
            }
        } else {
            println!("  Service: offline check skipped (--offline)");
        }
    }
    Ok(())
}

fn bounded_text(value: &str, max: usize, label: &str) -> std::result::Result<String, String> {
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        Err(format!(
            "{label} must be nonempty, at most {max} UTF-8 bytes, and contain no control characters"
        ))
    } else {
        Ok(value.to_owned())
    }
}
fn selector(value: &str) -> std::result::Result<String, String> {
    bounded_text(value, 128, "selector")
}
fn search_text(value: &str) -> std::result::Result<String, String> {
    bounded_text(value, 512, "search")
}
fn cursor_text(value: &str) -> std::result::Result<String, String> {
    if value.len() > 4096 {
        Err("cursor must be at most 4096 UTF-8 bytes".into())
    } else {
        Ok(value.to_owned())
    }
}
fn auth_from_profile(profile: Option<&awr_team::RemoteProfile>) -> Result<AuthContext> {
    Ok(AuthContext {
        tenant_id: "local".into(),
        project_id: profile
            .map(|p| p.project_key.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_default(),
        actor_id: "cli".into(),
        client_id: "awr-cli".into(),
    })
}

fn run_publish_checkpoint(
    project: &Path,
    client_name: &str,
    external_session: &str,
    remote_session: Option<&str>,
    request_id: Option<&str>,
    remote: Option<&str>,
    dry_run: bool,
    json_output: bool,
) -> CliResult<()> {
    let root = project
        .canonicalize()
        .map_err(|e| Error::Storage(e.to_string()))?;
    let binding = binding::load_project_binding(&root)?
        .filter(|_| remote.is_none())
        .ok_or_else(|| Error::InvalidInput(
            "Publish a conversation through its Team binding. Select that binding and omit --remote.".into()
        ))?;
    let store = binding::open_companion(&root, Some(&binding))?;
    let local = store
        .get_binding(client_name, external_session)?
        .ok_or_else(|| {
            Error::NotFound(format!(
                "local companion binding for ({client_name}, {external_session}); run `awr client bind` first"
            ))
        })?;
    let target_session = remote_session
        .or(local.remote_session_id.as_deref())
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            Error::InvalidInput(
                "provide --session <REMOTE_SESSION_ID> (or bind with --session first)".into(),
            )
        })?;
    if local.status != "active"
        || local
            .remote_session_id
            .as_deref()
            .is_some_and(|s| s != target_session)
        || store.list_active_bindings()?.iter().any(|other| {
            other.remote_session_id.as_deref() == Some(target_session)
                && (other.client != client_name || other.external_session != external_session)
        })
    {
        return Err(Error::SourceConflict(
            "The selected Team session does not belong to this active conversation. Check the binding before publishing.".into()
        ).into());
    }
    let req_id = request_id
        .map(str::to_owned)
        .unwrap_or_else(|| format!("companion-ckpt-{}", Id::new()));
    let summary = local
        .digest
        .clone()
        .or_else(|| local.next_action.clone())
        .unwrap_or_else(|| format!("Local companion checkpoint for {}", local.work_ref));
    let mut input = workflow::TeamCheckpointInput {
        request_id: &req_id,
        work_id: &local.work_ref,
        session_id: target_session,
        next_action: local.next_action.clone().filter(|s| !s.trim().is_empty()),
        open_loops: (local.open_loops_explicit || !local.open_loops.is_empty())
            .then(|| local.open_loops.clone()),
        phase: None,
        host_client: Some(client_name),
        summary: &summary,
        artifacts: &[],
    };
    if dry_run {
        let preview = json!({
            "ok": true,
            "dry_run": true,
            "published": false,
            "payload": input.preview(),
        });
        print_value(&preview, json_output);
        return Ok(());
    }
    let mut snapshot = local.clone();
    let response = submit_binding_checkpoint(&root, &binding, &mut input, || {
        // Only reserve the conversation once Team has confirmed the exact
        // active session. A competing conversation cannot publish through it.
        if local.remote_session_id.is_none() {
            let attached = store.attach_binding(
                client_name,
                external_session,
                &local.work_ref,
                Some(target_session),
                &local.model,
            )?;
            // The receipt must only acknowledge the fields used to build the command.
            snapshot.remote_session_id = attached.remote_session_id;
            snapshot.updated_at = attached.updated_at;
        }
        Ok(())
    })?;
    let updated = store.mark_binding_published(&snapshot, &req_id).map_err(|_| {
        crate::cli_failure::CliFailure::client("LocalBindingUpdateFailed",
            "Progress was published. Check the local conversation binding before continuing.",
            json!({"published":true, "request_id":req_id, "work":local.work_ref, "session_id":target_session}),
        )
    })?;
    let result = json!({
        "ok": true,
        "dry_run": false,
        "published": true,
        "request_id": req_id,
        "local_binding_status": if updated.is_some() { "active" } else { "changed" },
        "binding": updated,
        "remote_response": response,
    });
    print_value(&result, json_output);
    Ok(())
}

fn run_promote(
    project: &Path,
    item_id: &str,
    workstream: Option<&str>,
    request_id: Option<&str>,
    remote: Option<&str>,
    dry_run: bool,
    json_output: bool,
) -> CliResult<()> {
    let root = project
        .canonicalize()
        .map_err(|e| Error::Storage(e.to_string()))?;
    let binding = binding::load_project_binding(&root)?;
    if binding.is_some() && remote.is_some() {
        return Err(Error::InvalidInput(
            "Promote this note through its own Team binding. Omit --remote.".into(),
        )
        .into());
    }
    let store = binding::open_companion(&root, binding.as_ref())?;
    let item = store
        .get_note(item_id)?
        .ok_or_else(|| Error::NotFound(format!("personal item {item_id}")))?;
    if !dry_run && item.status == "promoted" {
        return Err(Error::RuleViolation(format!(
            "personal item {item_id} was already promoted ({})",
            item.promoted_ref.as_deref().unwrap_or("unknown")
        ))
        .into());
    }
    let ws = workstream
        .map(str::to_owned)
        .or_else(|| binding.as_ref().and_then(|b| b.workstream_id.clone()));
    let req_id = request_id
        .map(str::to_owned)
        .unwrap_or_else(|| format!("companion-promote-{}", Id::new()));
    let rationale = if item.body.trim().is_empty() {
        item.title.trim().to_owned()
    } else {
        format!("{}: {}", item.title.trim(), item.body.trim())
    };
    let affected_work_keys: Vec<String> = item
        .work_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .into_iter()
        .collect();
    let mut proposed_notes = json!({
        "title": item.title,
        "summary": item.body,
        "provenance": {
            "source": "personal_companion_note",
            "local_item_id": item.id,
            "local_kind": item.kind,
        }
    });
    if let Some(ws_id) = &ws {
        proposed_notes["workstream_id"] = json!(ws_id);
    }
    let payload = json!({
        "protocol_version": 1,
        "request_id": req_id,
        "rationale": rationale,
        "affected_work_keys": affected_work_keys,
        "proposed_notes": proposed_notes,
    });
    if dry_run {
        let preview = json!({
            "ok": true,
            "dry_run": true,
            "promoted": false,
            "endpoint": "planning/suggest",
            "payload": payload,
        });
        print_value(&preview, json_output);
        return Ok(());
    }
    // Use the same binding that selected the note, even if the file changes mid-command.
    let client = match (remote, binding.as_ref()) {
        (Some(name), _) => client::TeamClient::new(&load_profile(&root, name)?)?,
        (None, Some(binding)) => client::TeamClient::from_binding(&root, binding)?,
        (None, None) => {
            return Err(Error::InvalidInput(
                "pass --remote <NAME> or bind this project to a Team service".into(),
            )
            .into());
        }
    };
    let response = client.planning_suggest(&payload)?;
    let promoted_ref = response
        .pointer("/result/suggestion_id")
        .or_else(|| response.get("suggestion_id"))
        .or_else(|| response.get("request_id"))
        .and_then(Value::as_str)
        .unwrap_or(&req_id)
        .to_owned();
    let updated = store.mark_note_promoted(item_id, &promoted_ref)?;
    let result = json!({
        "ok": true,
        "dry_run": false,
        "promoted": true,
        "promoted_ref": promoted_ref,
        "item": updated,
        "remote_response": response,
    });
    print_value(&result, json_output);
    Ok(())
}

fn print_value(value: &Value, json: bool) {
    if json {
        println!("{value}");
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
        );
    }
}
