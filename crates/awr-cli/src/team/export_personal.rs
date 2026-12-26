//! Audited, anti-split-brain Team -> Personal export (`awr team export-personal`).
//!
//! Guarantees:
//! - Default execution is a strictly read-only preview (`--dry-run`); `--apply`
//!   is required to write exported files.
//! - Anti-split-brain rule: never turns a Team-bound checkout into a second
//!   writable Personal authority in place. Writes only to an explicit `--output`
//!   directory that is nonexistent or empty and distinct from any Team-bound
//!   workspace.
//! - Supports both deterministic offline snapshots (`--from-snapshot <JSON>`)
//!   and live authorized Team reads (via `--remote` or `.awr/team-binding.json`).
//! - Emits standard Personal AWR sources (`GOALS.md`, `work-ledger.yaml`,
//!   `DECISIONS.md`) directly openable by `awr init --accept` and `awr status`,
//!   paired with a tamper-evident SHA-256 `provenance.json` manifest.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use awr_core::{Error, now_millis};
use clap::Args;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use super::binding;
use super::client::TeamClient;
use crate::cli_failure::CliResult;
use crate::remote::remote_name;

pub const EXPORT_SCHEMA_VERSION: &str = "awr-team-to-personal-export/v1";
pub const SNAPSHOT_SCHEMA_VERSION: &str = "awr-team-export-snapshot/v1";

const AUTHORITY_NOTICE: &str = "Audited point-in-time Personal AWR export from Team state. This directory is an independent Personal AWR snapshot and NOT a synchronized replica or second writable Team authority (anti-split-brain).";
const MAX_PAGES: usize = 100;

#[derive(Debug, Args)]
pub struct ExportPersonalArgs {
    /// Explicit target directory for exported Personal AWR sources (must be nonexistent or empty).
    #[arg(long, value_name = "DIR")]
    pub output: PathBuf,
    /// Preview the export plan without writing files (default when --apply is omitted).
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    /// Write GOALS.md, work-ledger.yaml, DECISIONS.md, and provenance.json into --output.
    #[arg(long)]
    pub apply: bool,
    /// Read a deterministic offline Team snapshot JSON file instead of querying a live Team server.
    #[arg(long, value_name = "PATH", conflicts_with = "remote")]
    pub from_snapshot: Option<PathBuf>,
    /// Named remote profile to query; omit to use the project's `.awr/team-binding.json`.
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Optional Team workstream ULID or external key filter.
    #[arg(long)]
    pub workstream: Option<String>,
}

fn deserialize_opt_string_or_u64<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected string or integer, got {other}"
        ))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotWorkstream {
    pub id: String,
    #[serde(default)]
    pub external_key: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotGoal {
    #[serde(alias = "goal_id", alias = "key")]
    pub id: String,
    pub title: String,
    #[serde(default = "default_active")]
    pub status: String,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub success_criteria: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotEvidenceSummary {
    #[serde(alias = "path")]
    pub locator: String,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotWorkItem {
    #[serde(alias = "external_key", alias = "key")]
    pub id: String,
    #[serde(default)]
    pub work_id: Option<String>,
    pub title: String,
    #[serde(default = "default_planned", alias = "state")]
    pub status: String,
    #[serde(default)]
    pub definition_state: Option<String>,
    #[serde(default)]
    pub historical_origin: Option<String>,
    #[serde(default)]
    pub workstream: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub milestone: Option<String>,
    #[serde(default)]
    pub goals: Vec<String>,
    #[serde(default, alias = "required_dependencies")]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub acceptance: Vec<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub next_action: Option<String>,
    #[serde(default)]
    pub blocker: Option<String>,
    #[serde(default)]
    pub evidence: Vec<SnapshotEvidenceSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDecision {
    #[serde(alias = "decision_id")]
    pub id: String,
    #[serde(default, alias = "decision_key")]
    pub key: Option<String>,
    #[serde(default)]
    pub work_id: Option<String>,
    #[serde(default)]
    pub work_title: Option<String>,
    #[serde(default = "default_open", alias = "status")]
    pub state: String,
    #[serde(alias = "title", alias = "summary")]
    pub question: String,
    #[serde(default, alias = "decision")]
    pub reply: Option<String>,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub decided_by: Option<String>,
    #[serde(default)]
    pub decided_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PartialSectionNote {
    pub section: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamExportSnapshot {
    #[serde(default = "default_snapshot_schema")]
    pub schema: String,
    pub project_key: String,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_u64")]
    pub project_revision: Option<String>,
    #[serde(default)]
    pub source_snapshot_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_u64")]
    pub coordinator_epoch: Option<String>,
    #[serde(default)]
    pub exported_at_unix_ms: Option<i64>,
    #[serde(default)]
    pub workstreams: Vec<SnapshotWorkstream>,
    #[serde(default)]
    pub goals: Vec<SnapshotGoal>,
    #[serde(default)]
    pub work_items: Vec<SnapshotWorkItem>,
    #[serde(default)]
    pub decisions: Vec<SnapshotDecision>,
    #[serde(default)]
    pub partial_sections: Vec<PartialSectionNote>,
}

fn default_snapshot_schema() -> String {
    SNAPSHOT_SCHEMA_VERSION.into()
}
fn default_active() -> String {
    "active".into()
}
fn default_planned() -> String {
    "planned".into()
}
fn default_open() -> String {
    "open".into()
}

#[derive(Debug, Clone, Serialize)]
struct ExportedFileManifestEntry {
    path: String,
    bytes: usize,
    sha256: String,
}

#[derive(Debug, Clone, Serialize)]
struct ExportCounts {
    workstreams: usize,
    goals: usize,
    work_items: usize,
    dependencies: usize,
    decisions: usize,
    evidence_summaries: usize,
}

struct RenderedBundle {
    goals_md: String,
    work_ledger_yaml: String,
    decisions_md: String,
    provenance_json: String,
    provenance_value: Value,
    counts: ExportCounts,
    file_entries: Vec<ExportedFileManifestEntry>,
    bundle_sha256: String,
}

#[derive(Debug, Serialize)]
struct LedgerDocument {
    schema_version: u32,
    project: LedgerProjectMeta,
    work_items: Vec<LedgerWorkItem>,
}

#[derive(Debug, Serialize)]
struct LedgerProjectMeta {
    name: String,
    external_key: String,
    authority_mode: &'static str,
}

#[derive(Debug, Serialize)]
struct LedgerEvidenceItem {
    locator: String,
    summary: String,
}

#[derive(Debug, Serialize)]
struct LedgerWorkItem {
    id: String,
    title: String,
    status: String,
    #[serde(skip_serializing_if = "is_false")]
    archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    historical_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    milestone: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    goals: Vec<String>,
    depends_on: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    acceptance: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocker: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    evidence: Vec<LedgerEvidenceItem>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

pub fn run(project: &Path, args: &ExportPersonalArgs, json_output: bool) -> CliResult<()> {
    let root = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());

    validate_output_dir(&root, &args.output)?;

    let (source_mode, snapshot) = if let Some(snapshot_path) = args.from_snapshot.as_deref() {
        let mut snap = load_offline_snapshot(snapshot_path)?;
        if let Some(ws) = args.workstream.as_deref() {
            filter_snapshot_by_workstream(&mut snap, ws)?;
        }
        ("offline_snapshot", snap)
    } else {
        let snap = fetch_live_snapshot(&root, args.remote.as_deref(), args.workstream.as_deref())?;
        ("live_team_query", snap)
    };

    let exported_at = snapshot
        .exported_at_unix_ms
        .unwrap_or(now_millis().unwrap_or(0));
    let rendered = render_bundle(
        &snapshot,
        source_mode,
        args.workstream.as_deref(),
        exported_at,
    )?;

    if !args.apply {
        let output_display = args.output.display().to_string();
        let next_action = format!(
            "Review the export summary and re-run with `--output {} --apply` to write GOALS.md, work-ledger.yaml, DECISIONS.md, and provenance.json.",
            args.output.display()
        );
        let payload = json!({
            "ok": true,
            "mode": "dry_run",
            "applied": false,
            "source_mode": source_mode,
            "output_dir": output_display,
            "authority_notice": AUTHORITY_NOTICE,
            "project_key": snapshot.project_key,
            "project_revision": snapshot.project_revision,
            "source_snapshot_id": snapshot.source_snapshot_id,
            "counts": rendered.counts,
            "partial_sections": snapshot.partial_sections,
            "bundle_sha256": rendered.bundle_sha256,
            "planned_files": rendered.file_entries,
            "provenance_preview": rendered.provenance_value,
            "next_action": next_action,
        });
        print_output(
            &payload,
            &snapshot,
            &rendered,
            &args.output,
            false,
            json_output,
        );
        return Ok(());
    }

    write_bundle(&args.output, &rendered)?;

    let output_display = args.output.display().to_string();
    let next_action = format!(
        "Run `awr --project {} init --accept` and `awr --project {} status` to open the exported Personal AWR directory.",
        args.output.display(),
        args.output.display()
    );
    let payload = json!({
        "ok": true,
        "mode": "apply",
        "applied": true,
        "source_mode": source_mode,
        "output_dir": output_display,
        "authority_notice": AUTHORITY_NOTICE,
        "project_key": snapshot.project_key,
        "project_revision": snapshot.project_revision,
        "source_snapshot_id": snapshot.source_snapshot_id,
        "counts": rendered.counts,
        "partial_sections": snapshot.partial_sections,
        "bundle_sha256": rendered.bundle_sha256,
        "written_files": [
            "GOALS.md",
            "work-ledger.yaml",
            "DECISIONS.md",
            "provenance.json",
        ],
        "files": rendered.file_entries,
        "next_action": next_action,
    });
    print_output(
        &payload,
        &snapshot,
        &rendered,
        &args.output,
        true,
        json_output,
    );
    Ok(())
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_abs(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(canon) = joined.canonicalize() {
        canon
    } else if let (Some(parent), Some(name)) = (joined.parent(), joined.file_name()) {
        if let Ok(canon_parent) = parent.canonicalize() {
            canon_parent.join(name)
        } else {
            normalize_lexical(&joined)
        }
    } else {
        normalize_lexical(&joined)
    }
}

fn validate_output_dir(project_root: &Path, output: &Path) -> CliResult<()> {
    if output.as_os_str().is_empty() {
        return Err(Error::InvalidInput("--output directory must be nonempty".into()).into());
    }
    let abs_output = resolve_abs(output);
    let abs_root = resolve_abs(project_root);
    let binding_in_root = binding::binding_file_path(&abs_root).is_file();

    if (binding_in_root && abs_output == abs_root)
        || abs_output.join(binding::DEFAULT_BINDING_REL_PATH).exists()
    {
        return Err(Error::RuleViolation(
            "refusing to export Personal AWR sources into a Team-bound workspace (anti-split-brain); choose a new empty --output directory".into(),
        )
        .into());
    }

    if output.exists() {
        if !output.is_dir() {
            return Err(Error::InvalidInput(format!(
                "export target {} exists and is not a directory",
                output.display()
            ))
            .into());
        }
        let mut entries = fs::read_dir(output).map_err(|e| {
            Error::Storage(format!(
                "failed to inspect export target {}: {e}",
                output.display()
            ))
        })?;
        if entries.next().is_some() {
            return Err(Error::SourceConflict(format!(
                "export target {} must be nonexistent or empty to prevent overwriting existing sources or creating split-brain state",
                output.display()
            ))
            .into());
        }
    }
    Ok(())
}

fn load_offline_snapshot(path: &Path) -> CliResult<TeamExportSnapshot> {
    let raw = fs::read_to_string(path).map_err(|e| {
        Error::InvalidInput(format!(
            "failed to read snapshot file {}: {e}",
            path.display()
        ))
    })?;
    let mut snapshot: TeamExportSnapshot = serde_json::from_str(&raw).map_err(|e| {
        Error::InvalidInput(format!(
            "invalid Team export snapshot JSON in {}: {e}",
            path.display()
        ))
    })?;
    if snapshot.project_key.trim().is_empty() {
        return Err(
            Error::InvalidInput("snapshot JSON requires a nonempty project_key".into()).into(),
        );
    }
    snapshot.source_url = snapshot.source_url.as_deref().and_then(sanitize_url);
    Ok(snapshot)
}

fn filter_snapshot_by_workstream(snapshot: &mut TeamExportSnapshot, filter: &str) -> CliResult<()> {
    let needle = filter.trim();
    if needle.is_empty() {
        return Ok(());
    }
    let matched_ids: BTreeSet<String> = snapshot
        .workstreams
        .iter()
        .filter(|ws| ws.id == needle || ws.external_key.as_deref() == Some(needle))
        .flat_map(|ws| {
            let mut keys = vec![ws.id.clone()];
            if let Some(ext) = &ws.external_key {
                keys.push(ext.clone());
            }
            keys
        })
        .collect();
    if !snapshot.workstreams.is_empty() && matched_ids.is_empty() {
        return Err(Error::NotFound(format!("workstream '{needle}' not found in snapshot")).into());
    }
    snapshot
        .workstreams
        .retain(|ws| ws.id == needle || ws.external_key.as_deref() == Some(needle));
    snapshot.work_items.retain(|w| {
        w.workstream
            .as_deref()
            .is_some_and(|ws| ws == needle || matched_ids.contains(ws))
    });
    let kept_work_ids: BTreeSet<String> = snapshot
        .work_items
        .iter()
        .flat_map(|w| {
            let mut keys = vec![w.id.clone()];
            if let Some(wid) = &w.work_id {
                keys.push(wid.clone());
            }
            keys
        })
        .collect();
    snapshot.decisions.retain(|d| {
        d.work_id
            .as_deref()
            .is_none_or(|wid| kept_work_ids.contains(wid))
    });
    snapshot.partial_sections.push(PartialSectionNote {
        section: "workstream_filter".into(),
        reason: format!("export filtered to workstream '{needle}'"),
    });
    Ok(())
}

fn fetch_live_snapshot(
    root: &Path,
    remote: Option<&str>,
    workstream_filter: Option<&str>,
) -> CliResult<TeamExportSnapshot> {
    let (client, label) = super::resolve_team_client(root, remote)?;
    let local_binding = if remote.is_none() {
        binding::load_project_binding(root)?
    } else {
        None
    };

    let caps = client.query_raw(&json!({
        "protocol_version": 1,
        "op": "capabilities"
    }))?;
    let supported_queries: BTreeSet<String> = caps
        .get("queries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let supports = |op: &str| supported_queries.is_empty() || supported_queries.contains(op);

    let mut project_revision = extract_revision(&caps);
    let mut source_snapshot_id = extract_str(&caps, "source_snapshot_id");
    let mut coordinator_epoch = extract_epoch(&caps);
    let mut partial_sections = Vec::new();

    // 1. Discover visible workstreams.
    let mut workstreams = paginate_workstreams(&client)?;
    if let Some(filter) = workstream_filter.map(str::trim).filter(|s| !s.is_empty()) {
        workstreams.retain(|ws| ws.id == filter || ws.external_key.as_deref() == Some(filter));
        if workstreams.is_empty() {
            return Err(Error::NotFound(format!(
                "workstream '{filter}' not found in visible Team workstreams"
            ))
            .into());
        }
        partial_sections.push(PartialSectionNote {
            section: "workstream_filter".into(),
            reason: format!("export filtered to workstream '{filter}'"),
        });
    }

    // 2. Fetch visible goals.
    let mut goals_by_id: BTreeMap<String, SnapshotGoal> = BTreeMap::new();
    if supports("goals.list") {
        let filter_ws_id = if workstream_filter.is_some() && workstreams.len() == 1 {
            Some(workstreams[0].id.as_str())
        } else {
            None
        };
        match paginate_goals(&client, filter_ws_id) {
            Ok((goals, meta)) => {
                merge_revision_meta(
                    &mut project_revision,
                    &mut source_snapshot_id,
                    &mut coordinator_epoch,
                    meta,
                );
                for g in goals {
                    goals_by_id.insert(g.id.clone(), g);
                }
            }
            Err(_) => {
                partial_sections.push(PartialSectionNote {
                    section: "goals".into(),
                    reason: "goals.list was unavailable or outside caller permissions; exported goals may be incomplete".into(),
                });
            }
        }
    } else {
        partial_sections.push(PartialSectionNote {
            section: "goals".into(),
            reason: "server capabilities did not advertise goals.list".into(),
        });
    }

    // 3. Fetch work items & dependencies per visible workstream.
    let mut raw_works = Vec::new();
    let mut id_to_external_key: BTreeMap<String, String> = BTreeMap::new();
    let mut incomplete_dep_works = 0usize;

    let prefer_graph = supports("work.graph");
    for ws in &workstreams {
        let ws_label = ws.external_key.clone().unwrap_or_else(|| ws.id.clone());
        let fetched = if prefer_graph {
            paginate_work_graph(&client, &ws.id, &ws_label).or_else(|_| {
                partial_sections.push(PartialSectionNote {
                    section: format!("work.graph:{ws_label}"),
                    reason:
                        "work.graph unavailable; fell back to work.list without full graph metadata"
                            .into(),
                });
                paginate_work_list(&client, &ws.id, &ws_label)
            })
        } else {
            paginate_work_list(&client, &ws.id, &ws_label)
        };
        let (items, fallback_goals, hidden_deps, meta) = fetched?;
        merge_revision_meta(
            &mut project_revision,
            &mut source_snapshot_id,
            &mut coordinator_epoch,
            meta,
        );
        incomplete_dep_works += hidden_deps;
        for (gid, gtitle) in fallback_goals {
            goals_by_id
                .entry(gid.clone())
                .or_insert_with(|| SnapshotGoal {
                    id: gid,
                    title: gtitle,
                    status: "active".into(),
                    priority: None,
                    summary: None,
                    success_criteria: Vec::new(),
                });
        }
        for item in items {
            if let Some(wid) = &item.work_id {
                id_to_external_key.insert(wid.clone(), item.id.clone());
            }
            id_to_external_key.insert(item.id.clone(), item.id.clone());
            raw_works.push(item);
        }
    }

    if incomplete_dep_works > 0 {
        partial_sections.push(PartialSectionNote {
            section: "dependencies".into(),
            reason: format!(
                "{incomplete_dep_works} work item(s) had upstream dependencies outside caller read scope"
            ),
        });
    }

    // Hydrate contract acceptance & goals from work.prepare when graph/list summaries omitted them.
    if supports("work.prepare") {
        for item in raw_works.iter_mut().take(500) {
            if !item.acceptance.is_empty() && !item.goals.is_empty() {
                continue;
            }
            let Some(work_id) = item.work_id.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            let req = json!({
                "protocol_version": 1,
                "op": "work.prepare",
                "work_id": work_id,
            });
            if let Ok(resp) = client.query_raw(&req) {
                let contract = resp
                    .pointer("/data/published_contract")
                    .or_else(|| resp.pointer("/data/visible_contract"));
                if let Some(contract) = contract {
                    if item.acceptance.is_empty() {
                        item.acceptance = string_vec(contract.get("acceptance"));
                    }
                    if item.goals.is_empty() {
                        item.goals = string_vec(contract.get("goals"));
                    }
                }
            }
        }
    }

    // Normalize internal Team work_ids in depends_on to exported external keys.
    for item in &mut raw_works {
        let mut normalized = Vec::new();
        for dep in &item.depends_on {
            let mapped = id_to_external_key
                .get(dep)
                .cloned()
                .unwrap_or_else(|| dep.clone());
            if !normalized.contains(&mapped) {
                normalized.push(mapped);
            }
        }
        item.depends_on = normalized;
    }

    // 4. Fetch visible decisions.
    let mut decisions = Vec::new();
    if supports("decisions.list") {
        let filter_ws_id = if workstream_filter.is_some() && workstreams.len() == 1 {
            Some(workstreams[0].id.as_str())
        } else {
            None
        };
        match paginate_decisions(&client, filter_ws_id) {
            Ok((items, meta)) => {
                merge_revision_meta(
                    &mut project_revision,
                    &mut source_snapshot_id,
                    &mut coordinator_epoch,
                    meta,
                );
                decisions = items;
            }
            Err(_) => {
                partial_sections.push(PartialSectionNote {
                    section: "decisions".into(),
                    reason: "decisions.list was unavailable or outside caller permissions".into(),
                });
            }
        }
    } else {
        partial_sections.push(PartialSectionNote {
            section: "decisions".into(),
            reason: "server capabilities did not advertise decisions.list".into(),
        });
    }

    let identity = caps.get("identity");
    let project_key = local_binding
        .as_ref()
        .map(|b| b.project_key.clone())
        .unwrap_or(label);
    let project_id = local_binding
        .as_ref()
        .and_then(|b| b.project_id.clone())
        .or_else(|| {
            identity
                .and_then(|id| id.get("project_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let tenant_id = local_binding
        .as_ref()
        .and_then(|b| b.tenant_id.clone())
        .or_else(|| {
            identity
                .and_then(|id| id.get("tenant_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let source_url = local_binding
        .as_ref()
        .and_then(|b| sanitize_url(&b.mcp_url));

    Ok(TeamExportSnapshot {
        schema: SNAPSHOT_SCHEMA_VERSION.into(),
        project_key: project_key.clone(),
        project_name: Some(project_key),
        project_id,
        tenant_id,
        source_url,
        project_revision,
        source_snapshot_id,
        coordinator_epoch,
        exported_at_unix_ms: Some(now_millis().unwrap_or(0)),
        workstreams,
        goals: goals_by_id.into_values().collect(),
        work_items: raw_works,
        decisions,
        partial_sections,
    })
}

struct RevisionMeta {
    project_revision: Option<String>,
    source_snapshot_id: Option<String>,
    coordinator_epoch: Option<String>,
}

fn extract_meta(resp: &Value) -> RevisionMeta {
    RevisionMeta {
        project_revision: extract_revision(resp),
        source_snapshot_id: extract_str(resp, "source_snapshot_id").or_else(|| {
            extract_str(
                resp.pointer("/data/as_of").unwrap_or(&Value::Null),
                "source_snapshot_id",
            )
        }),
        coordinator_epoch: extract_epoch(resp),
    }
}

fn merge_revision_meta(
    rev: &mut Option<String>,
    snap: &mut Option<String>,
    epoch: &mut Option<String>,
    meta: RevisionMeta,
) {
    if rev.is_none() {
        *rev = meta.project_revision;
    }
    if snap.is_none() {
        *snap = meta.source_snapshot_id;
    }
    if epoch.is_none() {
        *epoch = meta.coordinator_epoch;
    }
}

fn extract_str(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn extract_revision(value: &Value) -> Option<String> {
    let candidate = value
        .get("project_revision")
        .or_else(|| value.pointer("/data/as_of/project_revision"));
    match candidate {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn extract_epoch(value: &Value) -> Option<String> {
    match value.get("coordinator_epoch") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn paginate_workstreams(client: &TeamClient) -> CliResult<Vec<SnapshotWorkstream>> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut req = json!({
            "protocol_version": 1,
            "op": "workstreams.list",
            "limit": 100,
        });
        if let Some(c) = &cursor {
            req["cursor"] = json!(c);
        }
        let resp = client.query_raw(&req)?;
        let container = resp.get("data").filter(|v| v.is_object()).unwrap_or(&resp);
        if let Some(items) = container.get("items").and_then(Value::as_array) {
            for item in items {
                let Some(id) = item
                    .get("id")
                    .or_else(|| item.get("workstream_id"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                out.push(SnapshotWorkstream {
                    id: id.to_owned(),
                    external_key: extract_str(item, "external_key"),
                    title: extract_str(item, "title"),
                    state: extract_str(item, "state"),
                });
            }
        }
        cursor = container
            .get("next_cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(out)
}

fn paginate_goals(
    client: &TeamClient,
    workstream_id: Option<&str>,
) -> CliResult<(Vec<SnapshotGoal>, RevisionMeta)> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    let mut meta = RevisionMeta {
        project_revision: None,
        source_snapshot_id: None,
        coordinator_epoch: None,
    };
    for _ in 0..MAX_PAGES {
        let mut req = json!({
            "protocol_version": 1,
            "op": "goals.list",
            "limit": 100,
        });
        if let Some(ws) = workstream_id {
            req["workstream_id"] = json!(ws);
        }
        if let Some(c) = &cursor {
            req["cursor"] = json!(c);
        }
        let resp = client.query_raw(&req)?;
        let page_meta = extract_meta(&resp);
        merge_revision_meta(
            &mut meta.project_revision,
            &mut meta.source_snapshot_id,
            &mut meta.coordinator_epoch,
            page_meta,
        );
        let container = resp.get("data").filter(|v| v.is_object()).unwrap_or(&resp);
        if let Some(items) = container.get("items").and_then(Value::as_array) {
            for item in items {
                if item
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|k| k != "goal")
                {
                    continue;
                }
                let Some(id) = item
                    .get("goal_id")
                    .or_else(|| item.get("key"))
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let title = extract_str(item, "title").unwrap_or_else(|| id.to_owned());
                let status = extract_str(item, "status").unwrap_or_else(|| "active".into());
                let priority = extract_str(item, "priority");
                let summary = extract_str(item, "summary");
                let success_criteria = string_vec(item.get("success_criteria"));
                out.push(SnapshotGoal {
                    id: id.to_owned(),
                    title,
                    status,
                    priority,
                    summary,
                    success_criteria,
                });
            }
        }
        cursor = container
            .get("next_cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok((out, meta))
}

type WorkPageResult = (
    Vec<SnapshotWorkItem>,
    BTreeMap<String, String>,
    usize,
    RevisionMeta,
);

fn paginate_work_graph(
    client: &TeamClient,
    workstream_id: &str,
    workstream_label: &str,
) -> CliResult<WorkPageResult> {
    let mut out = Vec::new();
    let mut goal_titles = BTreeMap::new();
    let mut hidden_deps = 0usize;
    let mut cursor: Option<String> = None;
    let mut meta = RevisionMeta {
        project_revision: None,
        source_snapshot_id: None,
        coordinator_epoch: None,
    };
    for _ in 0..MAX_PAGES {
        let mut req = json!({
            "protocol_version": 1,
            "op": "work.graph",
            "workstream_id": workstream_id,
            "limit": 100,
        });
        if let Some(c) = &cursor {
            req["cursor"] = json!(c);
        }
        let resp = client.query_raw(&req)?;
        let page_meta = extract_meta(&resp);
        merge_revision_meta(
            &mut meta.project_revision,
            &mut meta.source_snapshot_id,
            &mut meta.coordinator_epoch,
            page_meta,
        );
        let container = resp.get("data").filter(|v| v.is_object()).unwrap_or(&resp);
        if let Some(items) = container.get("items").and_then(Value::as_array) {
            for item in items {
                if item.get("dependencies_complete") == Some(&Value::Bool(false)) {
                    hidden_deps += 1;
                }
                if let Some(gt) = item.get("goal_titles").and_then(Value::as_array) {
                    for g in gt {
                        if let (Some(id), Some(title)) = (
                            g.get("id").and_then(Value::as_str),
                            g.get("title").and_then(Value::as_str),
                        ) {
                            goal_titles.insert(id.to_owned(), title.to_owned());
                        }
                    }
                }
                if let Some(parsed) = parse_work_item_json(item, workstream_label) {
                    out.push(parsed);
                }
            }
        }
        cursor = container
            .get("next_cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok((out, goal_titles, hidden_deps, meta))
}

fn paginate_work_list(
    client: &TeamClient,
    workstream_id: &str,
    workstream_label: &str,
) -> CliResult<WorkPageResult> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    let mut meta = RevisionMeta {
        project_revision: None,
        source_snapshot_id: None,
        coordinator_epoch: None,
    };
    for _ in 0..MAX_PAGES {
        let mut req = json!({
            "protocol_version": 1,
            "op": "work.list",
            "workstream_id": workstream_id,
            "limit": 100,
        });
        if let Some(c) = &cursor {
            req["cursor"] = json!(c);
        }
        let resp = client.query_raw(&req)?;
        let page_meta = extract_meta(&resp);
        merge_revision_meta(
            &mut meta.project_revision,
            &mut meta.source_snapshot_id,
            &mut meta.coordinator_epoch,
            page_meta,
        );
        let container = resp.get("data").filter(|v| v.is_object()).unwrap_or(&resp);
        if let Some(items) = container.get("items").and_then(Value::as_array) {
            for item in items {
                if let Some(parsed) = parse_work_item_json(item, workstream_label) {
                    out.push(parsed);
                }
            }
        }
        cursor = container
            .get("next_cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok((out, BTreeMap::new(), 0, meta))
}

fn parse_work_item_json(item: &Value, workstream_label: &str) -> Option<SnapshotWorkItem> {
    let work_id = extract_str(item, "work_id");
    let id = extract_str(item, "external_key")
        .or_else(|| extract_str(item, "key"))
        .or_else(|| extract_str(item, "id"))
        .or_else(|| work_id.clone())?;
    let title = extract_str(item, "title").unwrap_or_else(|| id.clone());
    let definition_state = extract_str(item, "definition_state");
    let status = extract_str(item, "state")
        .or_else(|| extract_str(item, "status"))
        .or_else(|| extract_str(&item["summary"]["runtime"], "value"))
        .unwrap_or_else(|| match definition_state.as_deref() {
            Some(state @ ("draft" | "cancelled" | "archived")) => state.into(),
            _ => "planned".into(),
        });
    let owner = extract_str(item, "owner").or_else(|| extract_str(item, "owner_display_name"));
    let priority = extract_str(item, "priority");
    let milestone = extract_str(item, "milestone");
    let goals = string_vec(item.get("goals"));
    let mut depends_on = string_vec(
        item.get("required_dependencies")
            .or_else(|| item.get("depends_on")),
    );
    for hist in string_vec(item.get("historical_dependencies")) {
        if !depends_on.contains(&hist) {
            depends_on.push(hist);
        }
    }
    let acceptance = string_vec(item.get("acceptance"));
    let summary = extract_str(item, "summary");
    let next_action = extract_str(item, "next_action");
    let blocker = extract_str(item, "blocker");
    let evidence = parse_evidence_vec(item.get("evidence"));

    Some(SnapshotWorkItem {
        id,
        work_id,
        title,
        status,
        definition_state,
        historical_origin: extract_str(item, "historical_origin"),
        workstream: Some(workstream_label.to_owned()),
        owner,
        priority,
        milestone,
        goals,
        depends_on,
        acceptance,
        summary,
        next_action,
        blocker,
        evidence,
    })
}

fn parse_evidence_vec(raw: Option<&Value>) -> Vec<SnapshotEvidenceSummary> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(s) = item.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(SnapshotEvidenceSummary {
                    locator: trimmed.to_owned(),
                    summary: None,
                });
            }
        } else if let Some(obj) = item.as_object() {
            let locator = obj
                .get("locator")
                .or_else(|| obj.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(loc) = locator {
                let summary = obj
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                out.push(SnapshotEvidenceSummary {
                    locator: loc.to_owned(),
                    summary,
                });
            }
        }
    }
    out
}

fn paginate_decisions(
    client: &TeamClient,
    workstream_id: Option<&str>,
) -> CliResult<(Vec<SnapshotDecision>, RevisionMeta)> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    let mut meta = RevisionMeta {
        project_revision: None,
        source_snapshot_id: None,
        coordinator_epoch: None,
    };
    for _ in 0..MAX_PAGES {
        let mut req = json!({
            "protocol_version": 1,
            "op": "decisions.list",
            "decision_state": "all",
            "limit": 100,
        });
        if let Some(ws) = workstream_id {
            req["workstream_id"] = json!(ws);
        }
        if let Some(c) = &cursor {
            req["cursor"] = json!(c);
        }
        let resp = client.query_raw(&req)?;
        let page_meta = extract_meta(&resp);
        merge_revision_meta(
            &mut meta.project_revision,
            &mut meta.source_snapshot_id,
            &mut meta.coordinator_epoch,
            page_meta,
        );
        let container = resp.get("data").filter(|v| v.is_object()).unwrap_or(&resp);
        if let Some(items) = container.get("items").and_then(Value::as_array) {
            for item in items {
                let Some(id) = item
                    .get("decision_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let question = extract_str(item, "question")
                    .or_else(|| extract_str(item, "title"))
                    .or_else(|| extract_str(item, "summary"))
                    .unwrap_or_else(|| format!("Decision {id}"));
                let reply = extract_str(item, "reply")
                    .or_else(|| extract_str(item, "decision"))
                    .or_else(|| {
                        item.pointer("/reply/body")
                            .or_else(|| item.pointer("/reply/text"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    });
                out.push(SnapshotDecision {
                    id: id.to_owned(),
                    key: extract_str(item, "decision_key").or_else(|| extract_str(item, "key")),
                    work_id: extract_str(item, "work_id"),
                    work_title: extract_str(item, "work_title"),
                    state: extract_str(item, "state")
                        .or_else(|| extract_str(item, "status"))
                        .unwrap_or_else(|| "open".into()),
                    question,
                    reply,
                    rationale: extract_str(item, "rationale"),
                    decided_by: extract_str(item, "decided_by")
                        .or_else(|| extract_str(item, "replied_by")),
                    decided_at: extract_str(item, "decided_at")
                        .or_else(|| extract_str(item, "replied_at")),
                });
            }
        }
        cursor = container
            .get("next_cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok((out, meta))
}

fn string_vec(raw: Option<&Value>) -> Vec<String> {
    match raw {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_owned()],
        _ => Vec::new(),
    }
}

fn sanitize_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw.trim()).ok()?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

fn sanitize_anchor(raw: &str) -> String {
    let stripped = raw.strip_prefix("GOALS.md#").unwrap_or(raw);
    let mut out = String::new();
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if (ch.is_whitespace() || ch == '/' || ch == ':' || ch == '.') && !out.ends_with('-')
        {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "goal".into()
    } else {
        trimmed.to_owned()
    }
}

fn sanitize_attr(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if clean.is_empty() {
        "active".into()
    } else {
        clean
    }
}

fn normalize_personal_status(item: &SnapshotWorkItem) -> (&'static str, bool, bool) {
    let archived_definition = item
        .definition_state
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("archived"));
    let lower = item.status.trim().to_ascii_lowercase();
    let archived = archived_definition || lower == "archived";
    match lower.as_str() {
        "planned" | "todo" => ("planned", archived, false),
        "draft" => ("draft", archived, false),
        "ready" => ("ready", archived, false),
        "in_progress" | "active" => ("in_progress", archived, false),
        "claimed" | "in_review" | "review" | "rework" => ("in_progress", archived, true),
        "blocked" => ("blocked", archived, false),
        "waiting" => ("waiting", archived, false),
        "completed" | "done" => ("completed", archived, false),
        "cancelled" | "canceled" => ("cancelled", archived, false),
        // A retired definition alone says nothing about completion. Only restore
        // the Personal outcome when its original baseline is present.
        "archived"
            if archived_definition
                && item.historical_origin.as_deref()
                    == Some(awr_source::PERSONAL_COMPLETED_ORIGIN) =>
        {
            ("completed", true, true)
        }
        _ => ("planned", archived, true),
    }
}

fn render_bundle(
    snapshot: &TeamExportSnapshot,
    source_mode: &str,
    workstream_filter: Option<&str>,
    exported_at_unix_ms: i64,
) -> CliResult<RenderedBundle> {
    let project_name = snapshot
        .project_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&snapshot.project_key)
        .to_owned();

    // 1. Sort goals deterministically and assign unique markdown-heading-v1 anchors.
    let mut goals = snapshot.goals.clone();
    goals.sort_by(|a, b| a.id.cmp(&b.id));
    let mut used_anchors = BTreeSet::new();
    let mut goal_key_map: BTreeMap<String, String> = BTreeMap::new();
    let mut goals_md = String::new();

    if goals.is_empty() {
        goals_md.push_str(&format!(
            "# {project_name} Goals {{#project-goals status=active}}\n\nNo goals were present in the exported Team snapshot.\n"
        ));
    } else {
        for (idx, g) in goals.iter().enumerate() {
            let base = sanitize_anchor(&g.id);
            let mut anchor = base.clone();
            let mut suffix = 2usize;
            while !used_anchors.insert(anchor.clone()) {
                anchor = format!("{base}-{suffix}");
                suffix += 1;
            }
            let canonical_goal_key = format!("GOALS.md#{anchor}");
            goal_key_map.insert(g.id.clone(), canonical_goal_key.clone());
            goal_key_map.insert(anchor.clone(), canonical_goal_key.clone());
            goal_key_map.insert(canonical_goal_key.clone(), canonical_goal_key);

            if idx > 0 {
                goals_md.push('\n');
            }
            let status_attr = sanitize_attr(&g.status);
            let priority_attr = g
                .priority
                .as_deref()
                .map(sanitize_attr)
                .map(|p| format!(" priority={p}"))
                .unwrap_or_default();
            goals_md.push_str(&format!(
                "# {} {{#{anchor} status={status_attr}{priority_attr}}}\n",
                g.title.trim()
            ));
            if let Some(summary) = g
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                goals_md.push('\n');
                goals_md.push_str(summary);
                goals_md.push('\n');
            }
            if !g.success_criteria.is_empty() {
                goals_md.push_str("\n**Success criteria:**\n\n");
                for criterion in &g.success_criteria {
                    let c = criterion.trim();
                    if !c.is_empty() {
                        goals_md.push_str(&format!("- {c}\n"));
                    }
                }
            }
        }
    }

    // 2. Sort work items deterministically and render standard yaml-ledger-v1 work-ledger.yaml.
    let mut works = snapshot.work_items.clone();
    works.sort_by(|a, b| a.id.cmp(&b.id));
    let mut dep_count = 0usize;
    let mut evidence_count = 0usize;
    let mut ledger_items = Vec::with_capacity(works.len());

    for w in &works {
        let (personal_status, archived, team_state_mapped) = normalize_personal_status(w);
        let mut mapped_goals = Vec::new();
        for g in &w.goals {
            let resolved = goal_key_map.get(g).cloned().unwrap_or_else(|| g.clone());
            if !mapped_goals.contains(&resolved) {
                mapped_goals.push(resolved);
            }
        }
        mapped_goals.sort();

        let mut deps: Vec<String> = w
            .depends_on
            .iter()
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty() && d != &w.id)
            .collect();
        deps.sort();
        deps.dedup();
        dep_count += deps.len();

        let mut seen_locators = BTreeSet::new();
        let mut evidence = Vec::new();
        for ev in &w.evidence {
            let loc = ev.locator.trim();
            if loc.is_empty() || !seen_locators.insert(loc.to_owned()) {
                continue;
            }
            evidence.push(LedgerEvidenceItem {
                locator: loc.to_owned(),
                summary: ev
                    .summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(
                        "Exported Team evidence summary; re-verify locally before completing work.",
                    )
                    .to_owned(),
            });
        }
        evidence_count += evidence.len();

        let summary = match (
            w.summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            team_state_mapped,
        ) {
            (Some(base), true) => {
                Some(format!("{base} [exported_team_state: {}]", w.status.trim()))
            }
            (Some(base), false) => Some(base.to_owned()),
            (None, true) => Some(format!("[exported_team_state: {}]", w.status.trim())),
            (None, false) => None,
        };

        ledger_items.push(LedgerWorkItem {
            id: w.id.clone(),
            title: w.title.trim().to_owned(),
            status: personal_status.to_owned(),
            archived,
            historical_origin: w.historical_origin.clone(),
            owner: w.owner.clone(),
            priority: w.priority.clone(),
            milestone: w.milestone.clone(),
            goals: mapped_goals,
            depends_on: deps,
            acceptance: w.acceptance.clone(),
            summary,
            next_action: w.next_action.clone(),
            blocker: w.blocker.clone(),
            evidence,
        });
    }

    let doc = LedgerDocument {
        schema_version: 1,
        project: LedgerProjectMeta {
            name: project_name.clone(),
            external_key: snapshot.project_key.clone(),
            authority_mode: "source_first",
        },
        work_items: ledger_items,
    };
    let work_ledger_yaml = serde_yaml_ng::to_string(&doc).map_err(|e| {
        Error::Storage(format!(
            "failed to serialize exported work-ledger.yaml: {e}"
        ))
    })?;

    // 3. Sort decisions deterministically and render DECISIONS.md.
    let mut decisions = snapshot.decisions.clone();
    decisions.sort_by(|a, b| a.id.cmp(&b.id));
    let mut decisions_md = format!("# {project_name} Decisions\n\n");
    decisions_md.push_str(&format!(
        "Audited Team export from `{}` (revision: `{}`, snapshot: `{}`).\n",
        snapshot.project_key,
        snapshot.project_revision.as_deref().unwrap_or("unknown"),
        snapshot.source_snapshot_id.as_deref().unwrap_or("unknown"),
    ));
    if decisions.is_empty() {
        decisions_md.push_str("\nNo Team decisions were recorded in the exported snapshot.\n");
    } else {
        for d in &decisions {
            let label = d.key.as_deref().unwrap_or(&d.id);
            decisions_md.push_str(&format!("\n## {label}: {}\n\n", d.question.trim()));
            decisions_md.push_str(&format!("- **Decision ID:** `{}`\n", d.id));
            decisions_md.push_str(&format!("- **State:** `{}`\n", d.state.trim()));
            if let Some(wid) = &d.work_id {
                let title_suffix = d
                    .work_title
                    .as_deref()
                    .map(|t| format!(" ({t})"))
                    .unwrap_or_default();
                decisions_md.push_str(&format!("- **Work:** `{wid}`{title_suffix}\n"));
            }
            if let Some(reply) = d.reply.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                decisions_md.push_str(&format!("- **Decision / Reply:** {reply}\n"));
            }
            if let Some(rat) = d
                .rationale
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                decisions_md.push_str(&format!("- **Rationale:** {rat}\n"));
            }
            if let Some(by) = &d.decided_by {
                decisions_md.push_str(&format!("- **Decided by:** {by}\n"));
            }
            if let Some(at) = &d.decided_at {
                decisions_md.push_str(&format!("- **Decided at:** {at}\n"));
            }
        }
    }

    // 4. Build SHA-256 manifest & provenance.json.
    let mut file_entries = vec![
        ExportedFileManifestEntry {
            path: "DECISIONS.md".into(),
            bytes: decisions_md.len(),
            sha256: sha256_hex(decisions_md.as_bytes()),
        },
        ExportedFileManifestEntry {
            path: "GOALS.md".into(),
            bytes: goals_md.len(),
            sha256: sha256_hex(goals_md.as_bytes()),
        },
        ExportedFileManifestEntry {
            path: "work-ledger.yaml".into(),
            bytes: work_ledger_yaml.len(),
            sha256: sha256_hex(work_ledger_yaml.as_bytes()),
        },
    ];
    file_entries.sort_by(|a, b| a.path.cmp(&b.path));
    let bundle_sha256 = sha256_hex(
        &serde_json::to_vec(&file_entries)
            .map_err(|e| Error::Storage(format!("manifest hash serialization failed: {e}")))?,
    );

    let counts = ExportCounts {
        workstreams: snapshot.workstreams.len(),
        goals: goals.len(),
        work_items: works.len(),
        dependencies: dep_count,
        decisions: decisions.len(),
        evidence_summaries: evidence_count,
    };

    let provenance_value = json!({
        "schema": EXPORT_SCHEMA_VERSION,
        "authority_notice": AUTHORITY_NOTICE,
        "split_brain_prohibited": true,
        "source_mode": source_mode,
        "source_project": {
            "project_key": snapshot.project_key,
            "project_name": project_name,
            "project_id": snapshot.project_id,
            "tenant_id": snapshot.tenant_id,
            "source_url": snapshot.source_url,
            "workstream_filter": workstream_filter,
        },
        "source_revision": {
            "project_revision": snapshot.project_revision,
            "source_snapshot_id": snapshot.source_snapshot_id,
            "coordinator_epoch": snapshot.coordinator_epoch,
        },
        "exported_at_unix_ms": exported_at_unix_ms,
        "counts": counts,
        "partial_sections": snapshot.partial_sections,
        "files": file_entries,
        "bundle_sha256": bundle_sha256,
    });
    let provenance_json = format!(
        "{}\n",
        serde_json::to_string_pretty(&provenance_value)
            .map_err(|e| Error::Storage(format!("provenance JSON serialization failed: {e}")))?
    );

    Ok(RenderedBundle {
        goals_md,
        work_ledger_yaml,
        decisions_md,
        provenance_json,
        provenance_value,
        counts,
        file_entries,
        bundle_sha256,
    })
}

fn write_bundle(output: &Path, rendered: &RenderedBundle) -> CliResult<()> {
    fs::create_dir_all(output).map_err(|e| {
        Error::Storage(format!(
            "failed to create export directory {}: {e}",
            output.display()
        ))
    })?;
    for (name, content) in [
        ("GOALS.md", rendered.goals_md.as_str()),
        ("work-ledger.yaml", rendered.work_ledger_yaml.as_str()),
        ("DECISIONS.md", rendered.decisions_md.as_str()),
        ("provenance.json", rendered.provenance_json.as_str()),
    ] {
        let target = output.join(name);
        fs::write(&target, content)
            .map_err(|e| Error::Storage(format!("failed to write {}: {e}", target.display())))?;
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn print_output(
    payload: &Value,
    snapshot: &TeamExportSnapshot,
    rendered: &RenderedBundle,
    output: &Path,
    applied: bool,
    json_output: bool,
) {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(payload).expect("export-personal json")
        );
        return;
    }
    if applied {
        println!(
            "Exported Personal AWR snapshot from Team project '{}' to {}",
            snapshot.project_key,
            output.display()
        );
    } else {
        println!(
            "Dry-run preview: export Team project '{}' to Personal AWR directory {}",
            snapshot.project_key,
            output.display()
        );
    }
    println!("  Notice:      {AUTHORITY_NOTICE}");
    println!(
        "  Revision:    project_revision={}, source_snapshot_id={}",
        snapshot.project_revision.as_deref().unwrap_or("unknown"),
        snapshot.source_snapshot_id.as_deref().unwrap_or("unknown"),
    );
    println!(
        "  Exported:    {} goal(s), {} work item(s), {} dependency edge(s), {} decision(s), {} evidence summary(s)",
        rendered.counts.goals,
        rendered.counts.work_items,
        rendered.counts.dependencies,
        rendered.counts.decisions,
        rendered.counts.evidence_summaries,
    );
    println!("  Bundle SHA:  {}", rendered.bundle_sha256);
    if !snapshot.partial_sections.is_empty() {
        println!("  Partial/filtered sections:");
        for note in &snapshot.partial_sections {
            println!("    - {}: {}", note.section, note.reason);
        }
    }
    if applied {
        println!(
            "  Next:        awr --project {} init --accept && awr --project {} status",
            output.display(),
            output.display()
        );
    } else {
        println!(
            "  Next:        Re-run with `--output {} --apply` to write GOALS.md, work-ledger.yaml, DECISIONS.md, and provenance.json.",
            output.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_snapshot() -> TeamExportSnapshot {
        TeamExportSnapshot {
            schema: SNAPSHOT_SCHEMA_VERSION.into(),
            project_key: "alpha".into(),
            project_name: Some("Alpha Service".into()),
            project_id: Some("PRJ-ALPHA".into()),
            tenant_id: Some("org-1".into()),
            source_url: Some("https://team.example/v1/projects/alpha/mcp?token=secret".into()),
            project_revision: Some("42".into()),
            source_snapshot_id: Some("snap-42".into()),
            coordinator_epoch: Some("3".into()),
            exported_at_unix_ms: Some(1_700_000_000_000),
            workstreams: vec![SnapshotWorkstream {
                id: "WS-1".into(),
                external_key: Some("main".into()),
                title: Some("Mainline".into()),
                state: Some("active".into()),
            }],
            goals: vec![SnapshotGoal {
                id: "G-1".into(),
                title: "Ship Alpha GA".into(),
                status: "active".into(),
                priority: Some("P0".into()),
                summary: Some("Deliver reliable Team export.".into()),
                success_criteria: vec!["Exported repo initializes cleanly".into()],
            }],
            work_items: vec![
                SnapshotWorkItem {
                    id: "W-1".into(),
                    work_id: Some("01W1".into()),
                    title: "Foundation API".into(),
                    status: "completed".into(),
                    definition_state: Some("active".into()),
                    historical_origin: None,
                    workstream: Some("main".into()),
                    owner: Some("alice".into()),
                    priority: Some("P0".into()),
                    milestone: None,
                    goals: vec!["G-1".into()],
                    depends_on: vec![],
                    acceptance: vec!["API tests pass".into()],
                    summary: Some("Completed in Team".into()),
                    next_action: None,
                    blocker: None,
                    evidence: vec![SnapshotEvidenceSummary {
                        locator: "reports/w1-tests.json".into(),
                        summary: Some("All 24 unit tests passed".into()),
                    }],
                },
                SnapshotWorkItem {
                    id: "W-2".into(),
                    work_id: Some("01W2".into()),
                    title: "Export CLI".into(),
                    status: "in_review".into(),
                    definition_state: Some("active".into()),
                    historical_origin: None,
                    workstream: Some("main".into()),
                    owner: Some("bob".into()),
                    priority: Some("P1".into()),
                    milestone: None,
                    goals: vec!["G-1".into()],
                    depends_on: vec!["W-1".into()],
                    acceptance: vec!["CLI passes integration suite".into()],
                    summary: None,
                    next_action: Some("Finish review checklist".into()),
                    blocker: None,
                    evidence: vec![],
                },
            ],
            decisions: vec![SnapshotDecision {
                id: "DEC-1".into(),
                key: Some("ADR-001".into()),
                work_id: Some("W-2".into()),
                work_title: Some("Export CLI".into()),
                state: "decided".into(),
                question: "Require explicit empty --output directory?".into(),
                reply: Some("Yes, to guarantee anti-split-brain isolation.".into()),
                rationale: Some("Prevents accidental dual authority.".into()),
                decided_by: Some("alice".into()),
                decided_at: Some("2026-12-20T00:00:00Z".into()),
            }],
            partial_sections: vec![],
        }
    }

    #[test]
    fn export_restores_only_recorded_personal_outcomes() {
        let mut snapshot = sample_snapshot();
        snapshot.work_items = [
            json!({"work_id":"A","state":"archived","definition_state":"archived",
                "historical_origin":"personal_completed_baseline_v2"}),
            json!({"work_id":"B","state":"cancelled","definition_state":"cancelled",
                "historical_origin":"personal_cancelled_baseline"}),
            json!({"work_id":"C","state":"archived","definition_state":"archived"}),
            json!({"work_id":"D","state":"cancelled","definition_state":"archived",
                "historical_origin":"personal_completed_baseline_v2"}),
            json!({"work_id":"E","definition_state":"archived",
                "historical_origin":"personal_archived_baseline"}),
            json!({"work_id":"F","definition_state":"enabled",
                "summary":{"runtime":{"value":"blocked"}}}),
            json!({"work_id":"G","state":"archived","definition_state":"archived",
                "historical_origin":"personal_done_baseline"}),
        ]
        .iter()
        .map(|item| parse_work_item_json(item, "main").unwrap())
        .collect();
        let bundle = render_bundle(&snapshot, "live", None, 1).unwrap();
        let doc: Value = serde_yaml_ng::from_str(&bundle.work_ledger_yaml).unwrap();
        let items = &doc["work_items"];
        assert_eq!(items[0]["status"], "completed");
        assert_eq!(items[0]["archived"], true);
        assert_eq!(
            items[0]["historical_origin"],
            "personal_completed_baseline_v2"
        );
        assert!(items[0].get("evidence").is_none());
        assert_eq!(items[1]["status"], "cancelled");
        assert_eq!(items[1]["historical_origin"], "personal_cancelled_baseline");
        for index in [2, 4, 6] {
            assert_eq!(items[index]["archived"], true);
            assert_ne!(items[index]["status"], "completed");
            assert_ne!(items[index]["status"], "cancelled");
        }
        assert_eq!(items[3]["status"], "cancelled");
        assert_eq!(items[5]["status"], "blocked");
    }

    #[test]
    fn dry_run_does_not_write_and_apply_writes_verified_bundle() {
        let root =
            TempDir(std::env::temp_dir().join(format!("awr-export-unit-{}", awr_core::Id::new())));
        fs::create_dir_all(&root.0).unwrap();
        let snap_path = root.0.join("snapshot.json");
        fs::write(
            &snap_path,
            serde_json::to_string_pretty(&sample_snapshot()).unwrap(),
        )
        .unwrap();
        let out_dir = root.0.join("exported-personal");

        // Dry-run must not create out_dir.
        run(
            &root.0,
            &ExportPersonalArgs {
                output: out_dir.clone(),
                dry_run: true,
                apply: false,
                from_snapshot: Some(snap_path.clone()),
                remote: None,
                workstream: None,
            },
            true,
        )
        .unwrap();
        assert!(!out_dir.exists());

        // Apply writes all 4 expected files with valid SHA-256 digests.
        run(
            &root.0,
            &ExportPersonalArgs {
                output: out_dir.clone(),
                dry_run: false,
                apply: true,
                from_snapshot: Some(snap_path),
                remote: None,
                workstream: None,
            },
            true,
        )
        .unwrap();
        assert!(out_dir.join("GOALS.md").is_file());
        assert!(out_dir.join("work-ledger.yaml").is_file());
        assert!(out_dir.join("DECISIONS.md").is_file());
        assert!(out_dir.join("provenance.json").is_file());

        let prov: Value =
            serde_json::from_str(&fs::read_to_string(out_dir.join("provenance.json")).unwrap())
                .unwrap();
        assert_eq!(prov["schema"], EXPORT_SCHEMA_VERSION);
        assert_eq!(prov["split_brain_prohibited"], true);
        assert_eq!(prov["source_revision"]["project_revision"], "42");
        assert_eq!(prov["source_revision"]["source_snapshot_id"], "snap-42");
        // Token query parameter must be stripped from source_url.
        assert_eq!(
            prov["source_project"]["source_url"],
            "https://team.example/v1/projects/alpha/mcp"
        );
        for file in prov["files"].as_array().unwrap() {
            let rel = file["path"].as_str().unwrap();
            let expected = file["sha256"].as_str().unwrap();
            let bytes = fs::read(out_dir.join(rel)).unwrap();
            assert_eq!(sha256_hex(&bytes), expected, "checksum mismatch for {rel}");
        }
    }

    #[test]
    fn refuses_nonempty_output_and_team_bound_inplace_export() {
        let root =
            TempDir(std::env::temp_dir().join(format!("awr-export-guard-{}", awr_core::Id::new())));
        fs::create_dir_all(root.0.join(".awr")).unwrap();
        fs::write(root.0.join(".awr/team-binding.json"), "{}").unwrap();
        let snap_path = root.0.join("snapshot.json");
        fs::write(
            &snap_path,
            serde_json::to_string_pretty(&sample_snapshot()).unwrap(),
        )
        .unwrap();

        // Refuses in-place export over Team-bound workspace.
        let err = run(
            &root.0,
            &ExportPersonalArgs {
                output: root.0.clone(),
                dry_run: true,
                apply: false,
                from_snapshot: Some(snap_path.clone()),
                remote: None,
                workstream: None,
            },
            true,
        );
        assert!(err.is_err());

        // Refuses non-empty output directory.
        let non_empty = root.0.join("existing");
        fs::create_dir_all(&non_empty).unwrap();
        fs::write(non_empty.join("README.md"), "existing\n").unwrap();
        let err = run(
            &root.0,
            &ExportPersonalArgs {
                output: non_empty,
                dry_run: false,
                apply: true,
                from_snapshot: Some(snap_path),
                remote: None,
                workstream: None,
            },
            true,
        );
        assert!(err.is_err());
    }
}
