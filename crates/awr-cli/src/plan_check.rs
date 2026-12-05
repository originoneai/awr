use awr_core::{Error, Result};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Subcommand)]
pub enum PlanCommand {
    /// Lint goals and work ledger decomposition quality (TASK01-TASK10 core checks).
    Lint {
        /// Optional explicit ledger YAML path (defaults to manifest ledger or work-ledger.yaml).
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Exit non-zero when findings at or above this severity exist: error or warning.
        #[arg(long, value_parser = ["error", "warning"])]
        fail_on: Option<String>,
    },
    /// Report goal coverage, scope creep, and out-of-scope working-tree edits.
    Align {
        /// Optional explicit ledger YAML path.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Optional work item ID to check working-tree diff paths against.
        #[arg(long)]
        work: Option<String>,
    },
    /// Generate a structured project charter (GOALS.md + work-ledger.yaml) with Non-Goals and typed tasks.
    Charter {
        #[arg(long)]
        name: String,
        /// Problem statement this project solves.
        #[arg(long)]
        problem: String,
        /// Primary goal (repeat for multiple goals).
        #[arg(long = "goal", required = true)]
        goals: Vec<String>,
        /// Measurable success criterion (repeat for multiple).
        #[arg(long = "success", required = true)]
        success_criteria: Vec<String>,
        /// Explicit out-of-scope Non-Goal to prevent drift (repeat for multiple).
        #[arg(long = "non-goal", required = true)]
        non_goals: Vec<String>,
        /// First deliverable milestone name.
        #[arg(long, default_value = "M1")]
        milestone: String,
        /// Write GOALS.md and work-ledger.yaml (omit to preview only).
        #[arg(long)]
        accept: bool,
        /// Immediately initialize AWR runtime (.awr/project.toml + .awr/state.db) after writing charter files (implies --accept).
        #[arg(long)]
        init: bool,
        /// Allow overwriting existing GOALS.md or work-ledger.yaml when --accept or --init is passed.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Clone, Serialize)]
struct LintFinding {
    rule: &'static str,
    severity: &'static str,
    work_id: Option<String>,
    goal_id: Option<String>,
    message: String,
    suggestion: String,
}

#[derive(Debug, Deserialize, Default)]
struct LedgerDoc {
    #[serde(default)]
    goals: Vec<LedgerGoal>,
    #[serde(default)]
    work_items: Vec<LedgerWorkItem>,
}

#[derive(Debug, Deserialize, Default)]
struct LedgerGoal {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct LedgerWorkItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    goal: Value,
    #[serde(default)]
    depends_on: Value,
    #[serde(default)]
    paths: Value,
    #[serde(default)]
    acceptance: Value,
}

fn dep_ids(val: &Value) -> Vec<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                vec![]
            } else {
                vec![t.to_owned()]
            }
        }
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| {
                v.as_str()
                    .or_else(|| v.get("id").and_then(Value::as_str))
                    .or_else(|| v.get("work_id").and_then(Value::as_str))
                    .or_else(|| v.get("key").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn scope_paths(val: &Value) -> Vec<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                vec![]
            } else {
                vec![t.to_owned()]
            }
        }
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| {
                v.as_str()
                    .or_else(|| v.get("path").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn goal_refs(val: &Value) -> Vec<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                vec![]
            } else {
                vec![t.to_owned()]
            }
        }
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .collect(),
        _ => Vec::new(),
    }
}

const VAGUE_ACCEPTANCE_TERMS: &[&str] = &[
    "works",
    "work",
    "done",
    "ok",
    "good",
    "looks good",
    "clean",
    "clean code",
    "nice",
    "better",
    "improved",
    "ready",
    "tested",
    "tbd",
    "todo",
    "正常",
    "可用",
    "完成",
    "通过",
    "合理",
    "优雅",
    "更好",
    "体验更好",
    "优化",
    "完善",
    "待定",
    "待补",
];

const VALID_KINDS: &[&str] = &[
    "development",
    "research",
    "decision",
    "document",
    "feature",
    "fix",
    "bug",
    "verification",
    "docs",
    "chore",
    "maintenance",
    "refactor",
];

pub fn run_with_git_root(
    root: &Path,
    git_root: &Path,
    command: &PlanCommand,
    json_output: bool,
) -> Result<()> {
    let root = root.canonicalize()?;
    let git_dir = git_root.canonicalize().unwrap_or_else(|_| root.clone());
    match command {
        PlanCommand::Lint { ledger, fail_on } => {
            run_lint(&root, ledger.as_deref(), fail_on.as_deref(), json_output)
        }
        PlanCommand::Align { ledger, work } => run_align(
            &root,
            &git_dir,
            ledger.as_deref(),
            work.as_deref(),
            json_output,
        ),
        PlanCommand::Charter {
            name,
            problem,
            goals,
            success_criteria,
            non_goals,
            milestone,
            accept,
            init,
            force,
        } => run_charter(
            &root,
            name,
            problem,
            goals,
            success_criteria,
            non_goals,
            milestone,
            *accept,
            *init,
            *force,
            json_output,
        ),
    }
}

fn resolve_ledger_path(root: &Path, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        if resolved.is_file() || resolved.is_dir() {
            return Ok(resolved);
        }
        return Err(Error::NotFound(format!(
            "ledger path {}",
            resolved.display()
        )));
    }
    if root.join(".awr/project.toml").is_file() {
        if let Ok(manifest) = awr_source::Manifest::load(root) {
            if let Some(src) = manifest.sources.iter().find(|s| s.domain == "ledger") {
                if let Some(rel) = src.path.as_ref() {
                    let p = root.join(rel);
                    if p.is_file() || p.is_dir() {
                        return Ok(p);
                    }
                }
            }
        }
    }
    for rel in [
        "work-ledger.yaml",
        "ledger/work-ledger.yaml",
        "ledger/shards",
        "work-ledger",
        "ledger",
    ] {
        let p = root.join(rel);
        if p.is_file() || (p.is_dir() && dir_contains_yaml(&p)) {
            return Ok(p);
        }
    }
    Err(Error::NotFound(
        "work ledger YAML (checked .awr/project.toml, work-ledger.yaml, ledger/work-ledger.yaml); run `awr plan charter` or pass --ledger".into(),
    ))
}

fn load_ledger(path: &Path) -> Result<LedgerDoc> {
    if path.is_dir() {
        let mut combined = LedgerDoc::default();
        let mut files = Vec::new();
        collect_yaml_files(path, &mut files)?;
        files.sort();
        for file in files {
            let doc = load_single_ledger_file(&file)?;
            combined.goals.extend(doc.goals);
            combined.work_items.extend(doc.work_items);
        }
        return Ok(combined);
    }
    load_single_ledger_file(path)
}

fn collect_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let ft = entry.file_type()?;
        let p = entry.path();
        if ft.is_dir() {
            collect_yaml_files(&p, out)?;
        } else if ft.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"))
        {
            out.push(p);
        }
    }
    Ok(())
}

fn load_single_ledger_file(path: &Path) -> Result<LedgerDoc> {
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(LedgerDoc::default());
    }
    let val: Value = serde_yaml_ng::from_str(&raw)
        .map_err(|e| Error::InvalidInput(format!("invalid ledger YAML {}: {e}", path.display())))?;
    if val.is_null() {
        return Ok(LedgerDoc::default());
    }
    if let Some(obj) = val.as_object()
        && !obj.contains_key("work_items")
        && !obj.contains_key("goals")
        && (obj.contains_key("id") || obj.contains_key("work_id"))
        && obj.contains_key("title")
    {
        let item: LedgerWorkItem = serde_json::from_value(val).map_err(|e| {
            Error::InvalidInput(format!(
                "invalid single-item ledger YAML {}: {e}",
                path.display()
            ))
        })?;
        return Ok(LedgerDoc {
            goals: Vec::new(),
            work_items: vec![item],
        });
    }
    serde_json::from_value::<LedgerDoc>(val)
        .map_err(|e| Error::InvalidInput(format!("invalid ledger YAML {}: {e}", path.display())))
}

fn dir_contains_yaml(dir: &Path) -> bool {
    let mut files = Vec::new();
    collect_yaml_files(dir, &mut files).is_ok() && !files.is_empty()
}

fn collect_goals(root: &Path, doc: &LedgerDoc) -> Vec<LedgerGoal> {
    let mut seen = BTreeSet::new();
    let mut goals = Vec::new();
    for g in &doc.goals {
        let id = g.id.trim();
        if !id.is_empty() && seen.insert(id.to_owned()) {
            goals.push(LedgerGoal {
                id: id.to_owned(),
                title: g.title.clone(),
                status: g.status.clone(),
            });
        }
    }
    for rel in ["GOALS.md", "docs/GOALS.md"] {
        let p = root.join(rel);
        if let Ok(text) = fs::read_to_string(&p) {
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix('#') {
                    let heading = rest.trim_start_matches('#').trim();
                    if let Some((token, raw_title)) = heading.split_once(':') {
                        let tok = token.trim().trim_matches('`');
                        if !tok.is_empty()
                            && tok.len() <= 40
                            && tok
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                            && seen.insert(tok.to_owned())
                        {
                            let (title_part, status) = parse_md_goal_heading(raw_title);
                            goals.push(LedgerGoal {
                                id: tok.to_owned(),
                                title: title_part,
                                status,
                            });
                        }
                    }
                }
            }
        }
    }
    goals
}

fn parse_md_goal_heading(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((before, attrs)) = trimmed.rsplit_once('{')
        && let Some(attrs) = attrs.strip_suffix('}')
    {
        let status = attrs
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix("status="))
            .map(str::to_owned);
        return (before.trim().to_owned(), status);
    }
    (trimmed.to_owned(), None)
}

fn collect_goal_ids(root: &Path, doc: &LedgerDoc) -> BTreeSet<String> {
    collect_goals(root, doc).into_iter().map(|g| g.id).collect()
}

fn acceptance_entries(val: &Value) -> Vec<String> {
    match val {
        Value::String(s) => vec![s.clone()],
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v.get("text").and_then(Value::as_str).map(str::to_owned))
                    .or_else(|| {
                        v.get("criterion")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn is_vague_acceptance(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() < 6 {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let normalized = lower.trim_matches(|c: char| !c.is_alphanumeric());
    VAGUE_ACCEPTANCE_TERMS
        .iter()
        .any(|t| normalized == *t || trimmed == *t)
}

fn is_terminal(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "done" | "cancelled" | "canceled" | "archived" | "superseded"
    )
}

fn is_active_near_term(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "ready" | "in_progress" | "claimed"
    )
}

fn is_dev_kind(kind: Option<&str>) -> bool {
    matches!(
        kind.unwrap_or("development")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "development" | "feature" | "fix" | "bug" | "refactor"
    )
}

fn paths_overlap(a: &[String], b: &[String]) -> Vec<String> {
    let mut shared = Vec::new();
    for pa in a {
        let na = pa.trim().trim_end_matches('/');
        if na.is_empty() {
            continue;
        }
        for pb in b {
            let nb = pb.trim().trim_end_matches('/');
            if nb.is_empty() {
                continue;
            }
            if na == nb || na.starts_with(&format!("{nb}/")) || nb.starts_with(&format!("{na}/")) {
                shared.push(if na.len() >= nb.len() {
                    na.to_owned()
                } else {
                    nb.to_owned()
                });
            }
        }
    }
    shared.sort();
    shared.dedup();
    shared
}

fn detect_cycles(items: &[LedgerWorkItem]) -> Vec<Vec<String>> {
    let deps_owned: BTreeMap<&str, Vec<String>> = items
        .iter()
        .map(|w| (w.id.as_str(), dep_ids(&w.depends_on)))
        .collect();
    let deps_map: BTreeMap<&str, Vec<&str>> = deps_owned
        .iter()
        .map(|(k, v)| (*k, v.iter().map(String::as_str).collect()))
        .collect();
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut cycles: Vec<Vec<String>> = Vec::new();

    fn dfs<'a>(
        node: &'a str,
        deps_map: &BTreeMap<&'a str, Vec<&'a str>>,
        state: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
        cycles: &mut Vec<Vec<String>>,
    ) {
        state.insert(node, 1);
        stack.push(node);
        if let Some(deps) = deps_map.get(node) {
            for &dep in deps {
                match state.get(dep).copied().unwrap_or(0) {
                    1 => {
                        if let Some(pos) = stack.iter().position(|&x| x == dep) {
                            let mut cyc: Vec<String> =
                                stack[pos..].iter().map(|s| (*s).to_owned()).collect();
                            cyc.push(dep.to_owned());
                            cycles.push(cyc);
                        }
                    }
                    0 if deps_map.contains_key(dep) => {
                        dfs(dep, deps_map, state, stack, cycles);
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(node, 2);
    }

    for item in items {
        if state.get(item.id.as_str()).copied().unwrap_or(0) == 0 {
            dfs(
                item.id.as_str(),
                &deps_map,
                &mut state,
                &mut stack,
                &mut cycles,
            );
        }
    }
    cycles
}

fn run_lint(
    root: &Path,
    ledger_arg: Option<&Path>,
    fail_on: Option<&str>,
    json_output: bool,
) -> Result<()> {
    let ledger_path = resolve_ledger_path(root, ledger_arg)?;
    let doc = load_ledger(&ledger_path)?;
    let known_goals = collect_goal_ids(root, &doc);
    let by_id: BTreeMap<&str, &LedgerWorkItem> =
        doc.work_items.iter().map(|w| (w.id.as_str(), w)).collect();

    let mut findings: Vec<LintFinding> = Vec::new();
    let mut goal_coverage: BTreeMap<String, usize> =
        known_goals.iter().map(|g| (g.clone(), 0)).collect();

    for item in &doc.work_items {
        let terminal = is_terminal(&item.status);

        let item_goals = goal_refs(&item.goal);
        if item_goals.is_empty() {
            if !terminal {
                findings.push(LintFinding {
                    rule: "PLAN01_ORPHAN_WORK",
                    severity: "error",
                    work_id: Some(item.id.clone()),
                    goal_id: None,
                    message: format!("Work item {} has no goal binding", item.id),
                    suggestion:
                        "Bind `goal` to an explicit goal ID from GOALS.md or drop out-of-scope work."
                            .into(),
                });
            }
        } else {
            for g in &item_goals {
                if !known_goals.is_empty() && !known_goals.contains(g.as_str()) && !terminal {
                    findings.push(LintFinding {
                        rule: "PLAN01_ORPHAN_WORK",
                        severity: "warning",
                        work_id: Some(item.id.clone()),
                        goal_id: Some(g.clone()),
                        message: format!(
                            "Work item {} references goal '{g}' which is not registered in goals/GOALS.md",
                            item.id
                        ),
                        suggestion:
                            "Register the goal explicitly or re-bind to a declared goal.".into(),
                    });
                }
                *goal_coverage.entry(g.clone()).or_insert(0) += 1;
            }
        }

        if terminal {
            continue;
        }

        let acc = acceptance_entries(&item.acceptance);
        if acc.is_empty() {
            findings.push(LintFinding {
                rule: "PLAN03_VAGUE_ACCEPTANCE",
                severity: "error",
                work_id: Some(item.id.clone()),
                goal_id: None,
                message: format!("Work item {} has no acceptance criteria", item.id),
                suggestion: "Add at least one observable, verifiable acceptance assertion.".into(),
            });
        } else {
            for entry in &acc {
                if is_vague_acceptance(entry) {
                    findings.push(LintFinding {
                        rule: "PLAN03_VAGUE_ACCEPTANCE",
                        severity: "warning",
                        work_id: Some(item.id.clone()),
                        goal_id: None,
                        message: format!(
                            "Work item {} has vague acceptance entry: {:?}",
                            item.id, entry
                        ),
                        suggestion:
                            "Replace vague wording with concrete inputs, outputs, or test assertions (TASK07)."
                                .into(),
                    });
                }
            }
        }

        let item_paths = scope_paths(&item.paths);
        if is_active_near_term(&item.status)
            && is_dev_kind(item.kind.as_deref())
            && item_paths.is_empty()
        {
            findings.push(LintFinding {
                rule: "PLAN04_MISSING_SCOPE_PATHS",
                severity: "warning",
                work_id: Some(item.id.clone()),
                goal_id: None,
                message: format!(
                    "Active development item {} ({}) declares no `paths` scope boundary",
                    item.id, item.status
                ),
                suggestion:
                    "Declare allowed `paths` so scope-drift and parallel write conflicts can be detected (TASK03)."
                        .into(),
            });
        }

        if let Some(kind) = item.kind.as_deref() {
            let k = kind.trim().to_ascii_lowercase();
            if !VALID_KINDS.contains(&k.as_str()) {
                findings.push(LintFinding {
                    rule: "PLAN05_INVALID_KIND",
                    severity: "warning",
                    work_id: Some(item.id.clone()),
                    goal_id: None,
                    message: format!("Work item {} has non-standard kind '{kind}'", item.id),
                    suggestion: "Use one of: development, research, decision, document.".into(),
                });
            }
        }

        for dep_id in &dep_ids(&item.depends_on) {
            match by_id.get(dep_id.as_str()) {
                None => findings.push(LintFinding {
                    rule: "PLAN06_UNRESOLVED_DEP",
                    severity: "error",
                    work_id: Some(item.id.clone()),
                    goal_id: None,
                    message: format!("Work item {} depends on unknown item '{}'", item.id, dep_id),
                    suggestion: "Fix the dependency ID or create the prerequisite work item."
                        .into(),
                }),
                Some(dep) => {
                    if is_active_near_term(&item.status)
                        && is_dev_kind(item.kind.as_deref())
                        && matches!(dep.kind.as_deref().unwrap_or(""), "research" | "decision")
                        && !is_terminal(&dep.status)
                    {
                        findings.push(LintFinding {
                            rule: "PLAN05_UNRESOLVED_PREREQUISITE",
                            severity: "error",
                            work_id: Some(item.id.clone()),
                            goal_id: None,
                            message: format!(
                                "Development item {} is '{}' while prerequisite {} ({}) is still '{}'",
                                item.id,
                                item.status,
                                dep.id,
                                dep.kind.as_deref().unwrap_or("unknown"),
                                dep.status
                            ),
                            suggestion:
                                "Keep downstream development `blocked` until the research/decision prerequisite completes."
                                    .into(),
                        });
                    }
                }
            }
        }
    }

    for g in &collect_goals(root, &doc) {
        let active = !g.status.as_deref().is_some_and(is_terminal);
        if active && goal_coverage.get(&g.id).copied().unwrap_or(0) == 0 {
            findings.push(LintFinding {
                rule: "PLAN02_UNCOVERED_GOAL",
                severity: "warning",
                work_id: None,
                goal_id: Some(g.id.clone()),
                message: format!("Active goal {} ({}) has zero work items", g.id, g.title),
                suggestion:
                    "Decompose at least one concrete work item (or research/decision task) for this goal."
                        .into(),
            });
        }
    }

    for cyc in detect_cycles(&doc.work_items) {
        findings.push(LintFinding {
            rule: "PLAN06_DEPENDENCY_CYCLE",
            severity: "error",
            work_id: cyc.first().cloned(),
            goal_id: None,
            message: format!("Dependency cycle detected: {}", cyc.join(" -> ")),
            suggestion: "Break the cycle by extracting a shared contract/research task.".into(),
        });
    }

    let active_devs: Vec<(&LedgerWorkItem, Vec<String>, Vec<String>)> = doc
        .work_items
        .iter()
        .filter_map(|w| {
            if is_active_near_term(&w.status) && is_dev_kind(w.kind.as_deref()) {
                let p = scope_paths(&w.paths);
                if !p.is_empty() {
                    return Some((w, dep_ids(&w.depends_on), p));
                }
            }
            None
        })
        .collect();
    for i in 0..active_devs.len() {
        for j in (i + 1)..active_devs.len() {
            let (a, a_deps, a_paths) = &active_devs[i];
            let (b, b_deps, b_paths) = &active_devs[j];
            let ordered = a_deps.contains(&b.id) || b_deps.contains(&a.id);
            if !ordered {
                let shared = paths_overlap(a_paths, b_paths);
                if !shared.is_empty() {
                    findings.push(LintFinding {
                        rule: "PLAN07_PARALLEL_WRITE_CONFLICT",
                        severity: "warning",
                        work_id: Some(a.id.clone()),
                        goal_id: None,
                        message: format!(
                            "Parallel active items {} and {} have overlapping write paths: {}",
                            a.id,
                            b.id,
                            shared.join(", ")
                        ),
                        suggestion:
                            "Serialize with `depends_on` or narrow `paths` to non-overlapping owners (TASK09)."
                                .into(),
                    });
                }
            }
        }
    }

    let errors = findings.iter().filter(|f| f.severity == "error").count();
    let warnings = findings.iter().filter(|f| f.severity == "warning").count();
    let payload = json!({
        "ok": errors == 0,
        "ledger": ledger_path,
        "work_items_checked": doc.work_items.len(),
        "goals_known": known_goals.len(),
        "counts": {
            "errors": errors,
            "warnings": warnings,
            "total": findings.len(),
        },
        "findings": findings,
    });

    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "AWR Plan Lint ({} items, {} goals): {} error(s), {} warning(s)",
            doc.work_items.len(),
            known_goals.len(),
            errors,
            warnings
        );
        for f in &findings {
            let target = f.work_id.as_deref().or(f.goal_id.as_deref()).unwrap_or("-");
            println!("  [{}] {} ({}): {}", f.severity, f.rule, target, f.message);
            println!("      -> {}", f.suggestion);
        }
    }

    let should_fail = match fail_on {
        Some("error") => errors > 0,
        Some("warning") => errors > 0 || warnings > 0,
        _ => false,
    };
    if should_fail {
        return Err(Error::RuleViolation(format!(
            "plan lint failed ({errors} error(s), {warnings} warning(s))"
        )));
    }
    Ok(())
}

fn git_dirty_paths(root: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "-uall"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            if line.len() < 4 {
                return None;
            }
            let path = line[3..].trim();
            let path = path.rsplit_once(" -> ").map(|(_, dst)| dst).unwrap_or(path);
            Some(path.trim_matches('"').to_owned())
        })
        .collect()
}

fn path_within_scope(file: &str, scope_paths: &[String]) -> bool {
    let f = file.trim().trim_end_matches('/');
    for sp in scope_paths {
        let s = sp.trim().trim_end_matches('/');
        if s.is_empty() {
            continue;
        }
        if f == s || f.starts_with(&format!("{s}/")) {
            return true;
        }
    }
    false
}

fn run_align(
    root: &Path,
    git_root: &Path,
    ledger_arg: Option<&Path>,
    work_arg: Option<&str>,
    json_output: bool,
) -> Result<()> {
    let team_binding = crate::team::binding::load_project_binding(root)?;
    let companion = awr_store::LocalCompanionStore::summary_if_exists(root)?;
    let dirty_files = git_dirty_paths(git_root);

    let ledger_opt = resolve_ledger_path(root, ledger_arg).ok();
    let Some(ledger_path) = ledger_opt else {
        if let Some(binding) = team_binding {
            let payload = json!({
                "ok": true,
                "authority_mode": "team_connected",
                "team_binding": binding.summary_json(),
                "local_companion": companion,
                "working_tree_dirty_files": dirty_files,
                "next_action": "Run `awr team work list` for remote goal coverage or pass --ledger <path> to align a local ledger.",
            });
            if json_output {
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!(
                    "AWR Plan Align (team_connected: {}): {} dirty file(s), {} open personal item(s).",
                    binding.project_key,
                    dirty_files.len(),
                    companion.open_notes
                );
            }
            return Ok(());
        }
        return Err(Error::NotFound(
            "no work ledger found; run `awr plan charter` or pass --ledger".into(),
        ));
    };

    let doc = load_ledger(&ledger_path)?;
    let known_goals = collect_goal_ids(root, &doc);

    let mut per_goal: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for g in &known_goals {
        per_goal.insert(g.clone(), (0, 0, 0));
    }

    let mut orphan_count = 0usize;
    for item in &doc.work_items {
        let item_goals = goal_refs(&item.goal);
        let done = is_terminal(&item.status);
        let matched: Vec<&String> = item_goals
            .iter()
            .filter(|gid| known_goals.is_empty() || known_goals.contains(gid.as_str()))
            .collect();
        if matched.is_empty() {
            orphan_count += 1;
        } else {
            for gid in matched {
                let entry = per_goal.entry(gid.clone()).or_insert((0, 0, 0));
                entry.0 += 1;
                if done {
                    entry.1 += 1;
                } else {
                    entry.2 += 1;
                }
            }
        }
    }
    let denom = doc.work_items.len().max(1);
    let scope_creep_pct = ((orphan_count as f64) * 100.0 / (denom as f64)).round() as u64;

    let focus_item = if let Some(wid) = work_arg {
        doc.work_items.iter().find(|w| w.id == wid)
    } else {
        doc.work_items
            .iter()
            .find(|w| w.status == "in_progress" || w.status == "claimed")
    };

    let focus_paths = focus_item
        .map(|w| scope_paths(&w.paths))
        .unwrap_or_default();
    let out_of_scope_edits: Vec<String> = if !focus_paths.is_empty() {
        dirty_files
            .iter()
            .filter(|f| !f.starts_with(".awr/") && !f.starts_with(".local/"))
            .filter(|f| !path_within_scope(f, &focus_paths))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let goal_rows: Vec<Value> = per_goal
        .iter()
        .map(|(gid, (total, completed, open))| {
            let status = if *total == 0 {
                "uncovered"
            } else if *open == 0 {
                "satisfied"
            } else {
                "in_progress"
            };
            json!({
                "goal_id": gid,
                "status": status,
                "total": total,
                "completed": completed,
                "open": open,
            })
        })
        .collect();

    let payload = json!({
        "ok": true,
        "authority_mode": if team_binding.is_some() { "team_connected" } else { "personal" },
        "ledger": ledger_path,
        "goals": goal_rows,
        "scope_creep": {
            "orphan_or_unregistered_goal_items": orphan_count,
            "total_work_items": doc.work_items.len(),
            "ratio_percent": scope_creep_pct,
        },
        "focus_work": focus_item.map(|w| json!({
            "id": w.id,
            "title": w.title,
            "status": w.status,
            "declared_paths": w.paths,
        })),
        "out_of_scope_edits": out_of_scope_edits,
        "local_companion": companion,
    });

    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "AWR Plan Align: {} goal(s), {} work item(s), scope creep: {} ({}%)",
            per_goal.len(),
            doc.work_items.len(),
            orphan_count,
            scope_creep_pct
        );
        for row in &goal_rows {
            println!(
                "  Goal {}: {} ({}/{} done)",
                row["goal_id"].as_str().unwrap_or("-"),
                row["status"].as_str().unwrap_or("-"),
                row["completed"].as_u64().unwrap_or(0),
                row["total"].as_u64().unwrap_or(0)
            );
        }
        if !out_of_scope_edits.is_empty() {
            println!(
                "  WARNING: {} out-of-scope dirty file(s) outside focus work paths: {}",
                out_of_scope_edits.len(),
                out_of_scope_edits.join(", ")
            );
            println!(
                "  -> Record side ideas with `awr personal add` or split a separate work item to prevent drift."
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_charter(
    root: &Path,
    name: &str,
    problem: &str,
    goals: &[String],
    success_criteria: &[String],
    non_goals: &[String],
    milestone: &str,
    accept: bool,
    init: bool,
    force: bool,
    json_output: bool,
) -> Result<()> {
    let should_write = accept || init;
    let mut goals_md =
        format!("# {name} — Project Charter & Goals\n\n## Problem\n\n{problem}\n\n## Goals\n\n");
    let mut goal_ids = Vec::with_capacity(goals.len());
    for (idx, g) in goals.iter().enumerate() {
        let gid = format!("G-{:03}", idx + 1);
        goals_md.push_str(&format!("### {gid}: {g} {{#{gid} status=active}}\n\n"));
        goal_ids.push(gid);
    }
    goals_md.push_str("## Measurable Success Criteria\n\n");
    for (idx, s) in success_criteria.iter().enumerate() {
        goals_md.push_str(&format!("{}. {s}\n", idx + 1));
    }
    goals_md.push_str("\n## Explicit Non-Goals (Out of Scope)\n\n");
    for ng in non_goals {
        goals_md.push_str(&format!("- {ng}\n"));
    }

    let first_goal = goal_ids.first().map(String::as_str).unwrap_or("G-001");
    let t1_goal_yaml = if goal_ids.len() > 1 {
        let items: Vec<String> = goal_ids.iter().map(|id| format!("  - {id}")).collect();
        format!("\n{}", items.join("\n"))
    } else {
        format!(" {first_goal}")
    };
    // GOALS.md is the single authoritative goal source; work-ledger.yaml links
    // work items to goal IDs without duplicating a second `goals:` section.
    let ledger_yaml = format!(
        "schema_version: 1\nproject:\n  name: {}\n  authority_mode: source_first\nwork_items:\n- id: T-001\n  title: 'Research constraints and verify architecture assumptions'\n  kind: research\n  status: ready\n  milestone: {milestone}\n  goal:{t1_goal_yaml}\n  depends_on: []\n  paths:\n  - docs/\n  acceptance:\n  - Document verified technical constraints and open decisions with concrete references\n  next_action: Inspect existing constraints and record findings before starting development\n- id: T-002\n  title: 'Confirm core scope, Non-Goals, and first deliverable slice'\n  kind: decision\n  status: blocked\n  milestone: {milestone}\n  goal: {first_goal}\n  depends_on:\n  - T-001\n  paths:\n  - GOALS.md\n  acceptance:\n  - Project owner explicitly confirms GOALS.md success criteria and Non-Goals\n  next_action: Present trade-offs from T-001 and wait for explicit owner confirmation\n- id: T-003\n  title: 'Implement first vertical slice for {milestone}'\n  kind: development\n  status: blocked\n  milestone: {milestone}\n  goal: {first_goal}\n  depends_on:\n  - T-002\n  paths:\n  - src/\n  acceptance:\n  - Automated test verifies the primary {milestone} behavior end-to-end\n  next_action: Implement the confirmed {milestone} slice and run automated verification\n",
        serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""))
    );

    let goals_path = root.join("GOALS.md");
    let ledger_path = root.join("work-ledger.yaml");

    if should_write {
        if !force {
            for p in [&goals_path, &ledger_path] {
                if p.exists() {
                    return Err(Error::SourceConflict(format!(
                        "{} already exists; pass --force to overwrite",
                        p.display()
                    )));
                }
            }
        }
        fs::write(&goals_path, &goals_md)?;
        fs::write(&ledger_path, &ledger_yaml)?;
    }

    let initialization = if init {
        Some(crate::source::initialize_accept_value(root, None, None)?)
    } else {
        None
    };

    let payload = json!({
        "ok": true,
        "written": should_write,
        "initialized": initialization.is_some(),
        "files": [
            {"path": "GOALS.md", "bytes": goals_md.len()},
            {"path": "work-ledger.yaml", "bytes": ledger_yaml.len()},
        ],
        "initialization": initialization,
        "next_action": if init {
            "Charter written and AWR initialized. Run `awr status` or `awr plan lint` to start working."
        } else if accept {
            "Run `awr init --accept` (or re-run charter with `--init`) and `awr plan lint` to index and verify the new charter."
        } else {
            "Review the charter preview and re-run with `--accept --init` to write and initialize GOALS.md and work-ledger.yaml."
        },
    });
    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if init {
        println!("Created GOALS.md and work-ledger.yaml and initialized AWR for '{name}'.");
        println!("Next: run `awr status` and `awr plan lint`.");
    } else if accept {
        println!("Created GOALS.md and work-ledger.yaml for '{name}'.");
        println!("Next: run `awr init --accept` and `awr plan lint`.");
    } else {
        println!("=== Preview: GOALS.md ===\n{goals_md}");
        println!("=== Preview: work-ledger.yaml ===\n{ledger_yaml}");
        println!("Re-run with `--accept --init` to write and initialize these files.");
    }
    Ok(())
}
