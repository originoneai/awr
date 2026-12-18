//! Whole-chunk deterministic selection. No LLM, character/token slicing, or hard-fact rewriting.
use crate::{HardContext, SourceVersion};
use awr_context_kernel::{
    Budget as KernelBudget, BudgetUnit as KernelBudgetUnit, Chunk as KernelChunk, ContextTier,
    Entity as KernelEntity, Exactness as KernelExactness, Limits as KernelLimits,
    Measurement as KernelMeasurement, Omission as KernelOmission,
    OmissionReason as KernelOmissionReason, POLICY_WHOLE_CHUNKS_V1,
    PROTOCOL_VERSION as KERNEL_PROTOCOL_VERSION, PackRequest as KernelPackRequest,
    PackResult as KernelPackResult, Ranked as KernelRanked, SCOPE_NOTE as KERNEL_SCOPE_NOTE,
    Selection as KernelSelection, SourceContradiction, SourceProvenance, check_result,
    request_digest, validate_request,
};
use awr_core::{Error, Id, Result, Revision};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

pub const TOKENIZER: &str = "o200k_base";
pub const BUDGET_POLICY: &str = "awr.whole_chunks.v1";
pub const WORKSTREAM_BUDGET_POLICY: &str = "awr.workstream_chunks.v1";
pub const TOKEN_COUNT_SCOPE: &str = "Exact o200k_base ordinary-text token count of rendered_context, including headings, references and omission footer. JSON transport/envelope, tool framing and surrounding conversation are excluded. Counts for other model tokenizers may differ; no cross-tokenizer error bound is claimed.";

pub fn token_count(text: &str) -> usize {
    tiktoken_rs::o200k_base_singleton()
        .encode_ordinary(text)
        .len()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSection {
    Goal,
    Work,
    Acceptance,
    Rules,
    Dependencies,
    Decisions,
    Delta,
    Executions,
    Evidence,
    Metadata,
}
impl ContextSection {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Goal => "Goal",
            Self::Work => "Current Work",
            Self::Acceptance => "Acceptance",
            Self::Rules => "Rules",
            Self::Dependencies => "Dependencies",
            Self::Decisions => "Decisions",
            Self::Delta => "Recent Delta",
            Self::Executions => "Executions",
            Self::Evidence => "Evidence",
            Self::Metadata => "Metadata",
        }
    }

    pub(crate) fn kernel_name(self) -> &'static str {
        match self {
            Self::Goal => "goal",
            Self::Work => "work",
            Self::Acceptance => "acceptance",
            Self::Rules => "rules",
            Self::Dependencies => "dependencies",
            Self::Decisions => "decisions",
            Self::Delta => "delta",
            Self::Executions => "executions",
            Self::Evidence => "evidence",
            Self::Metadata => "metadata",
        }
    }

    pub(crate) fn rank(self) -> u16 {
        match self {
            Self::Goal => 0,
            Self::Work => 1,
            Self::Acceptance => 2,
            Self::Rules => 3,
            Self::Dependencies => 4,
            Self::Decisions => 5,
            Self::Delta => 6,
            Self::Executions => 7,
            Self::Evidence => 8,
            Self::Metadata => 9,
        }
    }
}

/// Classifies a chunk into one of the three budget governance tiers.
pub fn tier_for_chunk(required: bool, priority: Option<u16>) -> ContextTier {
    if required {
        ContextTier::Tier1HardConstraints
    } else if priority.unwrap_or(50) < 55 {
        ContextTier::Tier2TaskContext
    } else {
        ContextTier::Tier3OptionalKnowledge
    }
}

pub(crate) fn source_provenance_from_version(
    source: &SourceVersion,
    trust_level: &str,
    scoped: bool,
) -> SourceProvenance {
    let version = if scoped {
        format!("{:?}", source.freshness).to_ascii_lowercase()
    } else {
        let short_fp = &source.fingerprint[..source.fingerprint.len().min(12)];
        format!("r{}:{short_fp}", source.revision)
    };
    SourceProvenance {
        locator: source.locator.clone(),
        version,
        trust_level: trust_level.into(),
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SelectedEntity {
    pub kind: String,
    pub id: Id,
    pub revision: Revision,
}
#[derive(Debug, Clone, Serialize)]
pub struct ContextIdentity {
    pub project_id: Id,
    pub project_key: String,
    pub project_revision: Revision,
    pub work_item_id: Id,
    pub work_item_key: String,
    pub work_item_revision: Revision,
    pub branch_id: Option<Id>,
    pub source_versions: Vec<SourceVersion>,
}
/// Stable semantic identity. Global/source audit cursors stay in ContextIdentity;
/// they are not inputs to this version's rendered text or cache hash.
#[derive(Debug, Clone, Serialize)]
pub struct WorkstreamContextIdentity {
    pub version: u32,
    pub workstream_id: Id,
    pub authority_version: Revision,
    pub ownership_revision: Revision,
    pub reader_binding: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextChunk {
    /// Unique within a section. It is an identifier, never truncated by the budgeter.
    pub key: String,
    pub section: ContextSection,
    pub text: String,
    pub entities: Vec<SelectedEntity>,
}
#[derive(Debug, Clone, Serialize)]
pub struct RankedChunk {
    /// Lower is preferred. Equal priority uses newer recency, section, then exact key.
    pub priority: u16,
    pub recency: Revision,
    pub chunk: ContextChunk,
}
#[derive(Debug, Clone, Serialize)]
pub struct ChunkSelection {
    pub key: String,
    pub section: ContextSection,
    pub required: bool,
    pub tier: ContextTier,
    pub entities: Vec<SelectedEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<SourceProvenance>,
}
#[derive(Debug, Clone, Serialize)]
pub struct OmittedChunk {
    pub key: String,
    pub section: ContextSection,
    pub tier: ContextTier,
    pub entities: Vec<SelectedEntity>,
    pub reason: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<SourceProvenance>,
}
#[derive(Debug, Clone, Serialize)]
pub struct BudgetedContext {
    pub identity: ContextIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workstream_identity: Option<WorkstreamContextIdentity>,
    pub rendered_context: String,
    pub context_hash: String,
    pub kernel_pack_digest: String,
    pub token_estimate: usize,
    pub required_tokens: usize,
    pub token_budget: usize,
    pub tokenizer: &'static str,
    pub token_count_scope: &'static str,
    pub policy: &'static str,
    pub selected_chunks: Vec<ChunkSelection>,
    pub selected_entities: Vec<SelectedEntity>,
    pub omitted_chunks: Vec<OmittedChunk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenances: Vec<SourceProvenance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contradictions: Vec<SourceContradiction>,
}

/// Preserve this hard subset verbatim; L1 callers must also add unresolved required dependencies
/// and other mandatory facts. This function does not certify whole-context completeness.
pub fn hard_chunks(hard: &HardContext) -> Result<Vec<ContextChunk>> {
    let entity = SelectedEntity {
        kind: "work_item".into(),
        id: hard.work.meta.id,
        revision: hard.work.meta.revision,
    };
    let mut chunks = vec![
        ContextChunk {
            key: hard.work.meta.external_key.clone(),
            section: ContextSection::Work,
            text: format!(
                "Status: {}\nRaw status: {}\nBlocker present: {}\nBlocker:\n{}\nNext Action:\n{}",
                serde_json::to_string(&hard.work.status)?,
                serde_json::to_string(&hard.work.raw_status)?,
                hard.work.blocker.is_some(),
                hard.work.blocker.as_deref().unwrap_or(""),
                hard.work.next_action
            ),
            entities: vec![entity.clone()],
        },
        ContextChunk {
            key: "acceptance".into(),
            section: ContextSection::Acceptance,
            text: hard
                .work
                .acceptance
                .iter()
                .enumerate()
                .map(|(i, text)| format!("{}. {text}", i + 1))
                .collect::<Vec<_>>()
                .join("\n"),
            entities: vec![entity],
        },
    ];
    for rule in &hard.rules {
        chunks.push(ContextChunk {
            key: rule.meta.external_key.clone(),
            section: ContextSection::Rules,
            text: format!(
                "Severity: hard\nScope: {}\n{}",
                serde_json::to_string(&rule.scope)?,
                rule.text
            ),
            entities: vec![SelectedEntity {
                kind: "rule".into(),
                id: rule.meta.id,
                revision: rule.meta.revision,
            }],
        });
    }
    let mut notes = hard.issues.clone();
    for rule in &hard.unresolved {
        notes.push(format!(
            "{}: {}",
            rule.rule.item.meta.external_key,
            rule.reasons.join("; ")
        ));
    }
    if !hard.complete {
        chunks.push(ContextChunk {
            key: "hard_context_gaps".into(),
            section: ContextSection::Metadata,
            text: format!("CONTEXT INCOMPLETE (hard subset)\n{}", notes.join("\n")),
            entities: hard
                .unresolved
                .iter()
                .map(|r| SelectedEntity {
                    kind: "rule".into(),
                    id: r.rule.item.meta.id,
                    revision: r.rule.item.meta.revision,
                })
                .collect(),
        });
    }
    Ok(chunks)
}

fn normalized_identity(input: &ContextIdentity) -> Result<ContextIdentity> {
    if input.project_key.trim().is_empty() || input.work_item_key.trim().is_empty() {
        return Err(Error::InvalidInput(
            "context identity keys must not be blank".into(),
        ));
    }
    let mut sources = BTreeMap::new();
    for source in &input.source_versions {
        if let Some(prior) = sources.insert(source.id, source.clone()) {
            if serde_json::to_value(prior)? != serde_json::to_value(source)? {
                return Err(Error::InvalidInput(format!(
                    "conflicting context source {}",
                    source.id
                )));
            }
        }
    }
    let mut identity = input.clone();
    identity.source_versions = sources.into_values().collect();
    Ok(identity)
}
fn normalize_chunk(chunk: &ContextChunk) -> Result<ContextChunk> {
    if chunk.key.trim().is_empty() || chunk.entities.iter().any(|e| e.kind.trim().is_empty()) {
        return Err(Error::InvalidInput(
            "context chunk and entity kinds must have keys".into(),
        ));
    }
    let mut chunk = chunk.clone();
    chunk.entities.sort();
    chunk.entities.dedup();
    Ok(chunk)
}

fn render(
    identity: &ContextIdentity,
    chunks: &[(&ContextChunk, bool)],
    omitted: usize,
    scope: Option<&WorkstreamContextIdentity>,
) -> String {
    render_segments(identity, chunks, omitted, scope).0
}

fn render_segments<'a>(
    identity: &ContextIdentity,
    chunks: &[(&'a ContextChunk, bool)],
    omitted: usize,
    scope: Option<&WorkstreamContextIdentity>,
) -> (String, Vec<(usize, usize, &'a ContextChunk)>) {
    let mut text = if let Some(scope) = scope {
        format!(
            "Project: {} [{}]\nWorkstream: {} | authority {} | ownership {}\nWork: {} [{}] r{}\nBranch: {}\nSources:\n",
            identity.project_key,
            identity.project_id,
            scope.workstream_id,
            scope.authority_version,
            scope.ownership_revision,
            identity.work_item_key,
            identity.work_item_id,
            identity.work_item_revision,
            identity
                .branch_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "main".into())
        )
    } else {
        format!(
            "Project: {} [{}] r{}\nWork: {} [{}] r{}\nBranch: {}\nSources:\n",
            identity.project_key,
            identity.project_id,
            identity.project_revision,
            identity.work_item_key,
            identity.work_item_id,
            identity.work_item_revision,
            identity
                .branch_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "main".into())
        )
    };
    for source in &identity.source_versions {
        if scope.is_some() {
            let _ = writeln!(
                text,
                "{} {:?} {}",
                source.id, source.freshness, source.locator
            );
            continue;
        }
        let _ = writeln!(
            text,
            "{} r{} {} {:?} {}",
            source.id, source.revision, source.fingerprint, source.freshness, source.locator
        );
    }
    let mut ordered = chunks.to_vec();
    ordered.sort_by(|(a, _), (b, _)| (a.section, &a.key).cmp(&(b.section, &b.key)));
    let mut section = None;
    let mut segments = vec![];
    for (chunk, _) in ordered {
        if section != Some(chunk.section) {
            let _ = write!(text, "\n## {}\n", chunk.section.title());
            section = Some(chunk.section);
        }
        let _ = writeln!(text, "[{}]", chunk.key);
        for entity in &chunk.entities {
            let _ = writeln!(text, "{}:{}@r{}", entity.kind, entity.id, entity.revision);
        }
        let start = text.len();
        text.push_str(&chunk.text);
        segments.push((start, text.len(), chunk));
        text.push('\n');
    }
    let _ = write!(
        text,
        "\nOptional chunks omitted: {omitted}. Full details remain available through explicit queries.\n"
    );
    (text, segments)
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| (k.clone(), canonical(v)))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect(),
        Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

pub(crate) fn render_chunks_for_page(
    identity: &ContextIdentity,
    chunks: &[(&ContextChunk, bool)],
    page_index: usize,
    total_pages: usize,
    pinned_version_digest: &str,
    scope: Option<&WorkstreamContextIdentity>,
) -> String {
    let mut text = render(identity, chunks, 0, scope);
    let _ = writeln!(
        text,
        "Hard-constraint page {}/{} | pinned_version: {} | writes_blocked_until_complete: true",
        page_index + 1,
        total_pages,
        pinned_version_digest
    );
    text
}

pub(crate) fn budget_context_with_metadata(
    identity: &ContextIdentity,
    request_binding: &Value,
    required: &[ContextChunk],
    optional: &[RankedChunk],
    token_budget: usize,
    scope: Option<&WorkstreamContextIdentity>,
    chunk_provenances: &BTreeMap<(ContextSection, String), SourceProvenance>,
    provenances: Vec<SourceProvenance>,
    contradictions: Vec<SourceContradiction>,
) -> Result<BudgetedContext> {
    if let Some(scope) = scope {
        if scope.version != 1
            || scope.authority_version == 0
            || scope.ownership_revision == 0
            || scope.reader_binding.is_empty()
        {
            return Err(Error::InvalidInput(
                "invalid workstream context identity".into(),
            ));
        }
    }
    budget_context_selected(
        identity,
        request_binding,
        required,
        optional,
        token_budget,
        scope,
        chunk_provenances,
        Some(provenances),
        contradictions,
    )
}

/// Required chunks are indivisible. Optional candidates are tried in stable priority order;
/// a non-fitting candidate is skipped, allowing a later smaller chunk to fit. Render order is
/// fixed section/key order. Every trial counts the complete text, not the sum of chunk counts.
pub fn budget_context(
    identity: &ContextIdentity,
    request_binding: &Value,
    required: &[ContextChunk],
    optional: &[RankedChunk],
    token_budget: usize,
) -> Result<BudgetedContext> {
    budget_context_selected(
        identity,
        request_binding,
        required,
        optional,
        token_budget,
        None,
        &BTreeMap::new(),
        None,
        vec![],
    )
}

pub fn budget_workstream_context(
    identity: &ContextIdentity,
    scope: &WorkstreamContextIdentity,
    request_binding: &Value,
    required: &[ContextChunk],
    optional: &[RankedChunk],
    token_budget: usize,
) -> Result<BudgetedContext> {
    if scope.version != 1
        || scope.authority_version == 0
        || scope.ownership_revision == 0
        || scope.reader_binding.is_empty()
    {
        return Err(Error::InvalidInput(
            "invalid workstream context identity".into(),
        ));
    }
    budget_context_selected(
        identity,
        request_binding,
        required,
        optional,
        token_budget,
        Some(scope),
        &BTreeMap::new(),
        None,
        vec![],
    )
}

#[allow(clippy::too_many_arguments)]
fn budget_context_selected(
    identity: &ContextIdentity,
    request_binding: &Value,
    required: &[ContextChunk],
    optional: &[RankedChunk],
    token_budget: usize,
    scope: Option<&WorkstreamContextIdentity>,
    chunk_provenances: &BTreeMap<(ContextSection, String), SourceProvenance>,
    explicit_provenances: Option<Vec<SourceProvenance>>,
    contradictions: Vec<SourceContradiction>,
) -> Result<BudgetedContext> {
    if token_budget == 0 || token_budget > 100_000 {
        return Err(Error::InvalidInput(
            "context token budget must be 1..100000".into(),
        ));
    }
    let identity = normalized_identity(identity)?;
    let required = required
        .iter()
        .map(normalize_chunk)
        .collect::<Result<Vec<_>>>()?;
    let mut optional = optional
        .iter()
        .map(|candidate| {
            Ok(RankedChunk {
                priority: candidate.priority,
                recency: candidate.recency,
                chunk: normalize_chunk(&candidate.chunk)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    optional.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| b.recency.cmp(&a.recency))
            .then_with(|| (a.chunk.section, &a.chunk.key).cmp(&(b.chunk.section, &b.chunk.key)))
    });
    let mut keys = BTreeSet::new();
    let mut versions = BTreeMap::new();
    // Even an omitted candidate must not silently introduce an inconsistent snapshot.
    for chunk in required.iter().chain(optional.iter().map(|c| &c.chunk)) {
        if !keys.insert((chunk.section, &chunk.key)) {
            return Err(Error::InvalidInput(format!(
                "duplicate context chunk {}",
                chunk.key
            )));
        }
        for entity in &chunk.entities {
            if let Some(revision) = versions.insert((&entity.kind, entity.id), entity.revision) {
                if revision != entity.revision {
                    return Err(Error::InvalidInput(format!(
                        "conflicting entity revision {}",
                        entity.id
                    )));
                }
            }
            if entity.kind == "work_item"
                && entity.id == identity.work_item_id
                && entity.revision != identity.work_item_revision
            {
                return Err(Error::InvalidInput(
                    "work revision conflicts with context identity".into(),
                ));
            }
        }
    }
    let default_provenance = identity.source_versions.first().map(|s| {
        let trust = if s.freshness == awr_core::Freshness::Fresh {
            "authoritative_fresh"
        } else {
            "stale_unverified"
        };
        source_provenance_from_version(s, trust, scope.is_some())
    });
    let mut selected = required
        .iter()
        .map(|chunk| (chunk, true, None::<u16>))
        .collect::<Vec<_>>();
    let required_view: Vec<(&ContextChunk, bool)> =
        selected.iter().map(|(c, r, _)| (*c, *r)).collect();
    let required_tokens = token_count(&render(&identity, &required_view, optional.len(), scope));
    if required_tokens > token_budget {
        return Err(Error::BudgetExceeded {
            required: required_tokens,
            budget: token_budget,
        });
    }
    let mut selected_optional = 0;
    let mut omitted_chunks = Vec::new();
    for candidate in &optional {
        selected.push((&candidate.chunk, false, Some(candidate.priority)));
        let trial_view: Vec<(&ContextChunk, bool)> =
            selected.iter().map(|(c, r, _)| (*c, *r)).collect();
        let trial = render(
            &identity,
            &trial_view,
            optional.len() - selected_optional - 1,
            scope,
        );
        if token_count(&trial) <= token_budget {
            selected_optional += 1;
        } else {
            selected.pop();
            let prov = chunk_provenances
                .get(&(candidate.chunk.section, candidate.chunk.key.clone()))
                .cloned()
                .or_else(|| default_provenance.clone());
            omitted_chunks.push(OmittedChunk {
                key: candidate.chunk.key.clone(),
                section: candidate.chunk.section,
                tier: tier_for_chunk(false, Some(candidate.priority)),
                entities: candidate.chunk.entities.clone(),
                reason: "insufficient_budget_for_whole_chunk",
                provenance: prov,
            });
        }
    }
    let final_view: Vec<(&ContextChunk, bool)> =
        selected.iter().map(|(c, r, _)| (*c, *r)).collect();
    let rendered_context = render(&identity, &final_view, omitted_chunks.len(), scope);
    let token_estimate = token_count(&rendered_context);
    if token_estimate > token_budget {
        return Err(Error::BudgetExceeded {
            required: token_estimate,
            budget: token_budget,
        });
    }
    selected.sort_by(|(a, _, _), (b, _, _)| (a.section, &a.key).cmp(&(b.section, &b.key)));
    let selected_chunks = selected
        .iter()
        .map(|(chunk, required, priority)| {
            let prov = chunk_provenances
                .get(&(chunk.section, chunk.key.clone()))
                .cloned()
                .or_else(|| default_provenance.clone());
            ChunkSelection {
                key: chunk.key.clone(),
                section: chunk.section,
                required: *required,
                tier: tier_for_chunk(*required, *priority),
                entities: chunk.entities.clone(),
                provenance: prov,
            }
        })
        .collect::<Vec<_>>();
    let mut selected_entities = selected
        .iter()
        .flat_map(|(chunk, _, _)| chunk.entities.clone())
        .collect::<Vec<_>>();
    selected_entities.push(SelectedEntity {
        kind: "work_item".into(),
        id: identity.work_item_id,
        revision: identity.work_item_revision,
    });
    selected_entities.sort();
    selected_entities.dedup();
    let policy = if scope.is_some() {
        WORKSTREAM_BUDGET_POLICY
    } else {
        BUDGET_POLICY
    };
    let hash_identity = if let Some(scope) = scope {
        serde_json::json!({"project_id":identity.project_id,"project_key":identity.project_key,
            "work_item_id":identity.work_item_id,"work_item_key":identity.work_item_key,
            "work_item_revision":identity.work_item_revision,"branch_id":identity.branch_id,
            "scope":scope,"sources":identity.source_versions.iter().map(|s|serde_json::json!({"id":s.id,"locator":s.locator,"freshness":s.freshness})).collect::<Vec<_>>()})
    } else {
        serde_json::to_value(&identity)?
    };
    let binding = canonical(
        &serde_json::json!({"policy":policy,"tokenizer":TOKENIZER,"budget":token_budget,
        "identity":hash_identity,"request":request_binding,"selected_chunks":selected_chunks,"selected_entities":selected_entities,
        "omitted_chunks":omitted_chunks,"rendered_context":rendered_context}),
    );
    let context_hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&binding)?));
    let kernel_pack_digest = verify_with_context_kernel(
        &identity,
        &binding,
        &required,
        &optional,
        &selected_chunks,
        &omitted_chunks,
        chunk_provenances,
        &default_provenance,
        token_budget,
        required_tokens,
        token_estimate,
        &rendered_context,
    )?;
    let provenances = explicit_provenances.unwrap_or_else(|| {
        identity
            .source_versions
            .iter()
            .map(|s| {
                let trust = if s.freshness == awr_core::Freshness::Fresh {
                    "authoritative_fresh"
                } else {
                    "stale_unverified"
                };
                source_provenance_from_version(s, trust, scope.is_some())
            })
            .collect()
    });
    Ok(BudgetedContext {
        identity,
        workstream_identity: scope.cloned(),
        rendered_context,
        context_hash,
        kernel_pack_digest,
        token_estimate,
        required_tokens,
        token_budget,
        tokenizer: TOKENIZER,
        token_count_scope: TOKEN_COUNT_SCOPE,
        policy,
        selected_chunks,
        selected_entities,
        omitted_chunks,
        provenances,
        contradictions,
    })
}

#[allow(clippy::too_many_arguments)]
fn verify_with_context_kernel(
    identity: &ContextIdentity,
    canonical_binding: &Value,
    required: &[ContextChunk],
    optional: &[RankedChunk],
    selected_chunks: &[ChunkSelection],
    omitted_chunks: &[OmittedChunk],
    chunk_provenances: &BTreeMap<(ContextSection, String), SourceProvenance>,
    default_provenance: &Option<SourceProvenance>,
    token_budget: usize,
    required_tokens: usize,
    token_estimate: usize,
    rendered_context: &str,
) -> Result<String> {
    let to_kernel_entity = |e: &SelectedEntity| KernelEntity {
        kind: e.kind.clone(),
        id: e.id.to_string(),
        // Kernel requires revision > 0; shifting by +1 preserves exact conflict semantics.
        revision: e.revision.saturating_add(1),
    };
    let to_kernel_chunk =
        |chunk: &ContextChunk, required_flag: bool, priority: Option<u16>| KernelChunk {
            key: chunk.key.clone(),
            section: chunk.section.kernel_name().into(),
            section_rank: chunk.section.rank(),
            encoding: "utf-8".into(),
            media: "text/plain".into(),
            text: chunk.text.clone(),
            entities: chunk.entities.iter().map(to_kernel_entity).collect(),
            cost: None,
            tier: Some(tier_for_chunk(required_flag, priority)),
            provenance: chunk_provenances
                .get(&(chunk.section, chunk.key.clone()))
                .cloned()
                .or_else(|| default_provenance.clone()),
        };

    let binding_digest = format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(canonical_binding)?)
    );
    let kernel_request = KernelPackRequest {
        protocol_version: KERNEL_PROTOCOL_VERSION,
        policy: POLICY_WHOLE_CHUNKS_V1.into(),
        identity: format!(
            "{}:{}@r{}",
            identity.project_key, identity.work_item_key, identity.work_item_revision
        ),
        pinned_entities: vec![KernelEntity {
            kind: "work_item".into(),
            id: identity.work_item_id.to_string(),
            revision: identity.work_item_revision.saturating_add(1),
        }],
        request_binding: serde_json::json!({"binding_digest": binding_digest}),
        budget: KernelBudget {
            unit: KernelBudgetUnit::ModelTokens,
            limit: token_budget as u64,
            exactness: KernelExactness::Exact,
            scope: TOKEN_COUNT_SCOPE.into(),
            tokenizer: Some(TOKENIZER.into()),
        },
        required: required
            .iter()
            .map(|c| to_kernel_chunk(c, true, None))
            .collect(),
        optional: optional
            .iter()
            .map(|r| KernelRanked {
                priority: r.priority,
                recency: r.recency,
                chunk: to_kernel_chunk(&r.chunk, false, Some(r.priority)),
            })
            .collect(),
        groups: vec![],
    };
    let limits = KernelLimits {
        max_chunks: 16_384,
        max_chunk_bytes: 1024 * 1024,
        max_total_bytes: 16 * 1024 * 1024,
        max_name_bytes: 512,
        ..KernelLimits::default()
    };
    let req_issues = validate_request(&kernel_request, &limits);
    if !req_issues.is_empty() {
        let joined = req_issues
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::InvalidInput(format!(
            "awr-context-kernel rejected pack request: {joined}"
        )));
    }
    let digest = request_digest(&kernel_request);
    let rendered_hash = format!("sha256:{:x}", Sha256::digest(rendered_context.as_bytes()));
    let kernel_result = KernelPackResult {
        protocol_version: KERNEL_PROTOCOL_VERSION,
        policy: POLICY_WHOLE_CHUNKS_V1.into(),
        request_digest: digest.clone(),
        selected: selected_chunks
            .iter()
            .map(|s| KernelSelection {
                section: s.section.kernel_name().into(),
                key: s.key.clone(),
                required: s.required,
                group: None,
            })
            .collect(),
        omitted: omitted_chunks
            .iter()
            .map(|o| KernelOmission {
                section: o.section.kernel_name().into(),
                key: o.key.clone(),
                reason: KernelOmissionReason::Budget,
                group: None,
            })
            .collect(),
        measurement: KernelMeasurement {
            unit: KernelBudgetUnit::ModelTokens,
            exactness: KernelExactness::Exact,
            scope: TOKEN_COUNT_SCOPE.into(),
            tokenizer: Some(TOKENIZER.into()),
            limit: token_budget as u64,
            required_used: required_tokens as u64,
            total_used: token_estimate as u64,
        },
        rendered_hash,
        scope_note: KERNEL_SCOPE_NOTE.into(),
    };
    let res_issues = check_result(&kernel_request, &kernel_result, &limits);
    if !res_issues.is_empty() {
        let joined = res_issues
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::SourceConflict(format!(
            "awr-context-kernel detected inconsistent pack result: {joined}"
        )));
    }
    Ok(digest)
}

/// Validate every selected chunk against only its selected current entity fields,
/// then scan the full rendering to detect matches spanning chunk boundaries.
pub(crate) fn validate_reviewed_budget(
    store: &awr_store::Store,
    budget: &BudgetedContext,
    required: &[ContextChunk],
    optional: &[RankedChunk],
) -> Result<()> {
    let chunks = required
        .iter()
        .chain(optional.iter().map(|c| &c.chunk))
        .filter_map(|chunk| {
            budget
                .selected_chunks
                .iter()
                .find(|s| s.key == chunk.key && s.section == chunk.section)
                .map(|s| (chunk, s.required))
        })
        .collect::<Vec<_>>();
    let (rendered, segments) = render_segments(
        &budget.identity,
        &chunks,
        budget.omitted_chunks.len(),
        budget.workstream_identity.as_ref(),
    );
    if rendered != budget.rendered_context {
        return Err(Error::SourceConflict(
            "context rendering differs from its reviewed chunks".into(),
        ));
    }
    let mut coverage = vec![];
    for (start, end, chunk) in &segments {
        store.ensure_entity_text(
            budget.identity.project_id,
            &chunk
                .entities
                .iter()
                .map(|e| (e.kind.clone(), e.id, e.revision))
                .collect::<Vec<_>>(),
            &chunk.text,
        )?;
        coverage.push((
            *start,
            *end,
            awr_core::content_text_ranges(&chunk.text)
                .into_iter()
                .map(|f| f.3)
                .collect::<BTreeSet<_>>(),
        ));
    }
    let findings = awr_core::content_text_ranges(&rendered);
    if findings.len() > 512
        || findings.iter().any(|(category, start, end, signature)| {
            *category == awr_core::SensitiveCategory::Credential
                || !coverage
                    .iter()
                    .any(|(a, b, allowed)| a <= start && end <= b && allowed.contains(signature))
        })
    {
        return Err(Error::RuleViolation(
            "context contains a credential or a finding across reviewed chunk boundaries".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod review_boundary_tests {
    use super::*;
    #[test]
    fn composition_must_not_create_a_new_finding_from_individually_safe_chunks() {
        let store = awr_store::Store::memory().unwrap();
        let identity = ContextIdentity {
            project_id: Id::new(),
            project_key: "fixture".into(),
            project_revision: 1,
            work_item_id: Id::new(),
            work_item_key: "W".into(),
            work_item_revision: 1,
            branch_id: None,
            source_versions: vec![],
        };
        let mut chunks = vec![
            ContextChunk {
                key: "a".into(),
                section: ContextSection::Work,
                text: "Public heading".into(),
                entities: vec![],
            },
            ContextChunk {
                key: "b".into(),
                section: ContextSection::Work,
                text: "Public body".into(),
                entities: vec![],
            },
        ];
        let safe = budget_context(&identity, &serde_json::json!({}), &chunks, &[], 5000).unwrap();
        validate_reviewed_budget(&store, &safe, &chunks, &[]).unwrap();
        chunks[0].text = "password:".into();
        for chunk in &chunks {
            awr_core::ensure_public_text(&chunk.text).unwrap();
        }
        let composed =
            budget_context(&identity, &serde_json::json!({}), &chunks, &[], 5000).unwrap();
        assert!(validate_reviewed_budget(&store, &composed, &chunks, &[]).is_err());
        let mut forged = safe;
        forged
            .rendered_context
            .push_str("password: synthetic-unreviewed");
        assert!(validate_reviewed_budget(&store, &forged, &chunks, &[]).is_err());
    }
}
