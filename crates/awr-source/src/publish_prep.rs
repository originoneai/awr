//! First-round Team publish preparation (AWR-TMCP-020).
//!
//! Maps a server-held YAML workstream ledger plus referenced Markdown/JSON
//! specs into a `workstreams.json` candidate. Preview identity, dependency,
//! acceptance and source diffs before ingest. Missing fields and unsupported
//! formats hard-reject. Source status / historical `done` stay source notes
//! only and never become completion receipts. Role or membership fields are
//! never invented from the ledger.
use crate::locator::fingerprint;
use awr_core::{
    Error, Id, Result, WORKSTREAM_CATALOG_VERSION, Workstream, WorkstreamCatalog, WorkstreamState,
};
use awr_team::{
    ContractExample, DependencyAcceptanceMode, DraftDefinitionState, GOVERNANCE_FILE,
    GovernanceCandidate, TASK_DEFINITIONS_FILE, TaskDefinition, TaskDefinitions, WorkContract,
    WorkId, WorkstreamBundle, WorkstreamContract,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

/// First-round supported ledger adapter id for Team publish preparation.
pub const SUPPORTED_LEDGER_ADAPTER: &str = "yaml-workstream-ledger-v1";

/// Mapping-default completion policy when the ledger omits one. This is a
/// contract field default, not a role or membership grant.
pub const DEFAULT_COMPLETION_POLICY: &str = "independent_review";

pub const SOURCE_BINDING_FILE: &str = "source_binding.json";
pub const WORKSTREAMS_FILE: &str = "workstreams.json";
pub const SOURCE_PROVENANCE_FILE: &str = "source_provenance.json";
pub const PARSER_VERSION: &str = "awr-team-workstreams/1";
pub const PARSER_VERSION_V2: &str = "awr-team-workstreams/2";
pub const PARSER_VERSION_V3: &str = "awr-team-workstreams/3";
pub const PARSER_VERSION_V4: &str = "awr-team-workstreams/4";
pub const PARSER_VERSION_V5: &str = "awr-team-workstreams/5";
pub const PARSER_VERSION_V6: &str = "awr-team-workstreams/6";
pub const PARSER_VERSION_V7: &str = "awr-team-workstreams/7";

const SUPPORTED_SPEC_EXTENSIONS: &[&str] = &["json", "md", "markdown"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum SoleSourceKind {
    ServerDirectory,
    PrivateManagementRepo,
}

/// Team project's sole authoritative source location. Developers do not need
/// author-laptop paths or ledger directory write access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoleSourceLocation {
    pub kind: SoleSourceKind,
    /// Absolute server directory, or private management-repo URL with pinned rev.
    pub locator: String,
    /// Subdirectory inside the bound location that holds the ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_relative_path: Option<String>,
}

impl SoleSourceLocation {
    pub fn server_directory(root: impl AsRef<Path>, ledger_relative_path: &str) -> Result<Self> {
        let root = root.as_ref();
        if !root.is_absolute() {
            return Err(Error::InvalidInput(
                "sole source server directory must be an absolute path".into(),
            ));
        }
        validate_relative_path(ledger_relative_path, "ledger")?;
        Ok(Self {
            kind: SoleSourceKind::ServerDirectory,
            locator: root.to_string_lossy().into_owned(),
            ledger_relative_path: Some(ledger_relative_path.into()),
        })
    }

    pub fn private_management_repo(
        locator: impl Into<String>,
        ledger_relative_path: &str,
    ) -> Result<Self> {
        let locator = locator.into();
        if locator.trim().is_empty() || locator.contains('\0') {
            return Err(Error::InvalidInput(
                "private management repo locator required".into(),
            ));
        }
        if !(locator.starts_with("git://")
            || locator.starts_with("https://")
            || locator.starts_with("ssh://"))
        {
            return Err(Error::InvalidInput(
                "private management repo locator must be git://, https://, or ssh://".into(),
            ));
        }
        validate_relative_path(ledger_relative_path, "ledger")?;
        Ok(Self {
            kind: SoleSourceKind::PrivateManagementRepo,
            locator,
            ledger_relative_path: Some(ledger_relative_path.into()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceStatusNote {
    pub work_external_key: String,
    pub raw_status: String,
    /// Source meaning only. Never a PG completion receipt.
    pub meaning: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FieldDiff {
    pub external_key: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PublishPreview {
    pub identity_added: Vec<String>,
    pub identity_removed: Vec<String>,
    pub identity_unchanged: Vec<String>,
    pub dependency_diffs: Vec<FieldDiff>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_acceptance_diffs: Vec<FieldDiff>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_settlement_diffs: Vec<FieldDiff>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples_diffs: Vec<FieldDiff>,
    /// Explicit simulation policy changes only; older previews keep their wire.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completion_policy_diffs: Vec<FieldDiff>,
    pub acceptance_diffs: Vec<FieldDiff>,
    pub source_diffs: Vec<FieldDiff>,
    pub workstream_identity_added: Vec<String>,
    pub workstream_identity_removed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencedSpec {
    pub path: String,
    pub digest: String,
    pub bytes: usize,
    /// Exact bytes observed through the root-confined open used for validation.
    #[serde(skip)]
    pub content: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishPackageFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// Immutable original-source provenance persisted beside the generated candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceProvenance {
    pub source_version_digest: String,
    pub ledger_relative_path: String,
    pub source_status_notes: Vec<SourceStatusNote>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamPublishPackage {
    pub project_id: String,
    pub source_location: SoleSourceLocation,
    pub source_version_digest: String,
    pub ledger_identity_digest: String,
    pub bundle_digest: String,
    pub graph_digest: String,
    pub preview: PublishPreview,
    pub source_status_notes: Vec<SourceStatusNote>,
    pub referenced_specs: Vec<ReferencedSpec>,
    pub files: Vec<PublishPackageFile>,
    pub parser_version: String,
    /// The hash of the governance candidate the package carries, when it carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub governance_digest: Option<String>,
}

impl TeamPublishPackage {
    pub fn workstreams_bytes(&self) -> Result<&[u8]> {
        self.files
            .iter()
            .find(|f| f.path == WORKSTREAMS_FILE)
            .map(|f| f.bytes.as_slice())
            .ok_or_else(|| Error::InvalidInput("publish package missing workstreams.json".into()))
    }

    pub fn bundle(&self) -> Result<WorkstreamBundle> {
        serde_json::from_slice(self.workstreams_bytes()?)
            .map_err(|e| Error::InvalidInput(format!("invalid workstreams.json candidate: {e}")))
    }
}

#[derive(Debug, Clone, Default)]
pub struct PublishPrepOptions {
    /// Optional previously activated bundle for preview diffs. First publish
    /// passes `None`.
    pub baseline: Option<WorkstreamBundle>,
    /// Override mapping-default completion policy. Empty rejects.
    pub completion_policy: Option<String>,
    /// The governance of this source, computed where the whole project is at hand. It becomes the
    /// package file `governance.json`; it describes governance and never grants any.
    pub governance: Option<GovernanceCandidate>,
}

/// Prepare a Team publish candidate from a bound server directory.
pub fn prepare_publish_from_server_directory(
    root: &Path,
    ledger_relative_path: &str,
    project_id: &str,
    options: &PublishPrepOptions,
) -> Result<TeamPublishPackage> {
    let location = SoleSourceLocation::server_directory(root, ledger_relative_path)?;
    let bytes = crate::read_under_root(root, ledger_relative_path).map_err(|e| {
        Error::InvalidInput(format!(
            "cannot read sole-source ledger {ledger_relative_path} under bound root: {e}"
        ))
    })?;
    prepare_publish_from_ledger_bytes(&location, root, &bytes, project_id, options)
}

/// Render a canonical initial YAML workstream ledger for a freshly provisioned
/// Team project (`work_items: []`, `goals: {}`) that preserves the project's
/// initial workstream catalog (including `legacy_default`) and is immediately
/// compatible with `YamlWorkstreamLedgerAdapter`, `apply_planning_changes_to_ledger`,
/// and `prepare_publish_from_ledger_bytes`.
pub fn render_initial_workstream_ledger(catalog: &WorkstreamCatalog) -> Result<Vec<u8>> {
    catalog
        .validate()
        .map_err(|e| Error::InvalidInput(e.to_string()))?;
    let definitions: Vec<Value> = catalog
        .workstreams
        .iter()
        .map(|ws| {
            serde_json::json!({
                "id": ws.id.to_string(),
                "external_key": ws.external_key,
                "title": ws.title,
                "state": match ws.state {
                    WorkstreamState::Active => "active",
                    WorkstreamState::Paused => "paused",
                    WorkstreamState::Archived => "archived",
                },
                "authority_version": ws.authority_version,
                "goal_keys": ws.goal_keys,
                "acceptance_contracts": ws.acceptance_contracts,
            })
        })
        .collect();
    let mut ws_obj = serde_json::Map::new();
    ws_obj.insert("version".into(), Value::from(catalog.version));
    if let Some(legacy) = catalog.legacy_default {
        ws_obj.insert("legacy_default".into(), Value::String(legacy.to_string()));
    }
    ws_obj.insert("definitions".into(), Value::Array(definitions));
    let doc = serde_json::json!({
        "workstreams": Value::Object(ws_obj),
        "goals": {},
        "work_items": [],
    });
    let yaml = serde_yaml_ng::to_string(&doc)
        .map_err(|e| Error::InvalidInput(format!("failed to render workstream ledger: {e}")))?;
    Ok(yaml.into_bytes())
}

const DEFAULT_BOOTSTRAP_ACCEPTANCE: &str =
    "Confirm deliverable satisfies the task scope and passes verification.";

const PERSONAL_TRANSFER_RULE: &str = "Verify the published acceptance criteria before claiming Team completion. Imported Personal records alone cannot establish Team acceptance.";

/// Earlier imports also tagged unfinished archived work as personal_done_baseline.
/// Only this unambiguous marker can restore an archived Personal completion.
pub const PERSONAL_COMPLETED_ORIGIN: &str = "personal_completed_baseline_v2";

fn set_personal_transfer_policy(
    item: &mut serde_json::Map<String, Value>,
    work: &BootstrapWorkSpec,
    mapping: PersonalTeamStatusMapping,
    previous: Option<&Value>,
) {
    // Respect Team edits, including an explicit empty list that blocks preparation.
    if let Some(rules) = previous.and_then(|prior| prior.get("hard_rules")) {
        item.insert("hard_rules".into(), rules.clone());
    } else if !mapping.is_historical {
        item.insert(
            "hard_rules".into(),
            serde_json::json!([PERSONAL_TRANSFER_RULE]),
        );
    }
    if mapping.is_historical {
        let origin = if mapping.definition_state == "cancelled" {
            "personal_cancelled_baseline"
        } else if work.personal_status.trim().eq_ignore_ascii_case("archived") {
            "personal_archived_baseline"
        } else {
            PERSONAL_COMPLETED_ORIGIN
        };
        item.insert("historical_origin".into(), Value::String(origin.into()));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapGoalSpec {
    pub key: String,
    pub title: String,
    #[serde(default = "default_bootstrap_goal_status")]
    pub status: String,
    #[serde(default)]
    pub success_criteria: Vec<String>,
}

fn default_bootstrap_goal_status() -> String {
    "active".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapWorkstreamSpec {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub goal_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapWorkSpec {
    pub key: String,
    pub title: String,
    pub personal_status: String,
    #[serde(default)]
    pub workstream_key: Option<String>,
    #[serde(default)]
    pub acceptance: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub goal_keys: Vec<String>,
    #[serde(default)]
    pub scope_paths: Vec<String>,
    #[serde(default)]
    pub evidence_provenance_sha256s: Vec<String>,
    #[serde(default)]
    pub checkpoint_provenance_sha256s: Vec<String>,
}

const MAX_DERIVED_BOOTSTRAP_WORKSTREAMS: usize = 11;

fn sanitize_derived_workstream_key(raw: &str, used: &mut BTreeSet<String>) -> String {
    let mut slug = String::new();
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
        } else if matches!(lower, '-' | '_' | ' ' | '/' | '.' | ':')
            && !slug.is_empty()
            && !slug.ends_with('-')
        {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug.trim_matches(|c| c == '-' || c == '_').to_string();
    let base = if trimmed.is_empty()
        || trimmed == "main"
        || !trimmed.as_bytes()[0].is_ascii_alphanumeric()
    {
        format!("track-{}", used.len() + 1)
    } else {
        trimmed
    };
    let mut candidate = base.clone();
    let mut suffix = 2usize;
    while candidate == "main" || !used.insert(candidate.clone()) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

fn truncate_workstream_title(raw: &str, max_chars: usize) -> String {
    let cleaned = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let truncated: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", truncated.trim_end())
}

/// Automatically partition a Personal project's works into multiple meaningful
/// Team workstreams when the Personal ledger declares >= 2 distinct milestones
/// or >= 2 distinct top-level goals. Small single-track projects stay on `main`.
pub fn derive_bootstrap_workstreams(
    goals: &[BootstrapGoalSpec],
    works: &mut [BootstrapWorkSpec],
    milestones_by_work: &BTreeMap<String, String>,
) -> Vec<BootstrapWorkstreamSpec> {
    if works.len() < 2 {
        return Vec::new();
    }

    let goal_titles: BTreeMap<&str, &str> = goals
        .iter()
        .map(|g| (g.key.trim(), g.title.trim()))
        .filter(|(k, t)| !k.is_empty() && !t.is_empty())
        .collect();

    let mut milestone_counts: BTreeMap<String, usize> = BTreeMap::new();
    for work in works.iter() {
        if let Some(ms) = milestones_by_work
            .get(work.key.trim())
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        {
            *milestone_counts.entry(ms.to_owned()).or_default() += 1;
        }
    }

    let use_milestones = milestone_counts.len() >= 2;
    let mut track_counts: BTreeMap<String, usize> = BTreeMap::new();
    if use_milestones {
        track_counts = milestone_counts;
    } else {
        for work in works.iter() {
            if let Some(primary_goal) = work
                .goal_keys
                .first()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            {
                *track_counts.entry(primary_goal.to_owned()).or_default() += 1;
            }
        }
    }

    if track_counts.len() < 2 {
        return Vec::new();
    }

    let mut ranked: Vec<(String, usize)> = track_counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(MAX_DERIVED_BOOTSTRAP_WORKSTREAMS);

    let mut used_keys = BTreeSet::new();
    let mut raw_to_ws_key: BTreeMap<String, String> = BTreeMap::new();
    let mut ws_specs: Vec<BootstrapWorkstreamSpec> = Vec::with_capacity(ranked.len());
    let mut goals_per_ws: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (raw_track, _) in &ranked {
        let ws_key = sanitize_derived_workstream_key(raw_track, &mut used_keys);
        let raw_title = if use_milestones {
            raw_track.as_str()
        } else {
            goal_titles
                .get(raw_track.as_str())
                .copied()
                .unwrap_or(raw_track.as_str())
        };
        let title = truncate_workstream_title(raw_title, 64);
        let title = if title.is_empty() {
            ws_key.clone()
        } else {
            title
        };
        raw_to_ws_key.insert(raw_track.clone(), ws_key.clone());
        ws_specs.push(BootstrapWorkstreamSpec {
            key: ws_key,
            title,
            goal_keys: Vec::new(),
        });
    }

    for work in works.iter_mut() {
        let raw_track = if use_milestones {
            milestones_by_work
                .get(work.key.trim())
                .map(String::as_str)
                .map(str::trim)
        } else {
            work.goal_keys.first().map(String::as_str).map(str::trim)
        };
        if let Some(ws_key) = raw_track.and_then(|t| raw_to_ws_key.get(t)) {
            work.workstream_key = Some(ws_key.clone());
            let entry = goals_per_ws.entry(ws_key.clone()).or_default();
            for gk in &work.goal_keys {
                let clean = gk.trim();
                if !clean.is_empty() {
                    entry.insert(clean.to_owned());
                }
            }
        } else {
            work.workstream_key = Some("main".to_string());
        }
    }

    for spec in &mut ws_specs {
        if let Some(gset) = goals_per_ws.remove(&spec.key) {
            spec.goal_keys = gset.into_iter().collect();
        }
    }

    ws_specs
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoricalLedgerWorkMeta {
    pub historical_origin: Option<String>,
    pub historical_dependencies: Vec<String>,
}

/// Extract display-only Strategy A historical provenance (`historical_origin`,
/// `resolved_historical_dependencies`, and `historical_dependencies`) from a
/// `yaml-workstream-ledger-v1` document without affecting execution contracts.
pub fn parse_workstream_ledger_history(
    bytes: &[u8],
) -> Result<BTreeMap<String, HistoricalLedgerWorkMeta>> {
    let document: Value = serde_yaml_ng::from_slice(bytes)
        .map_err(|e| Error::InvalidInput(format!("invalid workstream ledger YAML: {e}")))?;
    let Some(items) = document.get("work_items").and_then(Value::as_array) else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for item in items {
        let Some(id) = item
            .get("id")
            .or_else(|| item.get("key"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let historical_origin = item
            .get("historical_origin")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(ToOwned::to_owned);
        let mut historical_dependencies = Vec::new();
        let mut seen = BTreeSet::new();
        for field in [
            "resolved_historical_dependencies",
            "historical_dependencies",
        ] {
            if let Some(arr) = item.get(field).and_then(Value::as_array) {
                for entry in arr {
                    if let Some(dep) = entry
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != id && !s.chars().any(char::is_control))
                    {
                        if seen.insert(dep.to_string()) {
                            historical_dependencies.push(dep.to_string());
                        }
                    }
                }
            }
        }
        if historical_origin.is_some() || !historical_dependencies.is_empty() {
            out.insert(
                id.to_string(),
                HistoricalLedgerWorkMeta {
                    historical_origin,
                    historical_dependencies,
                },
            );
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersonalTeamStatusMapping {
    pub definition_state: &'static str,
    pub runtime_state: Option<&'static str>,
    pub is_historical: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalStatusBreakdown {
    #[serde(default)]
    pub draft: usize,
    #[serde(default)]
    pub planned: usize,
    #[serde(default)]
    pub ready: usize,
    #[serde(default)]
    pub in_progress: usize,
    #[serde(default)]
    pub blocked: usize,
    #[serde(default)]
    pub archived: usize,
    #[serde(default)]
    pub cancelled: usize,
}

impl PersonalStatusBreakdown {
    pub fn record(&mut self, mapping: PersonalTeamStatusMapping) {
        match (mapping.definition_state, mapping.runtime_state) {
            ("archived", _) => self.archived += 1,
            ("cancelled", _) => self.cancelled += 1,
            ("draft", _) => self.draft += 1,
            (_, Some("planned")) => self.planned += 1,
            (_, Some("in_progress")) => self.in_progress += 1,
            (_, Some("blocked")) => self.blocked += 1,
            _ => self.ready += 1,
        }
    }
}

/// Deterministic Strategy A status mapping from Personal AWR work status to Team
/// `definition_state` and initial/synced `work_runtime.state`.
///
/// Never forges Team completion receipts, verification claims, or active Team leases.
pub fn map_personal_status_for_team(personal_status: &str) -> PersonalTeamStatusMapping {
    match personal_status.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" | "complete" | "finished" | "closed" | "archived" => {
            PersonalTeamStatusMapping {
                definition_state: "archived",
                runtime_state: None,
                is_historical: true,
            }
        }
        "cancelled" | "canceled" => PersonalTeamStatusMapping {
            definition_state: "cancelled",
            runtime_state: None,
            is_historical: true,
        },
        "draft" => PersonalTeamStatusMapping {
            definition_state: "draft",
            runtime_state: None,
            is_historical: false,
        },
        "planned" | "backlog" | "todo" => PersonalTeamStatusMapping {
            definition_state: "enabled",
            runtime_state: Some("planned"),
            is_historical: false,
        },
        "claimed" | "in_progress" | "in-progress" | "wip" | "doing" | "working" => {
            PersonalTeamStatusMapping {
                definition_state: "enabled",
                runtime_state: Some("in_progress"),
                is_historical: false,
            }
        }
        "blocked" | "waiting" | "stuck" => PersonalTeamStatusMapping {
            definition_state: "enabled",
            runtime_state: Some("blocked"),
            is_historical: false,
        },
        _ => PersonalTeamStatusMapping {
            definition_state: "enabled",
            runtime_state: Some("ready"),
            is_historical: false,
        },
    }
}

pub fn summarize_personal_status_breakdown(works: &[BootstrapWorkSpec]) -> PersonalStatusBreakdown {
    let mut breakdown = PersonalStatusBreakdown::default();
    for work in works {
        breakdown.record(map_personal_status_for_team(&work.personal_status));
    }
    breakdown
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapLedgerRender {
    pub ledger_bytes: Vec<u8>,
    pub workstream_id: String,
    pub workstream_key: String,
    pub goals_count: usize,
    pub active_works_count: usize,
    pub historical_baseline_count: usize,
    pub cancelled_works_count: usize,
    pub resolved_historical_dependencies: usize,
    pub status_breakdown: PersonalStatusBreakdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalSyncRuntimeTarget {
    pub work_id: String,
    pub definition_state: &'static str,
    pub runtime_state: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalSyncLedgerRender {
    pub ledger_bytes: Vec<u8>,
    pub workstream_id: String,
    pub workstream_key: String,
    pub goals_count: usize,
    pub added_works_count: usize,
    pub updated_works_count: usize,
    pub preserved_team_works_count: usize,
    pub active_works_count: usize,
    pub historical_baseline_count: usize,
    pub cancelled_works_count: usize,
    pub resolved_historical_dependencies: usize,
    pub skipped_live_team_works: Vec<String>,
    pub status_breakdown: PersonalStatusBreakdown,
    pub runtime_targets: Vec<PersonalSyncRuntimeTarget>,
}

fn is_valid_bootstrap_key(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 128 && !raw.chars().any(char::is_control)
}

/// Render a Strategy A initial Team YAML workstream ledger from Personal AWR goals and works.
///
/// Strategy A rules:
/// - Unfinished Personal works (`draft`, `planned`, `ready`, `claimed`, `in_progress`, `blocked`,
///   `unknown`) become clean Team initial definitions (`enabled`, or `draft` for drafts) with
///   dependencies on already-completed historical Personal works resolved out of live gates.
/// - Completed Personal works (`done` / `completed`) become read-only historical baseline records
///   (`definition_state: archived`) without live dependencies or Team completion receipts.
/// - Cancelled Personal works (`cancelled`) become `definition_state: cancelled`.
pub fn render_bootstrap_workstream_ledger(
    catalog: &WorkstreamCatalog,
    workstream_key: Option<&str>,
    goals: &[BootstrapGoalSpec],
    works: &[BootstrapWorkSpec],
) -> Result<BootstrapLedgerRender> {
    catalog
        .validate()
        .map_err(|e| Error::InvalidInput(e.to_string()))?;
    if works.is_empty() {
        return Err(Error::InvalidInput(
            "bootstrap requires at least one work item".into(),
        ));
    }
    if works.len() > 2_000 {
        return Err(Error::InvalidInput(
            "bootstrap exceeds the 2000 work item limit".into(),
        ));
    }
    if goals.len() > 500 {
        return Err(Error::InvalidInput(
            "bootstrap exceeds the 500 goal limit".into(),
        ));
    }

    let target_ws = match workstream_key.map(str::trim).filter(|s| !s.is_empty()) {
        Some(key) => catalog
            .workstreams
            .iter()
            .find(|ws| ws.external_key == key || ws.id.to_string() == key)
            .ok_or_else(|| {
                Error::InvalidInput(format!("unknown target workstream `{key}` in catalog"))
            })?,
        None => catalog
            .workstreams
            .first()
            .ok_or_else(|| Error::InvalidInput("workstream catalog has no workstreams".into()))?,
    };
    let target_ws_key = target_ws.external_key.clone();
    let target_ws_id = target_ws.id.to_string();
    let mut catalog_ws_by_key: BTreeMap<String, String> = BTreeMap::new();
    for ws in &catalog.workstreams {
        catalog_ws_by_key.insert(ws.external_key.clone(), ws.external_key.clone());
        catalog_ws_by_key.insert(ws.id.to_string(), ws.external_key.clone());
    }

    let mut goal_keys_seen = BTreeSet::new();
    let mut goals_map = serde_json::Map::new();
    for goal in goals {
        let key = goal.key.trim();
        let title = goal.title.trim();
        if !is_valid_bootstrap_key(key) {
            return Err(Error::InvalidInput(format!("invalid goal key `{key}`")));
        }
        if title.is_empty() || title.chars().any(char::is_control) {
            return Err(Error::InvalidInput(format!(
                "invalid goal title for `{key}`"
            )));
        }
        if !goal_keys_seen.insert(key.to_string()) {
            return Err(Error::InvalidInput(format!("duplicate goal key `{key}`")));
        }
        let status = goal.status.trim();
        let normalized_status = if status.is_empty()
            || status.eq_ignore_ascii_case("unknown")
            || status.chars().any(char::is_control)
        {
            "active"
        } else {
            status
        };
        let criteria: Vec<Value> = goal
            .success_criteria
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty() && !c.chars().any(char::is_control))
            .map(|c| Value::String(c.to_string()))
            .collect();
        goals_map.insert(
            key.to_string(),
            serde_json::json!({
                "title": title,
                "status": normalized_status,
                "acceptance": criteria,
            }),
        );
    }

    let mut work_keys_seen = BTreeSet::new();
    let mut active_keys = BTreeSet::new();
    let mut historical_keys = BTreeSet::new();
    for work in works {
        let key = work.key.trim();
        let title = work.title.trim();
        if !is_valid_bootstrap_key(key) {
            return Err(Error::InvalidInput(format!("invalid work key `{key}`")));
        }
        WorkId::new(key.to_string())
            .map_err(|e| Error::InvalidInput(format!("invalid work key `{key}`: {e}")))?;
        if title.is_empty() || title.chars().any(char::is_control) {
            return Err(Error::InvalidInput(format!(
                "invalid work title for `{key}`"
            )));
        }
        if !work_keys_seen.insert(key.to_string()) {
            return Err(Error::InvalidInput(format!("duplicate work key `{key}`")));
        }
        if map_personal_status_for_team(&work.personal_status).is_historical {
            historical_keys.insert(key.to_string());
        } else {
            active_keys.insert(key.to_string());
        }
    }

    let mut active_works_count = 0usize;
    let mut historical_baseline_count = 0usize;
    let mut cancelled_works_count = 0usize;
    let mut resolved_historical_dependencies = 0usize;
    let mut status_breakdown = PersonalStatusBreakdown::default();
    let mut work_items = Vec::with_capacity(works.len());
    let mut goals_assigned_to_ws: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut goals_placed_anywhere: BTreeSet<String> = BTreeSet::new();

    for work in works {
        let key = work.key.trim();
        let title = work.title.trim();
        let mapping = map_personal_status_for_team(&work.personal_status);
        status_breakdown.record(mapping);
        let definition_state = mapping.definition_state;
        let is_historical = mapping.is_historical;
        match definition_state {
            "archived" => historical_baseline_count += 1,
            "cancelled" => cancelled_works_count += 1,
            _ => active_works_count += 1,
        }

        let mut acceptance: Vec<String> = work
            .acceptance
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty() && !a.chars().any(char::is_control))
            .map(ToOwned::to_owned)
            .collect();
        if acceptance.is_empty() {
            acceptance.push(DEFAULT_BOOTSTRAP_ACCEPTANCE.to_string());
        }

        let mut depends_on = Vec::new();
        let mut resolved_deps = Vec::new();
        let mut historical_deps = Vec::new();
        let mut seen_deps = BTreeSet::new();
        for dep in &work.dependencies {
            let dep_key = dep.trim();
            if dep_key.is_empty() || dep_key == key || !seen_deps.insert(dep_key.to_string()) {
                continue;
            }
            if !is_historical {
                if active_keys.contains(dep_key) {
                    depends_on.push(dep_key.to_string());
                } else if historical_keys.contains(dep_key) {
                    resolved_deps.push(dep_key.to_string());
                    resolved_historical_dependencies += 1;
                } else {
                    return Err(Error::InvalidInput(format!(
                        "work `{key}` depends on unknown work `{dep_key}`"
                    )));
                }
            } else if active_keys.contains(dep_key) || historical_keys.contains(dep_key) {
                historical_deps.push(dep_key.to_string());
            }
        }

        let mut goal_refs = Vec::new();
        let mut seen_goals = BTreeSet::new();
        for g in &work.goal_keys {
            let gk = g.trim();
            if !gk.is_empty()
                && !gk.chars().any(char::is_control)
                && seen_goals.insert(gk.to_string())
            {
                goal_refs.push(gk.to_string());
            }
        }

        let mut paths = Vec::new();
        let mut seen_paths = BTreeSet::new();
        for p in &work.scope_paths {
            let clean = p.trim();
            if !clean.is_empty()
                && !clean.chars().any(char::is_control)
                && seen_paths.insert(clean.to_string())
            {
                paths.push(clean.to_string());
            }
        }

        let item_ws_key = work
            .workstream_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|k| catalog_ws_by_key.get(k))
            .cloned()
            .unwrap_or_else(|| target_ws_key.clone());
        for gk in &goal_refs {
            goals_assigned_to_ws
                .entry(item_ws_key.clone())
                .or_default()
                .insert(gk.clone());
            goals_placed_anywhere.insert(gk.clone());
        }

        let mut item = serde_json::Map::new();
        item.insert("id".into(), Value::String(key.to_string()));
        item.insert("title".into(), Value::String(title.to_string()));
        item.insert("workstream".into(), Value::String(item_ws_key));
        item.insert(
            "definition_state".into(),
            Value::String(definition_state.to_string()),
        );
        item.insert(
            "acceptance".into(),
            Value::Array(acceptance.into_iter().map(Value::String).collect()),
        );
        if !goal_refs.is_empty() {
            item.insert(
                "goals".into(),
                Value::Array(goal_refs.into_iter().map(Value::String).collect()),
            );
        }
        if !depends_on.is_empty() {
            item.insert(
                "depends_on".into(),
                Value::Array(depends_on.into_iter().map(Value::String).collect()),
            );
        }
        if !paths.is_empty() {
            item.insert(
                "paths".into(),
                Value::Array(paths.into_iter().map(Value::String).collect()),
            );
        }
        set_personal_transfer_policy(&mut item, work, mapping, None);
        if !resolved_deps.is_empty() {
            item.insert(
                "resolved_historical_dependencies".into(),
                Value::Array(resolved_deps.into_iter().map(Value::String).collect()),
            );
        }
        if !historical_deps.is_empty() {
            item.insert(
                "historical_dependencies".into(),
                Value::Array(historical_deps.into_iter().map(Value::String).collect()),
            );
        }
        work_items.push(Value::Object(item));
    }

    let definitions: Vec<Value> = catalog
        .workstreams
        .iter()
        .map(|ws| {
            let mut ws_goal_keys: Vec<String> = ws.goal_keys.clone();
            let mut existing: BTreeSet<String> = ws_goal_keys.iter().cloned().collect();
            if let Some(assigned) = goals_assigned_to_ws.get(&ws.external_key) {
                for key in assigned {
                    if existing.insert(key.clone()) {
                        ws_goal_keys.push(key.clone());
                    }
                }
            }
            if ws.id == target_ws.id {
                for key in &goal_keys_seen {
                    if (catalog.workstreams.len() == 1 || !goals_placed_anywhere.contains(key))
                        && existing.insert(key.clone())
                    {
                        ws_goal_keys.push(key.clone());
                    }
                }
            }
            serde_json::json!({
                "id": ws.id.to_string(),
                "external_key": ws.external_key,
                "title": ws.title,
                "state": match ws.state {
                    WorkstreamState::Active => "active",
                    WorkstreamState::Paused => "paused",
                    WorkstreamState::Archived => "archived",
                },
                "authority_version": ws.authority_version,
                "goal_keys": ws_goal_keys,
                "acceptance_contracts": ws.acceptance_contracts,
            })
        })
        .collect();

    let mut ws_obj = serde_json::Map::new();
    ws_obj.insert("version".into(), Value::from(catalog.version));
    if let Some(legacy) = catalog.legacy_default {
        ws_obj.insert("legacy_default".into(), Value::String(legacy.to_string()));
    }
    ws_obj.insert("definitions".into(), Value::Array(definitions));

    let doc = serde_json::json!({
        "workstreams": Value::Object(ws_obj),
        "goals": Value::Object(goals_map),
        "work_items": Value::Array(work_items),
    });
    let yaml = serde_yaml_ng::to_string(&doc)
        .map_err(|e| Error::InvalidInput(format!("failed to render bootstrap ledger: {e}")))?;

    Ok(BootstrapLedgerRender {
        ledger_bytes: yaml.into_bytes(),
        workstream_id: target_ws_id,
        workstream_key: target_ws_key,
        goals_count: goal_keys_seen.len(),
        active_works_count,
        historical_baseline_count,
        cancelled_works_count,
        resolved_historical_dependencies,
        status_breakdown,
    })
}

/// Merge an incoming Personal AWR goal/work bundle into an existing Team project's
/// workstream ledger while preserving:
/// - All Team-only goals and work items not mentioned in the Personal bundle;
/// - Existing per-work workstream ownership (never triggering unauthorized moves);
/// - Bit-for-bit definitions of live-Team-protected works (active claims, active
///   sessions, unsettled executions, recovery-blocked items, selected completion
///   receipts, or open/approved review rounds).
#[allow(clippy::too_many_arguments)]
pub fn render_personal_sync_workstream_ledger(
    catalog: &WorkstreamCatalog,
    workstream_key: Option<&str>,
    previous_ledger_bytes: Option<&[u8]>,
    existing_workstreams: &BTreeMap<String, String>,
    existing_fallback_works: &[Value],
    existing_fallback_goals: &BTreeMap<String, Value>,
    live_protected_work_ids: &BTreeSet<String>,
    goals: &[BootstrapGoalSpec],
    works: &[BootstrapWorkSpec],
) -> Result<PersonalSyncLedgerRender> {
    catalog
        .validate()
        .map_err(|e| Error::InvalidInput(e.to_string()))?;
    if works.is_empty() {
        return Err(Error::InvalidInput(
            "personal sync requires at least one work item".into(),
        ));
    }
    if works.len() > 2_000 {
        return Err(Error::InvalidInput(
            "personal sync exceeds the 2000 work item limit".into(),
        ));
    }
    if goals.len() > 500 {
        return Err(Error::InvalidInput(
            "personal sync exceeds the 500 goal limit".into(),
        ));
    }

    let target_ws = match workstream_key.map(str::trim).filter(|s| !s.is_empty()) {
        Some(key) => catalog
            .workstreams
            .iter()
            .find(|ws| ws.external_key == key || ws.id.to_string() == key)
            .ok_or_else(|| {
                Error::InvalidInput(format!("unknown target workstream `{key}` in catalog"))
            })?,
        None => catalog
            .workstreams
            .first()
            .ok_or_else(|| Error::InvalidInput("workstream catalog has no workstreams".into()))?,
    };
    let target_ws_key = target_ws.external_key.clone();
    let target_ws_id = target_ws.id.to_string();
    let mut catalog_ws_by_key: BTreeMap<String, String> = BTreeMap::new();
    for ws in &catalog.workstreams {
        catalog_ws_by_key.insert(ws.external_key.clone(), ws.external_key.clone());
        catalog_ws_by_key.insert(ws.id.to_string(), ws.external_key.clone());
    }
    let mut sync_goals_by_ws: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    // Load previous goals & work items verbatim from prior ledger.yaml when available.
    let mut goals_map = serde_json::Map::new();
    let mut prev_work_order: Vec<String> = Vec::new();
    let mut prev_works_by_id: BTreeMap<String, Value> = BTreeMap::new();

    if let Some(bytes) = previous_ledger_bytes {
        if let Ok(doc) = serde_yaml_ng::from_slice::<Value>(bytes) {
            if let Some(prev_goals) = doc.get("goals").and_then(Value::as_object) {
                for (k, v) in prev_goals {
                    let key = k.trim();
                    if !key.is_empty() {
                        goals_map.insert(key.to_string(), v.clone());
                    }
                }
            }
            if let Some(prev_items) = doc.get("work_items").and_then(Value::as_array) {
                for entry in prev_items {
                    if let Some(id) = entry
                        .get("id")
                        .or_else(|| entry.get("key"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !prev_works_by_id.contains_key(id) {
                            prev_work_order.push(id.to_string());
                            prev_works_by_id.insert(id.to_string(), entry.clone());
                        }
                    }
                }
            }
        }
    }
    for (k, v) in existing_fallback_goals {
        let key = k.trim();
        if !key.is_empty() && !goals_map.contains_key(key) {
            goals_map.insert(key.to_string(), v.clone());
        }
    }
    for entry in existing_fallback_works {
        if let Some(id) = entry
            .get("id")
            .or_else(|| entry.get("key"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !prev_works_by_id.contains_key(id) {
                prev_work_order.push(id.to_string());
                prev_works_by_id.insert(id.to_string(), entry.clone());
            }
        }
    }

    // Merge incoming Personal goals onto existing goals (preserving Team-only goals).
    let mut incoming_goal_keys = BTreeSet::new();
    for goal in goals {
        let key = goal.key.trim();
        let title = goal.title.trim();
        if !is_valid_bootstrap_key(key) {
            return Err(Error::InvalidInput(format!("invalid goal key `{key}`")));
        }
        if title.is_empty() || title.chars().any(char::is_control) {
            return Err(Error::InvalidInput(format!(
                "invalid goal title for `{key}`"
            )));
        }
        if !incoming_goal_keys.insert(key.to_string()) {
            return Err(Error::InvalidInput(format!("duplicate goal key `{key}`")));
        }
        let status = goal.status.trim();
        let normalized_status = if status.is_empty()
            || status.eq_ignore_ascii_case("unknown")
            || status.chars().any(char::is_control)
        {
            "active"
        } else {
            status
        };
        let criteria: Vec<Value> = goal
            .success_criteria
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty() && !c.chars().any(char::is_control))
            .map(|c| Value::String(c.to_string()))
            .collect();
        goals_map.insert(
            key.to_string(),
            serde_json::json!({
                "title": title,
                "status": normalized_status,
                "acceptance": criteria,
            }),
        );
    }

    // Validate all incoming works and build the full active vs historical key partition.
    let mut incoming_keys = BTreeSet::new();
    let mut incoming_by_key: BTreeMap<String, &BootstrapWorkSpec> = BTreeMap::new();
    for work in works {
        let key = work.key.trim();
        let title = work.title.trim();
        if !is_valid_bootstrap_key(key) {
            return Err(Error::InvalidInput(format!("invalid work key `{key}`")));
        }
        WorkId::new(key.to_string())
            .map_err(|e| Error::InvalidInput(format!("invalid work key `{key}`: {e}")))?;
        if title.is_empty() || title.chars().any(char::is_control) {
            return Err(Error::InvalidInput(format!(
                "invalid work title for `{key}`"
            )));
        }
        if !incoming_keys.insert(key.to_string()) {
            return Err(Error::InvalidInput(format!("duplicate work key `{key}`")));
        }
        incoming_by_key.insert(key.to_string(), work);
    }

    let mut active_keys = BTreeSet::new();
    let mut historical_keys = BTreeSet::new();

    for (prev_id, prev_item) in &prev_works_by_id {
        let keep_preserved =
            !incoming_by_key.contains_key(prev_id) || live_protected_work_ids.contains(prev_id);
        if keep_preserved {
            let def_state = prev_item
                .get("definition_state")
                .and_then(Value::as_str)
                .unwrap_or("enabled");
            if matches!(def_state, "archived" | "cancelled") {
                historical_keys.insert(prev_id.clone());
            } else {
                active_keys.insert(prev_id.clone());
            }
        }
    }
    for work in works {
        let key = work.key.trim();
        if live_protected_work_ids.contains(key) && prev_works_by_id.contains_key(key) {
            continue;
        }
        if map_personal_status_for_team(&work.personal_status).is_historical {
            historical_keys.insert(key.to_string());
        } else {
            active_keys.insert(key.to_string());
        }
    }

    let mut work_items: Vec<Value> = Vec::with_capacity(prev_works_by_id.len() + works.len());
    let mut added_works_count = 0usize;
    let mut updated_works_count = 0usize;
    let mut preserved_team_works_count = 0usize;
    let mut active_works_count = 0usize;
    let mut historical_baseline_count = 0usize;
    let mut cancelled_works_count = 0usize;
    let mut resolved_historical_dependencies = 0usize;
    let mut skipped_live_team_works: Vec<String> = Vec::new();
    let mut status_breakdown = PersonalStatusBreakdown::default();
    let mut runtime_targets: Vec<PersonalSyncRuntimeTarget> = Vec::new();

    // 1. Preserve existing Team-only works and live-Team-protected works verbatim.
    for prev_id in &prev_work_order {
        let Some(prev_item) = prev_works_by_id.get(prev_id) else {
            continue;
        };
        let in_incoming = incoming_by_key.contains_key(prev_id);
        let is_protected = live_protected_work_ids.contains(prev_id);
        if !in_incoming || is_protected {
            if in_incoming && is_protected {
                skipped_live_team_works.push(prev_id.clone());
            } else {
                preserved_team_works_count += 1;
            }
            let mut preserved = prev_item.clone();
            if let Some(obj) = preserved.as_object_mut() {
                if !obj.contains_key("workstream") {
                    let ws = existing_workstreams
                        .get(prev_id)
                        .cloned()
                        .unwrap_or_else(|| target_ws_key.clone());
                    obj.insert("workstream".into(), Value::String(ws));
                }
            }
            work_items.push(preserved);
        }
    }

    // 2. Render incoming Personal works that are not live-Team-protected.
    for work in works {
        let key = work.key.trim();
        if live_protected_work_ids.contains(key) && prev_works_by_id.contains_key(key) {
            continue;
        }
        let title = work.title.trim();
        if prev_works_by_id.contains_key(key) {
            updated_works_count += 1;
        } else {
            added_works_count += 1;
        }
        let mapping = map_personal_status_for_team(&work.personal_status);
        status_breakdown.record(mapping);
        let definition_state = mapping.definition_state;
        let is_historical = mapping.is_historical;
        match definition_state {
            "archived" => historical_baseline_count += 1,
            "cancelled" => cancelled_works_count += 1,
            _ => active_works_count += 1,
        }
        runtime_targets.push(PersonalSyncRuntimeTarget {
            work_id: key.to_string(),
            definition_state,
            runtime_state: mapping.runtime_state,
        });

        let mut acceptance: Vec<String> = work
            .acceptance
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty() && !a.chars().any(char::is_control))
            .map(ToOwned::to_owned)
            .collect();
        if acceptance.is_empty() {
            acceptance.push(DEFAULT_BOOTSTRAP_ACCEPTANCE.to_string());
        }

        let mut depends_on = Vec::new();
        let mut resolved_deps = Vec::new();
        let mut historical_deps = Vec::new();
        let mut seen_deps = BTreeSet::new();
        for dep in &work.dependencies {
            let dep_key = dep.trim();
            if dep_key.is_empty() || dep_key == key || !seen_deps.insert(dep_key.to_string()) {
                continue;
            }
            if !is_historical {
                if active_keys.contains(dep_key) {
                    depends_on.push(dep_key.to_string());
                } else if historical_keys.contains(dep_key) {
                    resolved_deps.push(dep_key.to_string());
                    resolved_historical_dependencies += 1;
                } else {
                    return Err(Error::InvalidInput(format!(
                        "work `{key}` depends on unknown work `{dep_key}`"
                    )));
                }
            } else if active_keys.contains(dep_key) || historical_keys.contains(dep_key) {
                historical_deps.push(dep_key.to_string());
            }
        }

        let mut goal_refs = Vec::new();
        let mut seen_goals = BTreeSet::new();
        for g in &work.goal_keys {
            let gk = g.trim();
            if !gk.is_empty()
                && !gk.chars().any(char::is_control)
                && seen_goals.insert(gk.to_string())
            {
                goal_refs.push(gk.to_string());
            }
        }

        let mut paths = Vec::new();
        let mut seen_paths = BTreeSet::new();
        for p in &work.scope_paths {
            let clean = p.trim();
            if !clean.is_empty()
                && !clean.chars().any(char::is_control)
                && seen_paths.insert(clean.to_string())
            {
                paths.push(clean.to_string());
            }
        }

        let requested_ws = work
            .workstream_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|k| catalog_ws_by_key.get(k))
            .cloned();
        let ws_key = match (existing_workstreams.get(key), requested_ws) {
            (Some(existing), Some(req))
                if existing == &target_ws_key && catalog.workstreams.len() > 1 =>
            {
                req
            }
            (Some(existing), _) => existing.clone(),
            (None, Some(req)) => req,
            (None, None) => target_ws_key.clone(),
        };
        for gk in &goal_refs {
            sync_goals_by_ws
                .entry(ws_key.clone())
                .or_default()
                .insert(gk.clone());
        }

        let mut item = serde_json::Map::new();
        item.insert("id".into(), Value::String(key.to_string()));
        item.insert("title".into(), Value::String(title.to_string()));
        item.insert("workstream".into(), Value::String(ws_key));
        item.insert(
            "definition_state".into(),
            Value::String(definition_state.to_string()),
        );
        item.insert(
            "acceptance".into(),
            Value::Array(acceptance.into_iter().map(Value::String).collect()),
        );
        if !goal_refs.is_empty() {
            item.insert(
                "goals".into(),
                Value::Array(goal_refs.into_iter().map(Value::String).collect()),
            );
        }
        if !depends_on.is_empty() {
            item.insert(
                "depends_on".into(),
                Value::Array(depends_on.into_iter().map(Value::String).collect()),
            );
        }
        if !paths.is_empty() {
            item.insert(
                "paths".into(),
                Value::Array(paths.into_iter().map(Value::String).collect()),
            );
        }
        set_personal_transfer_policy(&mut item, work, mapping, prev_works_by_id.get(key));
        if !resolved_deps.is_empty() {
            item.insert(
                "resolved_historical_dependencies".into(),
                Value::Array(resolved_deps.into_iter().map(Value::String).collect()),
            );
        }
        if !historical_deps.is_empty() {
            item.insert(
                "historical_dependencies".into(),
                Value::Array(historical_deps.into_iter().map(Value::String).collect()),
            );
        }
        work_items.push(Value::Object(item));
    }

    let all_goal_keys: Vec<String> = goals_map.keys().cloned().collect();
    let definitions: Vec<Value> = catalog
        .workstreams
        .iter()
        .map(|ws| {
            let mut ws_goal_keys: Vec<String> = ws.goal_keys.clone();
            let mut existing: BTreeSet<String> = ws_goal_keys.iter().cloned().collect();
            if let Some(assigned) = sync_goals_by_ws.get(&ws.external_key) {
                for key in assigned {
                    if existing.insert(key.clone()) {
                        ws_goal_keys.push(key.clone());
                    }
                }
            }
            if ws.id == target_ws.id {
                for key in &all_goal_keys {
                    if catalog.workstreams.len() == 1 && existing.insert(key.clone()) {
                        ws_goal_keys.push(key.clone());
                    }
                }
            }
            serde_json::json!({
                "id": ws.id.to_string(),
                "external_key": ws.external_key,
                "title": ws.title,
                "state": match ws.state {
                    WorkstreamState::Active => "active",
                    WorkstreamState::Paused => "paused",
                    WorkstreamState::Archived => "archived",
                },
                "authority_version": ws.authority_version,
                "goal_keys": ws_goal_keys,
                "acceptance_contracts": ws.acceptance_contracts,
            })
        })
        .collect();

    let mut ws_obj = serde_json::Map::new();
    ws_obj.insert("version".into(), Value::from(catalog.version));
    if let Some(legacy) = catalog.legacy_default {
        ws_obj.insert("legacy_default".into(), Value::String(legacy.to_string()));
    }
    ws_obj.insert("definitions".into(), Value::Array(definitions));

    let doc = serde_json::json!({
        "workstreams": Value::Object(ws_obj),
        "goals": Value::Object(goals_map),
        "work_items": Value::Array(work_items),
    });
    let yaml = serde_yaml_ng::to_string(&doc)
        .map_err(|e| Error::InvalidInput(format!("failed to render personal sync ledger: {e}")))?;

    Ok(PersonalSyncLedgerRender {
        ledger_bytes: yaml.into_bytes(),
        workstream_id: target_ws_id,
        workstream_key: target_ws_key,
        goals_count: all_goal_keys.len(),
        added_works_count,
        updated_works_count,
        preserved_team_works_count,
        active_works_count,
        historical_baseline_count,
        cancelled_works_count,
        resolved_historical_dependencies,
        skipped_live_team_works,
        status_breakdown,
        runtime_targets,
    })
}

/// Prepare a candidate from already-loaded ledger bytes under a bound root
/// (server directory or materialized private management repo checkout).
pub fn prepare_publish_from_ledger_bytes(
    location: &SoleSourceLocation,
    content_root: &Path,
    ledger_bytes: &[u8],
    project_id: &str,
    options: &PublishPrepOptions,
) -> Result<TeamPublishPackage> {
    if project_id.trim().is_empty() || project_id.len() > 128 {
        return Err(Error::InvalidInput(
            "project_id required for publish prep".into(),
        ));
    }
    let relative = location
        .ledger_relative_path
        .as_deref()
        .ok_or_else(|| Error::InvalidInput("ledger_relative_path required".into()))?;
    validate_relative_path(relative, "ledger")?;
    if !relative.ends_with(".yaml") && !relative.ends_with(".yml") {
        return Err(Error::InvalidInput(format!(
            "unsupported ledger format for first-round Team publish: {relative}; only YAML workstream ledgers are supported"
        )));
    }

    // Preserve the YAML mapping's duplicate-key checks before converting to
    // JSON. Deserializing directly into JSON Value silently overwrites keys,
    // hiding ambiguous policies from subsequent strict contract validation.
    let document = serde_yaml_ng::from_slice::<serde_yaml_ng::Value>(ledger_bytes)
        .and_then(Value::deserialize)
        .map_err(|e| {
            Error::InvalidInput(format!(
                "unsupported or invalid YAML ledger for Team publish: {e}"
            ))
        })?;
    reject_role_invention(&document)?;

    let (catalog, key_to_id) = map_catalog(&document, project_id)?;
    let (contracts, status_notes, definitions) = map_contracts(&document, &key_to_id, options)?;
    let bundle = WorkstreamBundle {
        codec: if contracts
            .iter()
            .any(|entry| entry.contract.codec == WorkContract::CODEC_V7)
        {
            WorkstreamBundle::CODEC_V7
        } else if contracts
            .iter()
            .any(|entry| entry.contract.codec == WorkContract::CODEC_V6)
        {
            WorkstreamBundle::CODEC_V6
        } else if contracts
            .iter()
            .any(|entry| entry.contract.codec == WorkContract::CODEC_V5)
        {
            WorkstreamBundle::CODEC_V5
        } else if contracts
            .iter()
            .any(|entry| entry.contract.codec == WorkContract::CODEC_V4)
        {
            WorkstreamBundle::CODEC_V4
        } else if contracts
            .iter()
            .any(|entry| entry.contract.codec == WorkContract::CODEC_V3)
        {
            WorkstreamBundle::CODEC_V3
        } else if contracts
            .iter()
            .any(|entry| entry.contract.codec == WorkContract::CODEC_V2)
        {
            WorkstreamBundle::CODEC_V2
        } else {
            WorkstreamBundle::CODEC
        }
        .into(),
        catalog,
        contracts,
    };
    bundle
        .validate(project_id)
        .map_err(|e| Error::InvalidInput(e.to_string()))?;

    let referenced = load_referenced_specs(content_root, &bundle)?;
    let preview = preview_against_baseline(&bundle, options.baseline.as_ref(), location);

    let workstreams_bytes =
        serde_json::to_vec_pretty(&bundle).map_err(|e| Error::InvalidInput(e.to_string()))?;
    let binding_bytes =
        serde_json::to_vec_pretty(location).map_err(|e| Error::InvalidInput(e.to_string()))?;

    let source_version_digest = fingerprint(ledger_bytes);
    let provenance = SourceProvenance {
        source_version_digest: source_version_digest.clone(),
        ledger_relative_path: relative.into(),
        source_status_notes: status_notes.clone(),
    };
    let provenance_bytes =
        serde_json::to_vec_pretty(&provenance).map_err(|e| Error::InvalidInput(e.to_string()))?;

    let governance_digest = options
        .governance
        .as_ref()
        .map(|candidate| governance_digest(candidate, &bundle))
        .transpose()?;
    let mut files = vec![
        PublishPackageFile {
            path: WORKSTREAMS_FILE.into(),
            bytes: workstreams_bytes,
        },
        PublishPackageFile {
            path: SOURCE_BINDING_FILE.into(),
            bytes: binding_bytes,
        },
        PublishPackageFile {
            path: SOURCE_PROVENANCE_FILE.into(),
            bytes: provenance_bytes,
        },
        PublishPackageFile {
            // Persist the exact original ledger bytes so distinct source revisions
            // remain distinguishable after ingest (TMCP-020).
            path: relative.into(),
            bytes: ledger_bytes.to_vec(),
        },
    ];
    files.push(PublishPackageFile {
        path: TASK_DEFINITIONS_FILE.into(),
        bytes: serde_json::to_vec_pretty(&definitions)
            .map_err(|e| Error::InvalidInput(e.to_string()))?,
    });
    for spec in &referenced {
        files.push(PublishPackageFile {
            path: spec.path.clone(),
            bytes: spec.content.clone(),
        });
    }
    if let Some(candidate) = &options.governance {
        files.push(PublishPackageFile {
            path: GOVERNANCE_FILE.into(),
            bytes: serde_json::to_vec_pretty(candidate)
                .map_err(|e| Error::InvalidInput(e.to_string()))?,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(TeamPublishPackage {
        project_id: project_id.into(),
        source_location: location.clone(),
        source_version_digest,
        ledger_identity_digest: identity_digest(&bundle)?,
        bundle_digest: bundle
            .hash()
            .map_err(|e| Error::InvalidInput(e.to_string()))?,
        graph_digest: graph_digest(&bundle)?,
        preview,
        source_status_notes: status_notes,
        referenced_specs: referenced,
        files,
        governance_digest,
        parser_version: match bundle.codec.as_str() {
            WorkstreamBundle::CODEC_V7 => PARSER_VERSION_V7,
            WorkstreamBundle::CODEC_V6 => PARSER_VERSION_V6,
            WorkstreamBundle::CODEC_V5 => PARSER_VERSION_V5,
            WorkstreamBundle::CODEC_V4 => PARSER_VERSION_V4,
            WorkstreamBundle::CODEC_V3 => PARSER_VERSION_V3,
            WorkstreamBundle::CODEC_V2 => PARSER_VERSION_V2,
            _ => PARSER_VERSION,
        }
        .into(),
    })
}

/// Governance may only describe work this source has, and only in its canonical form.
fn governance_digest(candidate: &GovernanceCandidate, bundle: &WorkstreamBundle) -> Result<String> {
    candidate
        .validate()
        .map_err(|e| Error::InvalidInput(e.to_string()))?;
    let known: BTreeSet<&str> = bundle
        .contracts
        .iter()
        .map(|entry| entry.contract.external_key.as_str())
        .collect();
    if let Some(work) = candidate
        .works
        .iter()
        .find(|work| !known.contains(work.external_key.as_str()))
    {
        return Err(Error::InvalidInput(format!(
            "governance names work {} which the ledger does not have",
            work.external_key
        )));
    }
    candidate
        .hash()
        .map_err(|e| Error::InvalidInput(e.to_string()))
}

fn validate_relative_path(path: &str, label: &str) -> Result<()> {
    if path.is_empty() || path.starts_with('/') || path.contains('\0') {
        return Err(Error::InvalidInput(format!(
            "{label} path must be a non-empty relative path"
        )));
    }
    if Path::new(path)
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(Error::InvalidInput(format!(
            "{label} path must stay within the bound source location"
        )));
    }
    Ok(())
}

fn reject_role_invention(document: &Value) -> Result<()> {
    for key in ["members", "memberships", "grants", "permissions", "roles"] {
        if document.get(key).is_some() {
            return Err(Error::InvalidInput(format!(
                "ledger field `{key}` cannot be mapped into Team publish; do not invent role relationships from source"
            )));
        }
    }
    Ok(())
}

fn map_catalog(
    document: &Value,
    project_id: &str,
) -> Result<(WorkstreamCatalog, BTreeMap<String, Id>)> {
    let workstreams = document.get("workstreams").ok_or_else(|| {
        Error::InvalidInput(
            "YAML ledger missing workstreams; first-round Team publish requires yaml-workstream-ledger-v1".into(),
        )
    })?;
    let version = workstreams
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::InvalidInput("workstreams.version required".into()))?;
    if version != u64::from(WORKSTREAM_CATALOG_VERSION) {
        return Err(Error::InvalidInput(format!(
            "unsupported workstreams.version {version}"
        )));
    }
    let definitions = workstreams
        .get("definitions")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::InvalidInput("workstreams.definitions required".into()))?;
    if definitions.is_empty() {
        return Err(Error::InvalidInput(
            "workstreams.definitions must not be empty".into(),
        ));
    }
    let legacy_default = match workstreams.get("legacy_default") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(parse_id(raw, "workstreams.legacy_default")?),
        Some(_) => {
            return Err(Error::InvalidInput(
                "workstreams.legacy_default must be a ULID string".into(),
            ));
        }
    };

    let mut streams = Vec::new();
    let mut key_to_id = BTreeMap::new();
    for (index, def) in definitions.iter().enumerate() {
        let pointer = format!("/workstreams/definitions/{index}");
        let id_raw = required_string(def, "id", &pointer)?;
        let external_key = required_string(def, "external_key", &pointer)?;
        let title = required_string(def, "title", &pointer)?;
        let state_raw = required_string(def, "state", &pointer)?;
        let state: WorkstreamState = serde_json::from_value(Value::String(state_raw.clone()))
            .map_err(|_| {
                Error::InvalidInput(format!("{pointer}/state: unsupported state {state_raw}"))
            })?;
        let authority_version = def
            .get("authority_version")
            .and_then(Value::as_u64)
            .ok_or_else(|| Error::InvalidInput(format!("{pointer}/authority_version required")))?;
        if authority_version == 0 {
            return Err(Error::InvalidInput(format!(
                "{pointer}/authority_version must be > 0"
            )));
        }
        let goal_keys = string_list(def, "goal_keys", &pointer)?;
        let acceptance_contracts = string_list(def, "acceptance_contracts", &pointer)?;
        let id = parse_id(&id_raw, &format!("{pointer}/id"))?;
        if key_to_id.insert(external_key.clone(), id).is_some() {
            return Err(Error::InvalidInput(format!(
                "duplicate workstream external_key {external_key}"
            )));
        }
        streams.push(Workstream {
            id,
            project_id: project_id.into(),
            external_key,
            title,
            state,
            authority_version,
            goal_keys,
            acceptance_contracts,
        });
    }
    let catalog = WorkstreamCatalog {
        version: WORKSTREAM_CATALOG_VERSION,
        project_id: project_id.into(),
        legacy_default,
        workstreams: streams,
    };
    catalog
        .validate()
        .map_err(|e| Error::InvalidInput(e.to_string()))?;
    Ok((catalog, key_to_id))
}

pub(crate) fn task_definition_state(item: &Value, pointer: &str) -> Result<DraftDefinitionState> {
    match item.get("definition_state") {
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| {
            Error::InvalidInput(format!(
                "{pointer}/definition_state: expected draft, enabled, archived or cancelled"
            ))
        }),
        None => Ok(match item.get("status").and_then(Value::as_str) {
            Some("draft") => DraftDefinitionState::Draft,
            Some("archived") => DraftDefinitionState::Archived,
            Some("cancelled") => DraftDefinitionState::Cancelled,
            // Legacy source progress, including completed/done, is never
            // execution or acceptance proof. Planned remains enabled.
            _ => DraftDefinitionState::Enabled,
        }),
    }
}

/// YAML `id` is the display key; an omitted `work_id` retains the legacy
/// identity mapping. Validate both namespaces before publishing or writeback.
pub(crate) fn ledger_work_identities(items: &[Value]) -> Result<Vec<(String, WorkId)>> {
    let mut keys = BTreeSet::new();
    let mut ids = BTreeSet::new();
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let pointer = format!("/work_items/{index}");
            let external_key = required_string(item, "id", &pointer)?;
            let field = if item.get("work_id").is_some() {
                "work_id"
            } else {
                "id"
            };
            let work_id = WorkId::new(required_string(item, field, &pointer)?)
                .map_err(|e| Error::InvalidInput(format!("{pointer}/{field}: {e}")))?;
            if !keys.insert(external_key.clone()) {
                return Err(Error::InvalidInput(format!(
                    "duplicate work external key {external_key}"
                )));
            }
            if !ids.insert(work_id.clone()) {
                return Err(Error::InvalidInput(format!(
                    "duplicate work_id {}",
                    work_id.as_str()
                )));
            }
            Ok((external_key, work_id))
        })
        .collect()
}

fn map_contracts(
    document: &Value,
    key_to_id: &BTreeMap<String, Id>,
    options: &PublishPrepOptions,
) -> Result<(
    Vec<WorkstreamContract>,
    Vec<SourceStatusNote>,
    TaskDefinitions,
)> {
    let items = document
        .get("work_items")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::InvalidInput("work_items required for Team publish".into()))?;
    if items.is_empty() {
        return Err(Error::InvalidInput("work_items must not be empty".into()));
    }
    let completion_policy = options
        .completion_policy
        .clone()
        .unwrap_or_else(|| DEFAULT_COMPLETION_POLICY.into());
    if completion_policy.trim().is_empty() {
        return Err(Error::InvalidInput("completion_policy required".into()));
    }

    let mut contracts = Vec::new();
    let mut notes = Vec::new();
    let mut definitions = TaskDefinitions {
        works: BTreeMap::new(),
    };
    let identities = ledger_work_identities(items)?;
    for (index, (item, (external_key, work_id))) in items.iter().zip(identities).enumerate() {
        let pointer = format!("/work_items/{index}");
        let title = required_string(item, "title", &pointer)?;
        let definition_state = task_definition_state(item, &pointer)?;
        let workstream_key = required_string(item, "workstream", &pointer)?;
        let workstream_id = *key_to_id.get(&workstream_key).ok_or_else(|| {
            Error::InvalidInput(format!(
                "{pointer}/workstream: unknown workstream key {workstream_key}"
            ))
        })?;
        let acceptance = string_list(item, "acceptance", &pointer)?;
        if acceptance.is_empty() {
            return Err(Error::InvalidInput(format!(
                "{pointer}/acceptance required for Team contract candidates"
            )));
        }
        let goals = optional_string_list(item, &["goals", "goal"], &pointer)?;
        let scope_paths = optional_string_list(item, &["paths", "deliverables"], &pointer)?;
        let required_dependencies =
            optional_string_list(item, &["depends_on", "dependencies"], &pointer)?;
        let hard_rules = optional_string_list(item, &["hard_rules"], &pointer)?;
        let verification_requirements =
            optional_string_list(item, &["verification_requirements"], &pointer)?;
        let dependency_acceptance: BTreeMap<String, DependencyAcceptanceMode> = item
            .get("dependency_acceptance")
            .map(|raw| serde_json::from_value(raw.clone()))
            .transpose()
            .map_err(|_| {
                Error::InvalidInput(format!(
                    "{pointer}/dependency_acceptance: invalid policy map"
                ))
            })?
            .unwrap_or_default();
        let execution_settlement = item
            .get("execution_settlement")
            .map(|raw| serde_json::from_value(raw.clone()))
            .transpose()
            .map_err(|_| {
                Error::InvalidInput(format!(
                    "{pointer}/execution_settlement: invalid explicit settlement policy"
                ))
            })?;
        let examples: Option<Vec<ContractExample>> = item
            .get("examples")
            .map(|raw| serde_json::from_value(raw.clone()))
            .transpose()
            .map_err(|_| {
                Error::InvalidInput(format!(
                    "{pointer}/examples: invalid acceptance examples list"
                ))
            })?;
        if execution_settlement.is_some() && item.get("completion_policy").is_some() {
            // A mapping default cannot conceal a malformed settlement policy.
            required_string(item, "completion_policy", &pointer)?;
        }
        let item_policy = item
            .get("completion_policy")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| completion_policy.clone());

        if let Some(raw_status) = item.get("status").and_then(Value::as_str) {
            notes.push(SourceStatusNote {
                work_external_key: external_key.clone(),
                raw_status: raw_status.into(),
                meaning: "source_only".into(),
            });
        }

        let contract = WorkContract {
            codec: if examples.is_some() {
                WorkContract::CODEC_V7
            } else if dependency_acceptance
                .values()
                .any(|mode| matches!(mode, DependencyAcceptanceMode::CrossWorkstream(_)))
            {
                WorkContract::CODEC_V6
            } else if dependency_acceptance
                .values()
                .any(|mode| *mode == DependencyAcceptanceMode::SimulatedMemberIndependent)
            {
                WorkContract::CODEC_V5
            } else if item_policy
                == awr_team::ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY
            {
                WorkContract::CODEC_V4
            } else if execution_settlement.is_some() {
                WorkContract::CODEC_V3
            } else if item.get("dependency_acceptance").is_some() {
                WorkContract::CODEC_V2
            } else {
                WorkContract::CODEC
            }
            .into(),
            work_id,
            external_key: external_key.clone(),
            goals,
            hard_rules,
            scope_paths,
            acceptance,
            required_dependencies,
            completion_policy: item_policy,
            verification_requirements,
            dependency_acceptance,
            execution_settlement,
            examples,
            logical_resources: Vec::new(),
            required_completion_stages: Vec::new(),
            manual_attestation_policy: None,
        };
        contract
            .validate()
            .map_err(|e| Error::InvalidInput(format!("{pointer}: {e}")))?;
        definitions.works.insert(
            contract.work_id.as_str().into(),
            TaskDefinition {
                title,
                definition_state,
            },
        );
        contracts.push(WorkstreamContract {
            workstream_id,
            contract,
        });
    }
    Ok((contracts, notes, definitions))
}

fn load_referenced_specs(root: &Path, bundle: &WorkstreamBundle) -> Result<Vec<ReferencedSpec>> {
    let mut paths = BTreeSet::new();
    for stream in &bundle.catalog.workstreams {
        for path in &stream.acceptance_contracts {
            paths.insert(path.clone());
        }
    }
    let mut specs = Vec::new();
    for path in paths {
        validate_relative_path(&path, "referenced spec")?;
        let ext = Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !SUPPORTED_SPEC_EXTENSIONS.contains(&ext.as_str()) {
            return Err(Error::InvalidInput(format!(
                "unsupported referenced spec format `{path}`; first-round supports Markdown/JSON only"
            )));
        }
        let bytes = crate::read_under_root(root, &path).map_err(|e| {
            Error::InvalidInput(format!("missing or unsafe referenced spec `{path}`: {e}"))
        })?;
        if ext == "json" {
            let _: Value = serde_json::from_slice(&bytes).map_err(|e| {
                Error::InvalidInput(format!("referenced JSON spec `{path}` is invalid: {e}"))
            })?;
        }
        specs.push(ReferencedSpec {
            path,
            digest: fingerprint(&bytes),
            bytes: bytes.len(),
            content: bytes,
        });
    }
    Ok(specs)
}

fn preview_against_baseline(
    candidate: &WorkstreamBundle,
    baseline: Option<&WorkstreamBundle>,
    location: &SoleSourceLocation,
) -> PublishPreview {
    let mut preview = PublishPreview::default();
    for entry in &candidate.contracts {
        let after = &entry.contract;
        let prior_contract = baseline.and_then(|bundle| {
            bundle
                .contracts
                .iter()
                .find(|prior| prior.contract.external_key == after.external_key)
                .map(|entry| &entry.contract)
        });
        if (matches!(
            after.codec.as_str(),
            WorkContract::CODEC_V4
                | WorkContract::CODEC_V5
                | WorkContract::CODEC_V6
                | WorkContract::CODEC_V7
        ) || prior_contract.is_some_and(|prior| {
            matches!(
                prior.codec.as_str(),
                WorkContract::CODEC_V4
                    | WorkContract::CODEC_V5
                    | WorkContract::CODEC_V6
                    | WorkContract::CODEC_V7
            )
        })) && prior_contract.map(|prior| &prior.completion_policy)
            != Some(&after.completion_policy)
        {
            preview.completion_policy_diffs.push(FieldDiff {
                external_key: after.external_key.clone(),
                before: prior_contract.map(|prior| serde_json::json!(prior.completion_policy)),
                after: Some(serde_json::json!(after.completion_policy)),
            });
        }
        let before_examples = prior_contract.and_then(|prior| prior.examples.as_ref());
        if before_examples != after.examples.as_ref() {
            preview.examples_diffs.push(FieldDiff {
                external_key: after.external_key.clone(),
                before: before_examples.map(|entries| serde_json::json!(entries)),
                after: after
                    .examples
                    .as_ref()
                    .map(|entries| serde_json::json!(entries)),
            });
        }
        let before = baseline
            .and_then(|bundle| {
                bundle
                    .contracts
                    .iter()
                    .find(|prior| prior.contract.external_key == after.external_key)
            })
            .map(|entry| &entry.contract.dependency_acceptance);
        if before != Some(&after.dependency_acceptance)
            && (before.is_some_and(|m| !m.is_empty()) || !after.dependency_acceptance.is_empty())
        {
            preview.dependency_acceptance_diffs.push(FieldDiff {
                external_key: after.external_key.clone(),
                before: before.map(|m| serde_json::json!(m)),
                after: Some(serde_json::json!(after.dependency_acceptance)),
            });
        }
        let before = baseline
            .and_then(|bundle| {
                bundle
                    .contracts
                    .iter()
                    .find(|prior| prior.contract.external_key == after.external_key)
            })
            .and_then(|entry| entry.contract.execution_settlement.as_ref());
        if before != after.execution_settlement.as_ref() {
            preview.execution_settlement_diffs.push(FieldDiff {
                external_key: after.external_key.clone(),
                before: before.map(|policy| serde_json::json!(policy)),
                after: after
                    .execution_settlement
                    .as_ref()
                    .map(|policy| serde_json::json!(policy)),
            });
        }
    }
    let after_keys: BTreeSet<_> = candidate
        .contracts
        .iter()
        .map(|c| c.contract.external_key.clone())
        .collect();
    let after_streams: BTreeSet<_> = candidate
        .catalog
        .workstreams
        .iter()
        .map(|s| s.external_key.clone())
        .collect();
    let Some(baseline) = baseline else {
        preview.identity_added = after_keys.into_iter().collect();
        preview.workstream_identity_added = after_streams.into_iter().collect();
        preview.source_diffs.push(FieldDiff {
            external_key: "*".into(),
            before: None,
            after: Some(serde_json::json!({
                "kind": location.kind,
                "locator": location.locator,
                "ledger_relative_path": location.ledger_relative_path,
            })),
        });
        return preview;
    };

    let before_map: BTreeMap<_, _> = baseline
        .contracts
        .iter()
        .map(|c| (c.contract.external_key.clone(), &c.contract))
        .collect();
    let after_map: BTreeMap<_, _> = candidate
        .contracts
        .iter()
        .map(|c| (c.contract.external_key.clone(), &c.contract))
        .collect();
    for key in after_map.keys() {
        if before_map.contains_key(key) {
            preview.identity_unchanged.push(key.clone());
        } else {
            preview.identity_added.push(key.clone());
        }
    }
    for key in before_map.keys() {
        if !after_map.contains_key(key) {
            preview.identity_removed.push(key.clone());
        }
    }
    for (key, after) in &after_map {
        let Some(before) = before_map.get(key) else {
            continue;
        };
        if before.required_dependencies != after.required_dependencies {
            preview.dependency_diffs.push(FieldDiff {
                external_key: key.clone(),
                before: Some(serde_json::json!(before.required_dependencies)),
                after: Some(serde_json::json!(after.required_dependencies)),
            });
        }
        if before.acceptance != after.acceptance {
            preview.acceptance_diffs.push(FieldDiff {
                external_key: key.clone(),
                before: Some(serde_json::json!(before.acceptance)),
                after: Some(serde_json::json!(after.acceptance)),
            });
        }
    }
    let before_streams: BTreeSet<_> = baseline
        .catalog
        .workstreams
        .iter()
        .map(|s| s.external_key.clone())
        .collect();
    for key in &after_streams {
        if !before_streams.contains(key) {
            preview.workstream_identity_added.push(key.clone());
        }
    }
    for key in &before_streams {
        if !after_streams.contains(key) {
            preview.workstream_identity_removed.push(key.clone());
        }
    }
    preview.source_diffs.push(FieldDiff {
        external_key: "*".into(),
        before: Some(serde_json::json!({"baseline_codec": baseline.codec})),
        after: Some(serde_json::json!({
            "kind": location.kind,
            "locator": location.locator,
            "ledger_relative_path": location.ledger_relative_path,
            "candidate_codec": candidate.codec,
        })),
    });
    preview
}

fn identity_digest(bundle: &WorkstreamBundle) -> Result<String> {
    let mut identities = bundle
        .contracts
        .iter()
        .map(|c| {
            (
                c.contract.work_id.as_str().to_owned(),
                c.contract.external_key.clone(),
                c.workstream_id.to_string(),
            )
        })
        .collect::<Vec<_>>();
    identities.sort();
    let bytes = serde_json::to_vec(&identities).map_err(|e| Error::InvalidInput(e.to_string()))?;
    Ok(fingerprint(&bytes))
}

fn graph_digest(bundle: &WorkstreamBundle) -> Result<String> {
    let mut edges = Vec::new();
    for entry in &bundle.contracts {
        for dep in &entry.contract.required_dependencies {
            edges.push((entry.contract.work_id.as_str().to_owned(), dep.clone()));
        }
    }
    edges.sort();
    let bytes = serde_json::to_vec(&edges).map_err(|e| Error::InvalidInput(e.to_string()))?;
    Ok(format!("sha256:{:x}", Sha256::digest(bytes)))
}

fn parse_id(raw: &str, pointer: &str) -> Result<Id> {
    raw.parse::<Id>()
        .map_err(|_| Error::InvalidInput(format!("{pointer}: invalid ULID `{raw}`")))
}

fn required_string(value: &Value, field: &str, pointer: &str) -> Result<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Error::InvalidInput(format!("{pointer}/{field} required")))
}

fn string_list(value: &Value, field: &str, pointer: &str) -> Result<Vec<String>> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                item.as_str()
                    .map(str::to_owned)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        Error::InvalidInput(format!("{pointer}/{field}/{i} must be a string"))
                    })
            })
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(vec![s.clone()]),
        Some(_) => Err(Error::InvalidInput(format!(
            "{pointer}/{field} must be a string list"
        ))),
    }
}

fn optional_string_list(value: &Value, fields: &[&str], pointer: &str) -> Result<Vec<String>> {
    for field in fields {
        if value.get(*field).is_some() {
            return string_list(value, field, pointer);
        }
    }
    Ok(Vec::new())
}

/// Source status notes never authorize completion receipt writes.
pub fn source_status_notes_are_completion_receipts() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;

    fn fixture_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/team-mcp/publish-prep")
    }

    #[test]
    fn happy_path_yaml_maps_to_workstreams_candidate_with_preview() {
        let root = fixture_root();
        let baseline: WorkstreamBundle = serde_json::from_str(
            &fs::read_to_string(root.join("baseline-workstreams.json")).unwrap(),
        )
        .unwrap();
        let package = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions {
                baseline: Some(baseline),
                completion_policy: None,
                governance: None,
            },
        )
        .unwrap();
        let bundle = package.bundle().unwrap();
        assert_eq!(bundle.codec, WorkstreamBundle::CODEC);
        assert_eq!(bundle.contracts.len(), 2);
        assert_eq!(bundle.contracts[0].contract.external_key, "API-1");
        assert_eq!(
            bundle.contracts[1].contract.required_dependencies,
            vec!["API-1".to_string()]
        );
        assert!(
            package
                .preview
                .acceptance_diffs
                .iter()
                .any(|d| d.external_key == "API-1")
        );
        assert!(
            package
                .source_status_notes
                .iter()
                .any(|n| n.work_external_key == "API-1"
                    && n.raw_status == "completed"
                    && n.meaning == "source_only")
        );
        assert!(!source_status_notes_are_completion_receipts());
        assert!(
            package
                .files
                .iter()
                .any(|f| f.path == "contracts/api-v1.json")
        );
        assert!(
            package
                .files
                .iter()
                .any(|f| f.path == "contracts/client-v1.md")
        );
        assert_eq!(
            package.source_location.kind,
            SoleSourceKind::ServerDirectory
        );
        assert!(!package.bundle_digest.is_empty());
        assert!(!package.graph_digest.is_empty());
    }

    #[test]
    fn explicit_source_policy_versions_only_selected_contract_and_previews_changes() {
        let root = fixture_root();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let baseline = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        assert_eq!(baseline.parser_version, PARSER_VERSION);
        assert!(baseline.preview.dependency_acceptance_diffs.is_empty());
        let mut doc: Value = serde_yaml_ng::from_slice(&original).unwrap();
        doc["work_items"][1]["workstream"] = json!("api");
        doc["work_items"][1]["dependency_acceptance"] =
            json!({"API-1":"agent_reviewed_caller_asserted_reconciled"});
        let prepare = |doc: &Value, before: Option<WorkstreamBundle>| {
            prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                serde_yaml_ng::to_string(doc).unwrap().as_bytes(),
                "demo-project",
                &PublishPrepOptions {
                    baseline: before,
                    completion_policy: None,
                    governance: None,
                },
            )
        };
        let candidate = prepare(&doc, Some(baseline.bundle().unwrap())).unwrap();
        let bundle = candidate.bundle().unwrap();
        assert_eq!(candidate.parser_version, PARSER_VERSION_V2);
        assert_eq!(bundle.codec, WorkstreamBundle::CODEC_V2);
        assert_eq!(
            bundle.contracts[0].contract,
            baseline.bundle().unwrap().contracts[0].contract
        );
        assert_eq!(bundle.contracts[1].contract.codec, WorkContract::CODEC_V2);
        let diffs = &candidate.preview.dependency_acceptance_diffs;
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].before, Some(json!({})));
        assert_eq!(
            diffs[0].after,
            Some(doc["work_items"][1]["dependency_acceptance"].clone())
        );
        assert!(
            prepare(&doc, Some(bundle.clone()))
                .unwrap()
                .preview
                .dependency_acceptance_diffs
                .is_empty()
        );
        assert_eq!(
            prepare(&doc, None)
                .unwrap()
                .preview
                .dependency_acceptance_diffs[0]
                .before,
            None
        );
        let mut removed = doc.clone();
        removed["work_items"][1]
            .as_object_mut()
            .unwrap()
            .remove("dependency_acceptance");
        let tightened = prepare(&removed, Some(bundle)).unwrap();
        assert_eq!(tightened.parser_version, PARSER_VERSION);
        assert_eq!(
            tightened.preview.dependency_acceptance_diffs[0].after,
            Some(json!({}))
        );
        doc["work_items"][1]["workstream"] = json!("client");
        assert!(
            prepare(&doc, None)
                .unwrap_err()
                .to_string()
                .contains("same workstream")
        );
    }

    #[test]
    fn simulated_dependency_source_selects_v5_and_previews_exact_edges() {
        let root = fixture_root();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let baseline = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let old_bundle = baseline.bundle().unwrap();
        let mut doc: Value = serde_yaml_ng::from_slice(&original).unwrap();
        doc["work_items"][1]["workstream"] = json!("api");
        doc["work_items"][1]["dependency_acceptance"] =
            json!({"API-1":"simulated_member_independent"});
        let prepare = |doc: &Value, before: Option<WorkstreamBundle>| {
            prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                serde_yaml_ng::to_string(doc).unwrap().as_bytes(),
                "demo-project",
                &PublishPrepOptions {
                    baseline: before,
                    completion_policy: None,
                    governance: None,
                },
            )
        };
        let candidate = prepare(&doc, Some(old_bundle.clone())).unwrap();
        let bundle = candidate.bundle().unwrap();
        assert_eq!(candidate.parser_version, PARSER_VERSION_V5);
        assert_eq!(bundle.codec, WorkstreamBundle::CODEC_V5);
        assert_eq!(bundle.contracts[1].contract.codec, WorkContract::CODEC_V5);
        assert_eq!(
            bundle.contracts[1].contract.completion_policy,
            "independent_review"
        );
        assert!(bundle.contracts[1].contract.execution_settlement.is_none());
        assert_eq!(
            bundle.contracts[0].contract,
            old_bundle.contracts[0].contract
        );
        assert_eq!(
            bundle.contracts[0].contract.hash().unwrap(),
            old_bundle.contracts[0].contract.hash().unwrap()
        );
        assert_eq!(
            candidate.preview.dependency_acceptance_diffs[0].after,
            Some(json!({"API-1":"simulated_member_independent"}))
        );
        assert!(
            prepare(&doc, Some(bundle.clone()))
                .unwrap()
                .preview
                .dependency_acceptance_diffs
                .is_empty()
        );
        let mut removed = doc.clone();
        removed["work_items"][1]
            .as_object_mut()
            .unwrap()
            .remove("dependency_acceptance");
        let changed = prepare(&removed, Some(bundle)).unwrap();
        assert_eq!(
            changed.preview.dependency_acceptance_diffs[0].after,
            Some(json!({}))
        );
        for invalid in [
            Value::Null,
            json!({}),
            json!({"API-1":"unknown"}),
            json!({"absent":"simulated_member_independent"}),
            json!({"CLIENT-1":"simulated_member_independent"}),
        ] {
            let mut invalid_doc = doc.clone();
            invalid_doc["work_items"][1]["dependency_acceptance"] = invalid;
            assert!(prepare(&invalid_doc, None).is_err());
        }
        doc["work_items"][1]["workstream"] = json!("client");
        assert!(prepare(&doc, None).is_err());
        assert_eq!(fs::read(root.join("ledger.yaml")).unwrap(), original);
    }

    #[test]
    fn cross_stream_source_selects_v6_and_previews_both_policy_dimensions() {
        let root = fixture_root();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let baseline = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let old = baseline.bundle().unwrap();
        let mut doc: Value = serde_yaml_ng::from_slice(&original).unwrap();
        let prepare = |doc: &Value, before: Option<WorkstreamBundle>| {
            prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                serde_yaml_ng::to_string(doc).unwrap().as_bytes(),
                "demo-project",
                &PublishPrepOptions {
                    baseline: before,
                    completion_policy: None,
                    governance: None,
                },
            )
        };
        for assurance in ["team_independent", "simulated_member_independent"] {
            for version in ["fixed_delivery", "current_contract"] {
                doc["work_items"][1]["dependency_acceptance"] = json!({"API-1":{
                    "cross_workstream":{"review_assurance":assurance,"version_policy":version}
                }});
                let candidate = prepare(&doc, Some(old.clone())).unwrap();
                let bundle = candidate.bundle().unwrap();
                assert_eq!(candidate.parser_version, PARSER_VERSION_V6);
                assert_eq!(bundle.codec, WorkstreamBundle::CODEC_V6);
                assert_eq!(bundle.contracts[1].contract.codec, WorkContract::CODEC_V6);
                assert_eq!(
                    bundle.contracts[0].contract.hash().unwrap(),
                    old.contracts[0].contract.hash().unwrap()
                );
                assert_eq!(
                    bundle.contracts[1].contract.completion_policy,
                    old.contracts[1].contract.completion_policy
                );
                assert_eq!(
                    candidate.preview.dependency_acceptance_diffs[0].after,
                    Some(doc["work_items"][1]["dependency_acceptance"].clone())
                );
                assert!(
                    prepare(&doc, Some(bundle))
                        .unwrap()
                        .preview
                        .dependency_acceptance_diffs
                        .is_empty()
                );
            }
        }
        let valid = doc.clone();
        doc["work_items"][1]["workstream"] = json!("api");
        assert!(prepare(&doc, None).is_err());
        for bad in [
            Value::Null,
            json!({}),
            json!({"API-1":{"cross_workstream":{"review_assurance":"unknown","version_policy":"fixed_delivery"}}}),
        ] {
            let mut invalid = valid.clone();
            invalid["work_items"][1]["dependency_acceptance"] = bad;
            assert!(prepare(&invalid, None).is_err());
        }
        let mut cycle = valid;
        cycle["work_items"][0]["depends_on"] = json!(["CLIENT-1"]);
        cycle["work_items"][0]["dependency_acceptance"] = json!({"CLIENT-1":{
            "cross_workstream":{"review_assurance":"team_independent","version_policy":"current_contract"}
        }});
        assert!(
            prepare(&cycle, None)
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
        assert_eq!(fs::read(root.join("ledger.yaml")).unwrap(), original);
    }

    #[test]
    fn independent_workspace_policy_is_explicit_versioned_and_previewed() {
        let root = fixture_root();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let baseline = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        assert!(
            json!(baseline.preview)
                .get("execution_settlement_diffs")
                .is_none()
        );
        let mut doc: Value = serde_yaml_ng::from_slice(&original).unwrap();
        doc["work_items"][0]["completion_policy"] =
            json!(awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY);
        doc["work_items"][0]["verification_requirements"] =
            json!(["independently verify artifact bytes"]);
        doc["work_items"][0]["execution_settlement"] =
            json!({"mode":"independent_workspace_v1","workspace_id":"worker-a"});
        let prepare = |doc: &Value, before: Option<WorkstreamBundle>| {
            prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                serde_yaml_ng::to_string(doc).unwrap().as_bytes(),
                "demo-project",
                &PublishPrepOptions {
                    baseline: before,
                    completion_policy: None,
                    governance: None,
                },
            )
        };
        let candidate = prepare(&doc, Some(baseline.bundle().unwrap())).unwrap();
        let bundle = candidate.bundle().unwrap();
        assert_eq!(candidate.parser_version, PARSER_VERSION_V3);
        assert_eq!(bundle.codec, WorkstreamBundle::CODEC_V3);
        assert_eq!(bundle.contracts[0].contract.codec, WorkContract::CODEC_V3);
        assert_eq!(
            bundle.contracts[1].contract,
            baseline.bundle().unwrap().contracts[1].contract
        );
        assert_eq!(candidate.preview.execution_settlement_diffs.len(), 1);
        let diff = &candidate.preview.execution_settlement_diffs[0];
        assert_eq!(diff.external_key, "API-1");
        assert_eq!(diff.before, None);
        assert_eq!(
            diff.after,
            Some(doc["work_items"][0]["execution_settlement"].clone())
        );
        assert!(
            prepare(&doc, Some(bundle.clone()))
                .unwrap()
                .preview
                .execution_settlement_diffs
                .is_empty()
        );
        assert_eq!(
            prepare(&doc, None)
                .unwrap()
                .preview
                .execution_settlement_diffs[0]
                .after,
            diff.after
        );

        let mut changed = doc.clone();
        changed["work_items"][0]["execution_settlement"]["workspace_id"] = json!("worker-b");
        let moved = prepare(&changed, Some(bundle.clone())).unwrap();
        assert_ne!(moved.bundle_digest, candidate.bundle_digest);
        assert_eq!(
            moved.preview.execution_settlement_diffs[0].before,
            diff.after
        );
        assert_ne!(
            moved.preview.execution_settlement_diffs[0].after,
            diff.after
        );

        doc["work_items"][1]["workstream"] = json!("api");
        doc["work_items"][1]["dependency_acceptance"] =
            json!({"API-1":"agent_reviewed_caller_asserted_reconciled"});
        let mixed = prepare(&doc, None).unwrap();
        assert_eq!(
            mixed.bundle().unwrap().contracts[1].contract.codec,
            WorkContract::CODEC_V2
        );
        assert_eq!(mixed.parser_version, PARSER_VERSION_V3);

        let mut removed = changed.clone();
        removed["work_items"][0]
            .as_object_mut()
            .unwrap()
            .remove("execution_settlement");
        let tightened = prepare(&removed, Some(moved.bundle().unwrap())).unwrap();
        assert_eq!(tightened.parser_version, PARSER_VERSION);
        assert!(
            tightened.preview.execution_settlement_diffs[0]
                .before
                .is_some()
        );
        assert_eq!(tightened.preview.execution_settlement_diffs[0].after, None);
        assert_eq!(fs::read(root.join("ledger.yaml")).unwrap(), original);
    }

    #[test]
    fn simulated_member_source_policy_has_distinct_codec_and_reviewable_preview() {
        let root = fixture_root();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let baseline = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let mut doc: Value = serde_yaml_ng::from_slice(&original).unwrap();
        doc["work_items"][0]["completion_policy"] =
            json!(awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY);
        doc["work_items"][0]["verification_requirements"] = json!(["verify artifact bytes"]);
        doc["work_items"][0]["execution_settlement"] =
            json!({"mode":"independent_workspace_v1","workspace_id":"worker-a"});
        let prepare = |bytes: &[u8], before: Option<WorkstreamBundle>| {
            prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                bytes,
                "demo-project",
                &PublishPrepOptions {
                    baseline: before,
                    completion_policy: None,
                    governance: None,
                },
            )
        };
        let older = prepare(
            &serde_json::to_vec(&doc).unwrap(),
            Some(baseline.bundle().unwrap()),
        )
        .unwrap();
        assert_eq!(older.parser_version, PARSER_VERSION_V3);
        assert!(
            json!(older.preview)
                .get("completion_policy_diffs")
                .is_none()
        );
        doc["work_items"][0]["completion_policy"] =
            json!(awr_team::ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY);
        let candidate = prepare(
            &serde_json::to_vec(&doc).unwrap(),
            Some(older.bundle().unwrap()),
        )
        .unwrap();
        let bundle = candidate.bundle().unwrap();
        assert_eq!(candidate.parser_version, PARSER_VERSION_V4);
        assert_eq!(bundle.codec, WorkstreamBundle::CODEC_V4);
        assert_eq!(bundle.contracts[0].contract.codec, WorkContract::CODEC_V4);
        assert_eq!(
            bundle.contracts[1].contract.hash().unwrap(),
            baseline.bundle().unwrap().contracts[1]
                .contract
                .hash()
                .unwrap()
        );
        assert!(candidate.preview.execution_settlement_diffs.is_empty());
        assert_eq!(candidate.preview.completion_policy_diffs.len(), 1);
        let diff = &candidate.preview.completion_policy_diffs[0];
        assert_eq!(diff.external_key, "API-1");
        assert_eq!(
            diff.before,
            Some(json!(
                awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY
            ))
        );
        assert_eq!(
            diff.after,
            Some(doc["work_items"][0]["completion_policy"].clone())
        );
        let yaml = serde_yaml_ng::to_string(&doc).unwrap();
        let same = prepare(yaml.as_bytes(), Some(bundle.clone())).unwrap();
        assert_eq!(
            same.bundle().unwrap().hash().unwrap(),
            bundle.hash().unwrap()
        );
        assert!(same.preview.completion_policy_diffs.is_empty());
        let initial = prepare(yaml.as_bytes(), None).unwrap();
        assert_eq!(initial.preview.completion_policy_diffs[0].before, None);
        assert_eq!(initial.preview.completion_policy_diffs[0].after, diff.after);
        doc["work_items"][0]["completion_policy"] =
            json!(awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY);
        let changed = prepare(&serde_json::to_vec(&doc).unwrap(), Some(bundle)).unwrap();
        assert_eq!(changed.parser_version, PARSER_VERSION_V3);
        assert_eq!(
            changed.preview.completion_policy_diffs[0].before,
            diff.after
        );
        assert_eq!(
            changed.preview.completion_policy_diffs[0].after,
            diff.before
        );
        assert_eq!(
            changed.bundle().unwrap().hash().unwrap(),
            older.bundle().unwrap().hash().unwrap()
        );
        assert_eq!(fs::read(root.join("ledger.yaml")).unwrap(), original);
    }

    #[test]
    fn simulated_member_source_policy_never_conceals_invalid_settlement() {
        let root = fixture_root();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let baseline = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let mut doc: Value = serde_yaml_ng::from_slice(&original).unwrap();
        doc["work_items"][0]["completion_policy"] =
            json!(awr_team::ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY);
        doc["work_items"][0]["verification_requirements"] = json!(["verify artifact bytes"]);
        let prepare = |doc: &Value| {
            prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                serde_json::to_vec(doc).unwrap().as_slice(),
                "demo-project",
                &PublishPrepOptions::default(),
            )
        };
        assert!(prepare(&doc).is_err());
        for policy in [
            Value::Null,
            json!({}),
            json!({"mode":"trusted_executor","workspace_id":"worker-a"}),
            json!({"mode":"independent_workspace_v1","workspace_id":"worker/path"}),
            json!({"mode":"independent_workspace_v1","workspace_id":"worker-a","human_approval":true}),
        ] {
            doc["work_items"][0]["execution_settlement"] = policy;
            assert!(prepare(&doc).is_err());
        }
        doc["work_items"][0]["execution_settlement"] =
            json!({"mode":"independent_workspace_v1","workspace_id":"worker-a"});
        assert!(prepare(&doc).is_ok());
        for field in ["paths", "verification_requirements"] {
            let mut empty = doc.clone();
            empty["work_items"][0][field] = json!([]);
            assert!(prepare(&empty).is_err());
        }
        for malformed in [Value::Null, json!(false), json!(42), json!("")] {
            let mut invalid = doc.clone();
            invalid["work_items"][0]["completion_policy"] = malformed;
            assert!(prepare(&invalid).is_err());
        }
        assert_eq!(fs::read(root.join("ledger.yaml")).unwrap(), original);
    }

    #[test]
    fn invalid_source_settlement_requests_are_rejected_instead_of_dropped() {
        let root = fixture_root();
        let baseline = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let mut doc: Value =
            serde_yaml_ng::from_slice(&fs::read(root.join("ledger.yaml")).unwrap()).unwrap();
        doc["work_items"][0]["completion_policy"] =
            json!(awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY);
        doc["work_items"][0]["verification_requirements"] = json!(["verify artifact"]);
        let prepare = |doc: &Value| {
            prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                serde_yaml_ng::to_string(doc).unwrap().as_bytes(),
                "demo-project",
                &PublishPrepOptions::default(),
            )
        };
        for policy in [
            Value::Null,
            json!({}),
            json!(false),
            json!({"mode":"trusted_executor","workspace_id":"worker"}),
            json!({"mode":"independent_workspace_v1","workspace_id":""}),
            json!({"mode":"independent_workspace_v1","workspace_id":"../shared"}),
            json!({"mode":"independent_workspace_v1","workspace_id":"worker","trusted_executor":true}),
        ] {
            doc["work_items"][0]["execution_settlement"] = policy;
            assert!(prepare(&doc).is_err());
        }
        doc["work_items"][0]["execution_settlement"] =
            json!({"mode":"independent_workspace_v1","workspace_id":"worker"});
        prepare(&doc).unwrap();
        let wire = doc.to_string();
        for (before, after) in [
            (
                "\"workspace_id\":\"worker\"",
                "\"workspace_id\":\"other\",\"workspace_id\":\"worker\"",
            ),
            (
                "\"mode\":\"independent_workspace_v1\"",
                "\"mode\":\"trusted_executor\",\"mode\":\"independent_workspace_v1\"",
            ),
            (
                "\"execution_settlement\":",
                "\"execution_settlement\":null,\"execution_settlement\":",
            ),
            (
                "\"completion_policy\":",
                "\"completion_policy\":\"ordinary_confirm\",\"completion_policy\":",
            ),
        ] {
            let duplicate = wire.replace(before, after);
            assert_ne!(duplicate, wire);
            let err = prepare_publish_from_ledger_bytes(
                &baseline.source_location,
                &root,
                duplicate.as_bytes(),
                "demo-project",
                &PublishPrepOptions::default(),
            )
            .unwrap_err();
            assert!(err.to_string().contains("duplicate entry"), "{err}");
        }
        // Block-style YAML must retain the same strictness as JSON-as-YAML.
        let yaml = serde_yaml_ng::to_string(&doc).unwrap();
        let duplicate = yaml.replace(
            "workspace_id: worker",
            "workspace_id: other\n    workspace_id: worker",
        );
        assert_ne!(duplicate, yaml);
        let err = prepare_publish_from_ledger_bytes(
            &baseline.source_location,
            &root,
            duplicate.as_bytes(),
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("duplicate entry"), "{err}");
        for invalid in [Value::Null, json!(false), json!(42), json!(""), json!({})] {
            doc["work_items"][0]["completion_policy"] = invalid;
            let options = PublishPrepOptions {
                baseline: None,
                completion_policy: Some(
                    awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY.into(),
                ),
                governance: None,
            };
            assert!(
                prepare_publish_from_ledger_bytes(
                    &baseline.source_location,
                    &root,
                    serde_yaml_ng::to_string(&doc).unwrap().as_bytes(),
                    "demo-project",
                    &options,
                )
                .is_err()
            );
        }
        doc["work_items"][0]
            .as_object_mut()
            .unwrap()
            .remove("completion_policy");
        assert!(prepare(&doc).is_err());
        doc["work_items"][0]["completion_policy"] =
            json!(awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY);
        doc["work_items"][0]["verification_requirements"] = json!([]);
        assert!(prepare(&doc).is_err());
    }

    #[test]
    fn missing_acceptance_hard_rejects() {
        let root = fixture_root();
        let err = prepare_publish_from_server_directory(
            &root,
            "missing-acceptance.yaml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("acceptance required"), "{err}");
    }

    #[test]
    fn unsupported_format_hard_rejects() {
        let root = fixture_root();
        let err = prepare_publish_from_server_directory(
            &root,
            "unsupported.xml",
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("unsupported ledger format"),
            "{err}"
        );
    }

    #[test]
    fn role_collections_are_not_invented_into_permissions() {
        let root = fixture_root();
        let mut doc: Value =
            serde_yaml_ng::from_slice(&fs::read(root.join("ledger.yaml")).unwrap()).unwrap();
        doc.as_object_mut()
            .unwrap()
            .insert("roles".into(), serde_json::json!([{"name":"admin"}]));
        let location = SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
        let bytes = serde_yaml_ng::to_string(&doc).unwrap().into_bytes();
        let err = prepare_publish_from_ledger_bytes(
            &location,
            &root,
            &bytes,
            "demo-project",
            &PublishPrepOptions::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("roles"), "{err}");
    }

    #[test]
    fn private_repo_locator_requires_safe_scheme() {
        assert!(
            SoleSourceLocation::private_management_repo(
                "https://git.example/team/awr-ledger.git#rev",
                "ledger/work-ledger.yaml"
            )
            .is_ok()
        );
        assert!(
            SoleSourceLocation::private_management_repo("/tmp/not-a-repo", "ledger.yaml").is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn root_confined_open_accepts_in_root_files_and_refuses_escaping_symlinks() {
        let root = fixture_root();
        let package = prepare_publish_from_server_directory(
            &root,
            "ledger.yaml",
            "demo",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        assert!(
            package
                .files
                .iter()
                .any(|f| f.path == "contracts/api-v1.json" && !f.bytes.is_empty())
        );

        let tmp = std::env::temp_dir().join(format!("awr-tmcp020-symlink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("contracts")).unwrap();
        // Copy fixture into disposable tree.
        fs::copy(root.join("ledger.yaml"), tmp.join("ledger.yaml")).unwrap();
        fs::copy(
            root.join("contracts/api-v1.json"),
            tmp.join("contracts/api-v1.json"),
        )
        .unwrap();
        fs::copy(
            root.join("contracts/client-v1.md"),
            tmp.join("contracts/client-v1.md"),
        )
        .unwrap();
        let outside = tmp.join("outside-secret.json");
        fs::write(&outside, br#"{"secret":"OUTSIDE_SENTINEL"}"#).unwrap();
        fs::remove_file(tmp.join("contracts/api-v1.json")).unwrap();
        std::os::unix::fs::symlink(&outside, tmp.join("contracts/api-v1.json")).unwrap();

        let err = prepare_publish_from_server_directory(
            &tmp,
            "ledger.yaml",
            "demo",
            &PublishPrepOptions::default(),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("contracts/api-v1.json")
                || msg.contains("refused")
                || msg.contains("symlink")
                || msg.contains("RuleViolation")
                || msg.contains("unsafe"),
            "escaping symlink must fail: {msg}"
        );
        // Ensure outside sentinel never packages.
        assert!(!msg.contains("OUTSIDE_SENTINEL"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn distinct_original_yaml_revisions_differ_in_persisted_package() {
        let root = fixture_root();
        let location = SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let mut revised = original.clone();
        revised.extend_from_slice(b"\n# revision-marker-2\n");
        let options = PublishPrepOptions::default();
        let a = prepare_publish_from_ledger_bytes(&location, &root, &original, "demo", &options)
            .unwrap();
        let b = prepare_publish_from_ledger_bytes(&location, &root, &revised, "demo", &options)
            .unwrap();
        assert_ne!(a.source_version_digest, b.source_version_digest);
        let a_ledger = a
            .files
            .iter()
            .find(|f| f.path == "ledger.yaml")
            .expect("original ledger bytes");
        let b_ledger = b
            .files
            .iter()
            .find(|f| f.path == "ledger.yaml")
            .expect("original ledger bytes");
        assert_ne!(a_ledger.bytes, b_ledger.bytes);
        assert_eq!(a_ledger.bytes, original);
        assert_eq!(b_ledger.bytes, revised);
        let a_prov = a
            .files
            .iter()
            .find(|f| f.path == SOURCE_PROVENANCE_FILE)
            .expect("provenance");
        let b_prov = b
            .files
            .iter()
            .find(|f| f.path == SOURCE_PROVENANCE_FILE)
            .expect("provenance");
        assert_ne!(a_prov.bytes, b_prov.bytes);
        let a_meta: SourceProvenance = serde_json::from_slice(&a_prov.bytes).unwrap();
        assert_eq!(a_meta.source_version_digest, a.source_version_digest);
        assert_eq!(a_meta.ledger_relative_path, "ledger.yaml");
    }

    #[test]
    fn examples_in_yaml_select_v7_and_preview_diffs() {
        let root = fixture_root();
        let location = SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
        let original = fs::read(root.join("ledger.yaml")).unwrap();
        let base_pkg = prepare_publish_from_ledger_bytes(
            &location,
            &root,
            &original,
            "demo",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let base_bundle = base_pkg.bundle().unwrap();
        assert_eq!(base_bundle.codec, WorkstreamBundle::CODEC);

        let mut doc: Value = serde_yaml_ng::from_slice(&original).unwrap();
        let criterion = doc["work_items"][0]["acceptance"][0]
            .as_str()
            .unwrap()
            .to_owned();
        doc["work_items"][0]["examples"] = serde_json::json!([
            {
                "id": "api-pos",
                "criterion": criterion,
                "kind": "positive",
                "given": "valid request",
                "when": "handler runs",
                "then": "returns success",
                "check_id": "unit.api.pos"
            },
            {
                "id": "api-neg",
                "criterion": criterion,
                "kind": "negative",
                "given": "invalid request",
                "when": "handler runs",
                "then": "returns error",
                "check_id": "unit.api.neg"
            }
        ]);
        let revised = serde_yaml_ng::to_string(&doc).unwrap().into_bytes();
        let pkg = prepare_publish_from_ledger_bytes(
            &location,
            &root,
            &revised,
            "demo",
            &PublishPrepOptions {
                baseline: Some(base_bundle),
                ..Default::default()
            },
        )
        .unwrap();
        let bundle = pkg.bundle().unwrap();
        assert_eq!(bundle.codec, WorkstreamBundle::CODEC_V7);
        assert_eq!(pkg.parser_version, PARSER_VERSION_V7);
        assert_eq!(bundle.contracts[0].contract.codec, WorkContract::CODEC_V7);
        assert_eq!(
            bundle.contracts[0]
                .contract
                .examples
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(pkg.preview.examples_diffs.len(), 1);
    }

    #[test]
    fn initial_workstream_ledger_round_trips_through_planning_writeback_and_publish() {
        let ws_id = Id::new();
        let catalog = WorkstreamCatalog {
            version: WORKSTREAM_CATALOG_VERSION,
            project_id: "proj-init".into(),
            legacy_default: Some(ws_id),
            workstreams: vec![Workstream {
                id: ws_id,
                project_id: "proj-init".into(),
                external_key: "main".into(),
                title: "Main Stream".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: vec![],
                acceptance_contracts: vec![],
            }],
        };
        let bytes = render_initial_workstream_ledger(&catalog).unwrap();
        let change = awr_team::DraftChange {
            op: awr_team::DraftOpKind::CreateTask,
            before: None,
            after: awr_team::TaskDraft {
                work_id: "T-1".into(),
                external_key: "T-1".into(),
                title: "Initial task".into(),
                goals: vec![],
                scope_paths: vec!["src/".into()],
                acceptance: vec!["passes unit tests".into()],
                required_dependencies: vec![],
                completion_policy: "independent_review".into(),
                dependency_acceptance: None,
                hard_rules: None,
                verification_requirements: None,
                execution_settlement: None,
                examples: None,
                definition_state: awr_team::DraftDefinitionState::Enabled,
                workstream: Some("main".into()),
                split_from: None,
                split_children: vec![],
            },
        };
        let patch = crate::apply_planning_changes_to_ledger(&bytes, &[change]).unwrap();
        let root = std::env::temp_dir().join(format!("awr-init-ledger-{}", Id::new()));
        std::fs::create_dir_all(&root).unwrap();
        let loc = SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
        let pkg = prepare_publish_from_ledger_bytes(
            &loc,
            &root,
            &patch.after_bytes,
            "proj-init",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let bundle = pkg.bundle().unwrap();
        assert_eq!(bundle.catalog.legacy_default, Some(ws_id));
        assert_eq!(bundle.catalog.workstreams.len(), 1);
        assert_eq!(bundle.catalog.workstreams[0].id, ws_id);
        assert_eq!(bundle.contracts.len(), 1);
        assert_eq!(bundle.contracts[0].contract.external_key, "T-1");
    }

    #[test]
    fn bootstrap_ledger_applies_strategy_a_and_compiles_cleanly() {
        let ws_id = Id::new();
        let catalog = WorkstreamCatalog {
            version: WORKSTREAM_CATALOG_VERSION,
            project_id: "proj-boot".into(),
            legacy_default: Some(ws_id),
            workstreams: vec![Workstream {
                id: ws_id,
                project_id: "proj-boot".into(),
                external_key: "main".into(),
                title: "Main".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: vec![],
                acceptance_contracts: vec![],
            }],
        };
        let goals = vec![BootstrapGoalSpec {
            key: "G-1".into(),
            title: "Ship v1".into(),
            status: "active".into(),
            success_criteria: vec!["All checks pass".into()],
        }];
        let works = vec![
            BootstrapWorkSpec {
                key: "W-DONE".into(),
                title: "Already finished in personal".into(),
                personal_status: "completed".into(),
                acceptance: vec!["unit tests pass".into()],
                dependencies: vec![],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-ACTIVE".into(),
                title: "In progress task".into(),
                personal_status: "in_progress".into(),
                acceptance: vec![],
                dependencies: vec!["W-DONE".into()],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec!["src/".into()],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-NEXT".into(),
                title: "Follow-up task".into(),
                personal_status: "planned".into(),
                acceptance: vec!["integration check".into()],
                dependencies: vec!["W-ACTIVE".into(), "W-DONE".into()],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-DROP".into(),
                title: "Cancelled task".into(),
                personal_status: "cancelled".into(),
                acceptance: vec![],
                dependencies: vec![],
                goal_keys: vec![],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
        ];

        let rendered =
            render_bootstrap_workstream_ledger(&catalog, Some("main"), &goals, &works).unwrap();
        assert_eq!(rendered.goals_count, 1);
        assert_eq!(rendered.active_works_count, 2);
        assert_eq!(rendered.historical_baseline_count, 1);
        assert_eq!(rendered.cancelled_works_count, 1);
        assert_eq!(rendered.resolved_historical_dependencies, 2);

        let root = std::env::temp_dir().join(format!("awr-boot-ledger-{}", Id::new()));
        std::fs::create_dir_all(&root).unwrap();
        let loc = SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
        let pkg = prepare_publish_from_ledger_bytes(
            &loc,
            &root,
            &rendered.ledger_bytes,
            "proj-boot",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let bundle = pkg.bundle().unwrap();
        assert_eq!(bundle.contracts.len(), 4);
        assert_eq!(bundle.catalog.workstreams[0].goal_keys, vec!["G-1"]);

        let active = bundle
            .contracts
            .iter()
            .find(|c| c.contract.external_key == "W-ACTIVE")
            .unwrap();
        assert!(active.contract.required_dependencies.is_empty());
        assert_eq!(active.contract.acceptance.len(), 1);
        assert_eq!(active.contract.hard_rules, [PERSONAL_TRANSFER_RULE]);

        let next = bundle
            .contracts
            .iter()
            .find(|c| c.contract.external_key == "W-NEXT")
            .unwrap();
        assert_eq!(next.contract.required_dependencies, vec!["W-ACTIVE"]);

        let mut retired = works[0].clone();
        retired.personal_status = "archived".into();
        let retired =
            render_bootstrap_workstream_ledger(&catalog, Some("main"), &goals, &[retired]).unwrap();
        let history = parse_workstream_ledger_history(&retired.ledger_bytes).unwrap();
        assert_eq!(
            history["W-DONE"].historical_origin.as_deref(),
            Some("personal_archived_baseline")
        );

        let defs_bytes = pkg
            .files
            .iter()
            .find(|f| f.path == TASK_DEFINITIONS_FILE)
            .unwrap()
            .bytes
            .as_slice();
        let defs: TaskDefinitions = serde_json::from_slice(defs_bytes).unwrap();
        assert_eq!(
            defs.works["W-DONE"].definition_state,
            awr_team::DraftDefinitionState::Archived
        );
        assert_eq!(
            defs.works["W-ACTIVE"].definition_state,
            awr_team::DraftDefinitionState::Enabled
        );
        assert_eq!(
            defs.works["W-DROP"].definition_state,
            awr_team::DraftDefinitionState::Cancelled
        );
    }

    #[test]
    fn personal_status_mapping_covers_every_lifecycle_state() {
        let draft = map_personal_status_for_team("draft");
        assert_eq!(draft.definition_state, "draft");
        assert_eq!(draft.runtime_state, None);
        assert!(!draft.is_historical);

        let planned = map_personal_status_for_team("planned");
        assert_eq!(planned.definition_state, "enabled");
        assert_eq!(planned.runtime_state, Some("planned"));

        let ready = map_personal_status_for_team("ready");
        assert_eq!(ready.definition_state, "enabled");
        assert_eq!(ready.runtime_state, Some("ready"));

        for st in ["claimed", "in_progress", "in-progress", "wip"] {
            let active = map_personal_status_for_team(st);
            assert_eq!(active.definition_state, "enabled");
            assert_eq!(active.runtime_state, Some("in_progress"));
        }

        let blocked = map_personal_status_for_team("blocked");
        assert_eq!(blocked.definition_state, "enabled");
        assert_eq!(blocked.runtime_state, Some("blocked"));

        let done = map_personal_status_for_team("completed");
        assert_eq!(done.definition_state, "archived");
        assert_eq!(done.runtime_state, None);
        assert!(done.is_historical);

        let cancelled = map_personal_status_for_team("cancelled");
        assert_eq!(cancelled.definition_state, "cancelled");
        assert_eq!(cancelled.runtime_state, None);
        assert!(cancelled.is_historical);
    }

    #[test]
    fn personal_sync_merges_statuses_preserves_team_only_and_protects_live_works() {
        let ws_id = awr_core::Id::new();
        let catalog = WorkstreamCatalog {
            version: awr_core::WORKSTREAM_CATALOG_VERSION,
            project_id: "proj-sync".into(),
            legacy_default: Some(ws_id),
            workstreams: vec![Workstream {
                id: ws_id,
                project_id: "proj-sync".into(),
                external_key: "main".into(),
                title: "Main".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: vec![],
                acceptance_contracts: vec![],
            }],
        };

        let initial_goals = vec![
            BootstrapGoalSpec {
                key: "G-1".into(),
                title: "Initial Goal".into(),
                status: "active".into(),
                success_criteria: vec![],
            },
            BootstrapGoalSpec {
                key: "G-TEAM".into(),
                title: "Team Only Goal".into(),
                status: "active".into(),
                success_criteria: vec![],
            },
        ];
        let initial_works = vec![
            BootstrapWorkSpec {
                key: "W-1".into(),
                title: "Task 1".into(),
                personal_status: "ready".into(),
                acceptance: vec!["ok".into()],
                dependencies: vec![],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-LIVE".into(),
                title: "Claimed In Team".into(),
                personal_status: "ready".into(),
                acceptance: vec!["team acceptance".into()],
                dependencies: vec![],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec!["src/live.rs".into()],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-TEAM-ONLY".into(),
                title: "Created Only In Team".into(),
                personal_status: "planned".into(),
                acceptance: vec!["stay intact".into()],
                dependencies: vec![],
                goal_keys: vec!["G-TEAM".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
        ];
        let initial = render_bootstrap_workstream_ledger(
            &catalog,
            Some("main"),
            &initial_goals,
            &initial_works,
        )
        .unwrap();
        assert_eq!(initial.status_breakdown.ready, 2);
        assert_eq!(initial.status_breakdown.planned, 1);

        let updated_works = vec![
            BootstrapWorkSpec {
                key: "W-1".into(),
                title: "Task 1 Completed".into(),
                personal_status: "completed".into(),
                acceptance: vec!["ok".into()],
                dependencies: vec![],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-LIVE".into(),
                title: "Should Be Protected".into(),
                personal_status: "cancelled".into(),
                acceptance: vec!["overwrite attempt".into()],
                dependencies: vec![],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-2".into(),
                title: "Task 2 In Progress".into(),
                personal_status: "in_progress".into(),
                acceptance: vec!["api ready".into()],
                dependencies: vec!["W-1".into()],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
            BootstrapWorkSpec {
                key: "W-3".into(),
                title: "Task 3 Blocked".into(),
                personal_status: "blocked".into(),
                acceptance: vec!["unblocked".into()],
                dependencies: vec!["W-2".into()],
                goal_keys: vec!["G-1".into()],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
                workstream_key: None,
            },
        ];

        let protected = BTreeSet::from(["W-LIVE".to_string()]);
        let mut previous: Value = serde_yaml_ng::from_slice(&initial.ledger_bytes).unwrap();
        previous["work_items"][0]["hard_rules"] = serde_json::json!(["Preserve audit records"]);
        let previous = serde_yaml_ng::to_string(&previous).unwrap();
        let synced = render_personal_sync_workstream_ledger(
            &catalog,
            Some("main"),
            Some(previous.as_bytes()),
            &BTreeMap::new(),
            &[json!({"id":"W-3","hard_rules":[]})],
            &BTreeMap::new(),
            &protected,
            &[BootstrapGoalSpec {
                key: "G-1".into(),
                title: "Initial Goal Updated".into(),
                status: "active".into(),
                success_criteria: vec!["ship".into()],
            }],
            &updated_works,
        )
        .unwrap();

        assert_eq!(synced.added_works_count, 1); // W-2
        assert_eq!(synced.updated_works_count, 2); // W-1, W-3
        assert_eq!(synced.preserved_team_works_count, 1); // W-TEAM-ONLY
        assert_eq!(synced.skipped_live_team_works, vec!["W-LIVE"]);
        assert_eq!(synced.resolved_historical_dependencies, 1); // W-2 -> W-1 (now archived)
        assert_eq!(synced.goals_count, 2); // G-1 + preserved G-TEAM
        assert_eq!(synced.status_breakdown.in_progress, 1);
        assert_eq!(synced.status_breakdown.blocked, 1);
        assert_eq!(synced.status_breakdown.archived, 1);

        let root = std::env::temp_dir().join(format!("awr-sync-test-{}", Id::new()));
        std::fs::create_dir_all(&root).unwrap();
        let loc = SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
        let pkg = prepare_publish_from_ledger_bytes(
            &loc,
            &root,
            &synced.ledger_bytes,
            "proj-sync",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let bundle = pkg.bundle().unwrap();
        let rules = |id: &str| {
            &bundle
                .contracts
                .iter()
                .find(|c| c.contract.external_key == id)
                .unwrap()
                .contract
                .hard_rules
        };
        assert_eq!(rules("W-1"), &["Preserve audit records"]);
        assert_eq!(rules("W-2"), &[PERSONAL_TRANSFER_RULE]);
        assert!(rules("W-3").is_empty());
        let defs_bytes = pkg
            .files
            .iter()
            .find(|f| f.path == TASK_DEFINITIONS_FILE)
            .unwrap()
            .bytes
            .as_slice();
        let defs: TaskDefinitions = serde_json::from_slice(defs_bytes).unwrap();
        assert_eq!(defs.works["W-LIVE"].title, "Claimed In Team");
        assert_eq!(
            defs.works["W-LIVE"].definition_state,
            awr_team::DraftDefinitionState::Enabled
        );
        assert_eq!(defs.works["W-TEAM-ONLY"].title, "Created Only In Team");
        assert_eq!(
            defs.works["W-1"].definition_state,
            awr_team::DraftDefinitionState::Archived
        );
        assert_eq!(
            defs.works["W-2"].definition_state,
            awr_team::DraftDefinitionState::Enabled
        );
        assert_eq!(
            defs.works["W-3"].definition_state,
            awr_team::DraftDefinitionState::Enabled
        );
    }
}
