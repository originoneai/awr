mod finished_work;
mod organization;
mod overview;
mod policy;
mod runtime_snapshot;
use awr_core::{Error, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
mod assessment;
mod batch;
mod branch;
mod capabilities;
mod catalog;
mod cli_failure;
mod client;
mod client_dialect;
mod client_install;
mod compaction;
mod context;
mod doctor;
mod document;
mod drill;
mod event_append;
mod execution;
mod finish;
mod git_hooks;
mod help;
mod host_save;
mod intake_plan;
mod ledger_ops;
mod management;
mod mutation;
mod nav;
mod onboarding;
mod personal;
mod plan_check;
mod query;
mod records;
mod recovery;
mod remote;
mod resume;
mod search;
mod session;
mod source;
mod source_changes;
mod source_relocation;
mod specification;
mod takeover;
mod takeover_analysis;
mod team;
mod usage;
mod verify;
mod work_action;
mod work_activate;
mod work_check;
mod work_create;
mod work_edit;
mod work_prepare;
mod workspace;

#[derive(Debug, Parser)]
#[command(
    name = "awr",
    version = env!("AWR_BUILD_VERSION"),
    about = "Persistent work state and minimal context for long-running agents"
)]
struct Cli {
    #[arg(long, global = true, default_value = ".")]
    project: PathBuf,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the local project hub, or inspect its catalog and background service.
    Overview(overview::OverviewArgs),
    /// Inspect, back up and explicitly restore a matching local runtime.
    Runtime {
        #[command(subcommand)]
        command: runtime_snapshot::RuntimeCommand,
    },
    /// Maintain explicitly mapped project phase, scope and focus.
    Organization {
        #[command(subcommand)]
        command: organization::OrganizationCommand,
    },
    /// Preview and apply a bounded batch of source edits.
    Batch {
        #[command(subcommand)]
        command: batch::BatchCommand,
    },
    /// Save explicit host edits with durable request identity and provenance.
    Host {
        #[command(subcommand)]
        command: host_save::HostCommand,
    },
    /// Edit registered Markdown documents or create source-backed drafts.
    Document {
        #[command(subcommand)]
        command: document::DocumentCommand,
    },
    /// Negotiate host capabilities without opening a project or its database.
    Capabilities(capabilities::CapabilitiesArgs),
    /// Preview source authority mapping; --accept initializes using the reviewed mapping.
    Init(onboarding::InitArgs),
    /// Take over an existing project in resumable steps.
    Takeover(takeover::TakeoverArgs),
    /// Diagnose project organization and recheck readiness after source edits.
    Intake {
        #[command(subcommand)]
        command: onboarding::IntakeCommand,
    },
    /// Bind client conversations and persist lifecycle checkpoints.
    Client {
        #[command(subcommand)]
        command: client::ClientCommand,
    },
    /// Register, run and inspect executions that can outlive the calling session.
    Execution {
        #[command(subcommand)]
        command: execution::ExecutionCommand,
    },
    /// Inspect saved work and verify execution evidence before resuming.
    Recovery {
        #[command(subcommand)]
        command: recovery::RecoveryCommand,
    },
    /// List, scan or index authoritative project sources.
    Source {
        #[command(subcommand)]
        command: source::SourceCommand,
    },
    /// Read-only mainline navigation across scope, dependencies, accounting and blockers.
    Nav(nav::NavArgs),
    /// Observe project usage, costs and execution time.
    Usage {
        #[command(subcommand)]
        command: usage::UsageCommand,
    },
    /// Refresh source projections and summarize current project work.
    Status {
        /// Return one page of current queue items (does not include terminal history).
        #[arg(long, value_parser=["all","current","ready","waiting","blocked"])]
        queue: Option<String>,
        #[arg(long, default_value_t = 0, requires = "queue")]
        offset: usize,
        #[arg(long, default_value_t = 20, value_parser=clap::value_parser!(u16).range(1..=100), requires = "queue")]
        page_size: u16,
        /// Action is the daily queue; full/summary retain the earlier diagnostic views.
        #[arg(long, default_value="action", value_parser=["action","full","summary"])]
        view: String,
        /// Exact work keys in the action/summary scope; repeat to select several.
        #[arg(long)]
        work: Vec<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        milestone: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        /// Use the last recorded snapshot without refreshing business sources.
        #[arg(long)]
        cached: bool,
        /// Verify completion reports against this explicit full source SHA.
        #[arg(long)]
        source_sha: Option<String>,
    },
    /// List dependency-ready work with explicit reasons for excluded work.
    Ready {
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        branch: Option<String>,
        /// Use the last recorded snapshot without refreshing business sources.
        #[arg(long)]
        cached: bool,
        /// Also include unresumed interrupted sessions grouped by resumable_now / resumable_later.
        #[arg(long)]
        include_resumable: bool,
    },
    /// Offline assessment replay, shadow compare, and advice kill-switch.
    Assessment {
        #[command(subcommand)]
        command: assessment::AssessmentCommand,
    },
    /// Read one work item without expanding the full ledger or event history.
    Work {
        #[command(subcommand)]
        command: query::WorkCommand,
    },
    /// Read-only goal views: coverage, uncovered goals and orphan references.
    Goal {
        #[command(subcommand)]
        command: query::GoalCommand,
    },
    /// Start, inspect, checkpoint or end an explicitly identified agent session.
    Session {
        #[command(subcommand)]
        command: session::SessionCommand,
    },
    /// Add evidence records or inspect a specific record and its report reference.
    Evidence {
        #[command(subcommand)]
        command: records::EvidenceCommand,
    },
    /// Verify completed work for a commit using local observations or fresh checks.
    Verify(verify::VerifyArgs),
    /// Finish personal work or publish a Team progress checkpoint without closing the Team task.
    Finish(finish::FinishArgs),
    /// Inspect a specific authoritative decision.
    Decision {
        #[command(subcommand)]
        command: records::DecisionCommand,
    },
    /// Inspect explicit specification versions, supersessions and requirement coverage.
    Spec {
        #[command(subcommand)]
        command: specification::SpecificationCommand,
    },
    /// Import, inspect or explicitly read a registered artifact.
    Artifact {
        #[command(subcommand)]
        command: records::ArtifactCommand,
    },
    /// Compile revision-bound context after refreshing project sources.
    Context {
        #[command(subcommand)]
        command: context::ContextCommand,
    },
    /// Read one referenced goal, plan, rule, work item or checkpoint.
    Object {
        #[command(subcommand)]
        command: drill::ObjectCommand,
    },
    /// Append validated events or inspect immutable events and bounded history.
    Event {
        #[command(subcommand)]
        command: drill::EventCommand,
    },
    /// Search bounded summaries, optionally filtering by entity type, status or work item.
    Search(search::SearchArgs),
    /// Create, inspect and review source-bound mutation proposals.
    Proposal {
        #[command(subcommand)]
        command: mutation::ProposalCommand,
    },
    /// Create, inspect or select an Agent Work Branch without changing Git checkout.
    Branch {
        #[command(subcommand)]
        command: branch::BranchCommand,
    },
    /// Diagnose project/database state; apply only explicitly selected runtime repairs.
    Doctor(doctor::DoctorArgs),
    /// Share tracked project files between machines through an object store.
    Workspace(workspace::WorkspaceArgs),
    /// Read or switch project policy (sensitive-content admission mode).
    Policy {
        #[command(subcommand)]
        command: policy::PolicyCommand,
    },
    /// Lint plan quality, check goal alignment/drift, or bootstrap a new project charter.
    Plan {
        #[command(subcommand)]
        command: plan_check::PlanCommand,
    },
    /// Inspect ledger scale, archive terminal history, or shard monolithic YAML into a directory.
    Ledger {
        #[command(subcommand)]
        command: ledger_ops::LedgerCommand,
    },
    /// Manage private local notes, scratchpads and personal sub-tasks.
    Personal {
        #[command(subcommand)]
        command: personal::PersonalCommand,
    },
    /// Inspect Team protocol capabilities or submit a remote Team envelope.
    Team {
        #[command(subcommand)]
        command: team::TeamCommand,
    },
    /// Store Team remote endpoint and credential environment references.
    Remote {
        #[command(subcommand)]
        command: remote::RemoteCommand,
    },
    #[command(external_subcommand)]
    Unsupported(Vec<String>),
}

fn run(cli: &Cli) -> cli_failure::CliResult<()> {
    let invocation_root = &cli.project;
    let project_root = awr_source::resolve_project_root(invocation_root);
    let project = project_root.as_path();
    let policy = project
        .canonicalize()
        .ok()
        .and_then(|root| awr_source::SecretsPolicy::load(&root).ok())
        .unwrap_or_default();
    let _secrets_scope = policy.enter();
    if let Some(binding) = team::binding::load_project_binding(project)? {
        if let Some(handled) =
            handle_team_fenced_command(project, &cli.command, &binding, cli.json)?
        {
            return handled;
        }
    }
    let result = match &cli.command {
        Some(Command::Verify(args)) => {
            verify::run_with_git_root(project, invocation_root, args, cli.json)
        }
        Some(Command::Finish(args)) => {
            return finish::run_with_git_root(project, invocation_root, args, cli.json);
        }
        Some(Command::Overview(args)) => overview::run(project, args, cli.json),
        Some(Command::Host { command }) => host_save::run(project, command, cli.json),
        Some(Command::Runtime { command }) => runtime_snapshot::run(project, command, cli.json),
        Some(Command::Organization { command }) => organization::run(project, command, cli.json),
        Some(Command::Batch { command }) => batch::run(project, command, cli.json),
        Some(Command::Document { command }) => document::run(project, command, cli.json),
        Some(Command::Capabilities(args)) => capabilities::run(args, cli.json),
        Some(Command::Policy { command }) => policy::run(project, command, cli.json),
        Some(Command::Init(args)) => onboarding::run(project, args, cli.json),
        Some(Command::Takeover(args)) => takeover::run(project, args, cli.json),
        Some(Command::Intake { command }) => onboarding::inspect(project, command, cli.json),
        Some(Command::Client { command }) => {
            client::run(project, invocation_root, command, cli.json)
        }
        Some(Command::Execution { command }) => execution::run(project, command, cli.json),
        Some(Command::Recovery { command }) => recovery::run(project, command, cli.json),
        Some(Command::Source { command }) => source::run(project, command, cli.json),
        Some(Command::Nav(args)) => nav::run(project, &args, cli.json),
        Some(Command::Usage { command }) => usage::run(project, &command, cli.json),
        Some(Command::Status {
            queue,
            offset,
            page_size,
            branch,
            source_sha,
            cached,
            view,
            work,
            goal,
            milestone,
        }) => {
            let scope = awr_runtime::StatusScope {
                work: work.clone(),
                goal: goal.clone(),
                milestone: milestone.clone(),
            };
            if queue.is_some() && view != "action" {
                return Err(
                    awr_core::Error::InvalidInput("--queue requires --view action".into()).into(),
                );
            }
            if view == "full" && !scope.is_empty() {
                return Err(awr_core::Error::InvalidInput(
                    "scope selectors require --view action or summary".into(),
                )
                .into());
            }
            query::status_with_scope(
                project,
                branch.as_deref(),
                source_sha.as_deref(),
                cli.json,
                *cached,
                (view != "full").then_some(&scope),
                view == "action",
                queue
                    .as_deref()
                    .map(|q| (q, *offset, usize::from(*page_size))),
            )
        }
        Some(Command::Ready {
            limit,
            branch,
            cached,
            include_resumable,
        }) => query::ready(
            project,
            *limit,
            branch.as_deref(),
            cli.json,
            *cached,
            *include_resumable,
        ),
        Some(Command::Assessment { command }) => assessment::run(project, command, cli.json),
        Some(Command::Work { command }) => query::work(project, command, cli.json),
        Some(Command::Goal { command }) => query::goal(project, command, cli.json),
        Some(Command::Session { command }) => session::run(project, command, cli.json),
        Some(Command::Evidence { command }) => records::evidence(project, command, cli.json),
        Some(Command::Decision { command }) => records::decision(project, command, cli.json),
        Some(Command::Spec { command }) => specification::run(project, command, cli.json),
        Some(Command::Artifact { command }) => records::artifact(project, command, cli.json),
        Some(Command::Context { command }) => context::run(project, command, cli.json),
        Some(Command::Object { command }) => drill::object(project, command, cli.json),
        Some(Command::Event { command }) => drill::event(project, command, cli.json),
        Some(Command::Search(args)) => search::run(project, args, cli.json),
        Some(Command::Proposal { command }) => mutation::run(project, command, cli.json),
        Some(Command::Branch { command }) => branch::run(project, command, cli.json),
        Some(Command::Doctor(args)) => doctor::run(project, args, cli.json),
        Some(Command::Workspace(args)) => workspace::run(project, args, cli.json),
        Some(Command::Plan { command }) => {
            plan_check::run_with_git_root(project, invocation_root, command, cli.json)
        }
        Some(Command::Ledger { command }) => ledger_ops::run(project, command, cli.json),
        Some(Command::Personal { command }) => personal::run(project, command, cli.json),
        Some(Command::Team { command }) => {
            if !matches!(command, team::TeamCommand::Status { .. }) {
                require_team(project)?;
            }
            return team::run(project, command, cli.json);
        }
        Some(Command::Remote { command }) => {
            require_team(project)?;
            remote::run(project, command, cli.json)
        }
        None => {
            help::command().print_help().map_err(Error::from)?;
            Ok(())
        }
        Some(Command::Unsupported(args)) => Err(Error::Unsupported(args.join(" "))),
    };
    result.map_err(Into::into)
}

fn main() -> std::process::ExitCode {
    let args = std::env::args_os().collect::<Vec<_>>();
    for (index, arg) in args.iter().enumerate() {
        if let Err(error) = awr_core::ensure_public_text(&arg.to_string_lossy()) {
            let mut report =
                Error::RuleViolation("sensitive command arguments are not accepted".into())
                    .report();
            let mut details = error
                .report()
                .details
                .unwrap_or_else(|| serde_json::json!({}));
            details["argument_index"] = serde_json::json!(index);
            details["argument_index_basis"] = serde_json::json!("zero_based_process_argv");
            if details["category"] == "environment_dump" {
                details["next_action"] = serde_json::json!(
                    "Set required variables in the process environment before invoking awr; its supervisor and managed child inherit that environment. Standalone environment assignments are not accepted as recorded command arguments. Keep environment dumps outside AWR-managed data."
                );
            }
            report.details = Some(details);
            eprintln!(
                "{}",
                serde_json::to_string(&report).expect("error report serializes")
            );
            return std::process::ExitCode::from(1);
        }
    }
    let cli = match help::parse_from(&args) {
        Ok(cli) => cli,
        Err(error) => {
            if !error.use_stderr() {
                awr_local::maintain(None);
            }
            // A literal after `--` is data, and `--field=--json` is not the JSON flag.
            let json = args
                .iter()
                .skip(1)
                .take_while(|arg| *arg != "--")
                .any(|arg| arg == "--json");
            if error.use_stderr() && json {
                let report = Error::InvalidInput(error.to_string().trim().into()).report();
                eprintln!(
                    "{}",
                    serde_json::to_string(&report).expect("error report serializes")
                );
            } else {
                let _ = error.print();
            }
            return std::process::ExitCode::from(error.exit_code() as u8);
        }
    };
    let stateless_verify = matches!(&cli.command, Some(Command::Verify(args)) if args.stateless());
    if !matches!(
        cli.command,
        Some(Command::Overview(_) | Command::Runtime { .. })
    ) && !stateless_verify
    {
        let project = if matches!(cli.command, Some(Command::Capabilities(_))) {
            None
        } else {
            Some(cli.project.as_path())
        };
        awr_local::maintain(project);
    }
    let result = run(&cli);
    if result.is_ok() && matches!(cli.command, Some(Command::Init(_))) {
        awr_local::maintain(Some(&cli.project));
    }
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            error.print(cli.json);
            std::process::ExitCode::from(1)
        }
    }
}

/// Enforces the Team CLI fence for all local personal-DB mutating and query commands
/// whenever `.awr/team-binding.json` is active (unless `AWR_MODE=personal` is set).
fn handle_team_fenced_command(
    project: &std::path::Path,
    command: &Option<Command>,
    binding: &team::binding::TeamBinding,
    json_output: bool,
) -> Result<Option<cli_failure::CliResult<()>>> {
    let root = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    match command {
        Some(Command::Status { .. }) => {
            let companion = awr_store::LocalCompanionStore::summary_if_exists(&root)?;
            let next_action = "Project uses Team authority; run `awr team status` or `awr team work next` for live Team state, and `awr personal list` for private local items.";
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "read_only": true,
                        "fenced": true,
                        "authority_mode": "team_connected",
                        "team_binding": binding.summary_json(),
                        "local_companion": companion,
                        "next_action": next_action,
                    }))?
                );
            } else {
                println!(
                    "Project uses Team authority ({}, {}). Local personal database is fenced.\nLocal companion: {} active binding(s), {} open personal item(s), {} pending outbox item(s).\nNext: {next_action}",
                    binding.project_key,
                    binding.mcp_url,
                    companion.active_bindings,
                    companion.open_notes,
                    companion.pending_outbox,
                );
            }
            Ok(Some(Ok(())))
        }
        Some(Command::Ready { .. }) => {
            let companion = awr_store::LocalCompanionStore::summary_if_exists(&root)?;
            let next_action = "Project uses Team authority; run `awr team work next` to list ready Team work, or `awr personal list` for local companion tasks.";
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "read_only": true,
                        "fenced": true,
                        "authority_mode": "team_connected",
                        "team_binding": binding.summary_json(),
                        "local_companion": companion,
                        "next_action": next_action,
                    }))?
                );
            } else {
                println!(
                    "Project uses Team authority ({}, {}). Local personal database is fenced.\nNext: {next_action}",
                    binding.project_key, binding.mcp_url
                );
            }
            Ok(Some(Ok(())))
        }
        Some(
            Command::Work { .. }
            | Command::Session { .. }
            | Command::Execution { .. }
            | Command::Evidence { .. }
            | Command::Verify(_)
            | Command::Recovery { .. }
            | Command::Host { .. }
            | Command::Batch { .. }
            | Command::Plan { .. }
            | Command::Proposal { .. }
            | Command::Goal { .. }
            | Command::Decision { .. }
            | Command::Spec { .. }
            | Command::Artifact { .. }
            | Command::Object { .. }
            | Command::Event { .. }
            | Command::Search(_)
            | Command::Branch { .. }
            | Command::Nav(_)
            | Command::Usage { .. }
            | Command::Assessment { .. }
            | Command::Organization { .. }
            | Command::Document { .. }
            | Command::Ledger { .. }
            | Command::Source { .. }
            | Command::Intake { .. }
            | Command::Policy { .. },
        ) => Ok(Some(Err(awr_core::Error::RuleViolation(
            "This project is shared. Ask your assistant to check Team work with `awr team work next` and continue with `awr team pickup`. Local personal work, sessions, executions, evidence, verification, recovery, planning, and proposals are fenced (set AWR_MODE=personal only for explicit historical inspection)."
                .into(),
        )
        .into()))),
        _ => Ok(None),
    }
}

/// Team code is always built; the runtime switch decides whether it may run.
fn require_team(project: &std::path::Path) -> Result<()> {
    if awr_source::team_enabled(project)? {
        Ok(())
    } else {
        Err(Error::Unsupported(awr_source::TEAM_DISABLED_MESSAGE.into()))
    }
}
