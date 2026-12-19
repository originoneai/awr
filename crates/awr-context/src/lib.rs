//! Deterministic, source-refreshed context for resuming agent work.
pub use awr_core::{Error, Result};
mod bootstrap;
mod branch;
mod budget;
mod compile;
mod completeness;
mod delta;
mod hard;
mod invalidation;
mod pagination;
mod related;
pub use awr_context_kernel::{ContextTier, SourceContradiction, SourceProvenance};
pub use bootstrap::{BootstrapContext, BootstrapPack, BootstrapRequest, bootstrap};
pub use branch::BranchContextBinding;
pub use budget::{
    BUDGET_POLICY, BudgetedContext, ContextChunk, ContextIdentity, ContextSection, RankedChunk,
    SelectedEntity, TOKEN_COUNT_SCOPE, TOKENIZER, WORKSTREAM_BUDGET_POLICY,
    WorkstreamContextIdentity, budget_context, budget_workstream_context, hard_chunks,
    tier_for_chunk, token_count,
};
pub use compile::{
    ContextOmission, ContextRequest, RECENT_DECISIONS_TIER1_LIMIT, WorkContextReport,
    compile_branch_context, compile_context, compile_workstream_context,
    detect_source_contradictions,
};
pub use completeness::{
    CompletenessIssue, CompletenessRequest, ContextCompleteness, check_completeness,
    inspect_completeness,
};
pub use delta::{
    DeltaBaseline, DeltaContextReport, DeltaContextRequest, DeltaRequest, RecentDelta,
    branch_delta, context_delta, recent_delta,
};
pub use hard::{
    HardContext, HardWork, RuleScopeInput, RuleSelection, SourceVersion, hard_context, select_rules,
};
pub use invalidation::{
    InvalidationContextGaps, ReadinessBlock, ReadinessBlockReason, invalidation_context_gaps,
    readiness_complete_with_gaps,
};
pub use pagination::{
    ConsumedPageReceipt, PaginatedChunk, PaginatedContextPage, WriteReadinessGuard,
    WriteReadinessVerdict, check_recorded_write_readiness, compile_context_paginated,
    enforce_paginated_write_readiness,
};
pub use related::{
    DecisionFact, DecisionGap, DependencyFact, EvidenceGap, EvidenceSummary, RelatedWorkContext,
    related_work, related_work_in_workstream,
};

/// Withholding selected facts must never produce a falsely complete context packet.
fn public_context<T: serde::Serialize>(result: Result<T>) -> Result<T> {
    let report = result?;
    awr_core::ensure_public_data(&report).map_err(|_| Error::ContextIncomplete(
        "selected context contains sensitive content; the packet is withheld until its source is corrected".into()
    ))?;
    Ok(report)
}

fn public_source_context<T: serde::Serialize>(
    store: &awr_store::Store,
    result: Result<T>,
) -> Result<T> {
    let report = result?;
    store.ensure_source_output(&report).map_err(|_| Error::ContextIncomplete("selected context is not covered by its current source review; refresh or review the source".into()))?;
    Ok(report)
}

fn context_output_error(_: Error) -> Error {
    Error::ContextIncomplete("selected context contains unreviewed, stale or nonreviewable content; refresh and review the source before consuming it".into())
}
