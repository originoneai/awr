use awr_core::*;
use awr_source::{IndexReport, Manifest, index_project};
use awr_store::Store;
use clap::Subcommand;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Subcommand)]
pub enum WorkCommand {
    /// Preview activation of a draft, then accept the reviewed source and revision.
    Activate(crate::work_activate::ActivateArgs),
    /// Preview a small edit by work ID; apply the reviewed change without editing YAML.
    Edit(crate::work_edit::EditArgs),
    /// Inspect dependencies, impact, readiness and claims without admitting execution.
    Graph {
        #[arg(long)]
        root: Vec<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Read last recorded facts without refreshing files; currentness is not verified.
        #[arg(long)]
        cached: bool,
    },
    /// Explain management requirements without changing execution or completion policy.
    Assess(crate::management::AssessArgs),
    /// Record attributed observations and retain continuous management after upgrade.
    Manage(crate::management::ManageArgs),
    /// Record a work admission proposal or decision for governed work.
    Admit(crate::management::AdmitArgs),
    /// Record a containment proposal or decision for the children of a parent work.
    Contain(crate::management::ContainArgs),
    /// Record a reassessment decision for a work whose records show repeated failures or an unknown outcome.
    Reassess(crate::management::ReassessArgs),
    /// Open, resolve or withdraw a gap in the intent, acceptance, design, plan or definition of a work.
    Gap(crate::management::GapArgs),
    /// Record a review finding of a work, or close one; blocking findings return the work, the rest are deferred.
    Finding(crate::management::FindingArgs),
    /// Prepare readiness and the required context together; does not acknowledge consumption.
    Prepare(crate::work_prepare::PrepareArgs),
    /// Validate a real report and derive evidence metadata without registering or completing.
    PrepareCompletion(crate::work_prepare::CompletionArgs),
    /// Run example checks directly and record results, or inspect their recorded status.
    Check(crate::work_check::CheckArgs),
    /// Preview or accept a source-backed draft, optionally attempting activation.
    #[command(
        after_help = "Example: awr work create --title 'Review a report' --request-key review-report --acceptance 'The report is reviewed' --goal GUIDE --next-action 'Read the report' --activate"
    )]
    Create(crate::work_create::CreateArgs),
    /// Read the durable outcome for a stable creation request without applying it.
    CreateStatus(crate::work_create::StatusArgs),
    /// Explicitly recover a pending creation while retaining externally changed bytes.
    CreateRecover(crate::work_create::RecoverArgs),
    /// Record progress in the source ledger; requires an active owned runtime claim.
    Progress(crate::work_action::ActionArgs),
    /// Mark in-progress source work blocked with a concrete blocker.
    Block(crate::work_action::ActionArgs),
    /// Clear a blocked source state after rechecking required dependencies.
    Unblock(crate::work_action::ActionArgs),
    /// Cancel nonterminal source work and release this session's runtime claims.
    Cancel(crate::work_action::ActionArgs),
    /// Reopen completed/cancelled source work to planned with a reason and next action.
    Reopen(crate::work_action::ActionArgs),
    /// Complete source work only after verifying dependencies, acceptance and actual evidence reports.
    Complete(crate::work_action::CompleteArgs),
    /// Acquire a runtime claim for the selected session; never rewrites source ownership.
    Claim(crate::session::ClaimArgs),
    /// Release an explicit claim held by the selected session.
    Release(crate::session::ReleaseArgs),
    /// Read bounded event summaries for one work item, including retained history.
    History(crate::session::HistoryArgs),
    /// Close a session and hand off its latest checkpoint, optionally transferring its claim.
    Handoff(crate::session::HandoffArgs),
    /// Show source state, readiness, acceptance and related decision/evidence summaries.
    Show {
        id: String,
        #[arg(long)]
        branch: Option<String>,
        /// Explicit full source SHA for evidence currency (does not assume HEAD is clean).
        #[arg(long)]
        source_sha: Option<String>,
        /// Read last recorded facts without refreshing files; currentness is not verified.
        #[arg(long)]
        cached: bool,
    },
}

pub(crate) struct QueryProject {
    pub store: Store,
    pub project: Project,
    pub refresh: IndexReport,
    snapshot: Option<Value>,
    cached: bool,
    /// What the refresh released because the source calls the work finished; absent when nothing happened.
    pub reconciliation: Option<Value>,
}
impl QueryProject {
    /// Refresh the rebuildable projection cache only; authoritative files are never modified.
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let runtime = super::source::runtime_dir(&root, false)?;
        let database = runtime.join("state.db");
        if !database.is_file() {
            return Err(Error::NotFound(
                "AWR database; initialize this project first".into(),
            ));
        }
        let manifest = Manifest::load(&root)?;
        let mut store = Store::open(&database)?;
        let watch = store
            .project_by_root(&root)
            .map(|project| crate::finished_work::Watch::take(&store, project.id))
            .unwrap_or_else(|_| crate::finished_work::Watch::none());
        let refresh = index_project(&mut store, &root, &manifest, false)?;
        let reconciliation = if refresh.ok {
            watch.reconcile(&mut store)
        } else {
            None
        };
        let project = store.project(refresh.project_id)?;
        Ok(Self {
            store,
            project,
            refresh,
            snapshot: None,
            cached: false,
            reconciliation,
        })
    }
    pub(crate) fn open_read(root: &Path, cached: bool) -> Result<Self> {
        let root = root.canonicalize()?;
        let database = super::source::runtime_dir(&root, false)?.join("state.db");
        if !database.is_file() {
            return Err(Error::NotFound("AWR database; initialize first".into()));
        }
        let mut reconciliation = None;
        let snapshot = if cached {
            awr_source::recorded_snapshot(&root)?
        } else {
            let mut origin = Store::open(&database)?;
            let watch = origin
                .project_by_root(&root)
                .map(|project| crate::finished_work::Watch::take(&origin, project.id))
                .unwrap_or_else(|_| crate::finished_work::Watch::none());
            let mut snapshot = awr_source::refresh_snapshot(&mut origin, &root)?;
            if snapshot.refresh.ok {
                reconciliation = watch.reconcile(&mut origin);
                // The reply is read from a private copy: take it again so that it shows what was released.
                if reconciliation.is_some() {
                    snapshot = awr_source::refresh_snapshot(&mut origin, &root)?;
                }
            }
            snapshot
        };
        let project = snapshot.store.project(snapshot.refresh.project_id)?;
        let metadata = json!({"version":1,"storage":"private_memory","coherent":true,
            "project_revision":project.project_revision,"source_state_fingerprint":snapshot.source_state_fingerprint,
            "source_refresh_revision":if cached {None}else{Some(snapshot.refresh.change_window.through_revision)},
            "source_currentness_verified":!cached && snapshot.refresh.ok});
        Ok(Self {
            store: snapshot.store,
            project,
            refresh: snapshot.refresh,
            snapshot: Some(metadata),
            cached,
            reconciliation,
        })
    }
    pub(crate) fn metadata(&self) -> Value {
        let mut value = json!({"ok":self.refresh.ok,"project_revision":self.project.project_revision,
            "freshness_basis":if self.cached {"last_recorded_source_state"} else {"source_refresh"},"source_refresh_performed":!self.cached,"read_only":self.cached,"source_issues":self.refresh.issues,
            "source_warnings":self.refresh.sources.iter().map(|s|s.warnings.len()).sum::<usize>()});
        if !self.refresh.advisories.is_empty() {
            value["source_advisories"] = json!(self.refresh.advisories);
        }
        if let Some(snapshot) = &self.snapshot {
            value["snapshot"] = snapshot.clone();
        }
        if let Some(note) = &self.reconciliation {
            value["reconciliation"] = note.clone();
        }
        value
    }
    pub(crate) fn finish(&self) -> Result<()> {
        if self.refresh.ok {
            Ok(())
        } else {
            Err(Error::SourceStale(
                "source refresh incomplete; run source reindex or use --json to inspect source_issues".into(),
            ))
        }
    }
    // Other processes may advance runtime state during a multi-query view. Never label a mixed view coherent.
    pub(crate) fn check_revision(&self) -> Result<()> {
        let actual = self.store.project(self.project.id)?.project_revision;
        if actual == self.project.project_revision {
            Ok(())
        } else {
            Err(Error::RevisionConflict {
                expected: self.project.project_revision,
                actual,
            })
        }
    }
}

pub(crate) fn short(text: &str) -> String {
    awr_core::short_text(text)
}

pub(crate) fn branch(
    store: &Store,
    project: &Project,
    reference: Option<&str>,
) -> Result<Option<Id>> {
    match reference {
        Some(reference) => store.resolve_branch(project.id, reference),
        None => Ok(project.current_branch_id),
    }
}

pub fn status(
    root: &Path,
    reference: Option<&str>,
    source_sha: Option<&str>,
    json_output: bool,
    cached: bool,
) -> Result<()> {
    status_with_scope(
        root,
        reference,
        source_sha,
        json_output,
        cached,
        None,
        false,
        None,
    )
}
pub fn status_with_scope(
    root: &Path,
    reference: Option<&str>,
    source_sha: Option<&str>,
    json_output: bool,
    cached: bool,
    scope: Option<&awr_runtime::StatusScope>,
    action_view: bool,
    page: Option<(&str, usize, usize)>,
) -> Result<()> {
    if source_sha.is_some_and(|s| !is_source_sha(s)) {
        return Err(Error::InvalidInput(
            "--source-sha requires a full source SHA".into(),
        ));
    }
    let root = root.canonicalize()?;
    if let Some(binding) = crate::team::binding::load_project_binding(&root)? {
        let companion = awr_store::LocalCompanionStore::summary_if_exists(&root)?;
        let next_action = "Project uses Team authority; run `awr team status` or `awr team work next` for live Team state, and `awr personal list` for private local items.";
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "authority_mode": "team_connected",
                    "team_binding": binding.summary_json(),
                    "local_companion": companion,
                    "next_action": next_action,
                }))?
            );
        } else {
            println!(
                "Project uses Team authority ({}, {}).\nLocal companion: {} active binding(s), {} open personal item(s).\nNext: {next_action}",
                binding.project_key,
                binding.mcp_url,
                companion.active_bindings,
                companion.open_notes
            );
        }
        return Ok(());
    }
    let query = match QueryProject::open_read(&root, cached) {
        Ok(query) => query,
        Err(error) => {
            let initialized =
                root.join(".awr/project.toml").exists() || root.join(".awr/state.db").exists();
            let organization =
                awr_runtime::OrganizationReport::unavailable(initialized, &error.report().message);
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"ok":false,"total":null,"organization":organization,"next_action":organization.next_action,"error":error.report()})
                    )?
                );
            } else {
                println!("{}", organization.rendered());
            }
            return Err(error);
        }
    };
    let branch_id = branch(&query.store, &query.project, reference)?;
    let works = query.store.work_items(query.project.id)?;
    let report = query
        .store
        .ready_work(query.project.id, branch_id, now_millis()?)?;
    let organization = awr_runtime::inspect_organization(
        &query.store,
        &query.project,
        branch_id,
        source_sha,
        query.refresh.ok,
        &works,
        &report,
    )?;
    if let Some(scope) = scope {
        let mut value = if action_view {
            awr_runtime::action_status_page(
                &query.store,
                &query.project,
                scope,
                &works,
                &report,
                &organization,
                page,
            )?
        } else {
            awr_runtime::summarize_status(
                &query.store,
                &query.project,
                scope,
                &works,
                &report,
                &organization,
            )?
        };
        for (key, item) in query.metadata().as_object().expect("query metadata") {
            value[key] = item.clone();
        }
        query.check_revision()?;
        if json_output {
            println!("{}", serde_json::to_string(&value)?);
        } else if action_view {
            println!(
                "{} — {} to continue · {} claimable · {} waiting · {} blocked\n",
                query.project.name,
                value["current_total"],
                value["ready_count"],
                value["waiting_count"],
                value["blocked_count"],
            );
            let now = now_millis()?;
            let mut trusts = vec![];
            for (bucket, label, total) in [
                ("current", "Continue", "current_total"),
                ("ready", "Claimable", "ready_count"),
                ("waiting", "Waiting", "waiting_count"),
                ("blocked", "Blocked", "blocked_count"),
            ] {
                let Some(items) = value[bucket].as_array().filter(|items| !items.is_empty()) else {
                    continue;
                };
                println!("{label} ({} of {})", items.len(), value[total]);
                for item in items {
                    let (line, trust) = compact_work_line(
                        item["key"].as_str().unwrap_or(""),
                        item["next_action"].as_str().unwrap_or("Inspect work show"),
                        &item["progress"],
                        now,
                    );
                    println!("{line}");
                    trusts.push(trust);
                }
            }
            if let Ok(interrupted) = serde_json::from_value::<InterruptedSessionsReport>(
                value["interrupted_sessions"].clone(),
            ) {
                if interrupted.total > 0 {
                    println!(
                        "Interrupted ({} resumable now, {} later)",
                        interrupted.resumable_now.len(),
                        interrupted.resumable_later.len()
                    );
                    crate::recovery::print_interrupted_group(
                        "  Resumable now",
                        &interrupted.resumable_now,
                    );
                    crate::recovery::print_interrupted_group(
                        "  Resumable later",
                        &interrupted.resumable_later,
                    );
                }
            }
            if let Some(key) = value["suggested_work"]["key"].as_str() {
                println!("\nNext: awr work prepare {key}");
            } else {
                println!(
                    "\nNext: {}",
                    value["guidance"]["next_action"].as_str().unwrap_or("")
                );
            }
            println!("More: awr work show <KEY> · awr status --view full");
            print_compact_legend(&trusts);
        } else {
            println!(
                "Project: {} | {} selected | {} active | {} ready | {} not selectable\nNext: {}\nDetails: awr status --view full; awr work show KEY",
                query.project.name,
                value["total"],
                value["current_total"],
                value["ready_count"],
                value["blocked_count"],
                value["next_action"]
            );
            if value["progress"].is_null() {
                for item in value["current"].as_array().into_iter().flatten() {
                    println!("  Work: {}", item["key"].as_str().unwrap_or(""));
                    print_progress(&item["progress"], None);
                }
                if value["current_total"] == 0 && !value["suggested_work"].is_null() {
                    println!(
                        "  Suggested work: {}",
                        value["suggested_work"]["key"].as_str().unwrap_or("")
                    );
                    print_progress(&value["suggested_work"]["progress"], None);
                }
            }
        }
        if !json_output && !action_view && !value["progress"].is_null() {
            print_progress(&value["progress"], None);
        }
        return query.finish();
    }
    let mut counts = BTreeMap::<String, usize>::new();
    for work in &works {
        *counts
            .entry(
                serde_json::to_value(work.item.status)?
                    .as_str()
                    .unwrap()
                    .into(),
            )
            .or_default() += 1;
    }
    let mut current = works
        .iter()
        .filter(|w| matches!(w.item.status, WorkStatus::Claimed | WorkStatus::InProgress))
        .collect::<Vec<_>>();
    current.sort_by_key(|w| (&w.item.priority, &w.item.meta.external_key));
    let focus = current
        .iter()
        .find(|w| {
            organization
                .executable_work
                .contains(&w.item.meta.external_key)
        })
        .copied()
        .or_else(|| {
            report
                .ready
                .iter()
                .find(|w| {
                    organization
                        .executable_work
                        .contains(&w.work.item.meta.external_key)
                })
                .map(|w| &w.work)
        });
    let work_next = focus
        .map(|w| w.item.next_action.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| organization.next_action.clone());
    let next = if organization.business_execution_ready {
        work_next
    } else {
        organization.next_action.clone()
    };
    let mut value = query.metadata();
    value["project"] = json!(query.project.name);
    value["project_id"] = json!(query.project.id);
    value["branch_id"] = json!(branch_id);
    value["counts"] = json!(counts);
    value["total"] = json!(works.len());
    value["current"] = json!(
        current
            .iter()
            .take(5)
            .map(|w| work_brief(w))
            .collect::<Vec<_>>()
    );
    value["current_total"] = json!(current.len());
    value["ready_count"] = json!(report.ready.len());
    value["blocked_count"] = json!(report.blocked.len());
    value["next_action"] = json!(next);
    value["suggested_work"] = focus.map(work_brief).unwrap_or(Value::Null);
    value["organization"] = json!(organization);
    let interrupted =
        query
            .store
            .interrupted_sessions(query.project.id, branch_id, now_millis()?)?;
    if interrupted.total > 0 {
        value["interrupted_sessions"] = json!(interrupted);
    }
    query.check_revision()?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!(
            "Project: {}\nRevision: {}\nWork: {} total; {} ready; {} not selectable",
            query.project.name,
            query.project.project_revision,
            works.len(),
            report.ready.len(),
            report.blocked.len()
        );
        if let Some(work) = focus {
            println!(
                "Current: {} — {}\nStatus: {}\nBlocker: {}",
                work.item.meta.external_key,
                work.item.title,
                work.item.raw_status,
                work.item.blocker.as_deref().unwrap_or("none")
            );
        }
        if query.refresh.advisories.is_empty() {
            println!(
                "Next: {next}\nSource warnings: {}; issues: {}",
                value["source_warnings"],
                query.refresh.issues.len()
            );
        } else {
            println!(
                "Next: {next}\nSource warnings: {}; issues: {}; advisories: {}",
                value["source_warnings"],
                query.refresh.issues.len(),
                query.refresh.advisories.len()
            );
        }
        println!("{}", organization.rendered());
    }
    query.finish()
}

fn compact_work_line(key: &str, fallback: &str, progress: &Value, now: i64) -> (String, Trust) {
    let source = &progress["source_next_action"];
    let checkpoint = &progress["latest_checkpoint_next_action"];
    let source_at = source["projected_at"].as_i64();
    let checkpoint_at = checkpoint["recorded_at"].as_i64();
    let (observation, trust, timestamp) = match (source_at, checkpoint_at) {
        (Some(source_at), Some(checkpoint_at)) if checkpoint_at > source_at => {
            (checkpoint, Trust::Reported, Some(checkpoint_at))
        }
        _ => (source, Trust::Source, source_at),
    };
    let action = public_summary(observation["text"].as_str().unwrap_or(fallback), 90)
        .unwrap_or_else(|_| SENSITIVE_CONTENT_WITHHELD.into());
    let age = timestamp
        .map(|timestamp| {
            let seconds = now.saturating_sub(timestamp).max(0) / 1000;
            let (count, unit) = match seconds {
                0..60 => (seconds, "s"),
                60..3600 => (seconds / 60, "m"),
                3600..86400 => (seconds / 3600, "h"),
                _ => (seconds / 86400, "d"),
            };
            format!(", {count}{unit}")
        })
        .unwrap_or_default();
    (
        format!("  {key}  {action}  [{}{age}]", trust.marker()),
        trust,
    )
}

fn print_compact_legend(trusts: &[Trust]) {
    let legends = [
        Trust::Source,
        Trust::Reported,
        Trust::Recorded,
        Trust::Verified,
        Trust::Reviewed,
    ]
    .into_iter()
    .filter(|trust| trusts.contains(trust))
    .map(|trust| format!("[{}] = {}", trust.marker(), trust.legend()))
    .collect::<Vec<_>>();
    if !legends.is_empty() {
        println!("{}", legends.join(" "));
    }
}

#[cfg(test)]
mod compact_tests {
    use super::*;

    #[test]
    fn compact_age_uses_seconds_minutes_hours_and_days() {
        let progress = json!({"source_next_action":{"text":"Review", "projected_at":1000}});
        for (elapsed, age) in [
            (0, "0s"),
            (59, "59s"),
            (60, "1m"),
            (3599, "59m"),
            (3600, "1h"),
            (86399, "23h"),
            (86400, "1d"),
            (518400, "6d"),
        ] {
            let (line, trust) =
                compact_work_line("W", "Fallback", &progress, 1000 + elapsed * 1000);
            assert_eq!(line, format!("  W  Review  [ledger, {age}]"));
            assert_eq!(trust, Trust::Source);
        }
        assert_eq!(
            compact_work_line("W", "Fallback", &progress, 0).0,
            "  W  Review  [ledger, 0s]"
        );
    }

    #[test]
    fn compact_checkpoint_requires_a_strictly_newer_timestamp() {
        for source_at in [json!(1000), json!(2000), Value::Null] {
            let progress = json!({
                "source_next_action":{"text":"Source", "projected_at":source_at},
                "latest_checkpoint_next_action":{"text":"Checkpoint", "recorded_at":1000}
            });
            let (line, trust) = compact_work_line("W", "Fallback", &progress, 2000);
            assert!(line.contains("  Source  [ledger"), "{line}");
            assert_eq!(trust, Trust::Source);
        }
        assert_eq!(
            compact_work_line("W", "Fallback", &Value::Null, 2000),
            ("  W  Fallback  [ledger]".into(), Trust::Source)
        );
    }
}

fn print_progress(progress: &Value, full_source_action: Option<&str>) {
    if progress.is_null() {
        return;
    }
    let source = &progress["source_next_action"];
    println!(
        "  Source next: {}\n    Source: {} r{}; projected_at (Unix ms): {}",
        full_source_action.unwrap_or_else(|| source["text"].as_str().unwrap_or("")),
        source["locator"].as_str().unwrap_or("unknown"),
        source["source_revision"],
        source["projected_at"]
    );
    let checkpoint = &progress["latest_checkpoint_next_action"];
    if checkpoint.is_null() {
        println!("  Latest checkpoint: none in this work/branch scope");
    } else {
        println!(
            "  Checkpoint next: {}\n    Checkpoint: {}; session: {}; recorded_at (Unix ms): {}\n    Caller: {} (unverified); session label: {} (not caller proof)\n    Context hash: unverified. {}",
            checkpoint["text"].as_str().unwrap_or(""),
            checkpoint["checkpoint_id"].as_str().unwrap_or(""),
            checkpoint["session_id"].as_str().unwrap_or(""),
            checkpoint["recorded_at"],
            checkpoint["actor"]["agent_id"]
                .as_str()
                .unwrap_or("not declared"),
            checkpoint["session_label"]["agent_id"]
                .as_str()
                .unwrap_or(""),
            progress["boundary"].as_str().unwrap_or("")
        );
    }
    if (full_source_action.is_none() && source["truncated"] == true)
        || checkpoint["truncated"] == true
    {
        println!(
            "    Text shortened to 240 characters; use work show KEY for the full source action or session show SESSION for the checkpoint."
        );
    }
}

pub fn ready(
    root: &Path,
    limit: usize,
    reference: Option<&str>,
    json_output: bool,
    cached: bool,
    include_resumable: bool,
) -> Result<()> {
    if limit == 0 || limit > 100 {
        return Err(Error::InvalidInput("ready limit must be 1..100".into()));
    }
    let root_canon = root.canonicalize()?;
    if let Some(binding) = crate::team::binding::load_project_binding(&root_canon)? {
        let companion = awr_store::LocalCompanionStore::summary_if_exists(&root_canon)?;
        let next_action = "Project uses Team authority; run `awr team work next` to list ready Team work, or `awr personal list` for local companion tasks.";
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "authority_mode": "team_connected",
                    "team_binding": binding.summary_json(),
                    "local_companion": companion,
                    "next_action": next_action,
                }))?
            );
        } else {
            println!(
                "Project uses Team authority ({}, {}).\nNext: {next_action}",
                binding.project_key, binding.mcp_url
            );
        }
        return Ok(());
    }
    let query = QueryProject::open_read(root, cached)?;
    let branch_id = branch(&query.store, &query.project, reference)?;
    let report = query
        .store
        .ready_work(query.project.id, branch_id, now_millis()?)?;
    let organization = awr_runtime::inspect_organization(
        &query.store,
        &query.project,
        branch_id,
        None,
        query.refresh.ok,
        &query.store.work_items(query.project.id)?,
        &report,
    )?;
    let mut counts = BTreeMap::<String, usize>::new();
    for work in &report.blocked {
        for code in work
            .diagnostics
            .iter()
            .map(|d| d.code.clone())
            .collect::<std::collections::BTreeSet<_>>()
        {
            *counts.entry(code).or_default() += 1;
        }
    }
    let mut value = query.metadata();
    value["branch_id"] = json!(branch_id);
    value["organization"] = json!(organization);
    value["ready"] = json!(
        report
            .ready
            .iter()
            .take(limit)
            .map(ready_brief)
            .collect::<Vec<_>>()
    );
    value["ready_total"] = json!(report.ready.len());
    value["truncated"] = json!(report.ready.len() > limit);
    value["blocked_total"] = json!(report.blocked.len());
    value["queue_basis"] = json!(
        "new claims only; blocked_total means not selectable, including active work; use status for continuation and waits"
    );
    value["diagnostic_counts"] = json!(counts);
    value["blocked_sample"] = json!(
        report
            .blocked
            .iter()
            .take(3)
            .map(ready_brief)
            .collect::<Vec<_>>()
    );
    let resumable = if include_resumable {
        let interrupted =
            query
                .store
                .interrupted_sessions(query.project.id, branch_id, now_millis()?)?;
        value["resumable_now"] = json!(interrupted.resumable_now);
        value["resumable_later"] = json!(interrupted.resumable_later);
        value["resumable_total"] = json!(interrupted.total);
        Some(interrupted)
    } else {
        None
    };
    query.check_revision()?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("Claim queue only. Use awr status for current continuation and waits.");
        println!(
            "Ready: {}; not selectable: {}; revision: {}",
            report.ready.len(),
            report.blocked.len(),
            report.project_revision
        );
        let now = now_millis()?;
        let mut trusts = vec![];
        for work in report.ready.iter().take(limit) {
            let progress =
                awr_runtime::work_progress(&query.store, query.project.id, &work.work, branch_id)?;
            let (line, trust) = compact_work_line(
                &work.work.item.meta.external_key,
                &work.work.item.next_action,
                &progress,
                now,
            );
            println!("{line}");
            trusts.push(trust);
        }
        if let Some(interrupted) = &resumable {
            println!(
                "Interrupted sessions: {} ({} resumable now, {} resumable later)",
                interrupted.total,
                interrupted.resumable_now.len(),
                interrupted.resumable_later.len()
            );
            crate::recovery::print_interrupted_group("Resumable now", &interrupted.resumable_now);
            crate::recovery::print_interrupted_group(
                "Resumable later",
                &interrupted.resumable_later,
            );
        }
        if report.ready.is_empty() || !organization.business_execution_ready {
            println!("Next: {}", organization.next_action);
        }
        println!("Blocking reasons: {}", serde_json::to_string(&counts)?);
        if report.ready.len() > limit {
            println!(
                "Showing {limit} of {}; increase --limit for more.",
                report.ready.len()
            );
        }
        print_compact_legend(&trusts);
    }
    query.finish()
}

/// Read-only goal views over recorded projections and supports edges.
#[derive(Debug, Subcommand)]
pub enum GoalCommand {
    /// Aggregate goal coverage: per-goal work sets with status counts,
    /// uncovered goals and orphan work references. Pure aggregation; nothing
    /// is written and no judgment is made.
    Coverage {
        /// Use the last recorded snapshot without refreshing files; currentness is not verified.
        #[arg(long)]
        cached: bool,
    },
}

/// Read-only goal coverage across every declared goal and supports edge.
pub fn goal(root: &Path, command: &GoalCommand, json_output: bool) -> Result<()> {
    match command {
        GoalCommand::Coverage { cached } => {
            let query = QueryProject::open_read(root, *cached)?;
            let coverage = query.store.goal_coverage(query.project.id)?;
            query.check_revision()?;
            query.finish()?;
            let mut value = serde_json::to_value(&coverage)?;
            if let Some(object) = value.as_object_mut() {
                for (key, metadata) in query.metadata().as_object().unwrap() {
                    object.insert(key.clone(), metadata.clone());
                }
            }
            if json_output {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                print_goal_coverage_text(&coverage);
            }
            Ok(())
        }
    }
}

fn print_goal_coverage_text(coverage: &GoalCoverage) {
    let works: usize = coverage.goals.iter().map(|g| g.works.len()).sum();
    println!(
        "Goal coverage at revision {} ({} goals, {} supporting works)",
        coverage.project_revision,
        coverage.goals.len(),
        works
    );
    for goal in &coverage.goals {
        let counts = goal
            .status_counts
            .iter()
            .map(|(status, count)| format!("{count} {status}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "  [{}] {} — {} ({}: {})",
            goal.status,
            goal.key,
            goal.title,
            if counts.is_empty() { "works" } else { "status" },
            if counts.is_empty() {
                "0".to_string()
            } else {
                counts
            }
        );
    }
    match coverage.uncovered_goal.is_empty() {
        true => println!("Uncovered goals: none"),
        false => {
            println!("Uncovered goals:");
            for goal in &coverage.uncovered_goal {
                println!("  [{}] {} — {}", goal.status, goal.key, goal.title);
            }
        }
    }
    match coverage.orphan_work.is_empty() {
        true => println!("Orphan references: none"),
        false => {
            println!("Orphan references:");
            for orphan in &coverage.orphan_work {
                println!("  {} -> {} ({})", orphan.work, orphan.goal, orphan.reason);
            }
        }
    }
}

pub fn work(root: &Path, command: &WorkCommand, json_output: bool) -> Result<()> {
    match command {
        WorkCommand::Activate(args) => crate::work_activate::run(root, args, json_output),
        WorkCommand::Edit(args) => crate::work_edit::run(root, args, json_output),
        WorkCommand::Graph {
            root: roots,
            branch,
            limit,
            cached,
        } => {
            let query = QueryProject::open_read(root, *cached)?;
            let mut value = awr_runtime::work_graph(
                &query.store,
                root,
                &awr_runtime::WorkGraphRequest {
                    roots: roots.clone(),
                    branch: branch.clone(),
                    limit: *limit,
                },
            )?;
            query.check_revision()?;
            query.finish()?;
            for (k, v) in query.metadata().as_object().unwrap() {
                value[k] = v.clone();
            }
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }
        WorkCommand::Assess(args) => crate::management::assess(root, args),
        WorkCommand::Manage(args) => crate::management::manage(root, args),
        WorkCommand::Admit(args) => crate::management::admit(root, args),
        WorkCommand::Contain(args) => crate::management::contain(root, args),
        WorkCommand::Reassess(args) => crate::management::reassess(root, args),
        WorkCommand::Gap(args) => crate::management::gap(root, args),
        WorkCommand::Finding(args) => crate::management::finding(root, args),
        WorkCommand::Prepare(args) => crate::work_prepare::prepare(root, args, json_output),
        WorkCommand::Check(args) => crate::work_check::run(root, args, json_output),
        WorkCommand::PrepareCompletion(args) => {
            crate::work_prepare::completion(root, args, json_output)
        }
        WorkCommand::Create(args) => crate::work_create::create(root, args, json_output),
        WorkCommand::CreateStatus(args) => crate::work_create::status(root, args, json_output),
        WorkCommand::CreateRecover(args) => crate::work_create::recover(root, args, json_output),
        WorkCommand::Progress(args) => {
            crate::work_action::run(root, args, WorkAction::Progress, json_output)
        }
        WorkCommand::Block(args) => {
            crate::work_action::run(root, args, WorkAction::Block, json_output)
        }
        WorkCommand::Unblock(args) => {
            crate::work_action::run(root, args, WorkAction::Unblock, json_output)
        }
        WorkCommand::Cancel(args) => {
            crate::work_action::run(root, args, WorkAction::Cancel, json_output)
        }
        WorkCommand::Reopen(args) => {
            crate::work_action::run(root, args, WorkAction::Reopen, json_output)
        }
        WorkCommand::Complete(args) => crate::work_action::complete(root, args, json_output),
        WorkCommand::Claim(_)
        | WorkCommand::Release(_)
        | WorkCommand::History(_)
        | WorkCommand::Handoff(_) => crate::session::work(root, command, json_output),
        WorkCommand::Show {
            id,
            source_sha,
            branch: reference,
            cached,
        } => {
            if source_sha.as_ref().is_some_and(|s| !is_source_sha(s)) {
                return Err(Error::InvalidInput(
                    "--source-sha requires a full source SHA".into(),
                ));
            }
            let query = QueryProject::open_read(root, *cached)?;
            let branch_id = branch(&query.store, &query.project, reference.as_deref())?;
            let work =
                query
                    .store
                    .work_readiness(query.project.id, id, branch_id, now_millis()?)?;
            let decisions = query.store.decisions_for_work(query.project.id, id)?;
            let evidence = query.store.evidence_for_work(
                query.project.id,
                id,
                source_sha.as_deref(),
                branch_id,
            )?;
            let mut value = query.metadata();
            value["work"] = ready_brief(&work);
            if !work.work.item.spec_refs.is_empty() {
                value["work"]["spec_refs"] = json!(work.work.item.spec_refs);
            }
            if work.work.item.definition.is_some() {
                value["work"]["definition"] = json!(awr_runtime::work_definition_report(
                    &query.store,
                    query.project.id,
                    id
                )?);
            }
            if let Some(checks) = awr_runtime::work_checks(
                &query.store,
                root,
                &CheckGateRequest {
                    work: id.clone(),
                    branch: branch_id,
                    session: None,
                    source_sha: source_sha.clone().unwrap_or_default(),
                    check_waiver: None,
                },
            )? {
                value["checks"] = checks;
            }
            let admission = query
                .store
                .admission_status(query.project.id, id, branch_id)?;
            if admission.governed {
                value["work"]["admission"] = json!(admission);
            }
            if let Some(containment) =
                query
                    .store
                    .containment_block(query.project.id, id, branch_id)?
            {
                value["work"]["containment"] = json!(containment);
            }
            if let Some(reassessment) =
                query
                    .store
                    .reassessment_block(query.project.id, id, branch_id)?
            {
                value["work"]["reassessment"] = json!(reassessment);
            }
            if let Some(gaps) = query.store.gap_block(query.project.id, id, branch_id)? {
                value["work"]["gaps"] = json!(gaps);
            }
            if let Some(findings) = query.store.finding_block(query.project.id, id, branch_id)? {
                value["work"]["findings"] = json!(findings);
            }
            value["acceptance"] = json!(work.work.item.acceptance);
            value["source_ref"] = json!(work.work.item.meta.source_ref);
            value["progress"] =
                awr_runtime::work_progress(&query.store, query.project.id, &work.work, branch_id)?;
            value["required_dependencies"]=json!(work.dependencies.dependencies.iter().map(|d|json!({"external_key":d.item.meta.external_key,"status":d.item.status,"revision":d.item.meta.revision,"source_revision":d.item.meta.source_ref.source_revision,"freshness":d.source.freshness})).collect::<Vec<_>>());
            value["missing_dependencies"] = json!(work.dependencies.missing_keys);
            value["dependency_cycles"] = json!(work.dependencies.cycle_keys);
            value["decisions"]=json!(decisions.iter().map(|d|json!({"external_key":d.decision.item.meta.external_key,"summary":short(&d.decision.item.decision),"relevance":d.relevance,"reasons":d.reasons,"source_ref":d.decision.item.meta.source_ref})).collect::<Vec<_>>());
            value["evidence"]=json!(evidence.iter().map(|e|json!({"external_key":e.evidence.item.external_key,"summary":short(&e.evidence.item.summary),"level":e.evidence.item.level,"currency":e.currency,"missing_bindings":e.missing_bindings,"locator":e.evidence.item.locator,"source_sha":e.evidence.item.source_sha,"reasons":e.reasons,"trust":e.evidence.trust})).collect::<Vec<_>>());
            value["evidence_groups"] = json!(awr_core::evidence_groups(&evidence));
            value["evidence_currency_basis"] =
                json!({"requested_source_sha":source_sha,"branch_id":branch_id});
            query.check_revision()?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "{} — {}\nStatus: {}; ready: {}; revision: {} (project {})\nSummary: {}\nBlocker: {}",
                    id,
                    work.work.item.title,
                    work.work.item.raw_status,
                    work.ready,
                    work.work.item.meta.revision,
                    work.work.project_revision,
                    short(if work.work.item.summary.is_empty() {
                        &work.work.item.title
                    } else {
                        &work.work.item.summary
                    }),
                    work.work.item.blocker.as_deref().unwrap_or("none"),
                );
                print_progress(&value["progress"], Some(&work.work.item.next_action));
                if let Some(obligations) = value["checks"]["obligations"].as_array() {
                    for obligation in obligations {
                        if let Some(baselines) = obligation["baselines"].as_array() {
                            for baseline in baselines {
                                println!(
                                    "Baseline {}: {}",
                                    obligation["example"].as_str().unwrap_or("unknown"),
                                    baseline["classification"].as_str().unwrap_or("legacy")
                                );
                            }
                        }
                    }
                }
                for diagnostic in &work.diagnostics {
                    println!(
                        "{} [{}]: {}",
                        diagnostic.code, diagnostic.work_item_key, diagnostic.detail
                    );
                }
                if let Some(next) =
                    crate::help::definition_next_action(&value["work"]["diagnostics"])
                {
                    println!("Next: {next}");
                }
                println!("Acceptance:");
                for criterion in &work.work.item.acceptance {
                    println!("- {criterion}");
                }
                println!(
                    "Dependencies: {}; decisions: {}; evidence: {}\nSource: {} r{} ({:?})",
                    work.dependencies.dependencies.len(),
                    decisions.len(),
                    evidence.len(),
                    work.work.item.meta.source_ref.locator,
                    work.work.item.meta.source_ref.source_revision,
                    work.work.source.freshness
                );
                for group in value["evidence_groups"].as_array().unwrap() {
                    println!("Evidence: {}", group["locator"].as_str().unwrap());
                    for record in group["records"].as_array().unwrap() {
                        println!(
                            "  {}: {} / {}; source SHA: {}; missing bindings: {}",
                            record["external_key"].as_str().unwrap(),
                            record["level"].as_str().unwrap(),
                            record["currency"].as_str().unwrap(),
                            record["source_sha"].as_str().unwrap_or("unknown"),
                            record["missing_bindings"]
                        );
                    }
                }
            }
            query.finish()
        }
    }
}
