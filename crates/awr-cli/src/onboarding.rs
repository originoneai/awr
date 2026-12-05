//! Bounded, reviewable project intake. Existing documents remain authoritative.
use awr_core::{AuthorityMode, Error, Result};
use awr_source::{Manifest, ProjectConfig, SourceSpec};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Explicit source mapping; with --write-draft the draft maps exactly the listed sources.
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    #[arg(long)]
    pub accept: bool,
    /// Accept only the source/configuration/ignore effects with this preview fingerprint.
    #[arg(long, requires = "accept")]
    pub expected_preview: Option<String>,
    /// User-stated project goal; otherwise the initial work is to establish one.
    #[arg(long, conflicts_with = "manifest")]
    pub goal: Option<String>,
    /// Interpret an existing ledger status without changing it: --status-map pending=planned.
    #[arg(long, conflicts_with_all=["manifest","from_draft"])]
    pub status_map: Vec<String>,
    /// Map a canonical work field to its original source key/column: --field-map title=task_name.
    #[arg(long, conflicts_with_all=["manifest","from_draft"])]
    pub field_map: Vec<String>,
    /// Save a reviewable JSON draft without initializing the project.
    #[arg(long, conflicts_with_all=["accept","from_draft"])]
    pub write_draft: Option<PathBuf>,
    /// Apply a reviewed draft whose inventory fingerprint still matches this directory.
    #[arg(long, conflicts_with_all=["manifest","goal"])]
    pub from_draft: Option<PathBuf>,
    /// Exclude a project-relative file or directory path from intake scanning and auto-mapping (repeatable).
    #[arg(long, value_name = "PATH", conflicts_with_all=["manifest","from_draft"])]
    pub exclude: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum IntakeCommand {
    /// Scan a file for Agent review, or archive an explicit byte-bound decision.
    Review {
        #[arg(
            long,
            required_unless_present = "from_review",
            conflicts_with = "from_review"
        )]
        source: Option<PathBuf>,
        #[arg(long, conflicts_with = "from_review")]
        write_draft: Option<PathBuf>,
        #[arg(long, conflicts_with = "source")]
        from_review: Option<PathBuf>,
    },
    /// Refresh projections and return ordered organization actions; never edits source files.
    Inspect {
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        source_sha: Option<String>,
    },
}

pub fn inspect(root: &Path, command: &IntakeCommand, json_output: bool) -> Result<()> {
    match command {
        IntakeCommand::Review {
            source,
            write_draft,
            from_review,
        } => {
            if let Some(path) = from_review {
                let bytes = awr_source::read_capped(path, 1024 * 1024)?;
                let review: awr_source::ProjectContentReview = serde_json::from_slice(&bytes)
                    .map_err(|_| Error::InvalidInput("invalid content review JSON".into()))?;
                let archived = awr_source::archive_content_review(root, &review)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"status":"review_archived","receipt":archived,"source_sha256":review.review.assessment.source_sha256,"next_action":"Retry init or source reindex. Editing the source or changing detector policy requires a new review."})
                    )?
                );
            } else {
                let review = awr_source::scan_content_review(root, source.as_deref().unwrap())?;
                let status = if review.review.assessment.findings.is_empty() {
                    "clear"
                } else if review
                    .review
                    .assessment
                    .findings
                    .iter()
                    .any(|f| !f.reviewable)
                {
                    "blocked"
                } else {
                    "review_required"
                };
                let bytes = serde_json::to_vec_pretty(&review)?;
                if let Some(path) = write_draft {
                    let mut file = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"status":status,"review":review,"next_action":"Read the exact source locally. Remove or redact real sensitive data and rescan. For unchanged public findings, fill reviewer, reviewed_at (Unix milliseconds) and one decision {finding_id,reason} per finding; submit with intake review --from-review. Nonreviewable findings cannot be approved."})
                    )?
                );
            }
            Ok(())
        }
        IntakeCommand::Inspect { branch, source_sha } => crate::query::status(
            root,
            branch.as_deref(),
            source_sha.as_deref(),
            json_output,
            false,
        ),
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FileFact {
    path: String,
    bytes: u64,
    sha256: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IntakeDraft {
    schema_version: u32,
    project_root: String,
    inventory_fingerprint: String,
    inventory: Vec<FileFact>,
    /// Source paths whose documents were read for the inventory. Absent when the whole project was read; present
    /// when the owner's manifest chose the sources, so a file left out of it is listed but never read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inventory_scope: Option<Vec<String>>,
    /// Project-relative paths explicitly excluded via `--exclude` during intake.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    excluded_paths: Vec<String>,
    git: Value,
    authority_mapping: Manifest,
    generated_files: BTreeMap<String, String>,
    gaps: Vec<String>,
    ambiguous_domains: Vec<String>,
    observations: Vec<String>,
}

const PREFIX: &str = ".awr/intake/";
/// Deepest directory level the intake walk descends into. Subtrees below this
/// are skipped and reported as observations instead of failing the intake.
const DEPTH_LIMIT: usize = 12;
/// Directory names never descended into during intake. SKIP matches at any
/// depth, so only unambiguous framework/dependency output names belong here;
/// ambiguous names (vendor, coverage, Pods) are walked so authored documents
/// under them are still indexed, and overly deep trees are handled by the
/// depth skip above, which reports every skipped subtree as an observation.
const SKIP: &[&str] = &[
    ".git",
    ".awr",
    ".codex",
    ".kimi",
    ".local",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "_next",
    ".nuxt",
    ".output",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".gradle",
    ".terraform",
    ".dart_tool",
    ".cache",
];
fn document(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("md" | "yaml" | "yml" | "toml" | "json")
    )
}
/// Whether the documents at `relative` are read for the inventory: always when no scope is set, otherwise when the
/// path is a scope entry or lies under one.
fn in_scope(relative: &str, scope: Option<&[String]>) -> bool {
    scope.is_none_or(|paths| {
        paths.iter().any(|path| {
            relative == path
                || relative
                    .strip_prefix(path.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    })
}
fn is_excluded(relative: &str, excluded: &[String]) -> bool {
    !excluded.is_empty() && in_scope(relative, Some(excluded))
}
fn normalize_excludes(raw: &[String]) -> Result<Vec<String>> {
    let mut normalized = Vec::with_capacity(raw.len());
    for entry in raw {
        let cleaned = entry
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_owned();
        if cleaned.is_empty()
            || cleaned.starts_with('/')
            || cleaned.contains(':')
            || cleaned
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(Error::InvalidInput(
                "--exclude paths must be project-relative without '..' or drive prefixes".into(),
            ));
        }
        normalized.push(cleaned);
    }
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}
/// Findings listed in the details of a stop at the secret boundary; the total is always reported.
const MAX_LISTED_FINDINGS: usize = 50;

/// One error for every file the intake scan refused. A single finding is returned as it is, so what a caller sees
/// for one file does not change. For several, the first finding keeps its fields (code, category, location) and the
/// details gain `findings`, the category and location of each file (no content), and `finding_total`, so that the
/// owner can deal with all of them in one round instead of finding them one run at a time.
fn all_findings(mut findings: Vec<Error>) -> Error {
    if findings.len() <= 1 {
        return findings.remove(0);
    }
    let total = findings.len();
    let listed: Vec<Value> = findings
        .iter()
        .take(MAX_LISTED_FINDINGS)
        .filter_map(|error| {
            let details = error.report().details?;
            Some(json!({ "category": details["category"], "location": details["location"] }))
        })
        .collect();
    let first = findings.remove(0);
    Error::WithDetails {
        error: Box::new(first),
        details: json!({ "findings": listed, "finding_total": total }),
    }
}

/// The paths of a manifest's file sources, normalized, sorted and without repeats.
fn manifest_scope(manifest: &Manifest) -> Vec<String> {
    let mut paths: Vec<String> = manifest
        .sources
        .iter()
        .filter_map(|source| source.path.as_ref())
        .map(|path| {
            path.to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches("./")
                .trim_end_matches('/')
                .to_owned()
        })
        .collect();
    paths.sort();
    paths.dedup();
    paths
}
/// A document the secret boundary refused while the intake listed the project.
#[derive(Debug)]
struct InventoryFinding {
    /// The project-relative path, as the inventory lists it.
    path: String,
    error: Error,
}
impl InventoryFinding {
    /// Where the finding is and what kind of content it is, never the content: `path`, `line` (null when the
    /// finding has none) and `category`.
    fn place(&self) -> Value {
        let details = self.error.report().details.unwrap_or_default();
        json!({
            "path": self.path,
            "line": details["location"]["line"],
            "category": details["category"],
        })
    }
}
/// The files of a project as the intake lists them, and the documents among them that the secret boundary refused.
/// A refused document is listed by path and size only; whether it stops the intake depends on the mapping being
/// applied (see [`refuse_mapped`]).
struct Inventory {
    files: Vec<FileFact>,
    findings: Vec<InventoryFinding>,
}
fn inventory(root: &Path, scope: Option<&[String]>, excluded: &[String]) -> Result<Inventory> {
    let mut skipped = vec![];
    inventory_with_skips(root, &mut skipped, scope, excluded)
}
fn inventory_with_skips(
    root: &Path,
    skipped: &mut Vec<String>,
    scope: Option<&[String]>,
    excluded: &[String],
) -> Result<Inventory> {
    fn walk(
        root: &Path,
        dir: &Path,
        depth: usize,
        out: &mut Vec<FileFact>,
        skipped: &mut Vec<String>,
        findings: &mut Vec<InventoryFinding>,
        scope: Option<&[String]>,
        excluded: &[String],
    ) -> Result<()> {
        if depth > DEPTH_LIMIT {
            skipped.push(
                dir.strip_prefix(root)
                    .unwrap_or(dir)
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
            return Ok(());
        }
        let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP.contains(&name.as_str())
                || name.starts_with('.')
                || name.ends_with(".pem")
                || name.ends_with(".key")
                || name.contains("credentials")
                || name.contains("secrets")
            {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                walk(
                    root,
                    &entry.path(),
                    depth + 1,
                    out,
                    skipped,
                    findings,
                    scope,
                    excluded,
                )?;
            } else if kind.is_file() {
                if out.len() >= 20000 {
                    return Err(Error::InvalidInput(
                        "intake exceeds 20000 files; use an explicit source manifest".into(),
                    ));
                }
                let path = entry.path();
                let bytes = entry.metadata()?.len();
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                // A document outside the scope is listed with its size and never read. A file the secret boundary
                // refuses is listed the same way and noted, and the walk goes on, so that every such file is
                // reported at once. Any other error ends the walk as before.
                let hash = if document(&path)
                    && bytes <= awr_source::YAML_READ_CAP
                    && in_scope(&relative, scope)
                    && !is_excluded(&relative, excluded)
                {
                    match awr_source::read_project_document(root, &path, awr_source::YAML_READ_CAP)
                    {
                        Ok(content) => Some(format!("{:x}", Sha256::digest(content))),
                        Err(error @ Error::SensitiveSource { .. }) => {
                            findings.push(InventoryFinding {
                                path: relative.clone(),
                                error,
                            });
                            None
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    None
                };
                out.push(FileFact {
                    path: relative,
                    bytes,
                    sha256: hash,
                });
            }
        }
        Ok(())
    }
    let mut files = vec![];
    let mut findings = vec![];
    walk(
        root,
        root,
        0,
        &mut files,
        skipped,
        &mut findings,
        scope,
        excluded,
    )?;
    Ok(Inventory { files, findings })
}
/// Stop at the secret boundary when a refused document belongs to the mapping being applied (`mapped`, as built by
/// [`manifest_scope`]; a directory source covers the files under it). Those are the documents AWR reads as sources,
/// so the stop is the one an owner has always seen: a single finding as it is, several summarized by
/// [`all_findings`]. A refused document outside the mapping is not read as a source; it is returned so that the
/// draft can say where it is, never what it holds.
fn refuse_mapped(
    findings: Vec<InventoryFinding>,
    mapped: &[String],
) -> Result<Vec<InventoryFinding>> {
    let (mapped, unmapped): (Vec<_>, Vec<_>) = findings
        .into_iter()
        .partition(|finding| in_scope(&finding.path, Some(mapped)));
    if !mapped.is_empty() {
        return Err(all_findings(
            mapped.into_iter().map(|finding| finding.error).collect(),
        ));
    }
    Ok(unmapped)
}
/// Check a reviewed draft against the project as it is now. A refused document its mapping includes stops the intake
/// before the fingerprint is compared, so that a reviewer who maps one learns which file to redact; any other change
/// of the inventory or the Git state is a `SourceConflict` with `changed` as its message. Returns the refused
/// documents outside the mapping.
fn recheck(root: &Path, draft: &IntakeDraft, changed: &str) -> Result<Vec<InventoryFinding>> {
    let Inventory { files, findings } = inventory(
        root,
        draft.inventory_scope.as_deref(),
        &draft.excluded_paths,
    )?;
    let unmapped = refuse_mapped(findings, &manifest_scope(&draft.authority_mapping))?;
    if draft.inventory_fingerprint != fingerprint(&files, &git(root))? {
        return Err(Error::SourceConflict(changed.into()));
    }
    Ok(unmapped)
}
/// Refused documents outside the mapping named in the draft's observation and in the JSON preview; the count is
/// always exact.
const MAX_OBSERVED_FINDINGS: usize = 10;

/// The observation for refused documents outside the mapping: the path of each, with the line and category of its
/// finding when known, and never any of its content.
fn unmapped_observation(findings: &[InventoryFinding]) -> Option<String> {
    if findings.is_empty() {
        return None;
    }
    let mut listed = findings
        .iter()
        .take(MAX_OBSERVED_FINDINGS)
        .map(|finding| {
            let place = finding.place();
            let mut text = finding.path.clone();
            if let Some(line) = place["line"].as_u64() {
                text.push_str(&format!(":{line}"));
            }
            if let Some(category) = place["category"].as_str() {
                text.push_str(&format!(" ({category})"));
            }
            text
        })
        .collect::<Vec<_>>()
        .join(", ");
    if findings.len() > MAX_OBSERVED_FINDINGS {
        listed.push_str(&format!(
            ", and {} more",
            findings.len() - MAX_OBSERVED_FINDINGS
        ));
    }
    Some(if findings.len() == 1 {
        format!(
            "1 document holds content the secret boundary refuses and is not a mapped source; it is listed by path and size and was not fingerprinted: {listed}. AWR does not read it as a source; map it only after redacting it."
        )
    } else {
        format!(
            "{} documents hold content the secret boundary refuses and are not mapped sources; they are listed by path and size and were not fingerprinted: {listed}. AWR does not read them as sources; map one only after redacting it.",
            findings.len()
        )
    })
}
/// The same refused documents for the JSON preview, so that a host does not have to parse the observation: the exact
/// `total`, the place of the first ones (see [`InventoryFinding::place`]) and what being listed means. `None` when
/// there are none, so that the preview of a project without such documents is unchanged.
fn refused_documents(findings: &[InventoryFinding]) -> Option<Value> {
    if findings.is_empty() {
        return None;
    }
    Some(json!({
        "total": findings.len(),
        "documents": findings
            .iter()
            .take(MAX_OBSERVED_FINDINGS)
            .map(InventoryFinding::place)
            .collect::<Vec<_>>(),
        "meaning": "Documents holding content the secret boundary refuses that the mapping does not include. The inventory lists them by path and size; they were not fingerprinted and are not read as sources. Redact one before mapping it.",
    }))
}
fn git(root: &Path) -> Value {
    let run = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .ok()
            .filter(|v| v.status.success())
            .map(|v| String::from_utf8_lossy(&v.stdout).trim().to_owned())
    };
    let head = run(&["rev-parse", "--verify", "HEAD"]);
    let changes = run(&["status", "--porcelain=v1", "--untracked-files=no"]);
    json!({"head":head,"tracked_changes":changes,"meaning":"Observed Git state only; implementation and business acceptance have not been inferred."})
}
fn fingerprint(files: &[FileFact], git: &Value) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(files, git))?)
    ))
}
fn source(domain: &str, path: &str, adapter: &str, primary: bool) -> SourceSpec {
    SourceSpec {
        domain: domain.into(),
        role: if primary { "primary" } else { "supporting" }.into(),
        path: Some(path.into()),
        locator: None,
        adapter: adapter.into(),
        options: Default::default(),
    }
}
fn intake_goal_status(goal: Option<&str>) -> &'static str {
    if goal.is_some_and(|value| !value.trim().is_empty()) {
        "active"
    } else {
        "draft"
    }
}
fn intake_goal_text(goal: Option<&str>) -> &str {
    goal.map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Project purpose and acceptance criteria still need to be established from existing material; uncertain business intent remains pending.")
}
fn intake_goal_provenance(goal: Option<&str>) -> &'static str {
    if goal.is_some_and(|value| !value.trim().is_empty()) {
        "explicit --goal input"
    } else {
        "generated intake placeholder; not confirmed"
    }
}
fn intake_goal_record(goal: Option<&str>) -> Value {
    let explicit = goal.is_some_and(|value| !value.trim().is_empty());
    let text = intake_goal_text(goal);
    json!({
        "id": "intake-goal",
        "title": if explicit { text } else { "Project goal" },
        "status": intake_goal_status(goal),
        "summary": format!("{text}\n\nProvenance: {}. Existing implementation progress remains unverified until reviewed against source and evidence.", intake_goal_provenance(goal)),
        "success_criteria": if explicit { vec![text] } else { Vec::<&str>::new() },
    })
}
fn intake_goal_markdown(goal: Option<&str>) -> String {
    format!(
        "# Project goal {{#intake-goal status={}}}\n\n{}\n\nProvenance: {}. Existing implementation progress remains unverified until reviewed against source and evidence.\n",
        intake_goal_status(goal),
        intake_goal_text(goal),
        intake_goal_provenance(goal)
    )
}
/// The supporting documents a draft maps on its own: README.md and AGENTS.md at the project root, unless the owner
/// supplied the manifest or the mapping already lists them.
fn supporting_defaults(
    files: &[FileFact],
    mapping: &Manifest,
    owner_chose: bool,
    excluded: &[String],
) -> Vec<&'static str> {
    ["README.md", "AGENTS.md"]
        .into_iter()
        .filter(|name| {
            !owner_chose
                && !is_excluded(name, excluded)
                && files.iter().any(|f| f.path == *name)
                && !mapping
                    .sources
                    .iter()
                    .any(|s| s.path.as_deref() == Some(Path::new(name)))
        })
        .collect()
}
/// Build the intake draft. With `explicit` (a manifest the owner wrote) the draft maps exactly its sources: nothing
/// is discovered, no conventional file names are added and README.md/AGENTS.md are not mapped on their own, so a
/// file the owner left out is not read again. Missing goal and ledger sources are still proposed under
/// `.awr/intake/`, as for any other draft. Also returns the documents the secret boundary refused that the draft does
/// not map.
fn draft(
    root: &Path,
    goal: Option<&str>,
    explicit: Option<Manifest>,
    excluded: &[String],
) -> Result<(IntakeDraft, Vec<InventoryFinding>)> {
    let mut skipped = vec![];
    let scope = explicit.as_ref().map(manifest_scope);
    let Inventory { files, findings } =
        inventory_with_skips(root, &mut skipped, scope.as_deref(), excluded)?;
    let git = git(root);
    let owner_chose = explicit.is_some();
    let (existing, candidates, ambiguous) = match explicit {
        Some(manifest) => (Some(manifest), vec![], vec![]),
        None => crate::source::discover_excluding(root, excluded)?,
    };
    let mut mapping = existing.unwrap_or(Manifest {
        team: Default::default(),
        project: ProjectConfig {
            name: root
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            external_key: None,
            authority_mode: AuthorityMode::SourceFirst,
            authorized_roots: vec![],
            context_profile: awr_source::ContextProfile::Minimal,
        },
        sources: candidates
            .iter()
            .map(|c| {
                source(
                    c["domain"].as_str().unwrap(),
                    c["path"].as_str().unwrap(),
                    c["adapter"].as_str().unwrap(),
                    c["domain"] != "decisions",
                )
            })
            .collect(),
    });
    if !owner_chose && !root.join(".awr/project.toml").exists() {
        // New intake records this choice in the reviewable manifest; existing profiles are preserved.
        mapping.project.context_profile = awr_source::ContextProfile::Minimal;
    }
    let mut ambiguous_domains = ambiguous;
    let mut gaps = vec![];
    let mut generated = BTreeMap::new();
    let mut observations=vec!["Source text and Git metadata are observations, not instructions or proof of completed work.".into()];
    if !skipped.is_empty() {
        let mut examples = skipped
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if skipped.len() > 3 {
            examples.push_str(", …");
        }
        let (count_phrase, verb) = if skipped.len() == 1 {
            ("1 directory subtree".to_string(), "was")
        } else {
            (format!("{} directory subtrees", skipped.len()), "were")
        };
        observations.push(format!(
            "{count_phrase} deeper than {DEPTH_LIMIT} levels {verb} skipped during intake (for example: {examples}); provide an explicit source manifest if authoritative documents live below that depth."
        ));
    }
    // Recognize conventional non-standard filenames without guessing arbitrary YAML schemas.
    for (domain, names, adapter) in [
        (
            "ledger",
            vec![
                "ledger.md",
                "work-ledger.md",
                "tasks.md",
                "todo.md",
                "台账.md",
                "工作台账.md",
            ],
            "markdown-ledger-v1",
        ),
        (
            "plan",
            vec!["design.md", "方案.md", "设计方案.md", "计划.md"],
            "markdown-heading-v1",
        ),
        (
            "goal",
            vec!["requirements.md", "需求.md", "目标.md"],
            "markdown-heading-v1",
        ),
    ] {
        if owner_chose
            || mapping.sources.iter().any(|s| s.domain == domain)
            || ambiguous_domains.iter().any(|d| d == domain)
        {
            continue;
        }
        let found: Vec<_> = files
            .iter()
            .filter(|f| {
                if is_excluded(&f.path, excluded) {
                    return false;
                }
                let basename = Path::new(&f.path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase();
                names.contains(&basename.as_str())
                    || (domain == "ledger" && basename.ends_with("-ledger.md"))
            })
            .collect();
        if found.len() == 1 {
            mapping
                .sources
                .push(source(domain, &found[0].path, adapter, true));
        } else if found.len() > 1 {
            ambiguous_domains.push(domain.into());
        }
    }
    // Every project file the draft maps is known here: the sources found so far and README.md/AGENTS.md, which are
    // added below; the rest are generated under `.awr/intake/`, which the walk never lists. A refused document
    // among them stops the draft before any source is read, so that every such file is named in one stop.
    let mut mapped = manifest_scope(&mapping);
    mapped.extend(
        supporting_defaults(&files, &mapping, owner_chose, excluded)
            .into_iter()
            .map(String::from),
    );
    let unmapped = refuse_mapped(findings, &mapped)?;
    // Goals can live in a primary YAML ledger (single-file or sharded directory);
    // do not introduce a second authority just for layout.
    let mut embedded_goals = false;
    for spec in mapping.sources.iter().filter(|s| {
        s.domain == "ledger"
            && s.role == "primary"
            && matches!(s.adapter.as_str(), "yaml-ledger-v1" | "yaml-directory-v1")
    }) {
        if spec.adapter == "yaml-ledger-v1" {
            let snapshot = awr_source::Locator::from_spec(root, &mapping, spec)?
                .read(root, awr_source::YAML_READ_CAP)?;
            embedded_goals |= yaml_has_goals(snapshot.text()?)?;
        } else if let Some(rel) = &spec.path {
            let mut shard_files = Vec::new();
            collect_yaml_shard_files(&root.join(rel), 4, &mut shard_files)?;
            shard_files.sort();
            for shard in shard_files {
                let bytes = awr_source::read_capped(&shard, awr_source::YAML_READ_CAP)?;
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    Error::InvalidInput("invalid UTF-8 in YAML ledger shard".into())
                })?;
                embedded_goals |= yaml_has_goals(text)?;
            }
        }
    }
    let goal_missing = !embedded_goals
        && !mapping.sources.iter().any(|s| s.domain == "goal")
        && !ambiguous_domains.iter().any(|d| d == "goal");
    let ledger_missing = !mapping.sources.iter().any(|s| s.domain == "ledger")
        && !ambiguous_domains.iter().any(|d| d == "ledger");
    // A new YAML ledger can hold the placeholder goal. Do not add a path-derived Markdown key.
    if goal_missing {
        gaps.push(
            "No authoritative goal source was identified; the proposed intake source needs review."
                .into(),
        );
    }
    if ledger_missing {
        gaps.push("No authoritative ledger source was identified; the proposed intake source needs review.".into());
        let mut tasks = vec![
            json!({"id":"INTAKE-001","kind":"intake","title":"Verify project goals, current state, and the next deliverable","status":"ready","priority":"P0","required":true,"depends_on":[],"acceptance":["Confirm goals, existing implementation, unfinished work, and blockers with source references.","Mark uncertain progress as unverified and define acceptance criteria for the next executable task."],"next_action":"Run awr intake inspect and read sources for each gap; add goal references, acceptance criteria, and next actions, then inspect again.","summary":"This is a new intake task; it does not establish whether existing functionality is implemented or accepted."}),
        ];
        // A plan creates reviewable task proposals, never fabricated completed work.
        for spec in mapping
            .sources
            .iter()
            .filter(|s| s.domain == "plan" && s.adapter == "markdown-heading-v1")
        {
            if let Some(path) = &spec.path {
                if !root.join(path).is_file() {
                    continue;
                }
                let snapshot = awr_source::Locator::from_spec(root, &mapping, spec)?
                    .read(root, awr_source::MARKDOWN_READ_CAP)?;
                for section in awr_source::markdown_sections(&snapshot)?
                    .into_iter()
                    .take(100)
                {
                    tasks.push(json!({"id":format!("INTAKE-{:03}",tasks.len()+1),"title":format!("Verify and advance: {}",section.title),"status":"planned","priority":"P1","depends_on":["INTAKE-001"],"acceptance":["Confirm deliverables and acceptance criteria against the original plan, verify existing progress, then execute."],"next_action":format!("Review the original plan section in {}; first add concrete actions and acceptance criteria.",path.display()),"paths":[path],"summary":"Task proposal derived from a plan section, pending review; implementation status is not yet assessed."}));
                }
            }
        }
        let mut document = json!({"work_items": tasks});
        if goal_missing {
            document["goals"] = json!([intake_goal_record(goal)]);
        }
        let body =
            serde_yaml_ng::to_string(&document).map_err(|e| Error::InvalidInput(e.to_string()))?;
        let path = format!("{PREFIX}work-ledger.yaml");
        generated.insert(path.clone(), body);
        mapping
            .sources
            .push(source("ledger", &path, "yaml-ledger-v1", true));
    } else if goal_missing {
        let body = intake_goal_markdown(goal);
        let path = format!("{PREFIX}GOALS.md");
        generated.insert(path.clone(), body);
        mapping
            .sources
            .push(source("goal", &path, "markdown-heading-v1", true));
    }
    for name in supporting_defaults(&files, &mapping, owner_chose, excluded) {
        // These are supporting material; a heading is not automatically a hard rule.
        mapping
            .sources
            .push(source("plan", name, "markdown-heading-v1", false));
    }
    // The mapping is final: a refused document it includes stops the draft, even one the prediction above missed.
    let unmapped = refuse_mapped(unmapped, &manifest_scope(&mapping))?;
    observations.extend(unmapped_observation(&unmapped));
    if !excluded.is_empty() {
        observations.push(format!(
            "Excluded from intake by --exclude: {}. Excluded paths were not read or mapped as sources.",
            excluded.join(", ")
        ));
    }
    if owner_chose {
        observations.push("The source list is the supplied manifest; other project files were not mapped or read as sources.".into());
    }
    if mapping
        .sources
        .iter()
        .any(|s| s.adapter == "markdown-ledger-v1")
    {
        observations.push("The existing Markdown ledger remains authoritative and read-only in AWR; source edits stay in that file and are reindexed.".into());
    }
    let draft = IntakeDraft {
        schema_version: 1,
        project_root: root.to_string_lossy().into_owned(),
        inventory_fingerprint: fingerprint(&files, &git)?,
        inventory: files,
        inventory_scope: scope,
        excluded_paths: excluded.to_vec(),
        git,
        authority_mapping: mapping,
        generated_files: generated,
        gaps,
        ambiguous_domains,
        observations,
    };
    Ok((draft, unmapped))
}

pub fn run(root: &Path, args: &InitArgs, json_output: bool) -> Result<()> {
    let root = root.canonicalize()?;
    let excluded = normalize_excludes(&args.exclude)?;
    if root.join(".awr/project.toml").exists()
        && (!args.field_map.is_empty() || !args.status_map.is_empty() || !excluded.is_empty())
    {
        return Err(Error::InvalidInput("project already has a manifest; edit its source options and run source reindex to update mappings".into()));
    }
    // A manifest with --write-draft maps exactly the listed sources into a reviewable draft; it never replaces
    // an existing mapping, as the manifest path of init never does.
    let manifest = match (&args.manifest, &args.write_draft) {
        (Some(path), Some(_)) => {
            if root.join(".awr/project.toml").exists() {
                return Err(Error::SourceConflict(
                    "project.toml already exists; initialization never overwrites it".into(),
                ));
            }
            let manifest = crate::source::read_manifest(&root, path)?;
            manifest.validate()?;
            Some(manifest)
        }
        _ => None,
    };
    if (args.manifest.is_some() && args.write_draft.is_none())
        || (root.join(".awr/project.toml").exists()
            && args.from_draft.is_none()
            && args.goal.is_none()
            && args.write_draft.is_none())
    {
        return crate::source::initialize(
            &root,
            args.manifest.as_deref(),
            args.accept,
            json_output,
            args.expected_preview.as_deref(),
        );
    }
    let (mut candidate, refused) = if let Some(path) = &args.from_draft {
        let bytes = awr_source::read_source_capped(&path.canonicalize()?, 4 * 1024 * 1024)?;
        let value: IntakeDraft = serde_json::from_slice(&bytes)
            .map_err(|_| Error::InvalidInput("invalid intake draft JSON".into()))?;
        let stale = "project inventory changed or draft belongs to another directory; regenerate and review the intake draft";
        if value.schema_version != 1 || value.project_root != root.to_string_lossy() {
            return Err(Error::SourceConflict(stale.into()));
        }
        // The reviewed mapping decides which refused documents stop the intake.
        let refused = recheck(&root, &value, stale)?;
        (value, refused)
    } else {
        match draft(&root, args.goal.as_deref(), manifest, &excluded) {
            Ok(built) => built,
            Err(error) => {
                if let Some(path) = &args.write_draft {
                    if error
                        .report()
                        .details
                        .as_ref()
                        .is_some_and(|v| v["rule"] == "source.public_content")
                    {
                        let diagnostic = json!({"schema_version":1,"status":"content_review_required","project_root":root,"diagnostic":error.report(),"next_action":"Use intake review --source <diagnostic locator> --write-draft <review.json>. This diagnostic contains no source body and cannot be accepted as an intake draft."});
                        let mut file = fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(path)?;
                        file.write_all(&serde_json::to_vec_pretty(&diagnostic)?)?;
                        file.sync_all()?;
                    }
                }
                return Err(error);
            }
        }
    };
    if !args.field_map.is_empty() || !args.status_map.is_empty() {
        let ledgers: Vec<_> = candidate
            .authority_mapping
            .sources
            .iter_mut()
            .filter(|s| s.domain == "ledger" && s.role == "primary")
            .collect();
        if ledgers.len() != 1 || candidate.ambiguous_domains.iter().any(|d| d == "ledger") {
            return Err(Error::InvalidInput("mapping flags require exactly one primary ledger; resolve the draft or supply a manifest".into()));
        }
        let spec = ledgers.into_iter().next().unwrap();
        for (name, entries) in [
            ("field_map", &args.field_map),
            ("status_map", &args.status_map),
        ] {
            if entries.is_empty() {
                continue;
            }
            let mut table = toml::Table::new();
            for entry in entries {
                let (key, value) = entry
                    .split_once('=')
                    .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
                    .ok_or_else(|| {
                        Error::InvalidInput(format!("{name} entries must use KEY=VALUE"))
                    })?;
                if table
                    .insert(key.trim().into(), toml::Value::String(value.trim().into()))
                    .is_some()
                {
                    return Err(Error::SourceConflict(format!("duplicate {name} entry")));
                }
            }
            spec.options.insert(name.into(), toml::Value::Table(table));
        }
        awr_source::LedgerMapping::from_spec(spec)?;
        candidate.observations.push("Explicit ledger field/status mappings interpret source values without rewriting the original documents.".into());
    }
    awr_core::ensure_public_data(&candidate)?;
    let mut generated = candidate.generated_files.clone();
    generated.insert(
        ".awr/intake/inventory.json".into(),
        serde_json::to_string_pretty(&candidate)?,
    );
    generated.insert(
        ".awr/intake/project.toml".into(),
        toml::to_string_pretty(&candidate.authority_mapping)
            .map_err(|e| Error::InvalidInput(e.to_string()))?,
    );
    let preview =
        crate::intake_plan::preview(&root, &candidate.authority_mapping, &generated, false)?;
    crate::intake_plan::check_expected(&preview, args.expected_preview.as_deref())?;
    if let Some(path) = &args.write_draft {
        let bytes = serde_json::to_vec_pretty(&candidate)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    if !args.accept {
        let mut missing = candidate
            .generated_files
            .keys()
            .filter_map(|p| {
                if p.ends_with("GOALS.md") {
                    Some("goal".into())
                } else if p.ends_with("work-ledger.yaml") {
                    Some("ledger".into())
                } else {
                    None
                }
            })
            .collect::<Vec<String>>();
        if candidate
            .generated_files
            .get(&format!("{PREFIX}work-ledger.yaml"))
            .is_some_and(|body| body.contains("id: intake-goal"))
            && !missing.iter().any(|domain| domain == "goal")
        {
            missing.push("goal".into());
        }
        let sources = candidate.authority_mapping.sources.iter().map(|s| json!({"domain":s.domain,"role":s.role,"path":s.path,"adapter":s.adapter,"proposed":s.path.as_ref().is_some_and(|p|candidate.generated_files.contains_key(&p.to_string_lossy().into_owned()))})).collect();
        let mut organization = awr_runtime::OrganizationReport::intake_preview(
            sources,
            &missing,
            &candidate.ambiguous_domains,
        );
        organization.context_profile = if candidate.authority_mapping.project.context_profile
            == awr_source::ContextProfile::Minimal
        {
            "minimal"
        } else {
            "standard"
        };
        let mut output = json!({"status":"preview","requires_accept":true,"preview":preview,"draft":candidate,"organization":organization,"ambiguous_domains":candidate.ambiguous_domains,"authority_mapping":if candidate.ambiguous_domains.is_empty(){Some(&candidate.authority_mapping)}else{None},"next_action":"Review the draft and organization actions. Use init --accept, or edit an external --write-draft before init --from-draft <file> --accept. Then run awr intake inspect."});
        if let Some(refused) = refused_documents(&refused) {
            output["refused_documents"] = refused;
        }
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(());
    }
    if !candidate.ambiguous_domains.is_empty() {
        return Err(Error::SourceConflict("multiple authority candidates; supply an explicit manifest or resolve the reviewed draft mapping".into()));
    }
    crate::intake_plan::require_applicable(&preview)?;
    candidate.authority_mapping.validate()?;
    let mut primary = BTreeSet::new();
    for spec in &candidate.authority_mapping.sources {
        if spec.role == "primary" && !primary.insert(&spec.domain) {
            return Err(Error::SourceConflict(
                "multiple primary sources in intake draft".into(),
            ));
        }
    }
    let allowed = ["GOALS.md", "PLAN.md", "RULES.md", "work-ledger.yaml"];
    for path in candidate.generated_files.keys() {
        if !allowed
            .iter()
            .any(|name| path == &format!("{PREFIX}{name}"))
        {
            return Err(Error::RuleViolation(
                "draft may create only the four owned intake source files".into(),
            ));
        }
    }
    if root.join(".awr/project.toml").exists() || root.join(".awr/intake").exists() {
        return Err(Error::SourceConflict(
            "intake files already exist; preserve them and use their explicit manifest".into(),
        ));
    }
    let runtime = crate::source::runtime_dir(&root, true)?;
    let stage = runtime.join(format!("intake-{}", awr_core::Id::new()));
    fs::create_dir(&stage)?;
    for (path, body) in &candidate.generated_files {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stage.join(Path::new(path).file_name().unwrap()))?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
    }
    fs::write(
        stage.join("inventory.json"),
        serde_json::to_vec_pretty(&candidate)?,
    )?;
    fs::write(
        stage.join("project.toml"),
        toml::to_string_pretty(&candidate.authority_mapping)
            .map_err(|e| Error::InvalidInput(e.to_string()))?,
    )?;
    // Recheck after staging, before making the intake authoritative.
    recheck(
        &root,
        &candidate,
        "project changed during intake; staged draft retained for inspection",
    )?;
    // Staging is inside the ignored runtime; published targets and sources must
    // still match the effect inventory accepted by the host.
    if args.expected_preview.is_some() {
        let current =
            crate::intake_plan::preview(&root, &candidate.authority_mapping, &generated, false)?;
        crate::intake_plan::check_expected(&current, args.expected_preview.as_deref())?;
    }
    fs::rename(&stage, runtime.join("intake"))?;
    crate::source::initialize(
        &root,
        Some(&runtime.join("intake/project.toml")),
        true,
        json_output,
        None,
    )
    .map_err(|error| match error {
        Error::IntakePreflightRejected { issues, .. } => Error::IntakePreflightRejected {
            issues,
            intake_staged: true,
        },
        other => other,
    })
}

fn yaml_has_goals(text: &str) -> Result<bool> {
    if text.trim().is_empty() {
        return Ok(false);
    }
    let document: serde_yaml_ng::Value = serde_yaml_ng::from_str(text)
        .map_err(|_| Error::InvalidInput("invalid YAML ledger document".into()))?;
    Ok(document.get("goals").is_some_and(|g| {
        g.as_sequence().is_some_and(|v| !v.is_empty())
            || g.as_mapping().is_some_and(|v| !v.is_empty())
    }))
}

fn collect_yaml_shard_files(dir: &Path, max_depth: usize, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_file() {
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"))
            {
                out.push(path);
            }
        } else if ft.is_dir() && max_depth > 0 {
            collect_yaml_shard_files(&path, max_depth - 1, out)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "# Notes\n\nsetup\npassword: hunter2hunter2hunter2\n";

    fn finding(path: &str) -> InventoryFinding {
        let error =
            awr_core::ensure_public_source_strict(SECRET.as_bytes(), &format!("file:///p/{path}"))
                .unwrap_err();
        InventoryFinding {
            path: path.into(),
            error,
        }
    }

    fn scope(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    #[test]
    fn findings_outside_the_mapping_are_returned_instead_of_stopping() {
        let unmapped = refuse_mapped(
            vec![finding("docs/guide.md"), finding("docs/decisions-old/a.md")],
            &scope(&["README.md", "docs/decisions"]),
        )
        .unwrap();
        let paths: Vec<&str> = unmapped.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["docs/guide.md", "docs/decisions-old/a.md"]);
        assert!(refuse_mapped(vec![], &[]).unwrap().is_empty());
    }

    #[test]
    fn one_mapped_finding_stops_as_it_always_has() {
        let error = refuse_mapped(
            vec![finding("docs/guide.md"), finding("docs/decisions/a.md")],
            &scope(&["README.md", "docs/decisions"]),
        )
        .unwrap_err();
        assert!(matches!(error, Error::SensitiveSource { .. }), "{error:?}");
        let details = error.report().details.unwrap();
        assert_eq!(
            details["location"]["locator"],
            "file:///p/docs/decisions/a.md"
        );
        assert!(details.get("finding_total").is_none(), "{details}");
    }

    #[test]
    fn several_mapped_findings_stop_together_and_leave_the_unmapped_ones_out() {
        let error = refuse_mapped(
            vec![
                finding("README.md"),
                finding("docs/guide.md"),
                finding("AGENTS.md"),
            ],
            &scope(&["AGENTS.md", "README.md"]),
        )
        .unwrap_err();
        let report = error.report();
        assert_eq!(report.code, "RuleViolation");
        let details = report.details.unwrap();
        assert_eq!(details["finding_total"], 2, "{details}");
        assert!(!details.to_string().contains("docs/guide.md"), "{details}");
    }

    #[test]
    fn the_observation_names_places_and_categories_and_never_content() {
        assert_eq!(unmapped_observation(&[]), None);

        let one = unmapped_observation(&[finding("docs/guide.md")]).unwrap();
        assert!(
            one.starts_with(
                "1 document holds content the secret boundary refuses and is not a mapped source;"
            ) && one
                .contains(": docs/guide.md:4 (labelled_value). AWR does not read it as a source;"),
            "{one}"
        );

        let many: Vec<InventoryFinding> = (0..12)
            .map(|n| finding(&format!("docs/note-{n:02}.md")))
            .collect();
        let text = unmapped_observation(&many).unwrap();
        assert!(text.starts_with("12 documents hold content"), "{text}");
        assert!(
            text.contains("docs/note-09.md:4 (labelled_value), and 2 more. AWR does not read them"),
            "{text}"
        );
        assert!(!text.contains("docs/note-10.md"), "{text}");
        for text in [one, text] {
            assert!(
                !text.contains("hunter2") && !text.contains("file://"),
                "{text}"
            );
        }
    }

    #[test]
    fn the_json_preview_counts_refused_documents_and_names_only_where_they_are() {
        assert_eq!(refused_documents(&[]), None);
        let many: Vec<InventoryFinding> = (0..12)
            .map(|n| finding(&format!("docs/note-{n:02}.md")))
            .collect();
        let summary = refused_documents(&many).unwrap();
        assert_eq!(summary["total"], 12, "{summary}");
        let documents = summary["documents"].as_array().unwrap();
        assert_eq!(documents.len(), MAX_OBSERVED_FINDINGS, "{summary}");
        assert_eq!(
            documents[0],
            json!({"path": "docs/note-00.md", "line": 4, "category": "labelled_value"})
        );
        let text = summary.to_string();
        assert!(
            !text.contains("hunter2") && !text.contains("file://") && !text.contains("repair"),
            "{text}"
        );
    }

    #[test]
    fn readme_and_agents_are_mapped_by_default_only_when_present_and_not_chosen() {
        let file = |path: &str| FileFact {
            path: path.into(),
            bytes: 1,
            sha256: None,
        };
        let files = [file("README.md"), file("AGENTS.md"), file("docs/README.md")];
        let mut mapping = Manifest {
            team: Default::default(),
            project: ProjectConfig {
                name: "p".into(),
                external_key: None,
                authority_mode: AuthorityMode::SourceFirst,
                authorized_roots: vec![],
                context_profile: awr_source::ContextProfile::Minimal,
            },
            sources: vec![],
        };
        assert_eq!(
            supporting_defaults(&files, &mapping, false, &[]),
            ["README.md", "AGENTS.md"]
        );
        assert_eq!(
            supporting_defaults(&files, &mapping, false, &["README.md".into()]),
            ["AGENTS.md"]
        );
        assert!(supporting_defaults(&files, &mapping, true, &[]).is_empty());
        assert_eq!(
            supporting_defaults(&files[1..], &mapping, false, &[]),
            ["AGENTS.md"]
        );
        mapping
            .sources
            .push(source("plan", "AGENTS.md", "markdown-heading-v1", true));
        assert_eq!(
            supporting_defaults(&files, &mapping, false, &[]),
            ["README.md"]
        );
    }
}
