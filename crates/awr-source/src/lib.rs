//! Authoritative project source configuration and adapter contracts.
mod acceptance_lint;
mod adapter;
mod assessment_policy_file;
mod delivery_writeback;
mod directory;
mod document;
mod file_inventory;
mod freshness;
mod gates;
pub use gates::{
    CheckGates, GATES_FILE, GatePolicy, HookGates, VerifyGates, WriteGate, hook_work_path_matches,
};
mod git_worktree;
pub use git_worktree::{
    GitWorktreeResolution, WORKTREE_ISOLATED_ENV, has_awr_runtime, is_redundant_linked_worktree,
    resolve_git_main_worktree, resolve_project_root, worktree_isolated_override,
};
mod github_pr;
pub use github_pr::GithubPrSnapshotAdapter;
mod indexer;
mod ledger_mapping;
mod limits;
mod locator;
mod manifest;
mod markdown;
mod markdown_ledger;
mod mutation;
mod personal_import;
pub use personal_import::{
    MAX_PERSONAL_IMPORT_FILE_BYTES, MAX_PERSONAL_IMPORT_FILES, MAX_PERSONAL_IMPORT_TOTAL_BYTES,
    PersonalImportFile, PersonalImportPreview, PersonalImportStrategySummary,
    parse_personal_import_bundle,
};
mod planning_writeback;
mod policy;
mod publish_prep;
mod query_snapshot;
mod source_concurrency;
pub use query_snapshot::{
    QuerySnapshot, recorded_snapshot, refresh_snapshot, source_state_fingerprint,
    verify_read_snapshot,
};
mod yaml_create;
mod yaml_directory;
mod yaml_edit;
mod yaml_ledger;
mod yaml_mutation;

pub use adapter::{ParseContext, ProjectionBatch, SourceAdapter};
pub use assessment_policy_file::{
    ASSESSMENT_POLICY_FILE, ASSESSMENT_POLICY_READ_CAP, AssessmentPolicyFile,
    apply_assessment_policy, parse_assessment_policy, read_assessment_policy, read_candidate,
};
pub use awr_core::{Error, Result};
pub use delivery_writeback::{
    DeliveryCompletionReference, DeliverySourceNote, LockedSourceFile, SourceFileIdentity,
    prepare_delivery_source_note,
};
pub use directory::{DirectoryDelta, DirectoryInventory, MarkdownDirectoryAdapter};
pub use document::{
    DocumentAction, DocumentEdit, PreparedDocument, document_path_registration,
    prepare_document_draft, prepare_document_edit,
};
pub use file_inventory::{
    FileInventory, InventoryChange, InventoryDiff, compare_file_inventories, inventory_files,
};
pub use freshness::{SourceObservation, observe_source};
pub use indexer::{
    IndexIssue, IndexReport, IndexedSource, PreviewSources, index_project, index_project_locked,
    preview_index_project, scan_project, source_adapter, source_configuration,
};
pub use ledger_mapping::LedgerMapping;
pub use limits::{
    JSON_READ_CAP, MARKDOWN_READ_CAP, SERVER_LEDGER_READ_CAP, YAML_READ_CAP,
    ledger_size_limit_exceeded, source_read_cap,
};
pub use locator::{Locator, SourceSnapshot, fingerprint, read_capped, read_source_capped};
pub use policy::{
    ClaimPolicy, DEFAULT_CLAIM_TTL_ENV, DefaultTtl, MAX_ACTIVE_CLAIMS_CAP, MAX_CLAIM_TTL_MS,
    MIN_CLAIM_TTL_MS, POLICY_FILE, POLICY_VERSION, SecretsPolicy, parse_default_ttl,
};
pub use publish_prep::{
    BootstrapGoalSpec, BootstrapLedgerRender, BootstrapWorkSpec, BootstrapWorkstreamSpec,
    DEFAULT_COMPLETION_POLICY, FieldDiff, HistoricalLedgerWorkMeta, PARSER_VERSION,
    PERSONAL_COMPLETED_ORIGIN, PersonalStatusBreakdown, PersonalSyncLedgerRender,
    PersonalSyncRuntimeTarget, PersonalTeamStatusMapping, PublishPackageFile, PublishPrepOptions,
    PublishPreview, ReferencedSpec, SOURCE_BINDING_FILE, SOURCE_PROVENANCE_FILE,
    SUPPORTED_LEDGER_ADAPTER, SoleSourceKind, SoleSourceLocation, SourceProvenance,
    SourceStatusNote, TeamPublishPackage, WORKSTREAMS_FILE, derive_bootstrap_workstreams,
    map_personal_status_for_team, parse_workstream_ledger_history,
    prepare_publish_from_ledger_bytes, prepare_publish_from_server_directory,
    render_bootstrap_workstream_ledger, render_initial_workstream_ledger,
    render_personal_sync_workstream_ledger, source_status_notes_are_completion_receipts,
    summarize_personal_status_breakdown,
};
mod safe_fs;
pub use manifest::{
    ContextProfile, Manifest, ProjectConfig, RESERVED_INTAKE_FILES, SOURCE_ADAPTERS, SourceSpec,
    TEAM_DISABLED_MESSAGE, TEAM_ENABLED_ENV, TeamConfig, has_team_binding, is_runtime_owned_path,
    minimal_context, team_enabled, team_enabled_override,
};
pub use markdown::{
    MarkdownHeadingAdapter, MarkdownRulesAdapter, MarkdownSection, markdown_sections,
};
pub use markdown_ledger::MarkdownLedgerAdapter;
pub use mutation::{
    MutationSourceCheck, inspect_mutation_source, inspect_registered_source, verify_mutation_source,
};
pub use planning_writeback::{
    CompatibleStatusWriteback, FieldWriteAuthority, LedgerWritebackPatch, RUNTIME_ONLY_FIELDS,
    SOURCE_WRITABLE_FIELDS, VerifiedDomainStatus, apply_planning_changes_to_ledger,
    derive_compatible_status_writeback, refuse_external_overwrite,
    refuse_runtime_field_in_source_write, runtime_field_authority, source_field_authority,
};
pub use safe_fs::{open_dir_exact, open_file_exact, read_under_root};
pub use source_concurrency::{
    ShardCandidate, ShardObservation, ShardWrite, SourceWriteMode, form_shard_candidate,
    observe_candidate, observe_shard, refuse_stale_proposal_base, refuse_stale_whole_file,
    require_write_mode, source_write_mode,
};
pub use yaml_create::{
    PreparedWorkCreation, prepare_work_creation, prepare_work_creation_with_fields,
};
pub use yaml_directory::YamlDirectoryAdapter;
pub use yaml_ledger::{YamlLedgerAdapter, YamlWorkstreamLedgerAdapter};
pub use yaml_mutation::{
    PreparedYamlMutation, parse_mutation_projection, prepare_yaml_mutation,
    read_yaml_mutation_record, yaml_field_writable,
};
mod markdown_records;

mod markdown_mutation;
pub use markdown_mutation::*;

mod ledger_batch;
pub use ledger_batch::*;

mod adoption;
pub use adoption::*;

mod organization_edit;
pub use organization_edit::{edit_organization_fields, organization_fields};

mod content_review;
pub use content_review::{
    ProjectContentReview, archive_content_review, read_project_document, scan_content_review,
};
pub use locator::read_source_for_review;
