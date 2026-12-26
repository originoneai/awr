//! Provenance-preserving Personal -> Team migration (`awr team migrate`, #519).
//!
//! Guarantees:
//! - Default `--dry-run` is strictly read-only: authoritative sources are indexed
//!   into an isolated in-memory store, and local `.awr/state.db` is opened solely
//!   via `Store::open_readonly` (`SQLITE_OPEN_READ_ONLY`), never mutated.
//! - Selection supports all items, status filters, or explicit `--work` keys with
//!   automatic transitive dependency closure and explicit exclusion reporting.
//! - Imported Personal history retains SHA-256 source, evidence, and checkpoint
//!   provenance digests and never gains Team completion receipts, leases, or
//!   claim authority (`#340` / `#347`).
//! - `--apply` submits deterministically keyed planning suggestions
//!   (`migrate-<sha256_prefix>`) to `POST /v1/projects/{project}/planning/suggest`,
//!   supporting idempotent replay and failing closed on payload divergence.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};

use awr_core::{Error, Id, Result, WorkStatus};
use awr_source::Manifest;
use awr_store::Store;
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use super::binding::{self, validate_bearer_token};
use super::client::TeamClient;
use crate::cli_failure::CliResult;
use crate::remote::{load_profile, remote_name};

pub const MIGRATION_SCHEMA_VERSION: &str = "awr-personal-to-team-migration/v1";
const MAX_BATCH_WORK_KEYS: usize = 64;
const MAX_BATCH_JSON_BYTES: usize = 48 * 1024;
const MAX_RATIONALE_BYTES: usize = 7_500;
const MAX_LOCAL_SESSIONS: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrateStatusFilter {
    All,
    Unfinished,
    Done,
}

#[derive(Debug, Args)]
pub struct MigrateArgs {
    /// Select specific Personal work item external keys (repeatable; upstream dependencies are included automatically).
    #[arg(long = "work", value_name = "KEY")]
    pub works: Vec<String>,
    /// Filter root selection by Personal status when --work is omitted.
    #[arg(long, value_enum, default_value_t = MigrateStatusFilter::All)]
    pub status: MigrateStatusFilter,
    /// Target Team workstream key or ID recorded in the migration mapping (defaults to binding workstream or 'main').
    #[arg(long)]
    pub workstream: Option<String>,
    /// Target Team server base URL (e.g. 'https://team.example.com'); used with --project-key and --token-env.
    #[arg(long)]
    pub team_url: Option<String>,
    /// Target Team project key (used with --team-url; falls back to --remote or .awr/team-binding.json).
    #[arg(long)]
    pub project_key: Option<String>,
    /// Named remote profile to resolve Team endpoint and credential env.
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Environment variable holding a valid Team Bearer credential (used with --team-url).
    #[arg(long, default_value = "AWR_TEAM_TOKEN")]
    pub token_env: String,
    /// Preview only (default when --apply is omitted). Never mutates local or remote state.
    #[arg(long)]
    pub dry_run: bool,
    /// Submit the migration plan atomically via idempotent Team planning suggestions.
    #[arg(long, conflicts_with = "dry_run")]
    pub apply: bool,
    /// Skip optional remote target inspection during dry-run preview.
    #[arg(long)]
    pub offline: bool,
    /// Write a deterministic read-only provenance bundle to a new or empty directory.
    #[arg(long, value_name = "DIR")]
    pub export_bundle: Option<PathBuf>,
    /// Optional custom request ID prefix for deterministic idempotency or replay verification.
    #[arg(long)]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrustGuarantees {
    pub trust_level: &'static str,
    pub personal_history_only: bool,
    pub grants_completion_receipt: bool,
    pub grants_lease_or_claim: bool,
    pub mutates_personal_sqlite: bool,
}

impl Default for TrustGuarantees {
    fn default() -> Self {
        Self {
            trust_level: "personal_unverified_provenance",
            personal_history_only: true,
            grants_completion_receipt: false,
            grants_lease_or_claim: false,
            mutates_personal_sqlite: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceFileProvenance {
    pub locator: String,
    pub domain: String,
    pub adapter: String,
    pub sha256: String,
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct GoalMigrationEntry {
    pub key: String,
    pub title: String,
    pub status: String,
    pub success_criteria: Vec<String>,
    pub source_locator: String,
    pub source_fingerprint: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvidenceProvenanceEntry {
    pub external_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_key: Option<String>,
    pub evidence_type: String,
    pub personal_trust: String,
    pub imported_trust: &'static str,
    pub grants_completion_receipt: bool,
    pub locator: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_sha: Option<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<i64>,
    pub provenance_sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckpointProvenanceEntry {
    pub checkpoint_id: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_key: Option<String>,
    pub project_revision: u64,
    pub context_hash: String,
    pub digest: String,
    pub next_action: String,
    pub open_loops: Vec<String>,
    pub created_at: i64,
    pub provenance_sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkMigrationEntry {
    pub key: String,
    pub title: String,
    pub personal_status: String,
    pub selection_reason: &'static str,
    pub target_workstream: String,
    pub acceptance: Vec<String>,
    pub dependencies: Vec<String>,
    pub goal_keys: Vec<String>,
    pub source_locator: String,
    pub source_fingerprint: String,
    pub evidence_count: usize,
    pub evidence_provenance_sha256s: Vec<String>,
    pub checkpoint_count: usize,
    pub checkpoint_provenance_sha256s: Vec<String>,
    pub already_on_target: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExcludedWorkEntry {
    pub key: String,
    pub title: String,
    pub personal_status: String,
    pub unfinished: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationIssue {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteTargetInspection {
    pub checked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    pub available_workstreams: Vec<String>,
    pub existing_selected_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SqliteHistoryCoverage {
    pub sqlite_present: bool,
    pub read_only: bool,
    pub total_evidence_records: usize,
    pub selected_evidence_records: usize,
    pub total_checkpoints: usize,
    pub selected_checkpoints: usize,
    pub active_personal_sessions: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationPlan {
    pub schema: &'static str,
    pub project_name: String,
    pub source_project_key: String,
    pub target_workstream: String,
    pub provenance_sha256: String,
    pub idempotency_key: String,
    pub trust_guarantees: TrustGuarantees,
    pub source_files: Vec<SourceFileProvenance>,
    pub goals: Vec<GoalMigrationEntry>,
    pub selected_works: Vec<WorkMigrationEntry>,
    pub excluded_works: Vec<ExcludedWorkEntry>,
    pub unselected_unfinished_count: usize,
    pub total_acceptance_criteria: usize,
    pub sqlite_coverage: SqliteHistoryCoverage,
    pub evidence_provenance: Vec<EvidenceProvenanceEntry>,
    pub checkpoint_provenance: Vec<CheckpointProvenanceEntry>,
    pub remote_inspection: RemoteTargetInspection,
    pub blockers: Vec<MigrationIssue>,
    pub warnings: Vec<MigrationIssue>,
}

#[derive(Debug, Clone, Serialize)]
struct BatchApplyOutcome {
    batch_index: usize,
    batch_total: usize,
    request_id: String,
    work_keys: Vec<String>,
    suggestion_id: String,
    replayed: bool,
}

pub(super) struct ResolvedRemoteTarget {
    project_key: String,
    client: TeamClient,
}

pub fn run(project_root: &Path, args: &MigrateArgs, json_output: bool) -> CliResult<()> {
    let root = project_root
        .canonicalize()
        .map_err(|e| Error::Storage(e.to_string()))?;

    let remote_target = resolve_optional_remote(&root, args)?;
    let target_workstream = resolve_target_workstream(&root, args)?;

    let mut plan = build_migration_plan(
        &root,
        args,
        &target_workstream,
        if args.offline {
            None
        } else {
            remote_target.as_ref()
        },
    )?;

    if let Some(bundle_dir) = args.export_bundle.as_deref() {
        export_provenance_bundle(&root, bundle_dir, &plan)?;
    }

    if !args.apply {
        let output = json!({
            "ok": plan.blockers.is_empty(),
            "mode": "dry_run",
            "applied": false,
            "exported_bundle": args.export_bundle.as_ref().map(|p| p.display().to_string()),
            "plan": plan,
        });
        print_output(
            &output,
            &plan,
            None,
            args.export_bundle.as_deref(),
            json_output,
        );
        return Ok(());
    }

    if !plan.blockers.is_empty() {
        let detail = plan
            .blockers
            .iter()
            .map(|b| format!("{}: {}", b.code, b.message))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(Error::RuleViolation(format!(
            "migration blocked ({} blocker(s)): {detail}",
            plan.blockers.len()
        ))
        .into());
    }
    if plan.selected_works.is_empty() {
        return Err(Error::InvalidInput(
            "migration selection matched 0 work items; adjust --work or --status".into(),
        )
        .into());
    }

    let target = remote_target.ok_or_else(|| {
        Error::InvalidInput(
            "pass --team-url with --project-key, --remote <name>, or run inside a project with .awr/team-binding.json to --apply"
                .into(),
        )
    })?;

    // Ensure remote_inspection records target project key even if --offline was passed alongside --apply.
    if plan.remote_inspection.project_key.is_none() {
        plan.remote_inspection.project_key = Some(target.project_key.clone());
    }

    let batches = build_suggestion_batches(&plan)?;
    let total_batches = batches.len();
    let mut outcomes = Vec::with_capacity(total_batches);
    for (idx, (req_id, work_keys, payload)) in batches.into_iter().enumerate() {
        let response = target.client.planning_suggest(&payload)?;
        let suggestion_id = response
            .pointer("/result/suggestion_id")
            .or_else(|| response.get("suggestion_id"))
            .or_else(|| response.pointer("/receipt/suggestion_id"))
            .or_else(|| response.get("request_id"))
            .and_then(Value::as_str)
            .unwrap_or(&req_id)
            .to_string();
        let replayed = response
            .get("replayed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        outcomes.push(BatchApplyOutcome {
            batch_index: idx + 1,
            batch_total: total_batches,
            request_id: req_id,
            work_keys,
            suggestion_id,
            replayed,
        });
    }

    let all_replayed = !outcomes.is_empty() && outcomes.iter().all(|o| o.replayed);
    let output = json!({
        "ok": true,
        "mode": "apply",
        "applied": true,
        "replayed": all_replayed,
        "target_project_key": target.project_key,
        "exported_bundle": args.export_bundle.as_ref().map(|p| p.display().to_string()),
        "batches": outcomes,
        "plan": plan,
    });
    print_output(
        &output,
        &plan,
        Some(&outcomes),
        args.export_bundle.as_deref(),
        json_output,
    );
    Ok(())
}

fn resolve_target_workstream(root: &Path, args: &MigrateArgs) -> Result<String> {
    if let Some(ws) = args.workstream.as_deref() {
        let trimmed = ws.trim();
        if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
            return Err(Error::InvalidInput(
                "--workstream must be 1..128 non-control characters".into(),
            ));
        }
        return Ok(trimmed.to_string());
    }
    if let Some(binding) = binding::load_project_binding(root)? {
        if let Some(ws) = binding.workstream_id {
            if !ws.trim().is_empty() {
                return Ok(ws);
            }
        }
    }
    Ok("main".into())
}

fn validate_project_key(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_'))
    {
        return Err(Error::InvalidInput(
            "--project-key must be 1..64 ASCII letters, digits, '-' or '_' starting with a letter or digit"
                .into(),
        ));
    }
    Ok(trimmed.to_string())
}

pub(super) fn validate_request_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(Error::InvalidInput(
            "--request-id must be 1..80 ASCII letters, digits, '.', '-' or '_'".into(),
        ));
    }
    Ok(trimmed.to_string())
}

pub(super) fn build_project_url(base: &Url, project_key: &str, suffix: &str) -> Result<Url> {
    let mut url = base.clone();
    let prefix = url.path().trim_end_matches('/').to_string();
    url.set_path(&prefix);
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| Error::InvalidInput("invalid Team server base path".into()))?;
        segments
            .pop_if_empty()
            .extend(["v1", "projects", project_key]);
        for part in suffix.split('/').filter(|s| !s.is_empty()) {
            segments.push(part);
        }
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn resolve_optional_remote(
    root: &Path,
    args: &MigrateArgs,
) -> CliResult<Option<ResolvedRemoteTarget>> {
    if let Some(team_url) = args.team_url.as_deref() {
        let parsed = Url::parse(team_url.trim())
            .map_err(|_| Error::InvalidInput("invalid --team-url".into()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::InvalidInput("--team-url must use http or https".into()).into());
        }
        let project_key = match args.project_key.as_deref() {
            Some(key) => validate_project_key(key)?,
            None => {
                return Err(Error::InvalidInput(
                    "--project-key is required when using --team-url".into(),
                )
                .into());
            }
        };
        let token = std::env::var(&args.token_env).map_err(|_| {
            Error::InvalidInput(format!(
                "set {} to a nonempty valid Team Bearer credential",
                args.token_env
            ))
        })?;
        validate_bearer_token(&token)?;
        let query_url = build_project_url(&parsed, &project_key, "query")?;
        let command_url = build_project_url(&parsed, &project_key, "command")?;
        let planning_suggest_url = build_project_url(&parsed, &project_key, "planning/suggest")?;
        let client =
            TeamClient::with_urls_and_token(query_url, command_url, planning_suggest_url, token)?;
        return Ok(Some(ResolvedRemoteTarget {
            project_key,
            client,
        }));
    }
    if let Some(remote) = args.remote.as_deref() {
        let profile = load_profile(root, remote)?;
        let project_key = profile.project_key.clone();
        let client = TeamClient::new(&profile)?;
        return Ok(Some(ResolvedRemoteTarget {
            project_key,
            client,
        }));
    }
    if let Some(binding) = binding::load_project_binding(root)? {
        let project_key = binding.project_key.clone();
        let client = TeamClient::from_binding(root, &binding)?;
        return Ok(Some(ResolvedRemoteTarget {
            project_key,
            client,
        }));
    }
    Ok(None)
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

/// Normalize a source locator (`file://<root>/path` or relative path) into a
/// portable, forward-slash project-relative path without leaking host paths.
fn relative_locator(root: &Path, raw: &str) -> String {
    let path_buf = if let Ok(url) = Url::parse(raw) {
        if url.scheme() == "file" {
            url.to_file_path().ok()
        } else {
            None
        }
    } else {
        Some(PathBuf::from(raw))
    };
    if let Some(p) = path_buf {
        let stripped = p.strip_prefix(root).ok().or_else(|| {
            p.canonicalize()
                .ok()
                .and_then(|c| c.strip_prefix(root).ok().map(Path::to_path_buf))
                .as_deref()
                .and_then(|_| None)
        });
        if let Some(rel) = stripped {
            return rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
        }
        if let Ok(canon) = p.canonicalize() {
            if let Ok(rel) = canon.strip_prefix(root) {
                return rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
            }
        }
    }
    raw.to_string()
}

fn is_unfinished(status: WorkStatus) -> bool {
    !matches!(status, WorkStatus::Completed | WorkStatus::Cancelled)
}

fn matches_status_filter(status: WorkStatus, filter: MigrateStatusFilter) -> bool {
    match filter {
        MigrateStatusFilter::All => true,
        MigrateStatusFilter::Unfinished => is_unfinished(status),
        MigrateStatusFilter::Done => status == WorkStatus::Completed,
    }
}

pub(super) fn build_migration_plan(
    root: &Path,
    args: &MigrateArgs,
    target_workstream: &str,
    remote: Option<&ResolvedRemoteTarget>,
) -> CliResult<MigrationPlan> {
    let manifest = Manifest::load(root)?;
    let source_project_key = manifest
        .project
        .external_key
        .clone()
        .unwrap_or_else(|| manifest.project.name.clone());

    // Strictly isolated in-memory projection: zero writes to disk or .awr/.
    let mut mem_store = Store::memory()?;
    let index_report = awr_source::index_project(&mut mem_store, root, &manifest, true)?;
    let project_id = index_report.project_id;

    let mut blockers = Vec::new();
    let mut warnings = Vec::new();
    for issue in &index_report.issues {
        blockers.push(MigrationIssue {
            code: format!("SourceIndex:{}", issue.code),
            message: issue.message.clone(),
            key: issue.locator.as_deref().map(|l| relative_locator(root, l)),
        });
    }

    // Collect authoritative source file SHA-256 digests strictly read-only.
    let mut sources = mem_store.sources(project_id)?;
    sources.sort_by(|a, b| {
        relative_locator(root, &a.locator).cmp(&relative_locator(root, &b.locator))
    });
    let mut source_files = Vec::new();
    let mut seen_locators = BTreeSet::new();
    for src in &sources {
        let rel_locator = relative_locator(root, &src.locator);
        if !seen_locators.insert(rel_locator.clone()) {
            continue;
        }
        let candidate_path = root.join(&rel_locator);
        if candidate_path.is_file() {
            let bytes = fs::read(&candidate_path).map_err(Error::from)?;
            source_files.push(SourceFileProvenance {
                locator: rel_locator,
                domain: src.domain.clone(),
                adapter: src.adapter.clone(),
                sha256: sha256_hex(&bytes),
                bytes: bytes.len(),
            });
        } else {
            source_files.push(SourceFileProvenance {
                locator: rel_locator,
                domain: src.domain.clone(),
                adapter: src.adapter.clone(),
                sha256: src.fingerprint.clone(),
                bytes: 0,
            });
        }
    }

    // Collect projected goals, work items, and dependency/goal edges.
    let mut goals_raw = mem_store.goals(project_id)?;
    goals_raw.sort_by(|a, b| a.item.meta.external_key.cmp(&b.item.meta.external_key));
    let goals: Vec<GoalMigrationEntry> = goals_raw
        .into_iter()
        .map(|g| GoalMigrationEntry {
            key: g.item.meta.external_key,
            title: g.item.title,
            status: g.item.status,
            success_criteria: g.item.success_criteria,
            source_locator: relative_locator(root, &g.source.locator),
            source_fingerprint: g.item.meta.source_ref.source_fingerprint,
        })
        .collect();

    let mut works_raw = mem_store.work_items(project_id)?;
    works_raw.sort_by(|a, b| a.item.meta.external_key.cmp(&b.item.meta.external_key));
    let works_by_key: BTreeMap<String, awr_core::Projected<awr_core::WorkItem>> = works_raw
        .into_iter()
        .map(|w| (w.item.meta.external_key.clone(), w))
        .collect();

    let mut deps_by_key: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in mem_store.work_dependency_links(project_id)? {
        deps_by_key
            .entry(edge.from_key)
            .or_default()
            .insert(edge.to_key);
    }
    let mut goals_by_work: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in mem_store.work_goal_links(project_id)? {
        goals_by_work
            .entry(edge.from_key)
            .or_default()
            .insert(edge.to_key);
    }

    // Compute root selection & transitive dependency closure.
    let mut root_keys = BTreeSet::new();
    if !args.works.is_empty() {
        for raw in &args.works {
            let key = raw.trim();
            if !works_by_key.contains_key(key) {
                return Err(Error::NotFound(format!(
                    "work item '{key}' not found in Personal project sources"
                ))
                .into());
            }
            root_keys.insert(key.to_string());
        }
    } else {
        for (key, work) in &works_by_key {
            if matches_status_filter(work.item.status, args.status) {
                root_keys.insert(key.clone());
            }
        }
    }

    let mut selected_keys = BTreeSet::new();
    let mut closure_keys = BTreeSet::new();
    let mut queue: VecDeque<String> = root_keys.iter().cloned().collect();
    let mut missing_dep_pairs = BTreeSet::new();
    while let Some(current) = queue.pop_front() {
        if !selected_keys.insert(current.clone()) {
            continue;
        }
        if let Some(deps) = deps_by_key.get(&current) {
            for dep in deps {
                if !works_by_key.contains_key(dep) {
                    missing_dep_pairs.insert((current.clone(), dep.clone()));
                    continue;
                }
                if !root_keys.contains(dep) {
                    closure_keys.insert(dep.clone());
                }
                if !selected_keys.contains(dep) {
                    queue.push_back(dep.clone());
                }
            }
        }
    }
    for (from, missing) in missing_dep_pairs {
        blockers.push(MigrationIssue {
            code: "DanglingDependency".into(),
            message: format!("selected work '{from}' depends on missing work '{missing}'"),
            key: Some(from),
        });
    }

    // Strictly read-only local SQLite evidence & checkpoint provenance extraction.
    let (sqlite_coverage, all_evidence, all_checkpoints, active_sessions) =
        extract_readonly_sqlite_provenance(root, &selected_keys)?;
    if active_sessions > 0 {
        warnings.push(MigrationIssue {
            code: "ActivePersonalSession".into(),
            message: format!(
                "{active_sessions} active local Personal session(s) detected; checkpoint and end local sessions before final Team cutover"
            ),
            key: None,
        });
    }

    // Optional remote target inspection to detect existing keys on target without mutating anything.
    let remote_inspection = match remote {
        Some(target) => inspect_remote_target(target, target_workstream, &selected_keys),
        None => RemoteTargetInspection {
            checked: false,
            project_key: None,
            available_workstreams: Vec::new(),
            existing_selected_keys: Vec::new(),
        },
    };
    let existing_on_target: BTreeSet<&str> = remote_inspection
        .existing_selected_keys
        .iter()
        .map(String::as_str)
        .collect();
    for existing in &remote_inspection.existing_selected_keys {
        warnings.push(MigrationIssue {
            code: "TargetWorkAlreadyExists".into(),
            message: format!(
                "work '{existing}' already exists on target Team project; migration submits a reviewable planning suggestion without overwriting target work"
            ),
            key: Some(existing.clone()),
        });
    }

    // Group provenance digests by selected work key.
    let mut evidence_by_work: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut selected_evidence = Vec::new();
    for ev in all_evidence {
        let included = ev
            .work_key
            .as_deref()
            .is_some_and(|k| selected_keys.contains(k));
        if included {
            if let Some(work_key) = &ev.work_key {
                evidence_by_work
                    .entry(work_key.clone())
                    .or_default()
                    .push(ev.provenance_sha256.clone());
            }
            selected_evidence.push(ev);
        }
    }
    for digests in evidence_by_work.values_mut() {
        digests.sort();
    }

    let mut checkpoints_by_work: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut selected_checkpoints = Vec::new();
    for cp in all_checkpoints {
        let included = cp
            .work_key
            .as_deref()
            .is_some_and(|k| selected_keys.contains(k));
        if included {
            if let Some(work_key) = &cp.work_key {
                checkpoints_by_work
                    .entry(work_key.clone())
                    .or_default()
                    .push(cp.provenance_sha256.clone());
            }
            selected_checkpoints.push(cp);
        }
    }
    for digests in checkpoints_by_work.values_mut() {
        digests.sort();
    }

    let mut selected_works = Vec::new();
    let mut excluded_works = Vec::new();
    let mut unselected_unfinished_count = 0usize;
    let mut total_acceptance_criteria = 0usize;

    for (key, work) in &works_by_key {
        // Retired items stay inactive when pushed again. Keep any explicit outcome.
        let personal_status = if work.item.archived && is_unfinished(work.item.status) {
            "archived"
        } else {
            work.item.status.label()
        };
        if selected_keys.contains(key) {
            let selection_reason = if root_keys.contains(key) {
                "explicit_selection"
            } else if closure_keys.contains(key) {
                "dependency_closure"
            } else {
                "explicit_selection"
            };
            let deps: Vec<String> = deps_by_key
                .get(key)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            let goal_keys: Vec<String> = goals_by_work
                .get(key)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            let ev_digests = evidence_by_work.remove(key).unwrap_or_default();
            let cp_digests = checkpoints_by_work.remove(key).unwrap_or_default();
            total_acceptance_criteria += work.item.acceptance.len();
            if work.item.acceptance.is_empty() {
                warnings.push(MigrationIssue {
                    code: "MissingAcceptanceCriteria".into(),
                    message: format!(
                        "work '{key}' has no explicit acceptance criteria; Team review will require acceptance definitions before completion"
                    ),
                    key: Some(key.clone()),
                });
            }
            selected_works.push(WorkMigrationEntry {
                key: key.clone(),
                title: work.item.title.clone(),
                personal_status: personal_status.to_string(),
                selection_reason,
                target_workstream: target_workstream.to_string(),
                acceptance: work.item.acceptance.clone(),
                dependencies: deps,
                goal_keys,
                source_locator: relative_locator(root, &work.source.locator),
                source_fingerprint: work.item.meta.source_ref.source_fingerprint.clone(),
                evidence_count: ev_digests.len(),
                evidence_provenance_sha256s: ev_digests,
                checkpoint_count: cp_digests.len(),
                checkpoint_provenance_sha256s: cp_digests,
                already_on_target: existing_on_target.contains(key.as_str()),
            });
        } else {
            let unfinished = is_unfinished(work.item.status);
            if unfinished {
                unselected_unfinished_count += 1;
            }
            let reason = if !args.works.is_empty() {
                "not_in_work_selection"
            } else {
                "filtered_by_status"
            };
            excluded_works.push(ExcludedWorkEntry {
                key: key.clone(),
                title: work.item.title.clone(),
                personal_status: personal_status.to_string(),
                unfinished,
                reason,
            });
        }
    }

    if unselected_unfinished_count > 0 {
        warnings.push(MigrationIssue {
            code: "UnselectedUnfinishedWork".into(),
            message: format!(
                "{unselected_unfinished_count} unfinished Personal work item(s) are outside this selection and require explicit disposition before full project cutover"
            ),
            key: None,
        });
    }

    // Compute deterministic canonical provenance SHA-256 across sources, goals, selection, and local history digests.
    let canonical = json!({
        "schema": MIGRATION_SCHEMA_VERSION,
        "source_project_key": source_project_key,
        "target_workstream": target_workstream,
        "source_files": source_files.iter().map(|f| json!({
            "locator": f.locator,
            "sha256": f.sha256,
            "bytes": f.bytes,
        })).collect::<Vec<_>>(),
        "goals": goals.iter().map(|g| json!({
            "key": g.key,
            "title": g.title,
            "status": g.status,
            "success_criteria": g.success_criteria,
        })).collect::<Vec<_>>(),
        "selected_works": selected_works.iter().map(|w| json!({
            "key": w.key,
            "title": w.title,
            "personal_status": w.personal_status,
            "selection_reason": w.selection_reason,
            "acceptance": w.acceptance,
            "dependencies": w.dependencies,
            "goal_keys": w.goal_keys,
            "evidence_provenance_sha256s": w.evidence_provenance_sha256s,
            "checkpoint_provenance_sha256s": w.checkpoint_provenance_sha256s,
        })).collect::<Vec<_>>(),
    });
    let canonical_bytes = serde_json::to_vec(&canonical).expect("canonical migration plan JSON");
    let provenance_sha256 = sha256_hex(&canonical_bytes);
    let idempotency_key = match args.request_id.as_deref() {
        Some(custom) => validate_request_id(custom)?,
        None => format!("migrate-{}", &provenance_sha256[..24]),
    };

    Ok(MigrationPlan {
        schema: MIGRATION_SCHEMA_VERSION,
        project_name: manifest.project.name,
        source_project_key,
        target_workstream: target_workstream.to_string(),
        provenance_sha256,
        idempotency_key,
        trust_guarantees: TrustGuarantees::default(),
        source_files,
        goals,
        selected_works,
        excluded_works,
        unselected_unfinished_count,
        total_acceptance_criteria,
        sqlite_coverage: SqliteHistoryCoverage {
            sqlite_present: sqlite_coverage.sqlite_present,
            read_only: true,
            total_evidence_records: sqlite_coverage.total_evidence_records,
            selected_evidence_records: selected_evidence.len(),
            total_checkpoints: sqlite_coverage.total_checkpoints,
            selected_checkpoints: selected_checkpoints.len(),
            active_personal_sessions: active_sessions,
        },
        evidence_provenance: selected_evidence,
        checkpoint_provenance: selected_checkpoints,
        remote_inspection,
        blockers,
        warnings,
    })
}

fn extract_readonly_sqlite_provenance(
    root: &Path,
    selected_keys: &BTreeSet<String>,
) -> Result<(
    SqliteHistoryCoverage,
    Vec<EvidenceProvenanceEntry>,
    Vec<CheckpointProvenanceEntry>,
    usize,
)> {
    let db_path = root.join(".awr/state.db");
    if !db_path.is_file() {
        return Ok((
            SqliteHistoryCoverage {
                sqlite_present: false,
                read_only: true,
                total_evidence_records: 0,
                selected_evidence_records: 0,
                total_checkpoints: 0,
                selected_checkpoints: 0,
                active_personal_sessions: 0,
            },
            Vec::new(),
            Vec::new(),
            0,
        ));
    }

    // Strictly SQLITE_OPEN_READ_ONLY: never creates, upgrades, or mutates .awr/state.db.
    let store = Store::open_readonly(&db_path)?;
    let project = match store.project_by_root(root) {
        Ok(p) => p,
        Err(Error::NotFound(_)) => {
            return Ok((
                SqliteHistoryCoverage {
                    sqlite_present: true,
                    read_only: true,
                    total_evidence_records: 0,
                    selected_evidence_records: 0,
                    total_checkpoints: 0,
                    selected_checkpoints: 0,
                    active_personal_sessions: 0,
                },
                Vec::new(),
                Vec::new(),
                0,
            ));
        }
        Err(err) => return Err(err),
    };

    let work_id_to_key: BTreeMap<Id, String> = store
        .work_items(project.id)?
        .into_iter()
        .map(|w| (w.item.meta.id, w.item.meta.external_key))
        .collect();

    let mut evidence_out = Vec::new();
    let raw_evidence = store.evidence_records(project.id)?;
    let total_evidence_records = raw_evidence.len();
    for rec in raw_evidence {
        let item = rec.item;
        let work_key = item
            .work_item_id
            .and_then(|id| work_id_to_key.get(&id).cloned());
        let personal_trust = format!("{:?}", rec.trust).to_ascii_lowercase();
        let canonical = json!({
            "external_key": item.external_key,
            "work_key": work_key,
            "evidence_type": item.evidence_type,
            "personal_trust": personal_trust,
            "locator": item.locator,
            "artifact_sha256": item.sha256,
            "source_sha": item.source_sha,
            "summary": item.summary,
            "verified_at": item.verified_at,
        });
        let provenance_sha256 = sha256_hex(&serde_json::to_vec(&canonical).unwrap_or_default());
        evidence_out.push(EvidenceProvenanceEntry {
            external_key: item.external_key,
            work_key,
            evidence_type: item.evidence_type,
            personal_trust,
            imported_trust: "personal_unverified_provenance",
            grants_completion_receipt: false,
            locator: item.locator,
            artifact_sha256: item.sha256,
            source_sha: item.source_sha,
            summary: item.summary,
            verified_at: item.verified_at,
            provenance_sha256,
        });
    }
    evidence_out.sort_by(|a, b| {
        a.work_key
            .cmp(&b.work_key)
            .then_with(|| a.external_key.cmp(&b.external_key))
            .then_with(|| a.provenance_sha256.cmp(&b.provenance_sha256))
    });

    let sessions = store.sessions(project.id, false, MAX_LOCAL_SESSIONS)?;
    let mut active_sessions = 0usize;
    let mut checkpoints_out = Vec::new();
    for session in sessions {
        if session.status == "active" {
            active_sessions += 1;
        }
        let work_key = session
            .work_item_id
            .and_then(|id| work_id_to_key.get(&id).cloned());
        if let Some(cp) = store.latest_checkpoint(project.id, session.id)? {
            let canonical = json!({
                "checkpoint_id": cp.id.to_string(),
                "session_id": cp.session_id.to_string(),
                "work_key": work_key,
                "project_revision": cp.project_revision,
                "context_hash": cp.context_hash,
                "digest": cp.digest,
                "next_action": cp.next_action,
                "open_loops": cp.open_loops,
                "created_at": cp.created_at,
            });
            let provenance_sha256 = sha256_hex(&serde_json::to_vec(&canonical).unwrap_or_default());
            checkpoints_out.push(CheckpointProvenanceEntry {
                checkpoint_id: cp.id.to_string(),
                session_id: cp.session_id.to_string(),
                work_key,
                project_revision: cp.project_revision,
                context_hash: cp.context_hash,
                digest: cp.digest,
                next_action: cp.next_action,
                open_loops: cp.open_loops,
                created_at: cp.created_at,
                provenance_sha256,
            });
        }
    }
    checkpoints_out.sort_by(|a, b| {
        a.work_key
            .cmp(&b.work_key)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.checkpoint_id.cmp(&b.checkpoint_id))
    });

    let selected_evidence_records = evidence_out
        .iter()
        .filter(|e| {
            e.work_key
                .as_deref()
                .is_some_and(|k| selected_keys.contains(k))
        })
        .count();
    let selected_checkpoints = checkpoints_out
        .iter()
        .filter(|c| {
            c.work_key
                .as_deref()
                .is_some_and(|k| selected_keys.contains(k))
        })
        .count();

    Ok((
        SqliteHistoryCoverage {
            sqlite_present: true,
            read_only: true,
            total_evidence_records,
            selected_evidence_records,
            total_checkpoints: checkpoints_out.len(),
            selected_checkpoints,
            active_personal_sessions: active_sessions,
        },
        evidence_out,
        checkpoints_out,
        active_sessions,
    ))
}

fn inspect_remote_target(
    target: &ResolvedRemoteTarget,
    target_workstream: &str,
    selected_keys: &BTreeSet<String>,
) -> RemoteTargetInspection {
    let mut available_workstreams = Vec::new();
    let mut existing_selected_keys = BTreeSet::new();
    let mut matched_workstream_id: Option<String> = None;

    let ws_query = json!({
        "protocol_version": 1,
        "op": "workstreams.list",
        "limit": 100
    });
    let Ok(ws_resp) = target.client.query_raw(&ws_query) else {
        return RemoteTargetInspection {
            checked: false,
            project_key: Some(target.project_key.clone()),
            available_workstreams,
            existing_selected_keys: Vec::new(),
        };
    };

    if let Some(items) = ws_resp
        .pointer("/data/items")
        .or_else(|| ws_resp.pointer("/data/workstreams"))
        .and_then(Value::as_array)
    {
        for ws in items {
            let id = ws
                .get("workstream_id")
                .or_else(|| ws.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let ext = ws.get("external_key").and_then(Value::as_str).unwrap_or(id);
            if !ext.is_empty() {
                available_workstreams.push(ext.to_string());
            }
            if matched_workstream_id.is_none()
                && (ext == target_workstream || id == target_workstream)
                && !id.is_empty()
            {
                matched_workstream_id = Some(id.to_string());
            }
        }
    }
    available_workstreams.sort();
    available_workstreams.dedup();

    if let Some(ws_id) = matched_workstream_id {
        let work_query = json!({
            "protocol_version": 1,
            "op": "work.list",
            "workstream_id": ws_id,
            "limit": 200
        });
        if let Ok(work_resp) = target.client.query_raw(&work_query) {
            if let Some(items) = work_resp
                .pointer("/data/items")
                .or_else(|| work_resp.pointer("/data/works"))
                .and_then(Value::as_array)
            {
                for item in items {
                    let key = item
                        .get("external_key")
                        .or_else(|| item.get("work_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if selected_keys.contains(key) {
                        existing_selected_keys.insert(key.to_string());
                    }
                }
            }
        }
    }

    RemoteTargetInspection {
        checked: true,
        project_key: Some(target.project_key.clone()),
        available_workstreams,
        existing_selected_keys: existing_selected_keys.into_iter().collect(),
    }
}

pub(super) fn export_provenance_bundle(
    root: &Path,
    bundle_dir: &Path,
    plan: &MigrationPlan,
) -> Result<()> {
    let resolved_dir = if bundle_dir.is_absolute() {
        bundle_dir.to_path_buf()
    } else {
        root.join(bundle_dir)
    };
    let awr_dir = root.join(".awr");
    if resolved_dir.starts_with(&awr_dir) {
        return Err(Error::RuleViolation(
            "--export-bundle target must not be inside .awr/".into(),
        ));
    }
    if resolved_dir.exists() {
        if !resolved_dir.is_dir() {
            return Err(Error::InvalidInput(
                "--export-bundle path exists and is not a directory".into(),
            ));
        }
        let mut entries = fs::read_dir(&resolved_dir)?;
        if entries.next().is_some() {
            return Err(Error::RuleViolation(
                "--export-bundle target directory must be empty to prevent silent overwrite".into(),
            ));
        }
    } else {
        fs::create_dir_all(&resolved_dir)?;
    }

    let manifest_doc = json!({
        "schema": plan.schema,
        "project_name": plan.project_name,
        "source_project_key": plan.source_project_key,
        "target_workstream": plan.target_workstream,
        "provenance_sha256": plan.provenance_sha256,
        "idempotency_key": plan.idempotency_key,
        "trust_guarantees": plan.trust_guarantees,
        "source_files": plan.source_files,
        "sqlite_coverage": plan.sqlite_coverage,
    });
    let selection_doc = json!({
        "goals": plan.goals,
        "selected_works": plan.selected_works,
        "excluded_works": plan.excluded_works,
        "unselected_unfinished_count": plan.unselected_unfinished_count,
        "total_acceptance_criteria": plan.total_acceptance_criteria,
        "blockers": plan.blockers,
        "warnings": plan.warnings,
    });
    let provenance_doc = json!({
        "provenance_sha256": plan.provenance_sha256,
        "trust_guarantees": plan.trust_guarantees,
        "evidence_provenance": plan.evidence_provenance,
        "checkpoint_provenance": plan.checkpoint_provenance,
    });

    fs::write(
        resolved_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest_doc)?,
    )?;
    fs::write(
        resolved_dir.join("selection.json"),
        serde_json::to_vec_pretty(&selection_doc)?,
    )?;
    fs::write(
        resolved_dir.join("provenance.json"),
        serde_json::to_vec_pretty(&provenance_doc)?,
    )?;

    let sources_root = resolved_dir.join("sources");
    for src in &plan.source_files {
        let rel = Path::new(&src.locator);
        if rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            continue;
        }
        let origin = root.join(rel);
        if !origin.is_file() {
            continue;
        }
        let dest = sources_root.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&origin, &dest)?;
    }

    Ok(())
}

fn build_suggestion_batches(plan: &MigrationPlan) -> Result<Vec<(String, Vec<String>, Value)>> {
    let mut chunks: Vec<Vec<&WorkMigrationEntry>> = Vec::new();
    let mut current: Vec<&WorkMigrationEntry> = Vec::new();
    for work in &plan.selected_works {
        current.push(work);
        let test_payload = build_batch_payload(plan, "preview-size-check", 1, 1, &current);
        let serialized_len = serde_json::to_vec(&test_payload)?.len();
        if current.len() > 1
            && (current.len() > MAX_BATCH_WORK_KEYS || serialized_len > MAX_BATCH_JSON_BYTES)
        {
            let overflow = current.pop().expect("non-empty batch");
            chunks.push(current);
            current = vec![overflow];
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }

    let total = chunks.len();
    let mut out = Vec::with_capacity(total);
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let req_id = if total == 1 {
            plan.idempotency_key.clone()
        } else {
            format!("{}-b{:02}of{:02}", plan.idempotency_key, idx + 1, total)
        };
        let keys: Vec<String> = chunk.iter().map(|w| w.key.clone()).collect();
        let payload = build_batch_payload(plan, &req_id, idx + 1, total, &chunk);
        let size = serde_json::to_vec(&payload)?.len();
        if size > 60 * 1024 {
            return Err(Error::InvalidInput(format!(
                "migration batch {} exceeds the 60 KiB Team planning payload bound ({} bytes); use --work to migrate a smaller slice",
                idx + 1,
                size
            )));
        }
        out.push((req_id, keys, payload));
    }
    Ok(out)
}

fn build_batch_payload(
    plan: &MigrationPlan,
    request_id: &str,
    batch_index: usize,
    batch_total: usize,
    works: &[&WorkMigrationEntry],
) -> Value {
    let affected_work_keys: Vec<&str> = works.iter().map(|w| w.key.as_str()).collect();
    let batch_acceptance: usize = works.iter().map(|w| w.acceptance.len()).sum();
    let batch_evidence: usize = works.iter().map(|w| w.evidence_count).sum();
    let batch_checkpoints: usize = works.iter().map(|w| w.checkpoint_count).sum();

    let mut rationale = format!(
        "Personal -> Team provenance migration for '{}' into workstream '{}' (batch {}/{}; {} work item(s), {} acceptance criteria, {} evidence provenance digest(s), {} checkpoint digest(s); provenance sha256:{}). Imported Personal history retains original provenance only and grants no completion receipt, lease, or claim authority.",
        plan.project_name,
        plan.target_workstream,
        batch_index,
        batch_total,
        works.len(),
        batch_acceptance,
        batch_evidence,
        batch_checkpoints,
        &plan.provenance_sha256[..16],
    );
    if rationale.len() > MAX_RATIONALE_BYTES {
        rationale.truncate(MAX_RATIONALE_BYTES);
    }

    let goals_json: Vec<Value> = if batch_index == 1 {
        plan.goals
            .iter()
            .map(|g| {
                json!({
                    "key": g.key,
                    "title": g.title,
                    "status": g.status,
                    "success_criteria": g.success_criteria,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let work_items_json: Vec<Value> = works
        .iter()
        .map(|w| {
            json!({
                "key": w.key,
                "title": w.title,
                "personal_status": w.personal_status,
                "selection_reason": w.selection_reason,
                "acceptance": w.acceptance,
                "dependencies": w.dependencies,
                "goal_keys": w.goal_keys,
                "source_locator": w.source_locator,
                "source_fingerprint": w.source_fingerprint,
                "evidence_provenance_sha256s": w.evidence_provenance_sha256s,
                "checkpoint_provenance_sha256s": w.checkpoint_provenance_sha256s,
            })
        })
        .collect();

    let source_files_json: Vec<Value> = plan
        .source_files
        .iter()
        .map(|f| {
            json!({
                "locator": f.locator,
                "sha256": f.sha256,
                "bytes": f.bytes,
            })
        })
        .collect();

    json!({
        "protocol_version": 1,
        "request_id": request_id,
        "rationale": rationale,
        "affected_work_keys": affected_work_keys,
        "proposed_notes": {
            "migration_schema": plan.schema,
            "source_project_key": plan.source_project_key,
            "target_workstream": plan.target_workstream,
            "provenance_sha256": plan.provenance_sha256,
            "trust_guarantees": plan.trust_guarantees,
            "batch": {
                "index": batch_index,
                "total": batch_total,
            },
            "source_files": source_files_json,
            "goals": goals_json,
            "work_items": work_items_json,
        }
    })
}

fn print_output(
    value: &Value,
    plan: &MigrationPlan,
    outcomes: Option<&[BatchApplyOutcome]>,
    export_bundle: Option<&Path>,
    json_output: bool,
) {
    if json_output {
        println!("{value}");
        return;
    }
    let header = if outcomes.is_some() {
        "Team migration applied (reviewable Team planning suggestion)"
    } else {
        "Team migration dry-run preview (read-only; pass --apply to submit)"
    };
    println!("{header}");
    println!(
        "  Project          : {} ({})",
        plan.project_name, plan.source_project_key
    );
    println!("  Target workstream: {}", plan.target_workstream);
    println!("  Provenance SHA256: {}", plan.provenance_sha256);
    println!("  Idempotency key  : {}", plan.idempotency_key);
    println!(
        "  Selection        : {} work item(s) ({} acceptance criteria), {} goal(s), {} source file(s)",
        plan.selected_works.len(),
        plan.total_acceptance_criteria,
        plan.goals.len(),
        plan.source_files.len(),
    );
    println!(
        "  Local provenance : sqlite={}, evidence={}, checkpoints={} (unverified provenance only; grants no completion or claim authority)",
        plan.sqlite_coverage.sqlite_present,
        plan.sqlite_coverage.selected_evidence_records,
        plan.sqlite_coverage.selected_checkpoints,
    );
    if let Some(dir) = export_bundle {
        println!("  Exported bundle  : {}", dir.display());
    }
    if !plan.excluded_works.is_empty() {
        println!(
            "  Excluded items   : {} ({} unfinished)",
            plan.excluded_works.len(),
            plan.unselected_unfinished_count
        );
    }
    if !plan.blockers.is_empty() {
        println!("  Blockers ({}):", plan.blockers.len());
        for b in &plan.blockers {
            println!("    - [{}] {}", b.code, b.message);
        }
    }
    if !plan.warnings.is_empty() {
        println!("  Warnings ({}):", plan.warnings.len());
        for w in &plan.warnings {
            println!("    - [{}] {}", w.code, w.message);
        }
    }
    if let Some(batches) = outcomes {
        println!("  Submitted batches ({}):", batches.len());
        for b in batches {
            println!(
                "    - {}/{}: request_id={} suggestion_id={} replayed={} ({} work item(s))",
                b.batch_index,
                b.batch_total,
                b.request_id,
                b.suggestion_id,
                b.replayed,
                b.work_keys.len()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awr_core::{CheckpointDraft, EvidenceDraft, EvidenceLevel, SessionDraft, SessionOutcome};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    struct TempProject(PathBuf);
    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_personal_project(with_sqlite: bool) -> TempProject {
        let dir = std::env::temp_dir().join(format!("awr-migrate-test-{}", Id::new()));
        fs::create_dir_all(dir.join(".awr")).unwrap();
        fs::write(
            dir.join("GOALS.md"),
            "# G-1: Ship Payments\n\n- status: active\n- success: Checkout settles cleanly\n",
        )
        .unwrap();
        fs::write(
            dir.join("work-ledger.yaml"),
            r#"work_items:
  - id: W-1
    title: Build payment schema
    status: completed
    goal: G-1
    acceptance:
      - Schema migration applies cleanly
  - id: W-2
    title: Implement checkout endpoint
    status: in_progress
    goal: G-1
    depends_on:
      - W-1
    acceptance:
      - Checkout returns receipt
      - Invalid card returns 400
  - id: W-3
    title: Add billing dashboard
    status: planned
    goal: G-1
    acceptance:
      - Dashboard renders totals
"#,
        )
        .unwrap();
        fs::write(
            dir.join(".awr/project.toml"),
            r#"[project]
name = "Payments Personal"
external_key = "payments"

[team]
enabled = true

[[sources]]
domain = "goal"
role = "primary"
path = "GOALS.md"
adapter = "markdown-heading-v1"

[[sources]]
domain = "ledger"
role = "primary"
path = "work-ledger.yaml"
adapter = "yaml-ledger-v1"
"#,
        )
        .unwrap();

        if with_sqlite {
            let db_path = dir.join(".awr/state.db");
            let mut store = Store::open(&db_path).unwrap();
            let manifest = Manifest::load(&dir).unwrap();
            let report = awr_source::index_project(&mut store, &dir, &manifest, true).unwrap();
            let project_id = report.project_id;
            let mut rev = report.project_revision;
            let (_, ev_event) = store
                .record_evidence(
                    project_id,
                    rev,
                    EvidenceDraft {
                        work_item_key: Some("W-1".into()),
                        external_key: "ev-schema-test".into(),
                        evidence_type: "test".into(),
                        level: EvidenceLevel::LocallyVerified,
                        summary: "cargo test schema passed".into(),
                        locator: "logs/schema-test.txt".into(),
                        sha256: Some("a".repeat(64)),
                        source_sha: Some("b".repeat(64)),
                        command: Some("cargo test".into()),
                        scope: vec!["W-1".into()],
                        branch_id: None,
                        verified_at: Some(1_700_000_000_000),
                    },
                )
                .unwrap();
            rev = ev_event.project_revision;
            let (started, start_ev) = store
                .start_session(
                    project_id,
                    rev,
                    SessionDraft {
                        work_item_key: Some("W-2".into()),
                        agent_id: "agent-local".into(),
                        provider: "codex".into(),
                        model: "gpt-5".into(),
                        branch_id: None,
                        claim: false,
                        claim_ttl_ms: None,
                    },
                )
                .unwrap();
            rev = start_ev.project_revision;
            let (_, cp_ev) = store
                .create_checkpoint(
                    project_id,
                    rev,
                    started.session.id,
                    CheckpointDraft {
                        context_hash: "c".repeat(64),
                        digest: "Implemented half of checkout endpoint".into(),
                        next_action: "Add 400 card validation test".into(),
                        open_loops: vec!["Verify webhook retry".into()],
                        changed_entities: vec!["W-2".into()],
                    },
                )
                .unwrap();
            rev = cp_ev.project_revision;
            let _ = store
                .end_session(project_id, rev, started.session.id, SessionOutcome::Ended)
                .unwrap();
        }
        TempProject(dir)
    }

    fn base_args() -> MigrateArgs {
        MigrateArgs {
            works: vec![],
            status: MigrateStatusFilter::All,
            workstream: Some("main".into()),
            team_url: None,
            project_key: None,
            remote: None,
            token_env: "AWR_MIGRATE_TEST_TOKEN".into(),
            dry_run: true,
            apply: false,
            offline: true,
            export_bundle: None,
            request_id: None,
        }
    }

    #[test]
    fn dry_run_is_deterministic_preserves_sqlite_readonly_and_computes_dependency_closure() {
        let proj = temp_personal_project(true);
        let root = proj.0.canonicalize().unwrap();
        let db_path = root.join(".awr/state.db");
        let db_before = sha256_hex(&fs::read(&db_path).unwrap());

        // Selecting only W-2 must automatically pull W-1 via dependency_closure, exclude W-3,
        // and carry both W-1 evidence provenance and W-2 checkpoint provenance.
        let mut args = base_args();
        args.works = vec!["W-2".into()];

        let plan1 = build_migration_plan(&root, &args, "main", None).unwrap();
        let plan2 = build_migration_plan(&root, &args, "main", None).unwrap();

        assert_eq!(plan1.provenance_sha256, plan2.provenance_sha256);
        assert_eq!(plan1.idempotency_key, plan2.idempotency_key);
        assert!(plan1.idempotency_key.starts_with("migrate-"));
        assert!(plan1.blockers.is_empty(), "{:?}", plan1.blockers);

        // Trust invariants (#340 / #347).
        assert_eq!(
            plan1.trust_guarantees.trust_level,
            "personal_unverified_provenance"
        );
        assert!(!plan1.trust_guarantees.grants_completion_receipt);
        assert!(!plan1.trust_guarantees.grants_lease_or_claim);
        assert!(!plan1.trust_guarantees.mutates_personal_sqlite);

        // Dependency closure pulled W-1 in for explicit selection W-2; W-3 excluded as unfinished.
        let selected: BTreeMap<&str, &WorkMigrationEntry> = plan1
            .selected_works
            .iter()
            .map(|w| (w.key.as_str(), w))
            .collect();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected["W-1"].selection_reason, "dependency_closure");
        assert_eq!(selected["W-2"].selection_reason, "explicit_selection");
        assert_eq!(selected["W-1"].evidence_count, 1);
        assert_eq!(selected["W-2"].checkpoint_count, 1);
        assert_eq!(plan1.total_acceptance_criteria, 3);
        assert_eq!(plan1.excluded_works.len(), 1);
        assert_eq!(plan1.excluded_works[0].key, "W-3");
        assert_eq!(plan1.unselected_unfinished_count, 1);
        assert_eq!(plan1.sqlite_coverage.selected_evidence_records, 1);
        assert_eq!(plan1.sqlite_coverage.selected_checkpoints, 1);
        assert!(plan1.evidence_provenance[0].provenance_sha256.len() == 64);
        assert!(!plan1.evidence_provenance[0].grants_completion_receipt);

        // .awr/state.db bytes must be 100% untouched.
        let db_after = sha256_hex(&fs::read(&db_path).unwrap());
        assert_eq!(db_before, db_after);
    }

    #[test]
    fn export_bundle_writes_provenance_files_and_refuses_nonempty_or_internal_target() {
        let proj = temp_personal_project(false);
        let root = proj.0.canonicalize().unwrap();
        let args = base_args();
        let plan = build_migration_plan(&root, &args, "main", None).unwrap();

        // Refuses writing inside .awr/.
        let inside_awr = root.join(".awr/export");
        assert!(export_provenance_bundle(&root, &inside_awr, &plan).is_err());

        // Exports cleanly to a new directory.
        let bundle = root.join("migration-bundle");
        export_provenance_bundle(&root, &bundle, &plan).unwrap();
        assert!(bundle.join("manifest.json").is_file());
        assert!(bundle.join("selection.json").is_file());
        assert!(bundle.join("provenance.json").is_file());
        assert!(bundle.join("sources/GOALS.md").is_file());
        assert!(bundle.join("sources/work-ledger.yaml").is_file());

        // Refuses silent overwrite of a non-empty directory.
        assert!(export_provenance_bundle(&root, &bundle, &plan).is_err());
    }

    #[test]
    fn migration_keeps_archived_work_inactive_and_preserves_recorded_outcomes() {
        let proj = temp_personal_project(false);
        let root = proj.0.canonicalize().unwrap();
        fs::write(
            root.join("work-ledger.yaml"),
            r#"work_items:
  - {id: A, title: Settled, status: completed, archived: true}
  - {id: B, title: Withdrawn, status: cancelled, archived: true}
  - {id: C, title: Retired, status: planned, archived: true}
"#,
        )
        .unwrap();
        let plan = build_migration_plan(&root, &base_args(), "main", None).unwrap();
        let statuses: Vec<_> = plan
            .selected_works
            .iter()
            .map(|w| w.personal_status.as_str())
            .collect();
        assert_eq!(statuses, ["completed", "cancelled", "archived"]);
        assert!(!plan.trust_guarantees.grants_completion_receipt);
    }

    #[test]
    fn dangling_dependency_creates_blocker_that_prevents_apply() {
        let proj = temp_personal_project(false);
        let root = proj.0.canonicalize().unwrap();
        fs::write(
            root.join("work-ledger.yaml"),
            "work_items:\n  - id: W-9\n    title: Broken dep\n    status: planned\n    depends_on:\n      - W-MISSING\n    acceptance:\n      - Passes\n",
        )
        .unwrap();
        let args = base_args();
        let plan = build_migration_plan(&root, &args, "main", None).unwrap();
        assert!(
            plan.blockers.iter().any(|b| b.code == "DanglingDependency"),
            "{:?}",
            plan.blockers
        );
    }

    fn spawn_mock_team_server(
        requests: Arc<Mutex<Vec<(String, Value)>>>,
        seen_ids: Arc<Mutex<BTreeMap<String, Value>>>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = match stream.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let Some(end) = header_end else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let body: Value =
                    serde_json::from_slice(&buf[end..end + content_len]).unwrap_or(json!({}));
                requests.lock().unwrap().push((path.clone(), body.clone()));

                let (status, resp) = if path == "/v1/projects/payments/query" {
                    match body.get("op").and_then(Value::as_str) {
                        Some("workstreams.list") => (
                            200,
                            json!({ "ok": true, "data": { "items": [{ "workstream_id": "ws-main", "external_key": "main" }] } }),
                        ),
                        Some("work.list") => (
                            200,
                            json!({ "ok": true, "data": { "items": [{ "external_key": "W-1" }] } }),
                        ),
                        _ => (400, json!({ "code": "InvalidInput" })),
                    }
                } else if path == "/v1/projects/payments/planning/suggest" {
                    let req_id = body
                        .get("request_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let mut map = seen_ids.lock().unwrap();
                    if let Some(prev) = map.get(&req_id) {
                        if prev == &body {
                            (
                                200,
                                json!({
                                    "ok": true,
                                    "replayed": true,
                                    "result": { "suggestion_id": format!("sug-{req_id}") }
                                }),
                            )
                        } else {
                            (
                                409,
                                json!({
                                    "code": "Conflict",
                                    "message": "request_id reused with divergent payload"
                                }),
                            )
                        }
                    } else {
                        map.insert(req_id.clone(), body);
                        (
                            200,
                            json!({
                                "ok": true,
                                "replayed": false,
                                "result": { "suggestion_id": format!("sug-{req_id}") }
                            }),
                        )
                    }
                } else {
                    (404, json!({ "code": "NotFound" }))
                };

                let payload = resp.to_string();
                let http_resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(http_resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn apply_submits_provenance_idempotently_and_rejects_divergent_reuse() {
        let proj = temp_personal_project(true);
        let root = proj.0.canonicalize().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen_ids = Arc::new(Mutex::new(BTreeMap::new()));
        let base_url = spawn_mock_team_server(requests.clone(), seen_ids);

        let parsed = Url::parse(&base_url).unwrap();
        let client = TeamClient::with_urls_and_token(
            build_project_url(&parsed, "payments", "query").unwrap(),
            build_project_url(&parsed, "payments", "command").unwrap(),
            build_project_url(&parsed, "payments", "planning/suggest").unwrap(),
            "awr1.test-cred.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        )
        .unwrap();
        let target = ResolvedRemoteTarget {
            project_key: "payments".into(),
            client,
        };

        let mut args = base_args();
        args.dry_run = false;
        args.apply = true;
        args.offline = false;
        args.request_id = Some("migrate-fixed-test".into());

        // Remote inspection detects W-1 already exists on target.
        let plan = build_migration_plan(&root, &args, "main", Some(&target)).unwrap();
        assert!(plan.remote_inspection.checked);
        assert_eq!(plan.remote_inspection.existing_selected_keys, vec!["W-1"]);

        // First apply creates suggestion.
        let batches = build_suggestion_batches(&plan).unwrap();
        assert_eq!(batches.len(), 1);
        let (req_id, keys, payload) = &batches[0];
        assert_eq!(req_id, "migrate-fixed-test");
        assert_eq!(keys, &vec!["W-1", "W-2", "W-3"]);
        assert_eq!(
            payload["proposed_notes"]["trust_guarantees"]["grants_completion_receipt"],
            false
        );
        let r1 = target.client.planning_suggest(payload).unwrap();
        assert_eq!(r1["replayed"], false);

        // Second apply on unchanged project replays idempotently.
        let r2 = target.client.planning_suggest(payload).unwrap();
        assert_eq!(r2["replayed"], true);

        // Divergent payload with same request_id fails closed with Conflict.
        let mut diverged = payload.clone();
        diverged["rationale"] = json!("mutated rationale");
        let err = target.client.planning_suggest(&diverged).unwrap_err();
        assert!(format!("{err:?}").contains("Conflict"), "{err:?}");
    }
}
