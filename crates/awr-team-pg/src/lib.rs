//! PostgreSQL coordination store for Team V1.
//! Personal SQLite runtime does not depend on this crate.
mod agent_authorization;
mod batch_sharding;
mod bootstrap;
mod completion_independence;
mod connections;
mod cross_workstream_adoption;
mod cross_workstream_exports;
mod delegation_auth;
mod delivery_adoption;
mod delivery_guidance;
mod delivery_releases;
mod delivery_sync;
mod directory;
mod error;
mod execution;
mod governance;
mod graph;
mod import;
mod lease;
mod lock_order;
mod migrate;
mod operator_access;
mod operator_agent;
mod operator_backup;
mod operator_execution_attribution;
mod operator_history;
mod operator_quarantine;
mod operator_recovery;
mod ops_audit;
mod path;
mod pool;
mod project_registry;
mod read;
mod responsibility;
mod review;
mod review_findings;
mod runner;
mod scoped_runner;
mod selective_invalidation;
mod semantic_layers;
mod source;
mod sso_credentials;
mod team_handoff;
mod tx;
mod web_sessions;
mod webhook_outbox;
mod workstream_auth;
mod workstream_command;
mod workstream_read;
mod write_freeze;

pub use agent_authorization::AuthorizationStore;
pub use batch_sharding::{
    BatchAggregationReceipt, BatchManifestRecord, BatchShardRecord, BatchShardingStore, BatchState,
    BatchStopCondition, ClaimShardRequest, CreateBatchRequest, ReportShardRequest,
    ShardBoundarySpec, ShardClaimReceipt, ShardOutcome, ShardState, VerifyAggregationRequest,
    compute_input_manifest_digest, validate_shard_partition,
};
pub use bootstrap::Bootstrap;
pub use connections::{
    ConnectionScope, ConnectionStore, ConnectionSubject, MAX_CLIENT_NAME_CHARS, PgConnectionEffect,
    client_display_name,
};
pub use delegation_auth::{
    actor_requires_explicit_delegation, intersect_delegation_with_template,
    tmcp_actions_for_authorized, tmcp_actions_for_authorized_set,
};
pub use delivery_adoption::DeliveryAdoptionStore;
pub use delivery_releases::{
    ApprovedFact, ApprovedFactStatus, DeliveryReleaseRecord, DeliveryReleaseStore,
    FiveFactCompletionProjection, ImplementedFact, ImplementedFactStatus, MergedFact,
    MergedFactStatus, PostDeliveryRisk, PostReleaseCheckStatus, RecordReleaseRequest,
    RecordRollbackRequest, ReleaseTrustLevel, ReleasedFactStatus, ReleasedOrDeliveredFact,
    VerificationRunSummary, VerifiedFact, VerifiedFactStatus, WebhookDedupOutcome,
    WebhookReceiptRecord,
};
pub use delivery_sync::{
    ClaimDeliverySyncIntent, ConfigureDeliveryConnector, ConfigureDeliveryRouteTemplate,
    ConfirmDeliveryIntegration, DeliveryConnectorMapping, DeliveryIntegrationDispatch,
    DeliveryIntegrationPermit, DeliveryPublicationStep, DeliveryReadSet, DeliveryScheduleQuery,
    DeliverySourceLocator, DeliverySourceLocatorUpdate, DeliverySyncLease, DeliverySyncStore,
    DeliveryWorkerMappingsQuery, DispatchDeliveryIntegration, IngestDeliveryFacts,
    LeaseDeliveryIntegration, PrepareDeliveryIntegration, PrepareDeliverySourcePublication,
    RejectPreparedDeliveryIntegration, RenewDeliveryPublicationLease, ReserveDeliveryInspection,
    ReuseDeliveryRouteTemplate, SelectDeliveryCandidate,
};
pub use directory::{DirectoryApplyRequest, DirectoryStore};
pub use error::{BindingStage, PgError, PgResult, SourcePackageLimitKind};
pub use execution::{
    ExecutionRecord, ExecutionStore, OutboxDelivery, admit_live_fence, exactly_once_supported,
    unknown_effect_retains_resources,
};
pub use governance::{
    DEFAULT_REWORK_ROUND_LIMIT, REWORK_LIMIT, ReworkEscalationOption, ReworkEscalationRecord,
    list_rework_escalations, open_rework_escalation, resolve_rework_escalation,
    rework_limit_reached,
};
pub use graph::{
    DependencyEdge, EdgeMutation, GraphStore, ResourceBound, ResourceDomain, ResourceLeaseBind,
    SharedOutcomeRef, SplitProposal, necessary_dependencies_ready, paths_conflict,
    reference_shared_outcome, require_main_scope, resource_domain, resources_conflict,
    validate_cross_stream_graph, validate_required_graph, validate_resource_kind,
};
pub use import::{BackupRecord, FencingBarrier, ImportJob, ImportStore, InspectReport, RestoreRun};
pub use lease::{ClaimRecord, LeaseStore, SessionRecord};
pub use lock_order::{
    ResourceLockKey, lock_claim_after_work, lock_resources_sorted, lock_works_sorted,
    sort_resource_keys, sort_work_ids,
};
mod feedback;

pub use awr_source::{BootstrapGoalSpec, BootstrapWorkSpec, BootstrapWorkstreamSpec};
pub use migrate::{EXPECTED_SCHEMA_VERSION, check_schema, migrate};
pub use operator_access::{
    AccessActor, AccessCredential, AccessGrant, AccessPlan, AdminAccessPlan, OperatorAccess,
    ProjectAccessStore,
};
pub use operator_agent::{
    AgentAuthorizationIssuePlan, AgentProvisionPlan, AgentRenewPlan, OperatorAgent,
};
pub use operator_backup::OperatorBackup;
pub use operator_execution_attribution::{
    ExecutionAttributionEntry, ExecutionAttributionPlan, OperatorExecutionAttribution,
};
pub use operator_history::OperatorHistory;
pub use operator_quarantine::OperatorQuarantine;
pub use operator_recovery::OperatorRecovery;
pub use ops_audit::{
    DENY_CAPACITY_PER_PROJECT, OpsAuditStore, OpsAuditWrite, OpsCategory, OpsDenyWrite,
    OpsHistoryFilter, digest_of, record_deny, record_in_tx, redact_summary,
};
pub use path::{
    GENERATED as GENERATED_SOURCE_PACKAGE_LIMITS, MAX_FILE_BYTES, MAX_PACKAGE_BYTES,
    MAX_SOURCE_FILES, SourcePackageLimits, UPLOAD as UPLOAD_SOURCE_PACKAGE_LIMITS,
    validate_package, validate_package_with_limits, validate_source_path,
};
pub use pool::{PgClient, PgPool};
pub use project_registry::{
    CreateProjectReceipt, CreateProjectRequest, DeleteProjectReceipt, DeleteProjectRequest,
    NormalizedCreateProject, NormalizedDeleteProject, ProjectRegistryStore, RegisteredProject,
    bind_server_directory_source, build_initial_catalog, is_valid_project_key,
};
pub use read::{
    EventCursor, EventPage, EventRecord, PreparedWork, ReadStore, WorkGraph, capabilities,
    dispatch_query,
};
pub use responsibility::ResponsibilityStore;
pub use review::{CompletionReceipt, EvidenceRecord, PrDelivery, ReviewRound, ReviewStore};
pub use review_findings::{
    SubmittedFinding, SubmittedReviewScope, is_delta_path_in_scope, normalize_rel_path,
};
#[doc(hidden)]
pub use runner::fence_key;
pub use runner::{CrashPoint, ReferenceRunner, RunnerOutcome};
pub use scoped_runner::{
    ReferenceReportRequest, ReferenceRunRequest, ReferenceWrite, ReferenceWritePlan,
    ScopedReferenceRunner,
};
pub use selective_invalidation::{
    AdoptedConsumerEdge, BoundaryDecision, BoundaryRevalidateRequest, BoundaryRevalidation,
    BoundarySnapshot, CancelSplitRelation, DecidePlanningChangeRequest, ExecutionBoundary,
    ProviderChangeKind, RecordPlanningChangeRequest, ScopedPlanningChange,
    SelectiveInvalidateRequest, SelectiveInvalidationPlan, SelectiveInvalidationReceipt,
    SelectiveInvalidationStore, revalidate_execution_boundary, select_downstream_reevaluation,
};
pub use source::bootstrap::{
    BootstrapProjectReceipt, BootstrapProjectRequest, PersonalImportFile, PersonalImportPreview,
    PersonalStatusBreakdown, PersonalTeamStatusMapping, SyncPersonalReceipt, SyncPersonalRequest,
    map_personal_status_for_team, parse_personal_import_bundle,
};
pub use source::planning::{DraftCandidateCreate, PlanningCommandBind, SuggestionSubmit};
pub use source::planning_ops::{
    PlanningApproveRequest, PlanningDraftRequest, PlanningPublishRequest, PlanningRejectRequest,
    PlanningSuggestRequest,
};
pub use source::writeback::operator::{AbandonRequest, OperatorWriteback};
pub use source::writeback::unlogged::UnloggedCloseRequest;
pub use source::writeback::{ActivationImpactGate, WritebackActivateRequest};
pub use source::{
    CandidateRecord, CurrentSource, CurrentWorkstreamSource, IngestRequest, SOURCE_BINDING_FILE,
    SOURCE_PROVENANCE_FILE, SoleSourceBinding, SoleSourceKind, SourceFile, SourceStore,
    WORKSTREAMS_FILE,
};
pub use sso_credentials::{
    RegisteredSsoCredential, SSO_CREDENTIAL_PREFIX, SsoCredentialStore, hash_sso_bearer,
    is_valid_sso_credential_id,
};
pub use team_handoff::HandoffStore;
pub use tx::{CommandOutcome, CommandRequest, TeamStore, retry_rolled_back};
pub use web_sessions::{
    StoredWebSession, WebSessionPgStore, is_valid_ciphertext, is_valid_fingerprint,
};
pub use webhook_outbox::{
    ClaimedWebhookEvent, NewWebhookOutboxEvent, WebhookOutboxRecord, WebhookOutboxStore,
};
pub use workstream_auth::{
    command_business_action, map_membership_role, query_business_action, workstream_credential_hash,
};
pub use workstream_command::lessons::{
    CrossProjectExportRevocationReceipt, CrossProjectLessonExport, CrossProjectLessonExportView,
    DEFAULT_OFFER_TOKEN_TTL_MS, LessonEngagementDisposition, LessonEngagementRecord,
    LessonOfferTokenClaims, LessonStalenessAssessment, NOT_APPLICABLE_STALENESS_THRESHOLD,
    PromotedRuleLinkReceipt, evaluate_lesson_staleness, export_redacted_lesson, link_promoted_rule,
    mint_lesson_offer_token, persist_lesson_staleness_check, read_cross_project_exports,
    reconfirm_lesson, record_lesson_delivery, record_lesson_engagement,
    redact_lesson_content_for_cross_project, revoke_cross_project_export,
    verify_lesson_offer_token,
};
pub use workstream_command::reviews::{EvidenceRevocationReceipt, revoke_evidence_in_tx};
pub use workstream_command::{UpdateRecordRequest, WorkstreamCommand, WorkstreamCommandStore};
pub use workstream_read::{
    DEFAULT_ACTIVE_STALE_MS, DEFAULT_PROGRESS_GAP_MS, DEFAULT_WAIT_REVIEW_MS,
    FalsePositiveObservation, FalsePositiveSummary, HealthSignals, HealthThresholds,
    LessonOutcomeStats, LessonStats, MAX_PREPARE_LESSONS, PORTFOLIO_PAGE_MAX,
    PortfolioOverviewRequest, ProjectEntryIdentity, ProjectLessonsRequest, WorkDeprecationRecord,
    WorkstreamQuery, WorkstreamReadStore, record_work_deprecation, summarize_false_positives,
};
pub use write_freeze::{
    FreezeScopeKind, FreezeStatus, FreezeTriggerKind, UnfreezeRequest, VerificationReceipt,
    WriteFreezeRecord, WriteFreezeRequest, WriteFreezeStore, WriteFreezeTarget,
    WriteFreezeWatchGuard, resource_target_matches,
};

pub const SCHEMA: &str = "awr_team";

/// Connect a single dedicated client (owner migration / bootstrap path).
/// Domain stores use pooled connections via [`PgPool`] instead (ADR-0004).
pub async fn connect(url: &str) -> PgResult<tokio_postgres::Client> {
    pool::connect(url).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_contract_is_stable() {
        assert_eq!(SCHEMA, "awr_team");
        assert_eq!(EXPECTED_SCHEMA_VERSION, 77);
    }
}
