//! In-memory Personal AWR bundle parser for Web UI Strategy A import.
//!
//! Parses declarative Personal AWR files (`.awr/project.toml`, `GOALS.md`,
//! `work-ledger.yaml`, directory shards, etc.) strictly in memory using the
//! authoritative `awr-source` adapters—zero filesystem access, zero SQLite
//! reads, and zero parser drift relative to `awr team push`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use awr_core::{
    EntityKind, Error, Freshness, Id, Result, Source, WORKSTREAM_CATALOG_VERSION, Workstream,
    WorkstreamCatalog, WorkstreamState,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    BootstrapGoalSpec, BootstrapWorkSpec, BootstrapWorkstreamSpec, Manifest, ParseContext,
    PersonalStatusBreakdown, ProjectionBatch, SourceSnapshot, SourceSpec,
    derive_bootstrap_workstreams, fingerprint, render_bootstrap_workstream_ledger, source_adapter,
};

pub const MAX_PERSONAL_IMPORT_FILES: usize = 64;
pub const MAX_PERSONAL_IMPORT_FILE_BYTES: usize = 1024 * 1024; // 1 MiB per file
pub const MAX_PERSONAL_IMPORT_TOTAL_BYTES: usize = 3_500_000; // ~3.5 MiB total

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalImportFile {
    pub path: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalImportStrategySummary {
    pub strategy: String,
    pub active_works_count: usize,
    pub historical_baseline_count: usize,
    pub cancelled_works_count: usize,
    pub resolved_historical_dependencies: usize,
    pub goals_count: usize,
    #[serde(default)]
    pub status_breakdown: PersonalStatusBreakdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalImportPreview {
    pub suggested_key: String,
    pub suggested_title: String,
    pub source_project_key: String,
    pub matched_files: Vec<String>,
    pub request_id: String,
    pub provenance_sha256: String,
    pub strategy_a: PersonalImportStrategySummary,
    #[serde(default)]
    pub workstreams: Vec<BootstrapWorkstreamSpec>,
    pub goals: Vec<BootstrapGoalSpec>,
    pub works: Vec<BootstrapWorkSpec>,
    pub warnings: Vec<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
        } else if matches!(lower, '-' | '_' | ' ' | '/' | '.')
            && !out.is_empty()
            && !out.ends_with('-')
        {
            out.push('-');
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        "imported-project".into()
    } else {
        trimmed.to_string()
    }
}

fn normalize_relative_path(raw: &str) -> Result<String> {
    let replaced = raw.trim().replace('\\', "/");
    let trimmed = replaced.trim_start_matches("./");
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.len() > 256
        || trimmed.chars().any(char::is_control)
    {
        return Err(Error::InvalidInput(format!(
            "invalid import file path `{raw}`"
        )));
    }
    let mut segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(Error::InvalidInput(format!(
                "invalid import file path `{raw}`"
            )));
        }
        segments.push(seg);
    }
    let normalized = segments.join("/");
    let lower = normalized.to_ascii_lowercase();
    let file_name = segments.last().copied().unwrap_or("").to_ascii_lowercase();
    if file_name == ".env"
        || file_name.starts_with(".env.")
        || lower.starts_with(".awr/team/")
        || lower.starts_with(".awr/state.db")
        || lower.ends_with(".token")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
    {
        return Err(Error::InvalidInput(format!(
            "refused sensitive or runtime-only file `{normalized}`"
        )));
    }
    Ok(normalized)
}

fn extract_title_goal_id(title: &str) -> Option<&str> {
    let trimmed = title.trim();
    for sep in [":", "：", " - ", " — "] {
        if let Some((prefix, _)) = trimmed.split_once(sep) {
            let token = prefix.trim();
            if !token.is_empty()
                && token.len() <= 32
                && token.as_bytes()[0].is_ascii_alphabetic()
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                && token
                    .bytes()
                    .any(|b| b.is_ascii_digit() || matches!(b, b'-' | b'_'))
            {
                return Some(token);
            }
        }
    }
    None
}

fn strip_leading_goal_id<'a>(goal_key: &str, title: &'a str) -> &'a str {
    let trimmed = title.trim();
    for sep in [":", "：", " - ", " — "] {
        if let Some((prefix, rest)) = trimmed.split_once(sep) {
            if prefix.trim().eq_ignore_ascii_case(goal_key) {
                let clean = rest.trim();
                if !clean.is_empty() {
                    return clean;
                }
            }
        }
    }
    trimmed
}

fn extract_markdown_bullet_status(summary: &str) -> Option<String> {
    for line in summary.lines().take(12) {
        let trimmed = line.trim().trim_start_matches(['-', '*']).trim();
        let unbold = trimmed
            .trim_start_matches("**")
            .trim_start_matches("__")
            .trim();
        let lower = unbold.to_ascii_lowercase();
        let rest = if let Some(after) = lower.strip_prefix("status") {
            &unbold[unbold.len() - after.len()..]
        } else {
            continue;
        };
        let rest = rest
            .trim_start_matches("**")
            .trim_start_matches("__")
            .trim();
        let Some(val) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')) else {
            continue;
        };
        let clean = val
            .trim()
            .trim_matches(['`', '*', '_', '"', '\''])
            .trim()
            .to_ascii_lowercase();
        if matches!(
            clean.as_str(),
            "active"
                | "confirmed"
                | "completed"
                | "done"
                | "planned"
                | "draft"
                | "archived"
                | "cancelled"
                | "proposed"
        ) {
            return Some(if clean == "done" {
                "completed".into()
            } else {
                clean
            });
        }
    }
    None
}

fn canonical_goal_key(
    raw_key: &str,
    title: &str,
    referenced_goal_keys: &BTreeSet<String>,
) -> String {
    let trimmed = raw_key.trim();
    let candidate = if !trimmed.is_empty() && !trimmed.contains("://") && trimmed.len() <= 128 {
        trimmed.to_string()
    } else if let Some(prefix_id) = extract_title_goal_id(title) {
        prefix_id.to_string()
    } else if let Some((_, frag)) = trimmed.split_once('#') {
        let clean = frag.trim();
        if let Some(matched) = referenced_goal_keys
            .iter()
            .find(|rk| rk.eq_ignore_ascii_case(clean))
        {
            matched.clone()
        } else if !clean.is_empty() {
            clean.chars().take(96).collect()
        } else {
            sanitize_slug(title)
        }
    } else {
        sanitize_slug(title)
    };

    if candidate.is_empty() {
        "goal".to_string()
    } else {
        candidate.chars().take(96).collect::<String>()
    }
}

fn parse_in_memory_source(
    adapter_name: &str,
    domain: &str,
    rel_path: &str,
    text: &str,
    spec: &SourceSpec,
) -> Result<ProjectionBatch> {
    let adapter = source_adapter(adapter_name)?;
    let bytes = text.as_bytes().to_vec();
    let fp = fingerprint(&bytes);
    let locator = format!("project://{rel_path}");
    let format = if rel_path.ends_with(".md") || rel_path.ends_with(".markdown") {
        "markdown"
    } else if rel_path.ends_with(".json") {
        "json"
    } else {
        "yaml"
    };
    let source = Source {
        id: Id::from(1),
        project_id: Id::from(1),
        domain: domain.into(),
        role: spec.role.clone(),
        locator: locator.clone(),
        format: format.into(),
        adapter: adapter_name.into(),
        revision: 0,
        fingerprint: fp.clone(),
        freshness: Freshness::Fresh,
        config: serde_json::json!({}),
    };
    let snapshot = SourceSnapshot {
        locator,
        bytes,
        fingerprint: fp,
        content_review: None,
    };
    let context = ParseContext {
        source: &source,
        existing_ids: BTreeMap::new(),
    };
    adapter.parse(&snapshot, &context, spec)
}

fn synthetic_spec(domain: &str, path: &str, adapter: &str) -> SourceSpec {
    SourceSpec {
        domain: domain.into(),
        role: "primary".into(),
        path: Some(PathBuf::from(path)),
        locator: None,
        adapter: adapter.into(),
        options: toml::Table::new(),
    }
}

fn looks_like_workstream_ledger(text: &str) -> bool {
    text.lines()
        .any(|line| line.trim_start().starts_with("workstreams:"))
}

fn ingest_batch(
    batch: ProjectionBatch,
    raw_goals: &mut Vec<awr_core::Goal>,
    raw_works: &mut BTreeMap<String, awr_core::WorkItem>,
    deps_by_work: &mut BTreeMap<String, BTreeSet<String>>,
    goals_by_work: &mut BTreeMap<String, BTreeSet<String>>,
    evidence_by_work: &mut BTreeMap<String, Vec<String>>,
) {
    for goal in batch.goals {
        raw_goals.push(goal);
    }
    for work in batch.work_items {
        raw_works.insert(work.meta.external_key.clone(), work);
    }
    for ev in batch.evidence {
        let digest = ev
            .sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                let material = format!("{}|{}|{}", ev.locator, ev.summary, ev.evidence_type);
                sha256_hex(material.as_bytes())
            });
        for scope_key in &ev.scope {
            let trimmed = scope_key.trim();
            if !trimmed.is_empty() {
                let list = evidence_by_work.entry(trimmed.to_owned()).or_default();
                if !list.contains(&digest) {
                    list.push(digest.clone());
                }
            }
        }
    }
    for edge in batch.edges {
        if edge.from_kind == EntityKind::WorkItem
            && edge.to_kind == EntityKind::WorkItem
            && edge.relation == "depends_on"
        {
            deps_by_work
                .entry(edge.from_key)
                .or_default()
                .insert(edge.to_key);
        } else if edge.from_kind == EntityKind::WorkItem
            && edge.to_kind == EntityKind::Goal
            && edge.relation == "supports"
        {
            goals_by_work
                .entry(edge.from_key)
                .or_default()
                .insert(edge.to_key);
        }
    }
}

/// Parse an uploaded in-memory bundle of Personal AWR files into a validated
/// Strategy A preview ready for atomic Team bootstrap.
pub fn parse_personal_import_bundle(
    files: &[PersonalImportFile],
    folder_hint: Option<&str>,
) -> Result<PersonalImportPreview> {
    if files.is_empty() {
        return Err(Error::InvalidInput(
            "at least one project source file is required".into(),
        ));
    }
    if files.len() > MAX_PERSONAL_IMPORT_FILES {
        return Err(Error::InvalidInput(format!(
            "import bundle exceeds the {MAX_PERSONAL_IMPORT_FILES} file limit"
        )));
    }

    let mut file_map: BTreeMap<String, String> = BTreeMap::new();
    let mut total_bytes: usize = 0;
    for entry in files {
        let normalized = normalize_relative_path(&entry.path)?;
        let len = entry.text.len();
        if len > MAX_PERSONAL_IMPORT_FILE_BYTES {
            return Err(Error::InvalidInput(format!(
                "file `{normalized}` exceeds the 1 MiB limit"
            )));
        }
        total_bytes = total_bytes.saturating_add(len);
        if total_bytes > MAX_PERSONAL_IMPORT_TOTAL_BYTES {
            return Err(Error::InvalidInput(
                "import bundle exceeds the 3.5 MiB total limit".into(),
            ));
        }
        file_map.insert(normalized, entry.text.clone());
    }

    let mut warnings: Vec<String> = Vec::new();
    let mut matched_files: BTreeSet<String> = BTreeSet::new();
    let mut raw_goals: Vec<awr_core::Goal> = Vec::new();
    let mut raw_works: BTreeMap<String, awr_core::WorkItem> = BTreeMap::new();
    let mut deps_by_work: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut goals_by_work: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut evidence_by_work: BTreeMap<String, Vec<String>> = BTreeMap::new();

    let mut suggested_title = folder_hint
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .unwrap_or("Imported Project")
        .chars()
        .take(120)
        .collect::<String>();
    let mut source_project_key = sanitize_slug(&suggested_title);

    if let Some(manifest_text) = file_map.get(".awr/project.toml") {
        let manifest = Manifest::parse(manifest_text)?;
        matched_files.insert(".awr/project.toml".into());
        if !manifest.project.name.trim().is_empty() {
            suggested_title = manifest.project.name.trim().chars().take(120).collect();
        }
        if let Some(ext) = manifest
            .project
            .external_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            source_project_key = sanitize_slug(ext);
        } else {
            source_project_key = sanitize_slug(&suggested_title);
        }

        for spec in &manifest.sources {
            if !matches!(spec.domain.as_str(), "goal" | "ledger") {
                continue;
            }
            let Some(spec_path) = spec.path.as_ref() else {
                continue;
            };
            let rel_raw = spec_path.to_string_lossy().replace('\\', "/");
            let rel = rel_raw.trim_start_matches("./").trim_end_matches('/');
            if rel.is_empty() {
                continue;
            }
            match spec.adapter.as_str() {
                "yaml-ledger-v1"
                | "yaml-workstream-ledger-v1"
                | "markdown-ledger-v1"
                | "markdown-heading-v1" => {
                    if let Some(content) = file_map.get(rel) {
                        let batch = parse_in_memory_source(
                            &spec.adapter,
                            &spec.domain,
                            rel,
                            content,
                            spec,
                        )?;
                        matched_files.insert(rel.to_string());
                        ingest_batch(
                            batch,
                            &mut raw_goals,
                            &mut raw_works,
                            &mut deps_by_work,
                            &mut goals_by_work,
                            &mut evidence_by_work,
                        );
                    } else {
                        warnings.push(format!(
                            "Declared source `{rel}` was not included in upload."
                        ));
                    }
                }
                "yaml-directory-v1" | "markdown-directory-v1" => {
                    let prefix = format!("{rel}/");
                    let single_adapter = if spec.adapter == "yaml-directory-v1" {
                        "yaml-ledger-v1"
                    } else {
                        "markdown-heading-v1"
                    };
                    let mut count = 0usize;
                    for (path, content) in &file_map {
                        if !path.starts_with(&prefix) {
                            continue;
                        }
                        let is_yaml = path.ends_with(".yaml") || path.ends_with(".yml");
                        let is_md = path.ends_with(".md") || path.ends_with(".markdown");
                        if (spec.adapter == "yaml-directory-v1" && !is_yaml)
                            || (spec.adapter == "markdown-directory-v1" && !is_md)
                        {
                            continue;
                        }
                        let file_spec = synthetic_spec(&spec.domain, path, single_adapter);
                        let batch = parse_in_memory_source(
                            single_adapter,
                            &spec.domain,
                            path,
                            content,
                            &file_spec,
                        )?;
                        matched_files.insert(path.clone());
                        ingest_batch(
                            batch,
                            &mut raw_goals,
                            &mut raw_works,
                            &mut deps_by_work,
                            &mut goals_by_work,
                            &mut evidence_by_work,
                        );
                        count += 1;
                    }
                    if count == 0 {
                        warnings.push(format!(
                            "No files found under declared source directory `{rel}`."
                        ));
                    }
                }
                other => {
                    warnings.push(format!(
                        "Skipped unsupported source adapter `{other}` for `{rel}`."
                    ));
                }
            }
        }

        // Many Personal AWR repositories keep `GOALS.md` in the root without
        // declaring it in `.awr/project.toml`, while `work-ledger.yaml` only
        // embeds a subset of goals (leaving referenced goals orphaned). Merge
        // any uploaded root `GOALS.md` / `GOAL.md` automatically as a fallback.
        let undeclared_goal_files: Vec<String> = file_map
            .keys()
            .filter(|path| {
                !path.contains('/')
                    && !matched_files.contains(*path)
                    && matches!(path.to_ascii_lowercase().as_str(), "goals.md" | "goal.md")
            })
            .cloned()
            .collect();
        for path in undeclared_goal_files {
            if let Some(content) = file_map.get(&path) {
                let spec = synthetic_spec("goal", &path, "markdown-heading-v1");
                if let Ok(batch) =
                    parse_in_memory_source("markdown-heading-v1", "goal", &path, content, &spec)
                {
                    if !batch.goals.is_empty() {
                        matched_files.insert(path.clone());
                        let has_explicit_id_goals = batch
                            .goals
                            .iter()
                            .any(|g| extract_title_goal_id(&g.title).is_some());
                        for g in batch.goals {
                            let explicit = extract_title_goal_id(&g.title).is_some();
                            // Skip wrapper document headings like `# Project Goals` when
                            // the file defines explicit ID-prefixed goal sections (`## G-01: ...`).
                            if has_explicit_id_goals && !explicit {
                                continue;
                            }
                            raw_goals.push(g);
                        }
                    }
                }
            }
        }
    } else {
        // Direct file / manifest-free folder auto-detection.
        let mut ledger_candidates: Vec<String> = Vec::new();
        let mut goal_candidates: Vec<String> = Vec::new();
        for path in file_map.keys() {
            let file_name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
            if matches!(
                file_name.as_str(),
                "work-ledger.yaml" | "work-ledger.yml" | "ledger.yaml" | "ledger.yml"
            ) {
                ledger_candidates.push(path.clone());
            } else if matches!(file_name.as_str(), "goals.md" | "goal.md") {
                goal_candidates.push(path.clone());
            }
        }
        if ledger_candidates.is_empty() {
            for path in file_map.keys() {
                let lower = path.to_ascii_lowercase();
                if lower.ends_with(".yaml") || lower.ends_with(".yml") {
                    ledger_candidates.push(path.clone());
                }
            }
        }
        for path in &goal_candidates {
            if let Some(content) = file_map.get(path) {
                let spec = synthetic_spec("goal", path, "markdown-heading-v1");
                if let Ok(batch) =
                    parse_in_memory_source("markdown-heading-v1", "goal", path, content, &spec)
                {
                    matched_files.insert(path.clone());
                    ingest_batch(
                        batch,
                        &mut raw_goals,
                        &mut raw_works,
                        &mut deps_by_work,
                        &mut goals_by_work,
                        &mut evidence_by_work,
                    );
                }
            }
        }
        for path in &ledger_candidates {
            if let Some(content) = file_map.get(path) {
                let adapter = if looks_like_workstream_ledger(content) {
                    "yaml-workstream-ledger-v1"
                } else {
                    "yaml-ledger-v1"
                };
                let spec = synthetic_spec("ledger", path, adapter);
                let batch = parse_in_memory_source(adapter, "ledger", path, content, &spec)?;
                matched_files.insert(path.clone());
                ingest_batch(
                    batch,
                    &mut raw_goals,
                    &mut raw_works,
                    &mut deps_by_work,
                    &mut goals_by_work,
                    &mut evidence_by_work,
                );
            }
        }
        if raw_works.is_empty() {
            // Fallback: try markdown-ledger-v1 on TASKS.md / WORK.md / work-ledger.md.
            for path in file_map.keys() {
                let file_name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
                if matches!(
                    file_name.as_str(),
                    "tasks.md" | "work.md" | "work-ledger.md"
                ) {
                    if let Some(content) = file_map.get(path) {
                        let spec = synthetic_spec("ledger", path, "markdown-ledger-v1");
                        if let Ok(batch) = parse_in_memory_source(
                            "markdown-ledger-v1",
                            "ledger",
                            path,
                            content,
                            &spec,
                        ) {
                            if !batch.work_items.is_empty() {
                                matched_files.insert(path.clone());
                                ingest_batch(
                                    batch,
                                    &mut raw_goals,
                                    &mut raw_works,
                                    &mut deps_by_work,
                                    &mut goals_by_work,
                                    &mut evidence_by_work,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if raw_works.is_empty() {
        return Err(Error::InvalidInput(
            "no recognizable AWR work items found in the selected files".into(),
        ));
    }

    let referenced_goal_keys: BTreeSet<String> = goals_by_work
        .values()
        .flat_map(|set| set.iter().cloned())
        .collect();
    let mut goals_by_key: BTreeMap<String, BootstrapGoalSpec> = BTreeMap::new();
    let mut seen_lower: BTreeMap<String, String> = BTreeMap::new();
    for g in raw_goals {
        let key = canonical_goal_key(&g.meta.external_key, &g.title, &referenced_goal_keys);
        let lower = key.to_ascii_lowercase();
        let status =
            if g.status.trim().is_empty() || g.status.trim().eq_ignore_ascii_case("unknown") {
                extract_markdown_bullet_status(&g.summary).unwrap_or_else(|| "active".to_string())
            } else {
                g.status.trim().to_string()
            };
        let title = if g.meta.external_key.contains("://") {
            strip_leading_goal_id(&key, &g.title).to_string()
        } else {
            g.title
        };
        if let Some(existing_key) = seen_lower.get(&lower) {
            if let Some(existing) = goals_by_key.get_mut(existing_key) {
                if existing.success_criteria.is_empty() && !g.success_criteria.is_empty() {
                    existing.success_criteria = g.success_criteria;
                }
            }
            continue;
        }
        seen_lower.insert(lower, key.clone());
        goals_by_key.insert(
            key.clone(),
            BootstrapGoalSpec {
                key,
                title,
                status,
                success_criteria: g.success_criteria,
            },
        );
    }
    let goals: Vec<BootstrapGoalSpec> = goals_by_key.into_values().collect();

    let all_work_keys: BTreeSet<String> = raw_works.keys().cloned().collect();
    let mut works: Vec<BootstrapWorkSpec> = Vec::with_capacity(raw_works.len());
    let mut milestones_by_work: BTreeMap<String, String> = BTreeMap::new();
    for (key, item) in &raw_works {
        if let Some(ms) = item
            .milestone
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            milestones_by_work.insert(key.clone(), ms.to_owned());
        }
        let mut dependencies = Vec::new();
        if let Some(deps) = deps_by_work.get(key) {
            for dep in deps {
                if all_work_keys.contains(dep) {
                    dependencies.push(dep.clone());
                } else {
                    warnings.push(format!(
                        "Ignored missing dependency `{dep}` referenced by `{key}`."
                    ));
                }
            }
        }
        let goal_keys: Vec<String> = goals_by_work
            .get(key)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        let personal_status =
            if item.status == awr_core::WorkStatus::Unknown && !item.raw_status.trim().is_empty() {
                match item.raw_status.trim().to_ascii_lowercase().as_str() {
                    "done" | "completed" | "complete" | "finished" | "closed" => {
                        "completed".to_string()
                    }
                    "archived" => "archived".to_string(),
                    "cancelled" | "canceled" => "cancelled".to_string(),
                    "in-progress" | "in_progress" | "wip" | "doing" | "working" => {
                        "in_progress".to_string()
                    }
                    "blocked" | "waiting" | "stuck" => "blocked".to_string(),
                    "planned" | "backlog" | "todo" => "planned".to_string(),
                    "ready" | "open" => "ready".to_string(),
                    "draft" => "draft".to_string(),
                    _ => item.status.label().to_string(),
                }
            } else {
                item.status.label().to_string()
            };
        // Archiving hides work from navigation without changing its recorded outcome.
        let personal_status =
            if item.archived && !matches!(personal_status.as_str(), "completed" | "cancelled") {
                "archived".to_string()
            } else {
                personal_status
            };
        works.push(BootstrapWorkSpec {
            key: key.clone(),
            title: item.title.clone(),
            personal_status,
            workstream_key: None,
            acceptance: item.acceptance.clone(),
            dependencies,
            goal_keys,
            scope_paths: item.paths.clone(),
            evidence_provenance_sha256s: evidence_by_work.remove(key).unwrap_or_default(),
            checkpoint_provenance_sha256s: Vec::new(),
        });
    }

    let workstreams = derive_bootstrap_workstreams(&goals, &mut works, &milestones_by_work);

    // Dry-run through the exact Strategy A compiler to guarantee bootstrap validity.
    let preview_ws_id = Id::new();
    let mut catalog_streams = vec![Workstream {
        id: preview_ws_id,
        project_id: "preview".into(),
        external_key: "main".into(),
        title: "Main".into(),
        state: WorkstreamState::Active,
        authority_version: 1,
        goal_keys: Vec::new(),
        acceptance_contracts: Vec::new(),
    }];
    for ws in &workstreams {
        catalog_streams.push(Workstream {
            id: Id::new(),
            project_id: "preview".into(),
            external_key: ws.key.clone(),
            title: ws.title.clone(),
            state: WorkstreamState::Active,
            authority_version: 1,
            goal_keys: ws.goal_keys.clone(),
            acceptance_contracts: Vec::new(),
        });
    }
    let synthetic_catalog = WorkstreamCatalog {
        version: WORKSTREAM_CATALOG_VERSION,
        project_id: "preview".into(),
        legacy_default: Some(preview_ws_id),
        workstreams: catalog_streams,
    };
    let rendered =
        render_bootstrap_workstream_ledger(&synthetic_catalog, Some("main"), &goals, &works)?;

    let provenance_material: Vec<serde_json::Value> = matched_files
        .iter()
        .filter_map(|p| {
            file_map.get(p).map(|text| {
                serde_json::json!({
                    "path": p,
                    "sha256": sha256_hex(text.as_bytes()),
                })
            })
        })
        .collect();
    let provenance_bytes =
        serde_json::to_vec(&provenance_material).expect("provenance JSON serializes");
    let provenance_sha256 = sha256_hex(&provenance_bytes);
    let request_id = format!("web-import-{}", &provenance_sha256[..16]);

    Ok(PersonalImportPreview {
        suggested_key: source_project_key.clone(),
        suggested_title,
        source_project_key,
        matched_files: matched_files.into_iter().collect(),
        request_id,
        provenance_sha256,
        strategy_a: PersonalImportStrategySummary {
            strategy: "A_active_clean_historical_baseline".into(),
            active_works_count: rendered.active_works_count,
            historical_baseline_count: rendered.historical_baseline_count,
            cancelled_works_count: rendered.cancelled_works_count,
            resolved_historical_dependencies: rendered.resolved_historical_dependencies,
            goals_count: rendered.goals_count,
            status_breakdown: rendered.status_breakdown,
        },
        workstreams,
        goals,
        works,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_project_and_computes_strategy_a_summary() {
        let files = vec![
            PersonalImportFile {
                path: ".awr/project.toml".into(),
                text: r#"[project]
name = "Checkout Platform"
external_key = "checkout-platform"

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
"#
                .into(),
            },
            PersonalImportFile {
                path: "GOALS.md".into(),
                text: "# G-1: Launch Checkout\n\n- status: active\n".into(),
            },
            PersonalImportFile {
                path: "work-ledger.yaml".into(),
                text: r#"work_items:
  - id: W-DONE
    title: Build payment schema
    status: completed
    goal: G-1
    acceptance:
      - Migration passes
  - id: W-CANCEL
    title: Legacy experiment
    status: cancelled
    goal: G-1
  - id: W-ACTIVE
    title: Checkout API
    status: in_progress
    goal: G-1
    depends_on:
      - W-DONE
    acceptance:
      - Returns receipt
  - id: W-NEXT
    title: Checkout UI
    status: planned
    goal: G-1
    depends_on:
      - W-ACTIVE
      - W-DONE
"#
                .into(),
            },
        ];

        let preview = parse_personal_import_bundle(&files, Some("local-dir")).unwrap();
        assert_eq!(preview.suggested_title, "Checkout Platform");
        assert_eq!(preview.suggested_key, "checkout-platform");
        assert_eq!(preview.strategy_a.active_works_count, 2);
        assert_eq!(preview.strategy_a.historical_baseline_count, 1);
        assert_eq!(preview.strategy_a.cancelled_works_count, 1);
        assert_eq!(preview.strategy_a.resolved_historical_dependencies, 2);
        assert_eq!(preview.strategy_a.goals_count, 1);
        assert_eq!(preview.goals[0].key, "G-1");
        assert_eq!(preview.goals[0].status, "active");
        assert!(preview.request_id.starts_with("web-import-"));
    }

    #[test]
    fn parses_direct_files_without_manifest() {
        let files = vec![
            PersonalImportFile {
                path: "GOALS.md".into(),
                text: "# G-1: Ship Search\n".into(),
            },
            PersonalImportFile {
                path: "work-ledger.yaml".into(),
                text: r#"work_items:
  - id: S-1
    title: Build index
    status: done
    goal: G-1
  - id: S-2
    title: Query UI
    status: ready
    goal: G-1
    depends_on: [S-1]
"#
                .into(),
            },
        ];

        let preview = parse_personal_import_bundle(&files, Some("Search App")).unwrap();
        assert_eq!(preview.suggested_title, "Search App");
        assert_eq!(preview.suggested_key, "search-app");
        assert_eq!(preview.strategy_a.active_works_count, 1);
        assert_eq!(preview.strategy_a.historical_baseline_count, 1);
        assert_eq!(preview.strategy_a.resolved_historical_dependencies, 1);
        assert_eq!(preview.strategy_a.goals_count, 1);
    }

    #[test]
    fn archives_preserve_terminal_outcomes_without_inventing_completion() {
        let files = [PersonalImportFile {
            path: "work-ledger.yaml".into(),
            text: r#"work_items:
  - {id: A, title: Settled, status: completed, archived: true}
  - {id: B, title: Withdrawn, status: cancelled, archived: true}
  - {id: C, title: Retired, status: planned, archived: true}
"#
            .into(),
        }];
        let preview = parse_personal_import_bundle(&files, None).unwrap();
        let statuses: Vec<_> = preview
            .works
            .iter()
            .map(|w| w.personal_status.as_str())
            .collect();
        assert_eq!(statuses, ["completed", "cancelled", "archived"]);
    }

    #[test]
    fn rejects_sensitive_and_traversal_paths() {
        let traversal = vec![PersonalImportFile {
            path: "../etc/passwd".into(),
            text: "bad".into(),
        }];
        assert!(parse_personal_import_bundle(&traversal, None).is_err());

        let token_file = vec![PersonalImportFile {
            path: ".awr/team/owner.token".into(),
            text: "secret".into(),
        }];
        assert!(parse_personal_import_bundle(&token_file, None).is_err());

        let env_file = vec![PersonalImportFile {
            path: ".env.local".into(),
            text: "SECRET=1".into(),
        }];
        assert!(parse_personal_import_bundle(&env_file, None).is_err());
    }

    #[test]
    fn merges_undeclared_root_goals_md_and_preserves_historical_dag() {
        let files = vec![
            PersonalImportFile {
                path: ".awr/project.toml".into(),
                text: r#"[project]
name = "OriginOne Lumen"
external_key = "originone-lumen-agent"

[[sources]]
domain = "ledger"
role = "primary"
path = "work-ledger.yaml"
adapter = "yaml-ledger-v1"
"#
                .into(),
            },
            PersonalImportFile {
                path: "GOALS.md".into(),
                text: r#"# OriginOne Lumen Goals

## G-01: Core Engine
- **Status**: completed

## G-07: Dual-Engine Architecture
- **Status**: completed
"#
                .into(),
            },
            PersonalImportFile {
                path: "work-ledger.yaml".into(),
                text: r#"goals:
  - id: G-01
    title: Pure-Rust Lumen Backend
    status: active
work_items:
  - id: H-1
    title: Historical Root
    status: completed
    goal: [G-01]
  - id: H-2
    title: Historical Child
    status: completed
    goal: [G-07]
    depends_on: [H-1]
  - id: A-1
    title: Active Task
    status: in_progress
    goal: [G-07]
    depends_on: [H-2]
"#
                .into(),
            },
        ];

        let preview = parse_personal_import_bundle(&files, None).unwrap();
        let goal_keys: Vec<&str> = preview.goals.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(goal_keys, vec!["G-01", "G-07"]);
        assert_eq!(preview.goals[0].title, "Pure-Rust Lumen Backend");
        assert_eq!(preview.goals[1].title, "Dual-Engine Architecture");
        assert_eq!(preview.goals[1].status, "completed");
        assert_eq!(preview.workstreams.len(), 2);
        let ws_keys: Vec<&str> = preview.workstreams.iter().map(|w| w.key.as_str()).collect();
        assert_eq!(ws_keys, vec!["g-07", "g-01"]);
        assert_eq!(preview.workstreams[0].title, "Dual-Engine Architecture");
        assert_eq!(preview.workstreams[1].title, "Pure-Rust Lumen Backend");
        let work_ws: BTreeMap<&str, Option<&str>> = preview
            .works
            .iter()
            .map(|w| (w.key.as_str(), w.workstream_key.as_deref()))
            .collect();
        assert_eq!(work_ws["H-1"], Some("g-01"));
        assert_eq!(work_ws["H-2"], Some("g-07"));
        assert_eq!(work_ws["A-1"], Some("g-07"));

        let ws_id = Id::new();
        let mut streams = vec![Workstream {
            id: ws_id,
            project_id: "test".into(),
            external_key: "main".into(),
            title: "Main".into(),
            state: WorkstreamState::Active,
            authority_version: 1,
            goal_keys: Vec::new(),
            acceptance_contracts: Vec::new(),
        }];
        for ws in &preview.workstreams {
            streams.push(Workstream {
                id: Id::new(),
                project_id: "test".into(),
                external_key: ws.key.clone(),
                title: ws.title.clone(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: ws.goal_keys.clone(),
                acceptance_contracts: Vec::new(),
            });
        }
        let catalog = WorkstreamCatalog {
            version: WORKSTREAM_CATALOG_VERSION,
            project_id: "test".into(),
            legacy_default: Some(ws_id),
            workstreams: streams,
        };
        let rendered = render_bootstrap_workstream_ledger(
            &catalog,
            Some("main"),
            &preview.goals,
            &preview.works,
        )
        .unwrap();
        assert_eq!(rendered.resolved_historical_dependencies, 1);
        let history = crate::parse_workstream_ledger_history(&rendered.ledger_bytes).unwrap();
        assert_eq!(
            history["H-1"].historical_origin.as_deref(),
            Some("personal_completed_baseline_v2")
        );
        assert_eq!(history["H-2"].historical_dependencies, vec!["H-1"]);
        assert_eq!(history["A-1"].historical_dependencies, vec!["H-2"]);
    }
}
