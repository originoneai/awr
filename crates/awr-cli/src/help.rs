use crate::Cli;
use clap::{Arg, ArgAction, ArgMatches, Command, CommandFactory, FromArgMatches, error::ErrorKind};
use std::{
    ffi::{OsStr, OsString},
    fmt::Write,
};

struct Group {
    name: &'static str,
    title: &'static str,
    commands: &'static [(&'static str, &'static str)],
}

const DEFINITION_HELP: &str = "awr work help governance";

pub(crate) fn definition_next_action(diagnostics: &serde_json::Value) -> Option<&'static str> {
    diagnostics
        .as_array()?
        .iter()
        .any(|diagnostic| {
            diagnostic["code"] == "admission_obligations_unmet"
                && diagnostic["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("definition_not_declared"))
        })
        .then_some(DEFINITION_HELP)
}

pub(crate) fn definition_error_next_action(error: &serde_json::Value) -> Option<&'static str> {
    if let Some(next) = definition_next_action(&error["details"]["diagnostics"]) {
        return Some(next);
    }
    // Draft activation retains readiness diagnostics in the DependencyBlocked message.
    if error["code"] == "DependencyBlocked" {
        let diagnostics: serde_json::Value = serde_json::from_str(
            error["message"]
                .as_str()?
                .strip_prefix("dependency blocked: ")?,
        )
        .ok()?;
        return definition_next_action(&diagnostics);
    }
    None
}

static COMMAND_GROUPS: &[Group] = &[
    Group {
        name: "daily",
        title: "Daily work",
        commands: &[
            ("status", "What to continue, claim or wait for"),
            ("ready", "Work that can be claimed now"),
            ("work", "Read, prepare, progress and complete one work item"),
            ("session", "Start, checkpoint and end a work session"),
            ("context", "Compile the context for one work item"),
            ("evidence", "Record or read evidence"),
            ("verify", "Verify completed work for a commit"),
            ("finish", "Close personal work or report Team progress"),
            ("search", "Search work, decisions and evidence"),
            ("doctor", "Find and repair inconsistent runtime state"),
            ("overview", "Open the local project hub"),
        ],
    },
    Group {
        name: "planning",
        title: "Planning",
        commands: &[
            ("init", "Set up source mappings for a project"),
            (
                "plan",
                "Bootstrap charters, lint ledgers and check goal alignment",
            ),
            (
                "ledger",
                "Inspect scale, archive history and shard large YAML ledgers",
            ),
            ("intake", "Inspect project organization and readiness"),
            (
                "takeover",
                "Take over an existing project in resumable steps",
            ),
            ("source", "List, scan and index authoritative sources"),
            ("batch", "Preview and apply a batch of source edits"),
            (
                "host",
                "Save source edits with request identity and provenance",
            ),
            ("document", "Edit documents and create source-backed drafts"),
            ("proposal", "Create and review source mutation proposals"),
            ("organization", "Maintain project phase, scope and focus"),
            (
                "policy",
                "Read or switch the sensitive-source admission policy",
            ),
            ("goal", "Read goal coverage, uncovered goals and orphans"),
        ],
    },
    Group {
        name: "records",
        title: "Records",
        commands: &[
            ("event", "Append events and read event history"),
            ("object", "Read a referenced project object"),
            ("decision", "Read an authoritative decision"),
            ("artifact", "Import and read registered artifacts"),
            (
                "spec",
                "Read specification versions and requirement coverage",
            ),
            ("execution", "Run and inspect recorded executions"),
            ("recovery", "Inspect saved work and execution evidence"),
            ("assessment", "Replay assessments and compare advice"),
            ("nav", "Navigate scope, dependencies and blockers"),
            ("usage", "Record usage and inspect costs, time and coverage"),
        ],
    },
    Group {
        name: "hosts",
        title: "Hosts",
        commands: &[
            (
                "client",
                "Bind conversations and save lifecycle checkpoints",
            ),
            (
                "personal",
                "Manage private local notes, scratchpads and personal tasks",
            ),
            ("capabilities", "Inspect supported host capabilities"),
        ],
    },
    Group {
        name: "environments",
        title: "Environments",
        commands: &[
            ("runtime", "Inspect, back up and restore a local runtime"),
            ("workspace", "Share tracked files between machines"),
            ("branch", "Manage Agent Work Branches"),
        ],
    },
    Group {
        name: "collaboration",
        title: "Collaboration",
        commands: &[
            (
                "team",
                "Inspect Team capabilities and submit remote requests",
            ),
            (
                "remote",
                "Configure Team endpoints and credential references",
            ),
        ],
    },
];

static WORK_GROUPS: &[Group] = &[
    Group {
        name: "daily",
        title: "Daily work",
        commands: &[
            (
                "show",
                "Read one work item's state, acceptance and evidence",
            ),
            ("prepare", "Prepare readiness and required context"),
            ("claim", "Claim work for a session"),
            ("progress", "Record progress in the source ledger"),
            ("block", "Record a concrete blocker"),
            ("unblock", "Clear a blocker and recheck dependencies"),
            ("check", "Run example checks and record results"),
            (
                "prepare-completion",
                "Validate a report and prepare evidence metadata",
            ),
            (
                "complete",
                "Complete work with verified acceptance evidence",
            ),
            ("release", "Release a session's claim"),
        ],
    },
    Group {
        name: "planning",
        title: "Planning",
        commands: &[
            ("create", "Preview or accept a new task draft"),
            ("activate", "Preview and accept activation of a task draft"),
            ("edit", "Preview and apply a source-backed work edit"),
            ("graph", "Inspect dependencies, readiness and claims"),
            ("assess", "Explain management requirements"),
        ],
    },
    Group {
        name: "governance",
        title: "Governance",
        commands: &[
            ("admit", "Record an admission proposal or decision"),
            ("contain", "Record a containment proposal or decision"),
            ("reassess", "Record a reassessment decision"),
            ("gap", "Open, resolve or withdraw a work gap"),
            ("finding", "Record or close a review finding"),
            ("manage", "Record management observations"),
        ],
    },
    Group {
        name: "lifecycle",
        title: "Lifecycle",
        commands: &[
            ("cancel", "Cancel work and release its claims"),
            ("reopen", "Reopen completed or cancelled work"),
            ("handoff", "Hand off a session and its latest checkpoint"),
            ("history", "Read event summaries for one work item"),
        ],
    },
    Group {
        name: "recovery",
        title: "Recovery",
        commands: &[
            ("create-status", "Read the outcome of a creation request"),
            ("create-recover", "Recover a pending creation request"),
        ],
    },
];

// Team help is a nested scope: keep the ordinary Team Clap tree intact while
// grouping its usable command paths under the Team help route.
static TEAM_GROUPS: &[Group] = &[
    Group {
        name: "navigation",
        title: "Team navigation",
        commands: &[
            (
                "workstream list",
                "Discover workstreams visible to the caller",
            ),
            ("work next", "Suggest work and current-client sessions"),
            ("work inbox", "Read one page of coordination items"),
            ("work list", "List contracts in one workstream"),
            ("work search", "Search contract titles in one workstream"),
            ("work prepare", "Read required context for work"),
            ("work snapshot", "Read context and observations together"),
            ("work observe", "Read recorded progress for work"),
        ],
    },
    Group {
        name: "inspection",
        title: "Team inspection",
        commands: &[
            ("join", "Join a Team project and initialize local companion"),
            (
                "leave",
                "Unbind a Team project safely while preserving notes",
            ),
            ("push", "Push and initialize a Personal project into Team"),
            (
                "export-personal",
                "Export a Team snapshot to a standalone Personal directory",
            ),
            ("project create", "Create a new dynamic Team project"),
            ("status", "Show Team binding mode and service connectivity"),
            ("query", "Send a raw JSON read query to the Team service"),
            ("capabilities", "Inspect local or service capabilities"),
            (
                "session inspect",
                "Inspect a session and historical checkpoint",
            ),
            (
                "claim inspect",
                "Inspect a coordination claim without renewing it",
            ),
            ("execution inspect", "Inspect a recorded execution"),
            ("command inspect", "Inspect an original command request"),
        ],
    },
    Group {
        name: "recovery",
        title: "Team recovery",
        commands: &[
            (
                "work recovery",
                "Read current-ownership recovery candidates",
            ),
            (
                "recover",
                "Diagnose Team work state and suggest next action",
            ),
        ],
    },
    Group {
        name: "submission",
        title: "Team submission",
        commands: &[
            (
                "pickup",
                "Resume work, accept an assignment or claim available work",
            ),
            (
                "sync-checkpoint",
                "Sync a Team checkpoint with latest version",
            ),
            (
                "execution start",
                "Start local work under the current claim",
            ),
            ("execution report", "Report the result of a local run"),
            ("submit-git", "Request review of a published Git branch"),
            ("submit-delivery", "Register PR and request Team review"),
            ("review", "Submit a Team review decision for active work"),
            (
                "handoff",
                "Checkpoint and propose a Team handoff in one step",
            ),
            (
                "publish-checkpoint",
                "Publish local companion progress to a Team checkpoint",
            ),
            (
                "promote",
                "Promote a private personal item into a Team suggestion",
            ),
            ("migrate", "Preview or migrate a Personal project to Team"),
            ("command", "Submit or validate a Team command envelope"),
        ],
    },
];

// These are all usable Team command paths, including the legacy command form.
// Keeping the inventory explicit makes a future visible leaf fail the test until
// it is assigned to a Team help group.
#[cfg(test)]
static TEAM_COMMAND_PATHS: &[&str] = &[
    "join",
    "leave",
    "push",
    "export-personal",
    "project create",
    "status",
    "query",
    "capabilities",
    "workstream list",
    "work next",
    "work inbox",
    "work list",
    "work search",
    "work prepare",
    "work snapshot",
    "work observe",
    "work recovery",
    "session inspect",
    "claim inspect",
    "execution inspect",
    "command",
    "command inspect",
    "pickup",
    "sync-checkpoint",
    "execution start",
    "execution report",
    "submit-git",
    "submit-delivery",
    "review",
    "handoff",
    "recover",
    "publish-checkpoint",
    "promote",
    "migrate",
];

fn rows(group: &Group) -> String {
    let width = group
        .commands
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0);
    let mut text = format!("{}\n", group.title);
    for (name, description) in group.commands {
        writeln!(text, "  {name:width$}  {description}").unwrap();
    }
    if group.name == "governance" {
        writeln!(text, "\n{}", awr_core::WORK_DEFINITION_GUIDANCE).unwrap();
        writeln!(text, "\n{}", awr_core::WORK_DEFINITION_GAP_GUIDANCE).unwrap();
    }
    text
}

#[derive(Clone, Copy)]
enum HelpScope {
    Root,
    Work,
    Team,
}

fn overview(scope: HelpScope) -> String {
    let (scope_name, groups, heading, usage) = match scope {
        HelpScope::Root => (
            "awr",
            COMMAND_GROUPS,
            "Persistent work state and minimal context for long-running agents",
            "awr [--project <DIR>] [--json] <COMMAND>",
        ),
        HelpScope::Work => (
            "awr work",
            WORK_GROUPS,
            "Read and manage one work item",
            "awr work [OPTIONS] <COMMAND>",
        ),
        HelpScope::Team => (
            "awr team",
            TEAM_GROUPS,
            "Inspect and navigate authoritative Team state",
            "awr team [OPTIONS] <COMMAND>",
        ),
    };
    let mut text = format!(
        "{heading}\n\nUsage: {usage}\n\n{}\nMore: {scope_name} help <group>\n",
        rows(&groups[0])
    );
    let width = groups
        .iter()
        .skip(1)
        .map(|group| group.name.len())
        .max()
        .unwrap_or(0);
    for group in groups.iter().skip(1) {
        let members = group
            .commands
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(text, "  {:width$}  {members}", group.name).unwrap();
    }
    writeln!(text, "\nAll commands: {scope_name} help all").unwrap();
    text
}

fn grouped(command: Command, scope: HelpScope) -> Command {
    let command = if matches!(scope, HelpScope::Team) {
        command
    } else {
        command.override_help(overview(scope))
    };
    command.disable_help_subcommand(true).subcommand(
        Command::new("help")
            .hide(true)
            .about("Print this message or the help of the given subcommand(s)")
            .arg(Arg::new("command").num_args(0..).action(ArgAction::Append)),
    )
}

pub(crate) fn command() -> Command {
    grouped(Cli::command(), HelpScope::Root)
        .mut_subcommand("work", |command| grouped(command, HelpScope::Work))
        .mut_subcommand("team", |command| grouped(command, HelpScope::Team))
}

pub(crate) fn parse_from(args: &[OsString]) -> Result<Cli, clap::Error> {
    if let Ok(matches) = command().try_get_matches_from(args) {
        let request = match matches.subcommand() {
            Some(("help", help)) => Some((HelpScope::Root, help)),
            Some(("work", work)) => work
                .subcommand_matches("help")
                .map(|help| (HelpScope::Work, help)),
            Some(("team", team)) => team
                .subcommand_matches("help")
                .map(|help| (HelpScope::Team, help)),
            _ => None,
        };
        if let Some((scope, help)) = request {
            let program = args.first().map_or(OsStr::new("awr"), OsString::as_os_str);
            return Err(render_request(scope, help, program));
        }
    }
    // Keep clap's inherited help behavior for ordinary commands and detailed help.
    let matches = Cli::command()
        .override_help(overview(HelpScope::Root))
        .mut_subcommand("work", |command| {
            command.override_help(overview(HelpScope::Work))
        })
        .try_get_matches_from(args)?;
    Cli::from_arg_matches(&matches)
}

fn display(text: String) -> clap::Error {
    Command::new("awr")
        .override_help(text)
        .try_get_matches_from(["awr", "--help"])
        .unwrap_err()
}

fn legacy_help(path: &[&str], program: &OsStr) -> clap::Error {
    Cli::command()
        .try_get_matches_from(
            [program, OsStr::new("help")]
                .into_iter()
                .chain(path.iter().map(OsStr::new)),
        )
        .unwrap_err()
}

fn render_request(scope: HelpScope, matches: &ArgMatches, program: &OsStr) -> clap::Error {
    // Keep the derive command tree intact for legacy lists and detailed help.
    let mut command = Cli::command();
    let mut command_path = Vec::new();
    match scope {
        HelpScope::Root => {}
        HelpScope::Work => {
            command = command.find_subcommand("work").unwrap().clone();
            command_path.push("work");
        }
        HelpScope::Team => {
            command = command.find_subcommand("team").unwrap().clone();
            command_path.push("team");
        }
    }
    let path = matches
        .get_many::<String>("command")
        .unwrap_or_default()
        .collect::<Vec<_>>();
    for (index, name) in path.iter().enumerate() {
        let groups = match command_path.as_slice() {
            [] => Some(COMMAND_GROUPS),
            ["work"] => Some(WORK_GROUPS),
            ["team"] => Some(TEAM_GROUPS),
            _ => None,
        };
        if let Some(groups) = groups {
            if index + 1 == path.len() {
                if *name == "all" {
                    return legacy_help(&command_path, program);
                }
                if let Some(group) = groups.iter().find(|group| group.name == name.as_str()) {
                    return display(rows(group));
                }
            }
        }
        command.build();
        let Some(child) = command.find_subcommand(name).cloned() else {
            let available = groups
                .map(|groups| {
                    let mut names = groups.iter().map(|group| group.name).collect::<Vec<_>>();
                    names.push("all");
                    format!("\nAvailable groups: {}\n", names.join(", "))
                })
                .unwrap_or_default();
            return clap::Error::raw(
                ErrorKind::InvalidSubcommand,
                format!("Unknown help topic '{name}'.{available}"),
            );
        };
        command = child;
        command_path.push(name.as_str());
    }
    match command_path.as_slice() {
        [] => display(overview(HelpScope::Root)),
        ["work"] if matches!(scope, HelpScope::Work) => display(overview(HelpScope::Work)),
        ["team"] if matches!(scope, HelpScope::Team) => display(overview(HelpScope::Team)),
        _ => legacy_help(&command_path, program),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_groups(command: &Command, groups: &[Group]) -> Result<(), String> {
        for group in groups {
            if command
                .get_subcommands()
                .any(|child| !child.is_hide_set() && child.get_name() == group.name)
            {
                return Err(format!(
                    "help group '{}' shadows command '{}'",
                    group.name, group.name
                ));
            }
        }
        for child in command
            .get_subcommands()
            .filter(|child| !child.is_hide_set())
        {
            let count = groups
                .iter()
                .flat_map(|group| group.commands)
                .filter(|(name, _)| *name == child.get_name())
                .count();
            if count != 1 {
                return Err(format!(
                    "{} belongs to {count} groups; expected exactly one",
                    child.get_name()
                ));
            }
        }
        for group in groups {
            for (name, description) in group.commands {
                if command.find_subcommand(name).is_none() {
                    return Err(format!("group {} names unknown command {name}", group.name));
                }
                if description.is_empty() || description.chars().count() > 60 {
                    return Err(format!(
                        "description for {name} must contain 1 to 60 characters"
                    ));
                }
            }
        }
        Ok(())
    }

    fn team_path_exists(team: &Command, path: &str) -> bool {
        let mut command = team.clone();
        for name in path.split_whitespace() {
            command.build();
            let Some(child) = command.find_subcommand(name).cloned() else {
                return false;
            };
            command = child;
        }
        true
    }

    fn team_visible_leaf_paths(team: &Command) -> Vec<String> {
        fn visit(command: &Command, prefix: &mut Vec<String>, leaves: &mut Vec<String>) {
            let mut command = command.clone();
            command.build();
            for child in command.get_subcommands() {
                if child.is_hide_set() {
                    continue;
                }
                let mut child = child.clone();
                child.build();
                prefix.push(child.get_name().to_owned());
                let has_visible_child = child.get_subcommands().any(|nested| !nested.is_hide_set());
                // team command remains a valid legacy leaf while also exposing
                // the nested team command inspect read.
                if !has_visible_child || child.get_name() == "command" {
                    leaves.push(prefix.join(" "));
                }
                if has_visible_child {
                    visit(&child, prefix, leaves);
                }
                prefix.pop();
            }
        }

        let mut leaves = Vec::new();
        visit(team, &mut Vec::new(), &mut leaves);
        leaves.sort();
        leaves
    }

    fn validate_team_groups(
        team: &Command,
        groups: &[Group],
        command_paths: &[&str],
    ) -> Result<(), String> {
        for group in groups {
            if team
                .get_subcommands()
                .any(|child| !child.is_hide_set() && child.get_name() == group.name)
            {
                return Err(format!(
                    "help group '{}' shadows Team command '{}'",
                    group.name, group.name
                ));
            }
        }

        let mut expected = command_paths
            .iter()
            .map(|path| (*path).to_owned())
            .collect::<Vec<_>>();
        expected.sort();
        let actual = team_visible_leaf_paths(team);
        if actual != expected {
            return Err(format!(
                "Team visible leaf inventory mismatch: expected {expected:?}, found {actual:?}"
            ));
        }

        for path in command_paths {
            if command_paths
                .iter()
                .filter(|candidate| *candidate == path)
                .count()
                != 1
            {
                return Err(format!(
                    "Team command path '{path}' appears more than once in inventory"
                ));
            }
            if !team_path_exists(team, path) {
                return Err(format!(
                    "Team group inventory names unknown command path {path}"
                ));
            }
            let count = groups
                .iter()
                .flat_map(|group| group.commands)
                .filter(|(name, _)| *name == *path)
                .count();
            if count != 1 {
                return Err(format!(
                    "Team command path '{path}' belongs to {count} groups; expected exactly one"
                ));
            }
        }
        for group in groups {
            for (path, description) in group.commands {
                if !command_paths.contains(path) {
                    return Err(format!(
                        "group {} names unknown Team command path {path}",
                        group.name
                    ));
                }
                if !team_path_exists(team, path) {
                    return Err(format!(
                        "group {} names unknown Team command path {path}",
                        group.name
                    ));
                }
                if description.is_empty() || description.chars().count() > 60 {
                    return Err(format!(
                        "description for Team path {path} must contain 1 to 60 characters"
                    ));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn ac1_every_visible_command_belongs_to_exactly_one_group() {
        let mut command = command();
        command.build();
        validate_groups(&command, COMMAND_GROUPS).unwrap();
        validate_groups(command.find_subcommand("work").unwrap(), WORK_GROUPS).unwrap();
    }

    #[test]
    fn ac1_every_team_visible_leaf_belongs_to_exactly_one_group() {
        let team = command().find_subcommand("team").unwrap().clone();
        validate_team_groups(&team, TEAM_GROUPS, TEAM_COMMAND_PATHS).unwrap();
        assert!(overview(HelpScope::Team).len() <= 1280);
    }

    #[test]
    fn ac1_ungrouped_new_team_leaf_is_rejected() {
        let team = command()
            .find_subcommand("team")
            .unwrap()
            .clone()
            .subcommand(Command::new("ungrouped-command"));
        let error = validate_team_groups(&team, TEAM_GROUPS, TEAM_COMMAND_PATHS).unwrap_err();
        assert!(error.contains("ungrouped-command"), "{error}");
    }

    #[test]
    fn ac3_team_group_collision_is_rejected_by_name() {
        let team = command().find_subcommand("team").unwrap().clone();
        let mut colliding_groups = vec![Group {
            name: "session",
            title: "Colliding",
            commands: &[],
        }];
        colliding_groups.extend(TEAM_GROUPS.iter().map(|group| Group {
            name: group.name,
            title: group.title,
            commands: group.commands,
        }));
        let error = validate_team_groups(&team, &colliding_groups, TEAM_COMMAND_PATHS).unwrap_err();
        assert!(
            error.contains("help group 'session' shadows Team command 'session'"),
            "{error}"
        );

        for group in TEAM_GROUPS {
            let team = team.clone().subcommand(Command::new(group.name));
            let error = validate_team_groups(&team, TEAM_GROUPS, TEAM_COMMAND_PATHS).unwrap_err();
            let name = group.name;
            assert!(
                error.contains(&format!(
                    "help group '{name}' shadows Team command '{name}'"
                )),
                "{error}"
            );
        }
    }

    #[test]
    fn ac1_ungrouped_new_command_is_rejected_by_name() {
        for (command, groups) in [
            (command(), COMMAND_GROUPS),
            (
                command().find_subcommand("work").unwrap().clone(),
                WORK_GROUPS,
            ),
        ] {
            let command = command.subcommand(Command::new("ungrouped-command"));
            let error = validate_groups(&command, groups).unwrap_err();
            assert!(
                error.contains("ungrouped-command belongs to 0 groups"),
                "{error}"
            );
        }
    }

    #[test]
    fn ac3_group_names_never_shadow_visible_commands() {
        let mut command = command();
        command.build();
        validate_groups(&command, COMMAND_GROUPS).unwrap();
        validate_groups(command.find_subcommand("work").unwrap(), WORK_GROUPS).unwrap();
        for (command, groups) in [
            (command.clone(), COMMAND_GROUPS),
            (
                command.find_subcommand("work").unwrap().clone(),
                WORK_GROUPS,
            ),
        ] {
            for group in groups {
                assert!(
                    command.find_subcommand(group.name).is_none(),
                    "help group '{}' shadows command '{}'",
                    group.name,
                    group.name
                );
            }
        }
    }

    #[test]
    fn ac3_new_group_or_command_collision_is_rejected_by_name() {
        for (command, groups) in [
            (command(), COMMAND_GROUPS),
            (
                command().find_subcommand("work").unwrap().clone(),
                WORK_GROUPS,
            ),
        ] {
            let name = groups[0].commands[0].0;
            let mut new_groups = vec![Group {
                name,
                title: "New group",
                commands: &[],
            }];
            new_groups.extend(groups.iter().map(|group| Group {
                name: group.name,
                title: group.title,
                commands: group.commands,
            }));
            let error = validate_groups(&command, &new_groups).unwrap_err();
            assert!(
                error.contains(&format!("help group '{name}' shadows command '{name}'")),
                "{error}"
            );

            for group in groups {
                let command = command.clone().subcommand(Command::new(group.name));
                let error = validate_groups(&command, groups).unwrap_err();
                let name = group.name;
                assert!(
                    error.contains(&format!("help group '{name}' shadows command '{name}'")),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn duplicate_group_membership_is_rejected() {
        let group = Group {
            name: "duplicate",
            title: "Duplicate",
            commands: &[("status", "Read status"), ("status", "Read status twice")],
        };
        let error = validate_groups(
            &Command::new("awr").subcommand(Command::new("status")),
            &[group],
        )
        .unwrap_err();
        assert!(error.contains("status belongs to 2 groups"), "{error}");
    }

    #[test]
    fn group_descriptions_are_at_most_sixty_characters() {
        for group in COMMAND_GROUPS.iter().chain(WORK_GROUPS).chain(TEAM_GROUPS) {
            for (name, description) in group.commands {
                assert!(description.chars().count() <= 60, "{name}: {description}");
            }
        }
    }
}
