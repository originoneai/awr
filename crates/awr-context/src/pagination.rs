//! Version-pinned hard-constraint pagination and write-readiness guard.
use crate::budget::{render_chunks_for_page, tier_for_chunk};
use crate::compile::assemble_for_pagination;
use crate::{
    ContextChunk, ContextCompleteness, ContextIdentity, ContextRequest, ContextSection,
    SelectedEntity, WorkstreamContextIdentity, token_count,
};
use awr_context_kernel::{
    Chunk as KernelChunk, ContextTier, Entity as KernelEntity, SourceContradiction,
    SourceProvenance, paginate_required_chunks,
};
use awr_core::{Error, Id, Result, Revision};
use awr_store::Store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// One chunk delivered inside a version-pinned hard-constraint page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaginatedChunk {
    pub key: String,
    pub section: ContextSection,
    pub tier: ContextTier,
    pub required: bool,
    pub text: String,
    pub entities: Vec<SelectedEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<SourceProvenance>,
}

/// Receipt proving a caller observed one specific page at an exact pinned version digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumedPageReceipt {
    pub page_index: usize,
    pub pinned_version_digest: String,
}

/// One page of `Tier1HardConstraints` pinned to an exact source/project version digest.
#[derive(Debug, Clone, Serialize)]
pub struct PaginatedContextPage {
    pub page_chunks: Vec<PaginatedChunk>,
    pub page_index: usize,
    pub total_pages: usize,
    pub pinned_version_digest: String,
    pub writes_blocked_until_complete: bool,
    pub rendered_page: String,
    pub page_tokens: usize,
    pub token_budget: usize,
    pub tier: ContextTier,
    pub work_item_id: Id,
    pub work_item_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Id>,
    pub project_revision: Revision,
    pub page_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_readiness: Option<WriteReadinessVerdict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_provenances: Vec<SourceProvenance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contradictions: Vec<SourceContradiction>,
    pub completeness: ContextCompleteness,
}

impl PaginatedContextPage {
    /// Returns the receipt required by [`WriteReadinessGuard::verify_all_pages_consumed`].
    pub fn receipt(&self) -> ConsumedPageReceipt {
        ConsumedPageReceipt {
            page_index: self.page_index,
            pinned_version_digest: self.pinned_version_digest.clone(),
        }
    }
}

/// Result of checking whether all hard-constraint pages were consumed at the pinned version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteReadinessVerdict {
    pub writes_allowed: bool,
    pub pinned_version_digest: String,
    pub total_pages: usize,
    pub consumed_pages: Vec<usize>,
    pub missing_pages: Vec<usize>,
}

/// Guard that blocks writes until every hard-constraint page is consumed at the exact same version.
pub struct WriteReadinessGuard;

impl WriteReadinessGuard {
    pub fn verify_all_pages_consumed(
        consumed_pages: &[ConsumedPageReceipt],
        total_pages: usize,
        pinned_version: &str,
    ) -> Result<WriteReadinessVerdict> {
        if total_pages == 0 {
            return Err(Error::InvalidInput(
                "total_pages must be at least 1 for hard-constraint verification".into(),
            ));
        }
        if pinned_version.trim().is_empty() {
            return Err(Error::InvalidInput(
                "pinned_version must be nonempty".into(),
            ));
        }

        let mut seen = BTreeSet::new();
        for receipt in consumed_pages {
            if receipt.pinned_version_digest != pinned_version {
                return Err(Error::SourceConflict(format!(
                    "consumed context page {} pinned version `{}` does not match required `{pinned_version}`; restart hard-constraint pagination from page 0",
                    receipt.page_index, receipt.pinned_version_digest
                )));
            }
            if receipt.page_index >= total_pages {
                return Err(Error::InvalidInput(format!(
                    "consumed page_index {} is out of bounds for total_pages {total_pages}",
                    receipt.page_index
                )));
            }
            seen.insert(receipt.page_index);
        }

        let missing_pages: Vec<usize> =
            (0..total_pages).filter(|idx| !seen.contains(idx)).collect();
        if !missing_pages.is_empty() {
            return Err(Error::ContextIncomplete(format!(
                "writes are blocked until all {total_pages} hard-constraint pages are consumed at version `{pinned_version}`; missing pages: {missing_pages:?}"
            )));
        }

        Ok(WriteReadinessVerdict {
            writes_allowed: true,
            pinned_version_digest: pinned_version.to_owned(),
            total_pages,
            consumed_pages: seen.into_iter().collect(),
            missing_pages,
        })
    }
}

pub(crate) fn compute_pinned_version_digest(
    identity: &ContextIdentity,
    scope: Option<&WorkstreamContextIdentity>,
    required: &[ContextChunk],
) -> Result<String> {
    let mut ordered: Vec<&ContextChunk> = required.iter().collect();
    ordered.sort_by(|a, b| (a.section, &a.key).cmp(&(b.section, &b.key)));
    let payload = serde_json::json!({
        "project_id": identity.project_id,
        "project_revision": identity.project_revision,
        "work_item_id": identity.work_item_id,
        "work_item_revision": identity.work_item_revision,
        "branch_id": identity.branch_id,
        "workstream_identity": scope,
        "sources": identity.source_versions.iter().map(|s| {
            serde_json::json!({
                "id": s.id,
                "revision": s.revision,
                "fingerprint": s.fingerprint,
                "freshness": s.freshness,
                "locator": s.locator,
            })
        }).collect::<Vec<_>>(),
        "tier1_chunks": ordered.iter().map(|c| {
            serde_json::json!({
                "section": c.section,
                "key": c.key,
                "text": c.text,
            })
        }).collect::<Vec<_>>(),
    });
    let hash = Sha256::digest(serde_json::to_vec(&payload)?);
    Ok(format!("sha256:{hash:x}"))
}

/// Compile version-pinned hard-constraint pages when `Tier1HardConstraints` may exceed
/// `request.token_budget`. Callers must read every page `0..total_pages` at the same
/// `pinned_version_digest` and pass the collected receipts to
/// [`WriteReadinessGuard::verify_all_pages_consumed`] before performing writes.
pub fn compile_context_paginated(
    store: &mut Store,
    root: &Path,
    request: &ContextRequest,
    page_index: usize,
    expected_source_version: Option<&str>,
) -> Result<PaginatedContextPage> {
    awr_core::ensure_public_data(request)?;
    let assembled = assemble_for_pagination(store, root, request)?;
    let pinned_version_digest = compute_pinned_version_digest(
        &assembled.identity,
        assembled.workstream_identity.as_ref(),
        &assembled.required,
    )?;

    if let Some(expected) = expected_source_version {
        if expected != pinned_version_digest {
            return Err(Error::SourceConflict(format!(
                "pinned source version changed during hard-constraint pagination: expected `{expected}`, actual `{pinned_version_digest}`; restart from page 0"
            )));
        }
    }

    let mut chunk_lookup: BTreeMap<(&str, &str), &ContextChunk> = BTreeMap::new();
    let mut kernel_chunks = Vec::with_capacity(assembled.required.len());
    for chunk in &assembled.required {
        let sec = chunk.section.kernel_name();
        chunk_lookup.insert((sec, chunk.key.as_str()), chunk);
        kernel_chunks.push(KernelChunk {
            key: chunk.key.clone(),
            section: sec.into(),
            section_rank: chunk.section.rank(),
            encoding: "utf-8".into(),
            media: "text/plain".into(),
            text: chunk.text.clone(),
            entities: chunk
                .entities
                .iter()
                .map(|e| KernelEntity {
                    kind: e.kind.clone(),
                    id: e.id.to_string(),
                    revision: e.revision.saturating_add(1),
                })
                .collect(),
            cost: None,
            tier: Some(ContextTier::Tier1HardConstraints),
            provenance: assembled
                .chunk_provenances
                .get(&(chunk.section, chunk.key.clone()))
                .cloned(),
        });
    }

    let identity = &assembled.identity;
    let scope = assembled.workstream_identity.as_ref();
    let budget_limit = request.token_budget as u64;
    let windows = paginate_required_chunks(
        &kernel_chunks,
        &pinned_version_digest,
        budget_limit,
        |slice| {
            let refs: Vec<(&ContextChunk, bool)> = slice
                .iter()
                .filter_map(|kc| {
                    chunk_lookup
                        .get(&(kc.section.as_str(), kc.key.as_str()))
                        .map(|c| (*c, true))
                })
                .collect();
            let rendered = render_chunks_for_page(
                identity,
                &refs,
                0,
                kernel_chunks.len().max(1),
                &pinned_version_digest,
                scope,
            );
            token_count(&rendered) as u64
        },
    );

    let total_pages = windows.len();
    let Some(window) = windows.get(page_index) else {
        return Err(Error::InvalidInput(format!(
            "page_index {page_index} out of range (total_pages = {total_pages})"
        )));
    };

    let mut page_chunk_refs: Vec<(&ContextChunk, bool)> =
        Vec::with_capacity(window.chunk_refs.len());
    let mut page_chunks = Vec::with_capacity(window.chunk_refs.len());
    for cref in &window.chunk_refs {
        let Some(chunk) = chunk_lookup.get(&(cref.section.as_str(), cref.key.as_str())) else {
            continue;
        };
        page_chunk_refs.push((*chunk, true));
        let prov = assembled
            .chunk_provenances
            .get(&(chunk.section, chunk.key.clone()))
            .cloned()
            .or_else(|| assembled.source_provenances.first().cloned());
        page_chunks.push(PaginatedChunk {
            key: chunk.key.clone(),
            section: chunk.section,
            tier: tier_for_chunk(true, None),
            required: true,
            text: chunk.text.clone(),
            entities: chunk.entities.clone(),
            provenance: prov,
        });
    }

    let rendered_page = render_chunks_for_page(
        identity,
        &page_chunk_refs,
        page_index,
        total_pages,
        &pinned_version_digest,
        scope,
    );
    let page_tokens = token_count(&rendered_page);
    let page_hash = format!("sha256:{:x}", Sha256::digest(rendered_page.as_bytes()));

    let mut write_readiness = None;
    if let Some(session_id) = assembled.session_id {
        let existing =
            store.context_page_state(identity.project_id, identity.work_item_id, session_id)?;
        if total_pages > 1 || existing.is_some() {
            store.record_context_page_receipt(
                identity.project_id,
                identity.work_item_id,
                session_id,
                &pinned_version_digest,
                total_pages,
                request.token_budget,
                identity.project_revision,
                page_index,
                &page_hash,
            )?;
            if let Some(state) =
                store.context_page_state(identity.project_id, identity.work_item_id, session_id)?
            {
                let receipts: Vec<ConsumedPageReceipt> = state
                    .receipts
                    .iter()
                    .map(|r| ConsumedPageReceipt {
                        page_index: r.page_index,
                        pinned_version_digest: r.pinned_version_digest.clone(),
                    })
                    .collect();
                if let Ok(verdict) = WriteReadinessGuard::verify_all_pages_consumed(
                    &receipts,
                    state.manifest.total_pages,
                    &state.manifest.pinned_version_digest,
                ) {
                    write_readiness = Some(verdict);
                }
            }
        }
    }

    crate::public_context(Ok(PaginatedContextPage {
        page_chunks,
        page_index,
        total_pages,
        pinned_version_digest,
        writes_blocked_until_complete: true,
        rendered_page,
        page_tokens,
        token_budget: request.token_budget,
        tier: ContextTier::Tier1HardConstraints,
        work_item_id: identity.work_item_id,
        work_item_key: identity.work_item_key.clone(),
        session_id: assembled.session_id,
        project_revision: identity.project_revision,
        page_hash,
        write_readiness,
        source_provenances: assembled.source_provenances,
        contradictions: assembled.contradictions,
        completeness: assembled.completeness,
    }))
}

/// Enforces version-pinned hard-constraint pagination readiness before admitting a Personal
/// write for `(project_id, work_item_id, session_id)`.
///
/// - Returns `Ok(None)` when no multi-page hard-constraint context manifest was issued for
///   this `(work_item_id, session_id)` (preserving all legacy single-page flows).
/// - When a multi-page manifest exists, refreshes live source state (when `root` is provided),
///   checks version alignment against the live hard-constraint digest, and calls
///   [`WriteReadinessGuard::verify_all_pages_consumed`] against all persisted page receipts.
pub fn enforce_paginated_write_readiness(
    store: &mut Store,
    root: Option<&Path>,
    project_id: Id,
    work_item_id: Id,
    session_id: Id,
) -> Result<Option<WriteReadinessVerdict>> {
    let Some(state) = store.context_page_state(project_id, work_item_id, session_id)? else {
        return Ok(None);
    };
    if !state.manifest.has_cross_page_constraints || state.manifest.total_pages <= 1 {
        return Ok(None);
    }

    let mut required_total_pages = state.manifest.total_pages;
    let mut required_version = state.manifest.pinned_version_digest.clone();

    if let Some(root) = root {
        if let Some(work) = store
            .work_items(project_id)?
            .into_iter()
            .find(|w| w.item.meta.id == work_item_id)
        {
            let req = ContextRequest {
                work_item_key: Some(work.item.meta.external_key.clone()),
                session_id: Some(session_id),
                token_budget: state.manifest.token_budget,
                ..Default::default()
            };
            let assembled = assemble_for_pagination(store, root, &req)?;
            let live_digest = compute_pinned_version_digest(
                &assembled.identity,
                assembled.workstream_identity.as_ref(),
                &assembled.required,
            )?;
            if live_digest != required_version {
                let mut chunk_lookup: BTreeMap<(&str, &str), &ContextChunk> = BTreeMap::new();
                let mut kernel_chunks = Vec::with_capacity(assembled.required.len());
                for chunk in &assembled.required {
                    let sec = chunk.section.kernel_name();
                    chunk_lookup.insert((sec, chunk.key.as_str()), chunk);
                    kernel_chunks.push(KernelChunk {
                        key: chunk.key.clone(),
                        section: sec.into(),
                        section_rank: chunk.section.rank(),
                        encoding: "utf-8".into(),
                        media: "text/plain".into(),
                        text: chunk.text.clone(),
                        entities: chunk
                            .entities
                            .iter()
                            .map(|e| KernelEntity {
                                kind: e.kind.clone(),
                                id: e.id.to_string(),
                                revision: e.revision.saturating_add(1),
                            })
                            .collect(),
                        cost: None,
                        tier: Some(ContextTier::Tier1HardConstraints),
                        provenance: None,
                    });
                }
                let identity = &assembled.identity;
                let scope = assembled.workstream_identity.as_ref();
                let windows = paginate_required_chunks(
                    &kernel_chunks,
                    &live_digest,
                    state.manifest.token_budget as u64,
                    |slice| {
                        let refs: Vec<(&ContextChunk, bool)> = slice
                            .iter()
                            .filter_map(|kc| {
                                chunk_lookup
                                    .get(&(kc.section.as_str(), kc.key.as_str()))
                                    .map(|c| (*c, true))
                            })
                            .collect();
                        let rendered = render_chunks_for_page(
                            identity,
                            &refs,
                            0,
                            kernel_chunks.len().max(1),
                            &live_digest,
                            scope,
                        );
                        token_count(&rendered) as u64
                    },
                );
                required_total_pages = windows.len().max(1);
                required_version = live_digest;
            }
        }
    }

    let consumed: Vec<ConsumedPageReceipt> = state
        .receipts
        .iter()
        .map(|r| ConsumedPageReceipt {
            page_index: r.page_index,
            pinned_version_digest: r.pinned_version_digest.clone(),
        })
        .collect();
    verify_with_details(
        work_item_id,
        session_id,
        &consumed,
        required_total_pages,
        &required_version,
    )
    .map(Some)
}

/// Read-only check of recorded paginated context receipts (for read-only hook gates such as
/// `PreToolUse` `write_gate` where the store is opened read-only).
pub fn check_recorded_write_readiness(
    store: &Store,
    project_id: Id,
    work_item_id: Id,
    session_id: Id,
) -> Result<Option<WriteReadinessVerdict>> {
    let Some(state) = store.context_page_state(project_id, work_item_id, session_id)? else {
        return Ok(None);
    };
    if !state.manifest.has_cross_page_constraints || state.manifest.total_pages <= 1 {
        return Ok(None);
    }
    let consumed: Vec<ConsumedPageReceipt> = state
        .receipts
        .iter()
        .map(|r| ConsumedPageReceipt {
            page_index: r.page_index,
            pinned_version_digest: r.pinned_version_digest.clone(),
        })
        .collect();
    verify_with_details(
        work_item_id,
        session_id,
        &consumed,
        state.manifest.total_pages,
        &state.manifest.pinned_version_digest,
    )
    .map(Some)
}

fn verify_with_details(
    work_item_id: Id,
    session_id: Id,
    consumed: &[ConsumedPageReceipt],
    total_pages: usize,
    pinned_version: &str,
) -> Result<WriteReadinessVerdict> {
    match WriteReadinessGuard::verify_all_pages_consumed(consumed, total_pages, pinned_version) {
        Ok(verdict) => Ok(verdict),
        Err(err) => {
            let matching_pages: BTreeSet<usize> = consumed
                .iter()
                .filter(|r| r.pinned_version_digest == pinned_version && r.page_index < total_pages)
                .map(|r| r.page_index)
                .collect();
            let missing_pages: Vec<usize> = (0..total_pages)
                .filter(|idx| !matching_pages.contains(idx))
                .collect();
            let mismatched_versions: Vec<serde_json::Value> = consumed
                .iter()
                .filter(|r| r.pinned_version_digest != pinned_version)
                .map(|r| {
                    serde_json::json!({
                        "page_index": r.page_index,
                        "consumed_version": r.pinned_version_digest,
                    })
                })
                .collect();
            Err(err.with_details(serde_json::json!({
                "work_item_id": work_item_id,
                "session_id": session_id,
                "pinned_version_digest": pinned_version,
                "total_pages": total_pages,
                "consumed_pages": matching_pages.into_iter().collect::<Vec<_>>(),
                "missing_pages": missing_pages,
                "mismatched_versions": mismatched_versions,
            })))
        }
    }
}
