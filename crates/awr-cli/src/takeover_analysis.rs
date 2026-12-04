//! Deterministic multi-source project analysis and provenance verification for Takeover v2.
//!
//! Produces a bounded, secret-redacted `analysis-report.json` with stable `F-*` evidence IDs:
//! - `F-GIT-*`: Git evolution clusters, tags/releases, local branches (mainline vs active/stale sidelines),
//!   and working-tree uncommitted changes (runs in `replay` mode; skipped in `fresh` mode).
//! - `F-CODE-MOD-*` / `F-CODE-WIP-*`: Manifest-backed module inventory, per-module test discovery,
//!   and explicit unfinished markers (`TODO`, `FIXME`, `unimplemented!`, `todo!`) with `path:line` provenance
//!   (runs in both `replay` and `fresh` modes).
//! - `F-DOC-*`: Authority-ranked document intent extraction from `README*`, `CHANGELOG*`, `AGENTS.md`,
//!   `CLAUDE.md`, and `docs/**/*.md` with `path:line` provenance (runs in both modes).
//! - `F-SESS-*`: Opt-in historical agent session signal harvester (`--include-sessions` in `replay` mode only),
//!   extracting bounded structured signals with sensitive-text redaction and never copying raw transcripts.
//! - `verify_provenance_refs`: Deterministic check that flags generated goals/work items without valid
//!   `F-*` evidence references as `needs_owner_confirmation`.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const ANALYSIS_SCHEMA_VERSION: u64 = 1;
const MAX_TAGS: usize = 50;
const MAX_BRANCHES: usize = 100;
const MAX_WORKING_TREE_CHANGES: usize = 100;
const MAX_GIT_CLUSTERS: usize = 32;
const MAX_CLUSTER_TITLES: usize = 5;
const MAX_SOURCE_FILES_SCANNED: usize = 500;
const MAX_SOURCE_FILE_BYTES: u64 = 256 * 1024;
const MAX_WIP_MARKERS: usize = 100;
const MAX_MODULE_TEST_FILES: usize = 20;
const MAX_DOC_FILES: usize = 64;
const MAX_DOC_FILE_BYTES: u64 = 256 * 1024;
const MAX_DOC_ITEMS: usize = 120;
const MAX_SESSION_FILES: usize = 32;
const MAX_SESSION_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SESSION_SIGNALS: usize = 100;
const MAX_REQUEST_INDEX_ENTRIES: usize = 120;
const STALE_BRANCH_DAYS: i64 = 30;

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".awr",
    ".local",
    "target",
    "node_modules",
    "dist",
    "build",
    "vendor",
    "venv",
    ".venv",
    "__pycache__",
];

const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "java", "kt", "swift", "c", "cc",
    "cpp", "h", "hpp", "rb", "php", "sh", "bash", "zsh",
];

const GROUP_PREFIX_DIRS: &[&str] = &[
    "crates", "packages", "apps", "services", "libs", "tools", "modules", "plugins",
];

/// Explicit takeover mode controlling whether historical Git/session signals are replayed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TakeoverMode {
    /// Full historical reconstruction: Git evolution clustering + code topology + docs intent + optional sessions.
    #[default]
    Replay,
    /// Clean working-tree baseline: skip Git commit history and session replay; analyze current code topology + key docs only.
    Fresh,
}

impl TakeoverMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replay => "replay",
            Self::Fresh => "fresh",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnalysisOptions {
    pub mode: TakeoverMode,
    pub include_sessions: bool,
    pub session_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisReport {
    pub schema_version: u64,
    pub document: String,
    pub mode: TakeoverMode,
    pub history_replayed: bool,
    pub sessions_included: bool,
    pub git: GitEvolutionSummary,
    pub code: CodeTopologySummary,
    pub docs: DocIntentSummary,
    pub sessions: SessionHarvestSummary,
    pub evidence_index: Vec<EvidenceEntry>,
    pub evidence_counts: EvidenceCounts,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvidenceCounts {
    pub git: usize,
    pub code_modules: usize,
    pub code_wip: usize,
    pub docs: usize,
    pub sessions: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceEntry {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub provenance: Option<String>,
    pub label: Option<String>,
    pub withheld: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitEvolutionSummary {
    pub is_git_repository: bool,
    pub history_replayed: bool,
    pub tags: Vec<GitTagEntry>,
    pub branches: Vec<GitBranchEntry>,
    pub working_tree_changes: Vec<WorkingTreeChange>,
    pub git_clusters: Vec<GitCluster>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitTagEntry {
    pub id: String,
    pub name: Option<String>,
    pub oid: String,
    pub created_at: Option<String>,
    pub withheld: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitBranchEntry {
    pub id: String,
    pub name: Option<String>,
    pub oid: String,
    pub current: bool,
    pub merged_into_head: Option<bool>,
    pub committed_at: Option<String>,
    pub classification: String,
    pub withheld: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkingTreeChange {
    pub id: String,
    pub status: String,
    pub path: Option<String>,
    pub withheld: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCluster {
    pub id: String,
    pub prefix: String,
    pub commit_count: usize,
    pub first_authored_at: Option<String>,
    pub last_authored_at: Option<String>,
    pub recent_titles: Vec<String>,
    pub role: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CodeTopologySummary {
    pub modules: Vec<CodeModule>,
    pub wip_markers: Vec<CodeWipMarker>,
    pub source_files_scanned: usize,
    pub source_scan_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModule {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub manifest_path: String,
    pub root_dir: String,
    pub scripts: Vec<String>,
    pub test_files: Vec<String>,
    pub test_file_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeWipMarker {
    pub id: String,
    pub marker: String,
    pub path: Option<String>,
    pub line: usize,
    pub provenance: Option<String>,
    pub snippet: Option<String>,
    pub withheld: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocIntentSummary {
    pub files_scanned: usize,
    pub items: Vec<DocIntentItem>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocIntentItem {
    pub id: String,
    pub path: Option<String>,
    pub line: usize,
    pub provenance: Option<String>,
    pub authority: String,
    pub kind: String,
    pub text: Option<String>,
    pub withheld: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionHarvestSummary {
    pub enabled: bool,
    pub directories_scanned: Vec<String>,
    pub files_scanned: usize,
    pub signals: Vec<SessionSignal>,
    pub redacted_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSignal {
    pub id: String,
    pub kind: String,
    pub session_file: String,
    pub entry_index: usize,
    pub text: Option<String>,
    pub withheld: bool,
    pub redacted_category: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvenanceReport {
    pub checked_items: usize,
    pub grounded_count: usize,
    pub needs_owner_confirmation_count: usize,
    pub items: Vec<ProvenanceItemCheck>,
    pub needs_owner_confirmation: Vec<ProvenanceItemCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvenanceItemCheck {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    pub source_file: String,
    pub grounded: bool,
    pub status: String,
    pub reason: Option<String>,
    pub valid_refs: Vec<String>,
    pub invalid_refs: Vec<String>,
}

fn stable_evidence_id(prefix: &str, identity: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(identity.as_bytes()));
    format!("F-{prefix}-{}", &digest[..12])
}

fn redact_text(text: &str, max_chars: usize) -> (Option<String>, bool, Option<String>) {
    let trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.is_empty() {
        return (None, false, None);
    }
    if let Some(category) = awr_core::sensitive_text_category(&trimmed) {
        return (
            None,
            true,
            Some(format!("{category:?}").to_ascii_lowercase()),
        );
    }
    let clipped: String = trimmed.chars().take(max_chars).collect();
    (Some(clipped), false, None)
}

fn redact_path(path: &str) -> (Option<String>, bool) {
    if awr_core::sensitive_text_category(path).is_some() {
        (None, true)
    } else {
        (Some(path.to_string()), false)
    }
}

fn git_cmd(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    git_cmd(root, args).map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
}

fn parse_unix_timestamp_from_iso(iso: &str) -> Option<i64> {
    // Minimal deterministic YYYY-MM-DD day-count parser (sufficient for 30-day staleness).
    let date = iso.split('T').next()?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(year * 365 + month * 30 + day)
}

fn path_cluster_prefix(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [] | [_] => "(root)".to_string(),
        [first, second, ..] if GROUP_PREFIX_DIRS.contains(first) => format!("{first}/{second}"),
        [first, ..] => (*first).to_string(),
    }
}

fn collect_git_evolution(
    root: &Path,
    facts: Option<&Value>,
    mode: TakeoverMode,
) -> GitEvolutionSummary {
    let is_git = git_text(root, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true");
    if mode == TakeoverMode::Fresh || !is_git {
        return GitEvolutionSummary {
            is_git_repository: is_git,
            history_replayed: false,
            ..GitEvolutionSummary::default()
        };
    }

    let head_oid = git_text(root, &["rev-parse", "--verify", "HEAD"]);
    let head_date_days = git_text(root, &["show", "-s", "--format=%cI", "HEAD"])
        .as_deref()
        .and_then(parse_unix_timestamp_from_iso);

    // 1. Tags / releases
    let mut tags = Vec::new();
    if let Some(raw) = git_cmd(
        root,
        &[
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:short)%00%(objectname:short)%00%(creatordate:iso-strict)",
            "refs/tags",
        ],
    ) {
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines().filter(|l| !l.is_empty()).take(MAX_TAGS) {
            let parts: Vec<&str> = line.split('\0').collect();
            if parts.len() != 3 {
                continue;
            }
            let (name, withheld) = redact_path(parts[0]);
            let created_at = (!parts[2].is_empty()).then(|| parts[2].to_string());
            tags.push(GitTagEntry {
                id: stable_evidence_id("GIT-TAG", parts[0]),
                name,
                oid: parts[1].to_string(),
                created_at,
                withheld,
            });
        }
    }

    // 2. Local branches + unmerged classification
    let unmerged: BTreeSet<String> = if let Some(head) = head_oid.as_deref() {
        let selector = format!("--no-merged={head}");
        git_cmd(
            root,
            &[
                "for-each-ref",
                "--format=%(refname:short)",
                &selector,
                "refs/heads",
            ],
        )
        .map(|raw| {
            String::from_utf8_lossy(&raw)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
    } else {
        BTreeSet::new()
    };

    let mut branches = Vec::new();
    if let Some(raw) = git_cmd(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)%00%(objectname:short)%00%(HEAD)%00%(committerdate:iso-strict)",
            "refs/heads",
        ],
    ) {
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines().filter(|l| !l.is_empty()).take(MAX_BRANCHES) {
            let parts: Vec<&str> = line.split('\0').collect();
            if parts.len() != 4 {
                continue;
            }
            let raw_name = parts[0];
            let current = parts[2] == "*";
            let committed_at = (!parts[3].is_empty()).then(|| parts[3].to_string());
            let merged_into_head = head_oid.as_ref().map(|_| !unmerged.contains(raw_name));
            let classification = if current || merged_into_head == Some(true) {
                "mainline".to_string()
            } else {
                let stale = match (
                    head_date_days,
                    committed_at
                        .as_deref()
                        .and_then(parse_unix_timestamp_from_iso),
                ) {
                    (Some(head_d), Some(branch_d)) => {
                        head_d.saturating_sub(branch_d) > STALE_BRANCH_DAYS
                    }
                    _ => false,
                };
                if stale {
                    "stale_sideline".to_string()
                } else {
                    "active_sideline".to_string()
                }
            };
            let (name, withheld) = redact_path(raw_name);
            branches.push(GitBranchEntry {
                id: stable_evidence_id("GIT-BRANCH", raw_name),
                name,
                oid: parts[1].to_string(),
                current,
                merged_into_head,
                committed_at,
                classification,
                withheld,
            });
        }
    }

    // 3. Working-tree uncommitted changes (`git status --porcelain`)
    let mut working_tree_changes = Vec::new();
    if let Some(raw) = git_cmd(root, &["status", "--porcelain=v1", "-z"]) {
        let mut entries = raw.split(|b| *b == 0).filter(|s| !s.is_empty());
        while let Some(entry) = entries.next() {
            if working_tree_changes.len() >= MAX_WORKING_TREE_CHANGES {
                break;
            }
            let text = String::from_utf8_lossy(entry);
            if text.len() < 4 {
                continue;
            }
            let status = text[..2].trim().to_string();
            let raw_path = text[3..].to_string();
            // Rename/copy entries in `-z` format have a second NUL-terminated source path.
            if text.as_bytes()[0] == b'R' || text.as_bytes()[0] == b'C' {
                let _ = entries.next();
            }
            let (path, withheld) = redact_path(&raw_path);
            working_tree_changes.push(WorkingTreeChange {
                id: stable_evidence_id("GIT-WIP", &format!("{status}:{raw_path}")),
                status,
                path,
                withheld,
            });
        }
    }

    // 4. Commit history clustering by top-level module/directory prefix + recency
    let mut cluster_map: BTreeMap<String, ClusterAccum> = BTreeMap::new();
    let commits = facts
        .and_then(|f| f["commits"].as_array())
        .cloned()
        .unwrap_or_default();
    let total_commits = commits.len();
    for commit in &commits {
        let authored_at = commit["authored_at"].as_str().map(String::from);
        let title = commit["title"].as_str().unwrap_or_default();
        let (safe_title, _, _) = redact_text(title, 120);

        let mut prefixes = BTreeSet::new();
        if let Some(samples) = commit["paths"]["sample"].as_array() {
            for sample in samples {
                if let Some(path) = sample["path"].as_str() {
                    prefixes.insert(path_cluster_prefix(path));
                }
            }
        }
        if prefixes.is_empty() {
            prefixes.insert("(root)".to_string());
        }

        for prefix in prefixes {
            let acc = cluster_map.entry(prefix).or_default();
            acc.commit_count += 1;
            if let Some(ts) = authored_at.as_deref() {
                if acc.first_authored_at.as_deref().is_none_or(|cur| ts < cur) {
                    acc.first_authored_at = Some(ts.to_string());
                }
                if acc.last_authored_at.as_deref().is_none_or(|cur| ts > cur) {
                    acc.last_authored_at = Some(ts.to_string());
                }
            }
            if let Some(t) = safe_title.as_ref() {
                acc.titles
                    .push((authored_at.clone().unwrap_or_default(), t.clone()));
            }
        }
    }

    let mut git_clusters: Vec<GitCluster> = cluster_map
        .into_iter()
        .map(|(prefix, mut acc)| {
            acc.titles
                .sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let mut recent_titles = Vec::new();
            for (_, title) in acc.titles {
                if !recent_titles.contains(&title) {
                    recent_titles.push(title);
                    if recent_titles.len() >= MAX_CLUSTER_TITLES {
                        break;
                    }
                }
            }
            let role = if total_commits > 0 && acc.commit_count.saturating_mul(4) >= total_commits {
                "mainline".to_string()
            } else {
                "sideline".to_string()
            };
            GitCluster {
                id: stable_evidence_id("GIT-CLUSTER", &prefix),
                prefix,
                commit_count: acc.commit_count,
                first_authored_at: acc.first_authored_at,
                last_authored_at: acc.last_authored_at,
                recent_titles,
                role,
            }
        })
        .collect();

    git_clusters.sort_by(|a, b| {
        b.commit_count
            .cmp(&a.commit_count)
            .then_with(|| a.prefix.cmp(&b.prefix))
    });
    git_clusters.truncate(MAX_GIT_CLUSTERS);
    if !git_clusters.is_empty() && !git_clusters.iter().any(|c| c.role == "mainline") {
        git_clusters[0].role = "mainline".to_string();
    }

    GitEvolutionSummary {
        is_git_repository: true,
        history_replayed: true,
        tags,
        branches,
        working_tree_changes,
        git_clusters,
    }
}

#[derive(Default)]
struct ClusterAccum {
    commit_count: usize,
    first_authored_at: Option<String>,
    last_authored_at: Option<String>,
    titles: Vec<(String, String)>,
}

// --- Code Topology & Completeness Analyzer ------------------------------------------------------------------

fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name) || (name.starts_with('.') && name != ".github")
}

fn walk_project_files(root: &Path, max_files: usize) -> (Vec<String>, bool) {
    fn walk(
        root: &Path,
        dir: &Path,
        out: &mut Vec<String>,
        max_files: usize,
        truncated: &mut bool,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.filter_map(std::result::Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if out.len() >= max_files {
                *truncated = true;
                return;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if ft.is_dir() {
                if should_skip_dir(&name) {
                    continue;
                }
                walk(root, &path, out, max_files, truncated);
            } else if ft.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(rel);
            }
        }
    }

    let mut out = Vec::new();
    let mut truncated = false;
    walk(root, root, &mut out, max_files, &mut truncated);
    (out, truncated)
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(max_bytes)
        .read_to_end(&mut bytes)
        .ok()?;
    String::from_utf8(bytes).ok()
}

fn is_test_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains("/__tests__/")
        || name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
}

fn dir_of(rel: &str) -> String {
    match rel.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => ".".to_string(),
    }
}

fn file_belongs_to_dir(file: &str, root_dir: &str) -> bool {
    if root_dir == "." || root_dir.is_empty() {
        true
    } else {
        file.starts_with(&format!("{root_dir}/"))
    }
}

fn is_source_file(rel: &str) -> bool {
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    ext.as_deref()
        .is_some_and(|e| SOURCE_EXTENSIONS.contains(&e))
}

fn detect_wip_marker(line: &str) -> Option<&'static str> {
    if line.contains("unimplemented!(") {
        return Some("unimplemented!");
    }
    if line.contains("todo!(") {
        return Some("todo!");
    }
    for (marker, bytes) in [("FIXME", b"FIXME".as_slice()), ("TODO", b"TODO".as_slice())] {
        let hay = line.as_bytes();
        let mut start = 0;
        while let Some(pos) = line[start..].find(marker) {
            let abs = start + pos;
            let before_ok =
                abs == 0 || !hay[abs - 1].is_ascii_alphanumeric() && hay[abs - 1] != b'_';
            let after = abs + bytes.len();
            let after_ok = after >= hay.len()
                || matches!(hay[after], b':' | b'(' | b' ' | b'\t' | b'-' | b']');
            if before_ok && after_ok {
                return Some(marker);
            }
            start = after;
        }
    }
    None
}

fn collect_code_topology(root: &Path) -> CodeTopologySummary {
    let (all_files, _) = walk_project_files(root, 4000);
    let mut modules: Vec<CodeModule> = Vec::new();
    let mut seen_module_keys: BTreeSet<String> = BTreeSet::new();

    for rel in &all_files {
        let file_name = rel.rsplit('/').next().unwrap_or(rel);
        let full = root.join(rel);
        let root_dir = dir_of(rel);

        match file_name {
            "Cargo.toml" => {
                if let Some(content) = read_bounded_utf8(&full, MAX_SOURCE_FILE_BYTES)
                    && let Ok(parsed) = toml::from_str::<toml::Value>(&content)
                {
                    if let Some(pkg_name) = parsed
                        .get("package")
                        .and_then(|p| p.get("name"))
                        .and_then(|n| n.as_str())
                    {
                        let key = format!("rust_crate:{rel}:{pkg_name}");
                        if seen_module_keys.insert(key.clone()) {
                            modules.push(CodeModule {
                                id: stable_evidence_id("CODE-MOD", &key),
                                name: pkg_name.to_string(),
                                kind: "rust_crate".to_string(),
                                manifest_path: rel.clone(),
                                root_dir: root_dir.clone(),
                                scripts: Vec::new(),
                                test_files: Vec::new(),
                                test_file_count: 0,
                            });
                        }
                    }
                    if let Some(members) = parsed
                        .get("workspace")
                        .and_then(|w| w.get("members"))
                        .and_then(|m| m.as_array())
                    {
                        let key = format!("rust_workspace:{rel}");
                        if seen_module_keys.insert(key.clone()) {
                            let member_names: Vec<String> = members
                                .iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect();
                            modules.push(CodeModule {
                                id: stable_evidence_id("CODE-MOD", &key),
                                name: format!(
                                    "workspace ({} member pattern(s))",
                                    member_names.len()
                                ),
                                kind: "rust_workspace".to_string(),
                                manifest_path: rel.clone(),
                                root_dir: root_dir.clone(),
                                scripts: member_names,
                                test_files: Vec::new(),
                                test_file_count: 0,
                            });
                        }
                    }
                }
            }
            "package.json" => {
                if let Some(content) = read_bounded_utf8(&full, MAX_SOURCE_FILE_BYTES)
                    && let Ok(parsed) = serde_json::from_str::<Value>(&content)
                {
                    let name = parsed["name"]
                        .as_str()
                        .unwrap_or(if root_dir == "." {
                            "root-package"
                        } else {
                            &root_dir
                        })
                        .to_string();
                    let scripts: Vec<String> = parsed["scripts"]
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_default();
                    let key = format!("node_package:{rel}:{name}");
                    if seen_module_keys.insert(key.clone()) {
                        modules.push(CodeModule {
                            id: stable_evidence_id("CODE-MOD", &key),
                            name,
                            kind: "node_package".to_string(),
                            manifest_path: rel.clone(),
                            root_dir: root_dir.clone(),
                            scripts,
                            test_files: Vec::new(),
                            test_file_count: 0,
                        });
                    }
                }
            }
            "pyproject.toml" => {
                if let Some(content) = read_bounded_utf8(&full, MAX_SOURCE_FILE_BYTES)
                    && let Ok(parsed) = toml::from_str::<toml::Value>(&content)
                {
                    let name = parsed
                        .get("project")
                        .and_then(|p| p.get("name"))
                        .and_then(|n| n.as_str())
                        .or_else(|| {
                            parsed
                                .get("tool")
                                .and_then(|t| t.get("poetry"))
                                .and_then(|p| p.get("name"))
                                .and_then(|n| n.as_str())
                        })
                        .unwrap_or("python-project")
                        .to_string();
                    let key = format!("python_package:{rel}:{name}");
                    if seen_module_keys.insert(key.clone()) {
                        modules.push(CodeModule {
                            id: stable_evidence_id("CODE-MOD", &key),
                            name,
                            kind: "python_package".to_string(),
                            manifest_path: rel.clone(),
                            root_dir: root_dir.clone(),
                            scripts: Vec::new(),
                            test_files: Vec::new(),
                            test_file_count: 0,
                        });
                    }
                }
            }
            "go.mod" => {
                if let Some(content) = read_bounded_utf8(&full, MAX_SOURCE_FILE_BYTES) {
                    let name = content
                        .lines()
                        .find_map(|line| {
                            line.trim()
                                .strip_prefix("module ")
                                .map(|rest| rest.trim().to_string())
                        })
                        .unwrap_or_else(|| "go-module".to_string());
                    let key = format!("go_module:{rel}:{name}");
                    if seen_module_keys.insert(key.clone()) {
                        modules.push(CodeModule {
                            id: stable_evidence_id("CODE-MOD", &key),
                            name,
                            kind: "go_module".to_string(),
                            manifest_path: rel.clone(),
                            root_dir: root_dir.clone(),
                            scripts: Vec::new(),
                            test_files: Vec::new(),
                            test_file_count: 0,
                        });
                    }
                }
            }
            "docker-compose.yml" | "docker-compose.yaml" => {
                if let Some(content) = read_bounded_utf8(&full, MAX_SOURCE_FILE_BYTES)
                    && let Ok(parsed) = serde_yaml_ng::from_str::<Value>(&content)
                    && let Some(services) = parsed["services"].as_object()
                {
                    for service_name in services.keys() {
                        let key = format!("docker_service:{rel}:{service_name}");
                        if seen_module_keys.insert(key.clone()) {
                            modules.push(CodeModule {
                                id: stable_evidence_id("CODE-MOD", &key),
                                name: service_name.clone(),
                                kind: "docker_service".to_string(),
                                manifest_path: rel.clone(),
                                root_dir: root_dir.clone(),
                                scripts: Vec::new(),
                                test_files: Vec::new(),
                                test_file_count: 0,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Attach test files per module
    let all_tests: Vec<&String> = all_files.iter().filter(|f| is_test_file(f)).collect();
    for module in &mut modules {
        let matched: Vec<String> = all_tests
            .iter()
            .filter(|f| file_belongs_to_dir(f, &module.root_dir))
            .map(|f| (*f).clone())
            .collect();
        module.test_file_count = matched.len();
        module.test_files = matched.into_iter().take(MAX_MODULE_TEST_FILES).collect();
    }
    modules.sort_by(|a, b| {
        a.manifest_path
            .cmp(&b.manifest_path)
            .then_with(|| a.name.cmp(&b.name))
    });

    // Scan source files for explicit WIP markers
    let mut wip_markers = Vec::new();
    let mut source_files_scanned = 0;
    let mut source_scan_truncated = false;
    for rel in &all_files {
        if !is_source_file(rel) {
            continue;
        }
        if source_files_scanned >= MAX_SOURCE_FILES_SCANNED {
            source_scan_truncated = true;
            break;
        }
        source_files_scanned += 1;
        let Some(content) = read_bounded_utf8(&root.join(rel), MAX_SOURCE_FILE_BYTES) else {
            continue;
        };
        let (safe_path, path_withheld) = redact_path(rel);
        for (idx, line) in content.lines().enumerate() {
            if wip_markers.len() >= MAX_WIP_MARKERS {
                source_scan_truncated = true;
                break;
            }
            let Some(marker) = detect_wip_marker(line) else {
                continue;
            };
            let line_no = idx + 1;
            let (snippet, snippet_withheld, _) = redact_text(line, 160);
            let withheld = path_withheld || snippet_withheld;
            let provenance = safe_path.as_ref().map(|p| format!("{p}:{line_no}"));
            wip_markers.push(CodeWipMarker {
                id: stable_evidence_id("CODE-WIP", &format!("{rel}:{line_no}:{marker}")),
                marker: marker.to_string(),
                path: safe_path.clone(),
                line: line_no,
                provenance,
                snippet: if withheld { None } else { snippet },
                withheld,
            });
        }
        if wip_markers.len() >= MAX_WIP_MARKERS {
            break;
        }
    }

    CodeTopologySummary {
        modules,
        wip_markers,
        source_files_scanned,
        source_scan_truncated,
    }
}

// --- Document Intent Extractor ------------------------------------------------------------------------------

fn doc_authority_rank(rel: &str) -> Option<(u8, &'static str)> {
    let lower = rel.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let is_root = !lower.contains('/');
    if is_root
        && (name.starts_with("readme")
            || name.starts_with("changelog")
            || matches!(name, "agents.md" | "claude.md"))
    {
        return Some((1, "high"));
    }
    if lower.starts_with("docs/") && lower.ends_with(".md") {
        if lower.contains("/adr") || lower.contains("/decisions/") || name.starts_with("adr") {
            return Some((1, "high"));
        }
        if lower.contains("/design/")
            || lower.contains("/architecture/")
            || lower.contains("/rfcs/")
            || lower.contains("/specs/")
        {
            return Some((2, "medium"));
        }
        return Some((3, "standard"));
    }
    None
}

fn classify_section_intent(heading_lower: &str) -> &'static str {
    if heading_lower.contains("non-goal")
        || heading_lower.contains("non goal")
        || heading_lower.contains("out of scope")
    {
        "non_goal"
    } else if heading_lower.contains("decision") || heading_lower.contains("adr") {
        "decision"
    } else if heading_lower.contains("goal")
        || heading_lower.contains("objective")
        || heading_lower.contains("roadmap")
        || heading_lower.contains("milestone")
        || heading_lower.contains("scope")
    {
        "goal"
    } else {
        "heading"
    }
}

fn collect_doc_intent(root: &Path) -> DocIntentSummary {
    let (all_files, _) = walk_project_files(root, 4000);
    let mut ranked: Vec<(u8, &'static str, String)> = all_files
        .into_iter()
        .filter_map(|rel| doc_authority_rank(&rel).map(|(rank, auth)| (rank, auth, rel)))
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

    let mut items = Vec::new();
    let mut files_scanned = 0;
    let mut truncated = ranked.len() > MAX_DOC_FILES;

    for (_, authority, rel) in ranked.into_iter().take(MAX_DOC_FILES) {
        let Some(content) = read_bounded_utf8(&root.join(&rel), MAX_DOC_FILE_BYTES) else {
            continue;
        };
        files_scanned += 1;
        let (safe_path, path_withheld) = redact_path(&rel);
        let mut current_section_kind = "heading";
        for (idx, raw_line) in content.lines().enumerate() {
            if items.len() >= MAX_DOC_ITEMS {
                truncated = true;
                break;
            }
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let line_no = idx + 1;
            let (item_kind, body) = if trimmed.starts_with('#') {
                let heading_text = trimmed.trim_start_matches('#').trim();
                if heading_text.is_empty() {
                    continue;
                }
                let kind = classify_section_intent(&heading_text.to_ascii_lowercase());
                current_section_kind = kind;
                (kind, heading_text)
            } else if current_section_kind != "heading"
                && (trimmed.starts_with("- ") || trimmed.starts_with("* "))
            {
                (current_section_kind, trimmed[2..].trim())
            } else {
                continue;
            };

            let (safe_text, text_withheld, _) = redact_text(body, 200);
            let withheld = path_withheld || text_withheld;
            let provenance = safe_path.as_ref().map(|p| format!("{p}:{line_no}"));
            items.push(DocIntentItem {
                id: stable_evidence_id("DOC", &format!("{rel}:{line_no}:{item_kind}")),
                path: safe_path.clone(),
                line: line_no,
                provenance,
                authority: authority.to_string(),
                kind: item_kind.to_string(),
                text: if withheld { None } else { safe_text },
                withheld,
            });
        }
        if items.len() >= MAX_DOC_ITEMS {
            break;
        }
    }

    DocIntentSummary {
        files_scanned,
        items,
        truncated,
    }
}

// --- Opt-in Historical Session Harvester --------------------------------------------------------------------

fn discover_host_session_dirs(root: &Path) -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let encoded = canonical.to_string_lossy().replace(['/', '\\', ' '], "-");
    let mut dirs = Vec::new();
    let claude_proj = home.join(".claude").join("projects").join(&encoded);
    if claude_proj.is_dir() {
        dirs.push(claude_proj);
    }
    dirs
}

fn extract_signal_from_json_entry(
    entry: &Value,
    file_label: &str,
    entry_index: usize,
    out: &mut Vec<SessionSignal>,
    redacted_count: &mut usize,
) {
    let mut push_signal = |kind: &str, raw_text: &str| {
        if out.len() >= MAX_SESSION_SIGNALS {
            return;
        }
        let (safe_text, withheld, category) = redact_text(raw_text, 200);
        if safe_text.is_none() && !withheld {
            return;
        }
        if withheld {
            *redacted_count += 1;
        }
        out.push(SessionSignal {
            id: stable_evidence_id("SESS", &format!("{file_label}:{entry_index}:{kind}")),
            kind: kind.to_string(),
            session_file: file_label.to_string(),
            entry_index,
            text: safe_text,
            withheld,
            redacted_category: category,
        });
    };

    // Structured fields (custom or generic session formats)
    for key in ["goal", "user_goal", "prompt", "task"] {
        if let Some(s) = entry.get(key).and_then(Value::as_str) {
            push_signal("user_goal", s);
        }
    }
    for key in [
        "outcome",
        "final_outcome",
        "summary",
        "result",
        "final_answer",
    ] {
        if let Some(s) = entry.get(key).and_then(Value::as_str) {
            push_signal("final_outcome", s);
        }
    }
    for key in ["error", "blocker", "next_action", "open_loop"] {
        if let Some(s) = entry.get(key).and_then(Value::as_str) {
            push_signal("open_loop", s);
        }
    }
    if let Some(loops) = entry.get("open_loops").and_then(Value::as_array) {
        for item in loops.iter().take(5) {
            if let Some(s) = item.as_str() {
                push_signal("open_loop", s);
            }
        }
    }

    // Role-based transcript entries (e.g. Claude / OpenAI / Codex JSONL)
    let role = entry
        .get("role")
        .or_else(|| entry.get("type"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let content = entry
        .get("content")
        .or_else(|| entry.get("message").and_then(|m| m.get("content")))
        .or_else(|| entry.get("text"));
    let text_body = match content {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let joined: Vec<&str> = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            (!joined.is_empty()).then(|| joined.join(" "))
        }
        _ => None,
    };
    if let Some(body) = text_body {
        match role.as_str() {
            "user" | "human" => push_signal("user_goal", &body),
            "assistant" | "model" if entry.get("final").and_then(Value::as_bool) == Some(true) => {
                push_signal("final_outcome", &body)
            }
            "error" => push_signal("open_loop", &body),
            _ => {}
        }
    }
}

fn collect_sessions(root: &Path, options: &AnalysisOptions) -> SessionHarvestSummary {
    if !options.include_sessions || options.mode == TakeoverMode::Fresh {
        return SessionHarvestSummary::default();
    }

    let dirs = match &options.session_dir {
        Some(dir) => vec![dir.clone()],
        None => discover_host_session_dirs(root),
    };

    let mut summary = SessionHarvestSummary {
        enabled: true,
        directories_scanned: dirs
            .iter()
            .filter_map(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect(),
        ..SessionHarvestSummary::default()
    };

    let mut candidate_files: Vec<PathBuf> = Vec::new();
    for dir in &dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(std::result::Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if matches!(ext.as_deref(), Some("jsonl" | "json")) {
                candidate_files.push(path);
            }
        }
    }

    if candidate_files.len() > MAX_SESSION_FILES {
        summary.truncated = true;
    }

    for path in candidate_files.into_iter().take(MAX_SESSION_FILES) {
        if summary.signals.len() >= MAX_SESSION_SIGNALS {
            summary.truncated = true;
            break;
        }
        let Some(content) = read_bounded_utf8(&path, MAX_SESSION_FILE_BYTES) else {
            continue;
        };
        summary.files_scanned += 1;
        let file_label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "session".to_string());
        let is_jsonl = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));

        if is_jsonl {
            for (idx, line) in content.lines().enumerate() {
                if summary.signals.len() >= MAX_SESSION_SIGNALS {
                    summary.truncated = true;
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    extract_signal_from_json_entry(
                        &val,
                        &file_label,
                        idx + 1,
                        &mut summary.signals,
                        &mut summary.redacted_count,
                    );
                }
            }
        } else if let Ok(val) = serde_json::from_str::<Value>(&content) {
            if let Some(arr) = val.as_array() {
                for (idx, item) in arr.iter().enumerate() {
                    if summary.signals.len() >= MAX_SESSION_SIGNALS {
                        summary.truncated = true;
                        break;
                    }
                    extract_signal_from_json_entry(
                        item,
                        &file_label,
                        idx + 1,
                        &mut summary.signals,
                        &mut summary.redacted_count,
                    );
                }
            } else {
                extract_signal_from_json_entry(
                    &val,
                    &file_label,
                    1,
                    &mut summary.signals,
                    &mut summary.redacted_count,
                );
                if let Some(messages) = val.get("messages").and_then(Value::as_array) {
                    for (idx, item) in messages.iter().enumerate() {
                        if summary.signals.len() >= MAX_SESSION_SIGNALS {
                            summary.truncated = true;
                            break;
                        }
                        extract_signal_from_json_entry(
                            item,
                            &file_label,
                            idx + 2,
                            &mut summary.signals,
                            &mut summary.redacted_count,
                        );
                    }
                }
            }
        }
    }

    summary
}

// --- Top-level Orchestrator ---------------------------------------------------------------------------------

pub fn collect_analysis(
    root: &Path,
    facts: Option<&Value>,
    options: &AnalysisOptions,
) -> AnalysisReport {
    let git = collect_git_evolution(root, facts, options.mode);
    let code = collect_code_topology(root);
    let docs = collect_doc_intent(root);
    let sessions = collect_sessions(root, options);

    let mut evidence_index = Vec::new();

    for tag in &git.tags {
        evidence_index.push(EvidenceEntry {
            id: tag.id.clone(),
            source: "git".to_string(),
            kind: "tag".to_string(),
            provenance: tag.name.clone(),
            label: tag.name.clone(),
            withheld: tag.withheld,
        });
    }
    for branch in &git.branches {
        evidence_index.push(EvidenceEntry {
            id: branch.id.clone(),
            source: "git".to_string(),
            kind: branch.classification.clone(),
            provenance: branch.name.clone(),
            label: branch.name.clone(),
            withheld: branch.withheld,
        });
    }
    for change in &git.working_tree_changes {
        evidence_index.push(EvidenceEntry {
            id: change.id.clone(),
            source: "git".to_string(),
            kind: "working_tree_change".to_string(),
            provenance: change.path.clone(),
            label: change
                .path
                .as_ref()
                .map(|p| format!("{} {p}", change.status)),
            withheld: change.withheld,
        });
    }
    for cluster in &git.git_clusters {
        evidence_index.push(EvidenceEntry {
            id: cluster.id.clone(),
            source: "git".to_string(),
            kind: format!("cluster_{}", cluster.role),
            provenance: Some(cluster.prefix.clone()),
            label: Some(format!(
                "{} ({} commits)",
                cluster.prefix, cluster.commit_count
            )),
            withheld: false,
        });
    }
    for module in &code.modules {
        evidence_index.push(EvidenceEntry {
            id: module.id.clone(),
            source: "code".to_string(),
            kind: module.kind.clone(),
            provenance: Some(module.manifest_path.clone()),
            label: Some(module.name.clone()),
            withheld: false,
        });
    }
    for wip in &code.wip_markers {
        evidence_index.push(EvidenceEntry {
            id: wip.id.clone(),
            source: "code".to_string(),
            kind: format!("wip_{}", wip.marker.to_ascii_lowercase()),
            provenance: wip.provenance.clone(),
            label: wip.snippet.clone(),
            withheld: wip.withheld,
        });
    }
    for doc in &docs.items {
        evidence_index.push(EvidenceEntry {
            id: doc.id.clone(),
            source: "docs".to_string(),
            kind: doc.kind.clone(),
            provenance: doc.provenance.clone(),
            label: doc.text.clone(),
            withheld: doc.withheld,
        });
    }
    for sig in &sessions.signals {
        evidence_index.push(EvidenceEntry {
            id: sig.id.clone(),
            source: "sessions".to_string(),
            kind: sig.kind.clone(),
            provenance: Some(format!("{}:{}", sig.session_file, sig.entry_index)),
            label: sig.text.clone(),
            withheld: sig.withheld,
        });
    }

    let git_count = git.tags.len()
        + git.branches.len()
        + git.working_tree_changes.len()
        + git.git_clusters.len();
    let code_modules_count = code.modules.len();
    let code_wip_count = code.wip_markers.len();
    let docs_count = docs.items.len();
    let sessions_count = sessions.signals.len();
    let total = git_count + code_modules_count + code_wip_count + docs_count + sessions_count;

    AnalysisReport {
        schema_version: ANALYSIS_SCHEMA_VERSION,
        document: "awr_takeover_analysis_report".to_string(),
        mode: options.mode,
        history_replayed: git.history_replayed,
        sessions_included: sessions.enabled,
        git,
        code,
        docs,
        sessions,
        evidence_index,
        evidence_counts: EvidenceCounts {
            git: git_count,
            code_modules: code_modules_count,
            code_wip: code_wip_count,
            docs: docs_count,
            sessions: sessions_count,
            total,
        },
    }
}

impl AnalysisReport {
    pub fn valid_evidence_ids(&self) -> BTreeSet<String> {
        self.evidence_index.iter().map(|e| e.id.clone()).collect()
    }

    pub fn summary_for_request(&self, report_path: &Path) -> Value {
        let index_sample: Vec<&EvidenceEntry> = self
            .evidence_index
            .iter()
            .take(MAX_REQUEST_INDEX_ENTRIES)
            .collect();
        json!({
            "mode": self.mode.as_str(),
            "history_replayed": self.history_replayed,
            "sessions_included": self.sessions_included,
            "report_path": report_path,
            "evidence_counts": self.evidence_counts,
            "git_summary": {
                "cluster_count": self.git.git_clusters.len(),
                "tag_count": self.git.tags.len(),
                "branch_count": self.git.branches.len(),
                "working_tree_change_count": self.git.working_tree_changes.len(),
            },
            "code_summary": {
                "module_count": self.code.modules.len(),
                "wip_marker_count": self.code.wip_markers.len(),
                "source_files_scanned": self.code.source_files_scanned,
            },
            "docs_summary": {
                "files_scanned": self.docs.files_scanned,
                "item_count": self.docs.items.len(),
            },
            "sessions_summary": {
                "enabled": self.sessions.enabled,
                "files_scanned": self.sessions.files_scanned,
                "signal_count": self.sessions.signals.len(),
                "redacted_count": self.sessions.redacted_count,
            },
            "evidence_index": index_sample,
            "evidence_index_truncated": self.evidence_index.len() > MAX_REQUEST_INDEX_ENTRIES,
        })
    }

    pub fn summary_for_receipt(&self, report_path: &Path) -> Value {
        json!({
            "path": report_path,
            "mode": self.mode.as_str(),
            "history_replayed": self.history_replayed,
            "sessions_included": self.sessions_included,
            "evidence_counts": self.evidence_counts,
        })
    }
}

// --- Provenance Verification Gate ---------------------------------------------------------------------------

fn extract_evidence_refs(text: &str) -> Vec<String> {
    let mut refs = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'F' && bytes[i + 1] == b'-' {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if before_ok {
                let mut end = i + 2;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'-'
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                let token = &text[i..end];
                if token.len() >= 5 && token.chars().filter(|c| *c == '-').count() >= 2 {
                    refs.insert(token.to_string());
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    refs.into_iter().collect()
}

fn check_single_item(
    id: String,
    kind: &str,
    title: Option<String>,
    source_file: &str,
    blob: &str,
    valid_evidence_ids: &BTreeSet<String>,
) -> ProvenanceItemCheck {
    let found = extract_evidence_refs(blob);
    let mut valid_refs = Vec::new();
    let mut invalid_refs = Vec::new();
    for r in found {
        if valid_evidence_ids.contains(&r) {
            valid_refs.push(r);
        } else {
            invalid_refs.push(r);
        }
    }
    let grounded = !valid_refs.is_empty() && invalid_refs.is_empty();
    let (status, reason) = if grounded {
        ("grounded".to_string(), None)
    } else if !invalid_refs.is_empty() {
        (
            "needs_owner_confirmation".to_string(),
            Some("unknown_evidence_refs".to_string()),
        )
    } else {
        (
            "needs_owner_confirmation".to_string(),
            Some("ungrounded_no_evidence_ref".to_string()),
        )
    };
    ProvenanceItemCheck {
        id,
        kind: kind.to_string(),
        title,
        source_file: source_file.to_string(),
        grounded,
        status,
        reason,
        valid_refs,
        invalid_refs,
    }
}

/// Deterministic provenance check verifying whether generated goals and work items reference valid `F-*`
/// evidence IDs from the analysis report. Items without valid provenance are flagged as `needs_owner_confirmation`.
pub fn verify_provenance_refs(
    generated_files: &Map<String, Value>,
    valid_evidence_ids: &BTreeSet<String>,
) -> ProvenanceReport {
    let mut items = Vec::new();

    for (path, content_val) in generated_files {
        let Some(text) = content_val.as_str() else {
            continue;
        };
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".yaml") || lower.ends_with(".yml") {
            if let Ok(parsed) = serde_yaml_ng::from_str::<Value>(text) {
                for (section, kind) in [("goals", "goal"), ("work_items", "work_item")] {
                    if let Some(entries) = parsed.get(section).and_then(Value::as_array) {
                        for entry in entries {
                            let id = entry
                                .get("id")
                                .or_else(|| entry.get("key"))
                                .and_then(Value::as_str)
                                .unwrap_or("unknown")
                                .to_string();
                            let title =
                                entry.get("title").and_then(Value::as_str).map(String::from);
                            let blob = serde_json::to_string(entry).unwrap_or_default();
                            items.push(check_single_item(
                                id,
                                kind,
                                title,
                                path,
                                &blob,
                                valid_evidence_ids,
                            ));
                        }
                    }
                }
            }
        } else if lower.ends_with(".md") {
            let mut current_id: Option<String> = None;
            let mut current_title: Option<String> = None;
            let mut current_body = String::new();
            for line in text.lines() {
                if line.trim_start().starts_with('#')
                    && let Some(brace_start) = line.find("{#")
                    && let Some(brace_end) = line[brace_start..].find('}')
                {
                    if let Some(prev_id) = current_id.take() {
                        items.push(check_single_item(
                            prev_id,
                            "goal",
                            current_title.take(),
                            path,
                            &current_body,
                            valid_evidence_ids,
                        ));
                        current_body.clear();
                    }
                    let id_token = line[brace_start + 2..brace_start + brace_end]
                        .split_whitespace()
                        .next()
                        .unwrap_or("unknown")
                        .to_string();
                    let title = line
                        .trim_start_matches('#')
                        .split("{#")
                        .next()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    current_id = Some(id_token);
                    current_title = title;
                    current_body.push_str(line);
                    current_body.push('\n');
                } else if current_id.is_some() {
                    current_body.push_str(line);
                    current_body.push('\n');
                }
            }
            if let Some(prev_id) = current_id.take() {
                items.push(check_single_item(
                    prev_id,
                    "goal",
                    current_title.take(),
                    path,
                    &current_body,
                    valid_evidence_ids,
                ));
            }
        }
    }

    let checked_items = items.len();
    let grounded_count = items.iter().filter(|i| i.grounded).count();
    let needs_owner_confirmation: Vec<ProvenanceItemCheck> =
        items.iter().filter(|i| !i.grounded).cloned().collect();
    let needs_owner_confirmation_count = needs_owner_confirmation.len();

    ProvenanceReport {
        checked_items,
        grounded_count,
        needs_owner_confirmation_count,
        items,
        needs_owner_confirmation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_provenance_refs_flags_ungrounded_and_unknown_refs() {
        let mut valid = BTreeSet::new();
        valid.insert("F-CODE-MOD-1234567890ab".to_string());
        valid.insert("F-DOC-abcdef123456".to_string());

        let ledger = r#"
goals:
  - id: goal-grounded
    status: candidate
    title: Build core crate
    evidence:
      - F-CODE-MOD-1234567890ab
  - id: goal-ungrounded
    status: candidate
    title: Speculative goal without evidence
work_items:
  - id: W-1
    title: Fix documented gap
    notes: "Grounded in F-DOC-abcdef123456"
  - id: W-2
    title: Hallucinated ref
    evidence:
      - F-DOC-000000000000
"#;
        let mut files = Map::new();
        files.insert(
            ".awr/intake/work-ledger.yaml".to_string(),
            Value::String(ledger.to_string()),
        );

        let report = verify_provenance_refs(&files, &valid);
        assert_eq!(report.checked_items, 4);
        assert_eq!(report.grounded_count, 2);
        assert_eq!(report.needs_owner_confirmation_count, 2);

        let flagged: BTreeMap<String, Option<String>> = report
            .needs_owner_confirmation
            .iter()
            .map(|i| (i.id.clone(), i.reason.clone()))
            .collect();
        assert_eq!(
            flagged.get("goal-ungrounded").and_then(|r| r.as_deref()),
            Some("ungrounded_no_evidence_ref")
        );
        assert_eq!(
            flagged.get("W-2").and_then(|r| r.as_deref()),
            Some("unknown_evidence_refs")
        );
        assert!(
            report
                .needs_owner_confirmation
                .iter()
                .all(|i| i.status == "needs_owner_confirmation")
        );
    }

    #[test]
    fn path_cluster_prefix_groups_monorepo_and_top_level_paths() {
        assert_eq!(
            path_cluster_prefix("crates/awr-cli/src/main.rs"),
            "crates/awr-cli"
        );
        assert_eq!(path_cluster_prefix("packages/ui/index.ts"), "packages/ui");
        assert_eq!(path_cluster_prefix("src/lib.rs"), "src");
        assert_eq!(path_cluster_prefix("README.md"), "(root)");
    }

    #[test]
    fn detect_wip_marker_matches_explicit_markers_only() {
        assert_eq!(detect_wip_marker("// TODO: wire parser"), Some("TODO"));
        assert_eq!(
            detect_wip_marker("# FIXME(owner): edge case"),
            Some("FIXME")
        );
        assert_eq!(detect_wip_marker("    todo!(\"implement\")"), Some("todo!"));
        assert_eq!(
            detect_wip_marker("    unimplemented!()"),
            Some("unimplemented!")
        );
        assert_eq!(detect_wip_marker("let todo_count = 0;"), None);
    }
}
