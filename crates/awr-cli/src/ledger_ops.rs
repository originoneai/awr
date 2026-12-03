//! Ledger scale management: stats, cold/hot archiving, and directory sharding.
//!
//! Keeps authoritative YAML ledgers fast, conflict-free, and well below the
//! single-file `YAML_READ_CAP` while preserving 100% queryable history in SQLite.
use awr_core::{Error, Result};
use awr_source::{Manifest, SourceSpec, YAML_READ_CAP, index_project};
use awr_store::Store;
use clap::{Subcommand, ValueEnum};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ShardBy {
    /// Group work items by their primary goal ID (fallback: unassigned).
    Goal,
    /// Group work items by milestone (fallback: unassigned).
    Milestone,
    /// Group work items by workstream (fallback: default).
    Workstream,
    /// One YAML file per work item (<ID>.yaml).
    Item,
}

impl ShardBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Goal => "goal",
            Self::Milestone => "milestone",
            Self::Workstream => "workstream",
            Self::Item => "item",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum LedgerCommand {
    /// Inspect ledger file size, item counts, active/terminal ratio, and scale recommendations.
    Stats {
        /// Optional explicit ledger file or directory path.
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Move terminal (done/cancelled) work items into a supporting archive file while preserving SQLite history.
    Archive {
        /// Optional explicit primary ledger file or directory path.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Target archive YAML file (default: ledger/archive/archive-YYYY-MM.yaml).
        #[arg(long)]
        output: Option<PathBuf>,
        /// Comma-separated terminal statuses to archive.
        #[arg(long, default_value = "done,completed,cancelled,archived")]
        statuses: String,
        /// Only archive items bound to this goal ID.
        #[arg(long)]
        goal: Option<String>,
        /// Only archive items in this milestone.
        #[arg(long)]
        milestone: Option<String>,
        /// Archive terminal items even if an active item still depends_on them.
        #[arg(long)]
        include_active_deps: bool,
        /// Preview which items would be archived without modifying any files.
        #[arg(long)]
        dry_run: bool,
        /// Skip refreshing the local SQLite projection after archiving.
        #[arg(long)]
        no_reindex: bool,
    },
    /// Losslessly migrate a monolithic YAML ledger into a `yaml-directory-v1` sharded directory.
    Shard {
        /// Optional explicit monolithic ledger YAML file path.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Target directory for sharded YAML files (default: ledger/shards).
        #[arg(long, default_value = "ledger/shards")]
        output_dir: PathBuf,
        /// Grouping strategy for shard files.
        #[arg(long, value_enum, default_value_t = ShardBy::Goal)]
        by: ShardBy,
        /// Remove the original monolithic file after writing shards and updating project.toml.
        #[arg(long)]
        remove_monolith: bool,
        /// Preview the shard plan without writing files or updating project.toml.
        #[arg(long)]
        dry_run: bool,
        /// Skip refreshing the local SQLite projection after sharding.
        #[arg(long)]
        no_reindex: bool,
    },
}

pub fn run(project: &Path, command: &LedgerCommand, json_output: bool) -> Result<()> {
    let root = project.canonicalize()?;
    match command {
        LedgerCommand::Stats { ledger } => run_stats(&root, ledger.as_deref(), json_output),
        LedgerCommand::Archive {
            ledger,
            output,
            statuses,
            goal,
            milestone,
            include_active_deps,
            dry_run,
            no_reindex,
        } => run_archive(
            &root,
            ledger.as_deref(),
            output.as_deref(),
            statuses,
            goal.as_deref(),
            milestone.as_deref(),
            *include_active_deps,
            *dry_run,
            *no_reindex,
            json_output,
        ),
        LedgerCommand::Shard {
            ledger,
            output_dir,
            by,
            remove_monolith,
            dry_run,
            no_reindex,
        } => run_shard(
            &root,
            ledger.as_deref(),
            output_dir,
            *by,
            *remove_monolith,
            *dry_run,
            *no_reindex,
            json_output,
        ),
    }
}

struct ResolvedLedger {
    path: PathBuf,
    adapter: String,
    supporting_paths: Vec<PathBuf>,
}

fn resolve_ledger(root: &Path, explicit: Option<&Path>) -> Result<ResolvedLedger> {
    if let Some(p) = explicit {
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        if !resolved.exists() {
            return Err(Error::NotFound(format!(
                "ledger path {}",
                resolved.display()
            )));
        }
        let adapter = if resolved.is_dir() {
            "yaml-directory-v1".into()
        } else {
            "yaml-ledger-v1".into()
        };
        return Ok(ResolvedLedger {
            path: resolved,
            adapter,
            supporting_paths: Vec::new(),
        });
    }

    if root.join(".awr/project.toml").is_file() {
        let manifest = Manifest::load(root)?;
        let primary = manifest
            .sources
            .iter()
            .find(|s| s.domain == "ledger" && s.role == "primary")
            .or_else(|| manifest.sources.iter().find(|s| s.domain == "ledger"));
        if let Some(spec) = primary
            && let Some(rel) = spec.path.as_ref()
        {
            let path = root.join(rel);
            if path.exists() {
                let supporting_paths = manifest
                    .sources
                    .iter()
                    .filter(|s| s.domain == "ledger" && s.role == "supporting")
                    .filter_map(|s| s.path.as_ref().map(|p| root.join(p)))
                    .filter(|p| p.exists())
                    .collect();
                return Ok(ResolvedLedger {
                    path,
                    adapter: spec.adapter.clone(),
                    supporting_paths,
                });
            }
        }
    }

    for (rel, adapter) in [
        ("work-ledger.yaml", "yaml-ledger-v1"),
        ("ledger/work-ledger.yaml", "yaml-ledger-v1"),
        ("ledger/shards", "yaml-directory-v1"),
    ] {
        let p = root.join(rel);
        if p.exists() {
            return Ok(ResolvedLedger {
                path: p,
                adapter: adapter.into(),
                supporting_paths: Vec::new(),
            });
        }
    }

    Err(Error::NotFound(
        "work ledger (checked .awr/project.toml, work-ledger.yaml, ledger/work-ledger.yaml, ledger/shards)".into(),
    ))
}

fn collect_yaml_files(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut out = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let ft = entry.file_type()?;
            let p = entry.path();
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml")
                })
            {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn parse_yaml_value(path: &Path) -> Result<Value> {
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(Value::Null);
    }
    let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(&raw)
        .map_err(|e| Error::InvalidInput(format!("invalid YAML {}: {e}", path.display())))?;
    Ok(serde_json::to_value(yaml)?)
}

fn extract_items(val: &Value) -> Vec<Value> {
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    if let Some(arr) = obj.get("work_items").and_then(Value::as_array) {
        return arr.clone();
    }
    if !obj.contains_key("goals")
        && !obj.contains_key("plans")
        && !obj.contains_key("evidence")
        && (obj.contains_key("id") || obj.contains_key("work_id"))
        && obj.contains_key("title")
    {
        return vec![val.clone()];
    }
    Vec::new()
}

fn item_id(item: &Value) -> String {
    item.get("id")
        .or_else(|| item.get("work_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned()
}

fn item_status(item: &Value) -> String {
    item.get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn item_goals(item: &Value) -> Vec<String> {
    let Some(val) = item.get("goal").or_else(|| item.get("goals")) else {
        return Vec::new();
    };
    match val {
        Value::String(s) if !s.trim().is_empty() => vec![s.trim().to_owned()],
        Value::Array(arr) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn item_deps(item: &Value) -> Vec<String> {
    let Some(val) = item.get("depends_on").or_else(|| item.get("dependencies")) else {
        return Vec::new();
    };
    match val {
        Value::String(s) if !s.trim().is_empty() => vec![s.trim().to_owned()],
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

fn is_terminal_status(status: &str) -> bool {
    matches!(status, "done" | "completed" | "cancelled" | "archived")
}

fn rel_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn sanitize_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn run_stats(root: &Path, explicit: Option<&Path>, json_output: bool) -> Result<()> {
    let resolved = resolve_ledger(root, explicit)?;
    let files = collect_yaml_files(&resolved.path)?;

    let mut total_bytes: u64 = 0;
    let mut largest_file = String::new();
    let mut largest_file_bytes: u64 = 0;
    let mut total_items = 0usize;
    let mut active_items = 0usize;
    let mut terminal_items = 0usize;

    for file in &files {
        let bytes = fs::metadata(file)?.len();
        total_bytes += bytes;
        if bytes >= largest_file_bytes {
            largest_file_bytes = bytes;
            largest_file = rel_display(root, file);
        }
        let val = parse_yaml_value(file)?;
        for item in extract_items(&val) {
            total_items += 1;
            if is_terminal_status(&item_status(&item)) {
                terminal_items += 1;
            } else {
                active_items += 1;
            }
        }
    }

    let mut archived_items = 0usize;
    let mut archived_files = 0usize;
    for sup in &resolved.supporting_paths {
        for file in collect_yaml_files(sup)? {
            archived_files += 1;
            let val = parse_yaml_value(&file)?;
            archived_items += extract_items(&val).len();
        }
    }

    let cap_pct = ((largest_file_bytes as f64) * 100.0 / (YAML_READ_CAP as f64)).round() as u64;
    let terminal_pct = if total_items > 0 {
        ((terminal_items as f64) * 100.0 / (total_items as f64)).round() as u64
    } else {
        0
    };

    let mut recommendations = Vec::new();
    if terminal_items >= 50 && terminal_pct >= 40 {
        recommendations.push(format!(
            "Archive {terminal_items} terminal item(s) ({terminal_pct}% of primary ledger) with `awr ledger archive --dry-run`"
        ));
    }
    if resolved.path.is_file() && (total_items >= 150 || largest_file_bytes >= 512 * 1024) {
        recommendations.push(format!(
            "Shard monolithic ledger ({total_items} items, {} KB) into a directory with `awr ledger shard --by goal --dry-run`",
            largest_file_bytes / 1024
        ));
    }
    if cap_pct >= 60 {
        recommendations.push(format!(
            "Largest file is at {cap_pct}% of the {} KB YAML read cap; archive or shard before hitting the limit",
            YAML_READ_CAP / 1024
        ));
    }

    let payload = json!({
        "ok": true,
        "ledger": rel_display(root, &resolved.path),
        "adapter": resolved.adapter,
        "sharded": resolved.path.is_dir(),
        "file_count": files.len(),
        "total_bytes": total_bytes,
        "largest_file": largest_file,
        "largest_file_bytes": largest_file_bytes,
        "yaml_read_cap_bytes": YAML_READ_CAP,
        "cap_utilization_percent": cap_pct,
        "total_items": total_items,
        "active_items": active_items,
        "terminal_items": terminal_items,
        "terminal_ratio_percent": terminal_pct,
        "supporting_archive_files": archived_files,
        "supporting_archive_items": archived_items,
        "recommendations": recommendations,
    });

    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "AWR Ledger Stats: {} ({})",
            rel_display(root, &resolved.path),
            resolved.adapter
        );
        println!(
            "  Files: {} | Total size: {} KB | Largest: {} ({} KB, {}% of {} KB cap)",
            files.len(),
            total_bytes / 1024,
            largest_file,
            largest_file_bytes / 1024,
            cap_pct,
            YAML_READ_CAP / 1024
        );
        println!(
            "  Primary items: {} total ({} active, {} terminal / {}%)",
            total_items, active_items, terminal_items, terminal_pct
        );
        if archived_files > 0 {
            println!(
                "  Supporting archives: {} file(s), {} item(s)",
                archived_files, archived_items
            );
        }
        if recommendations.is_empty() {
            println!("  Health: OK (well within single-file scale thresholds)");
        } else {
            for rec in &recommendations {
                println!("  -> {rec}");
            }
        }
    }
    Ok(())
}

fn default_archive_path(root: &Path) -> PathBuf {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Derive approximate YYYY-MM deterministically from unix epoch (UTC) without extra deps.
    let days = (ts / 86_400) as i64;
    let (year, month) = civil_year_month(days);
    root.join(format!("ledger/archive/archive-{year:04}-{month:02}.yaml"))
}

fn civil_year_month(days_since_epoch: i64) -> (i64, u32) {
    // Howard Hinnant's civil_from_days algorithm (UTC).
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32)
}

#[allow(clippy::too_many_arguments)]
fn run_archive(
    root: &Path,
    explicit_ledger: Option<&Path>,
    explicit_output: Option<&Path>,
    statuses_csv: &str,
    goal_filter: Option<&str>,
    milestone_filter: Option<&str>,
    include_active_deps: bool,
    dry_run: bool,
    no_reindex: bool,
    json_output: bool,
) -> Result<()> {
    let resolved = resolve_ledger(root, explicit_ledger)?;
    let target_statuses: BTreeSet<String> = statuses_csv
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if target_statuses.is_empty() {
        return Err(Error::InvalidInput(
            "--statuses must specify at least one terminal status".into(),
        ));
    }

    let files = collect_yaml_files(&resolved.path)?;
    let mut parsed_files: Vec<(PathBuf, Value, bool)> = Vec::new();
    let mut active_referenced_deps: BTreeSet<String> = BTreeSet::new();
    let mut bytes_before: u64 = 0;

    for file in &files {
        bytes_before += fs::metadata(file)?.len();
        let val = parse_yaml_value(file)?;
        let is_single = val.as_object().is_some_and(|o| {
            !o.contains_key("work_items")
                && !o.contains_key("goals")
                && (o.contains_key("id") || o.contains_key("work_id"))
                && o.contains_key("title")
        });
        for item in extract_items(&val) {
            if !target_statuses.contains(&item_status(&item)) {
                for dep in item_deps(&item) {
                    active_referenced_deps.insert(dep);
                }
            }
        }
        parsed_files.push((file.clone(), val, is_single));
    }

    let mut to_archive: Vec<Value> = Vec::new();
    let mut skipped_active_deps: Vec<String> = Vec::new();
    let mut remaining_total = 0usize;
    let mut updated_files: Vec<(PathBuf, Option<Value>)> = Vec::new();

    for (file, mut val, is_single) in parsed_files {
        let items = extract_items(&val);
        if items.is_empty() {
            continue;
        }
        let mut kept = Vec::new();
        let mut file_changed = false;
        for item in items {
            let status = item_status(&item);
            let id = item_id(&item);
            let matches_status = target_statuses.contains(&status);
            let matches_goal =
                goal_filter.is_none_or(|g| item_goals(&item).iter().any(|ig| ig == g));
            let matches_milestone = milestone_filter.is_none_or(|m| {
                item.get("milestone")
                    .and_then(Value::as_str)
                    .is_some_and(|im| im.trim() == m)
            });

            if matches_status && matches_goal && matches_milestone {
                if !include_active_deps && !id.is_empty() && active_referenced_deps.contains(&id) {
                    skipped_active_deps.push(id);
                    kept.push(item);
                } else {
                    to_archive.push(item);
                    file_changed = true;
                }
            } else {
                kept.push(item);
            }
        }
        remaining_total += kept.len();
        if file_changed {
            if is_single {
                updated_files.push((file, None));
            } else if let Some(obj) = val.as_object_mut() {
                if kept.is_empty()
                    && resolved.path.is_dir()
                    && !obj.contains_key("goals")
                    && !obj.contains_key("plans")
                    && !obj.contains_key("workstreams")
                    && !obj.contains_key("evidence")
                {
                    updated_files.push((file, None));
                } else {
                    obj.insert("work_items".into(), Value::Array(kept));
                    updated_files.push((file, Some(val)));
                }
            }
        }
    }

    let archive_path = match explicit_output {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => root.join(p),
        None => default_archive_path(root),
    };

    let sample_ids: Vec<String> = to_archive.iter().take(10).map(item_id).collect();
    let mut manifest_updated = false;
    let mut reindexed = false;
    let mut reindex_issues: Vec<String> = Vec::new();

    if !dry_run && !to_archive.is_empty() {
        if let Some(parent) = archive_path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Merge with existing archive file if present (deduplicating by id)
        let mut combined = if archive_path.is_file() {
            extract_items(&parse_yaml_value(&archive_path)?)
        } else {
            Vec::new()
        };
        let mut seen_ids: BTreeSet<String> = combined
            .iter()
            .map(item_id)
            .filter(|id| !id.is_empty())
            .collect();
        for item in &to_archive {
            let id = item_id(item);
            if id.is_empty() || seen_ids.insert(id) {
                combined.push(item.clone());
            }
        }
        let archive_doc = json!({ "work_items": combined });
        let archive_yaml = serde_yaml_ng::to_string(&archive_doc)
            .map_err(|e| Error::InvalidInput(format!("serialize archive YAML: {e}")))?;
        fs::write(&archive_path, archive_yaml)?;

        // Write updated active ledger file(s)
        for (file, maybe_val) in updated_files {
            match maybe_val {
                Some(v) => {
                    let yaml = serde_yaml_ng::to_string(&v)
                        .map_err(|e| Error::InvalidInput(format!("serialize ledger YAML: {e}")))?;
                    fs::write(&file, yaml)?;
                }
                None => {
                    fs::remove_file(&file)?;
                }
            }
        }

        // Register archive directory (or file) in .awr/project.toml if present
        if root.join(".awr/project.toml").is_file() {
            manifest_updated = register_archive_source(root, &archive_path)?;
            if !no_reindex {
                let manifest = Manifest::load(root)?;
                let mut store = Store::open(&root.join(".awr/state.db"))?;
                let report = index_project(&mut store, root, &manifest, false)?;
                reindexed = report.ok;
                reindex_issues = report
                    .issues
                    .iter()
                    .map(|i| format!("{}: {}", i.mapping, i.message))
                    .collect();
            }
        }
    }

    let payload = json!({
        "ok": true,
        "dry_run": dry_run,
        "ledger": rel_display(root, &resolved.path),
        "archive_file": rel_display(root, &archive_path),
        "archived_count": to_archive.len(),
        "remaining_active_count": remaining_total,
        "skipped_active_deps_count": skipped_active_deps.len(),
        "skipped_active_deps": skipped_active_deps,
        "sample_archived_ids": sample_ids,
        "bytes_before": bytes_before,
        "manifest_updated": manifest_updated,
        "reindexed": reindexed,
        "reindex_issues": reindex_issues,
    });

    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let verb = if dry_run { "Would archive" } else { "Archived" };
        println!(
            "AWR Ledger Archive: {verb} {} item(s) -> {} ({} remaining in primary ledger)",
            to_archive.len(),
            rel_display(root, &archive_path),
            remaining_total
        );
        if !skipped_active_deps.is_empty() {
            println!(
                "  Kept {} terminal item(s) still referenced by active depends_on (pass --include-active-deps to override)",
                skipped_active_deps.len()
            );
        }
        if dry_run && !to_archive.is_empty() {
            println!("  Re-run without `--dry-run` to apply.");
        }
    }
    Ok(())
}

fn register_archive_source(root: &Path, archive_file: &Path) -> Result<bool> {
    let mut manifest = Manifest::load(root)?;
    let archive_rel = archive_file
        .strip_prefix(root)
        .unwrap_or(archive_file)
        .to_path_buf();
    let archive_dir_rel = archive_rel
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);

    let already_covered = manifest.sources.iter().any(|s| {
        if s.domain != "ledger" {
            return false;
        }
        let Some(p) = s.path.as_ref() else {
            return false;
        };
        if p == &archive_rel {
            return true;
        }
        s.adapter == "yaml-directory-v1"
            && archive_dir_rel
                .as_ref()
                .is_some_and(|dir| p == dir || archive_rel.starts_with(p))
    });

    if already_covered {
        return Ok(false);
    }

    let (path, adapter) = if let Some(dir) = archive_dir_rel {
        (dir, "yaml-directory-v1".to_owned())
    } else {
        (archive_rel, "yaml-ledger-v1".to_owned())
    };
    manifest.sources.push(SourceSpec {
        domain: "ledger".into(),
        role: "supporting".into(),
        path: Some(path),
        locator: None,
        adapter,
        options: toml::map::Map::new(),
    });
    manifest.validate()?;
    fs::write(
        root.join(".awr/project.toml"),
        toml::to_string_pretty(&manifest)
            .map_err(|e| Error::InvalidInput(format!("serialize project.toml: {e}")))?,
    )?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn run_shard(
    root: &Path,
    explicit_ledger: Option<&Path>,
    output_dir_arg: &Path,
    by: ShardBy,
    remove_monolith: bool,
    dry_run: bool,
    no_reindex: bool,
    json_output: bool,
) -> Result<()> {
    let resolved = resolve_ledger(root, explicit_ledger)?;
    if resolved.path.is_dir() {
        return Err(Error::InvalidInput(format!(
            "{} is already a directory; pass --ledger <monolithic.yaml> to shard a single file",
            rel_display(root, &resolved.path)
        )));
    }

    let doc = parse_yaml_value(&resolved.path)?;
    let Some(obj) = doc.as_object() else {
        return Err(Error::InvalidInput(
            "monolithic ledger root must be a YAML mapping".into(),
        ));
    };

    let items = extract_items(&doc);
    let mut meta_map = Map::new();
    for (k, v) in obj {
        if matches!(k.as_str(), "goals" | "plans" | "workstreams" | "evidence") {
            meta_map.insert(k.clone(), v.clone());
        }
    }

    let mut shards: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (idx, item) in items.iter().enumerate() {
        let key = match by {
            ShardBy::Goal => {
                let first_goal = item_goals(item).into_iter().next().unwrap_or_default();
                sanitize_slug(&first_goal, "unassigned")
            }
            ShardBy::Milestone => {
                let ms = item.get("milestone").and_then(Value::as_str).unwrap_or("");
                sanitize_slug(ms, "unassigned")
            }
            ShardBy::Workstream => {
                let ws = item
                    .get("workstream")
                    .or_else(|| item.get("workstream_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                sanitize_slug(ws, "default")
            }
            ShardBy::Item => {
                let id = item_id(item);
                let fallback = format!("item-{:04}", idx + 1);
                sanitize_slug(&id, &fallback)
            }
        };
        let filename = format!("{key}.yaml");
        shards.entry(filename).or_default().push(item.clone());
    }

    let output_dir = if output_dir_arg.is_absolute() {
        output_dir_arg.to_path_buf()
    } else {
        root.join(output_dir_arg)
    };
    let output_rel = output_dir
        .strip_prefix(root)
        .unwrap_or(&output_dir)
        .to_path_buf();

    let shard_summary: Vec<Value> = shards
        .iter()
        .map(|(file, list)| json!({ "file": file, "items": list.len() }))
        .collect();

    let mut manifest_updated = false;
    let mut reindexed = false;
    let mut reindex_issues: Vec<String> = Vec::new();
    let mut monolith_removed = false;

    if !dry_run {
        fs::create_dir_all(&output_dir)?;
        if !meta_map.is_empty() {
            let meta_yaml = serde_yaml_ng::to_string(&Value::Object(meta_map.clone()))
                .map_err(|e| Error::InvalidInput(format!("serialize _meta.yaml: {e}")))?;
            fs::write(output_dir.join("_meta.yaml"), meta_yaml)?;
        }
        for (filename, list) in &shards {
            let shard_doc = json!({ "work_items": list });
            let yaml = serde_yaml_ng::to_string(&shard_doc)
                .map_err(|e| Error::InvalidInput(format!("serialize shard {filename}: {e}")))?;
            fs::write(output_dir.join(filename), yaml)?;
        }

        if root.join(".awr/project.toml").is_file() {
            let mut manifest = Manifest::load(root)?;
            let old_rel = resolved
                .path
                .strip_prefix(root)
                .unwrap_or(&resolved.path)
                .to_path_buf();
            if let Some(src) = manifest
                .sources
                .iter_mut()
                .find(|s| s.domain == "ledger" && s.path.as_ref() == Some(&old_rel))
            {
                src.path = Some(output_rel.clone());
                src.adapter = "yaml-directory-v1".into();
                manifest_updated = true;
            } else {
                manifest.sources.push(SourceSpec {
                    domain: "ledger".into(),
                    role: "primary".into(),
                    path: Some(output_rel.clone()),
                    locator: None,
                    adapter: "yaml-directory-v1".into(),
                    options: toml::map::Map::new(),
                });
                manifest_updated = true;
            }
            manifest.validate()?;
            fs::write(
                root.join(".awr/project.toml"),
                toml::to_string_pretty(&manifest)
                    .map_err(|e| Error::InvalidInput(format!("serialize project.toml: {e}")))?,
            )?;

            if !no_reindex {
                let mut store = Store::open(&root.join(".awr/state.db"))?;
                if let Ok(project) = store.project_by_root(root)
                    && let Ok(sources) = store.sources(project.id)
                {
                    let old_locator = awr_source::Locator::File(resolved.path.clone())
                        .identity()
                        .ok();
                    for src in sources {
                        if old_locator.as_deref() == Some(src.locator.as_str()) {
                            let _ = store.retire_source(&src);
                        }
                    }
                }
                let report = index_project(&mut store, root, &manifest, false)?;
                reindexed = report.ok;
                reindex_issues = report
                    .issues
                    .iter()
                    .map(|i| format!("{}: {}", i.mapping, i.message))
                    .collect();
            }
        }

        if remove_monolith {
            fs::remove_file(&resolved.path)?;
            monolith_removed = true;
        }
    }

    let payload = json!({
        "ok": true,
        "dry_run": dry_run,
        "source_ledger": rel_display(root, &resolved.path),
        "output_dir": rel_display(root, &output_dir),
        "by": by.as_str(),
        "total_items": items.len(),
        "shard_count": shards.len(),
        "has_meta_file": !meta_map.is_empty(),
        "shards": shard_summary,
        "manifest_updated": manifest_updated,
        "reindexed": reindexed,
        "reindex_issues": reindex_issues,
        "monolith_removed": monolith_removed,
    });

    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let verb = if dry_run { "Would shard" } else { "Sharded" };
        println!(
            "AWR Ledger Shard: {verb} {} item(s) from {} -> {} ({} shard file(s), by {})",
            items.len(),
            rel_display(root, &resolved.path),
            rel_display(root, &output_dir),
            shards.len(),
            by.as_str()
        );
        if !meta_map.is_empty() {
            println!(
                "  Metadata preserved in {}/_meta.yaml",
                rel_display(root, &output_dir)
            );
        }
        for (file, list) in shards.iter().take(12) {
            println!("  - {file}: {} item(s)", list.len());
        }
        if shards.len() > 12 {
            println!("  ... and {} more shard file(s)", shards.len() - 12);
        }
        if dry_run {
            println!("  Re-run without `--dry-run` to apply.");
        } else if !monolith_removed {
            println!(
                "  Original monolith kept as backup at {} (pass --remove-monolith to delete).",
                rel_display(root, &resolved.path)
            );
        }
    }
    Ok(())
}
