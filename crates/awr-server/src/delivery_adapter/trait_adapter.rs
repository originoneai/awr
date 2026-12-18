//! Unified provider-neutral `DeliveryAdapter` trait for observation, rewritten
//! content-equivalence verification, and pull-only / on-demand refresh recovery.
//!
//! Implementations (`LocalGitAdapter`, `GitHubAdapter`) produce immutable
//! observations and content proofs only; they never grant approval or completion.

use super::{GitHubError, LocalGitError};
use awr_team::delivery::{
    AdapterCapabilities, ArtifactEntry, DeliveryCandidate, DeliveryEnvelope,
    IntegrationContentProof, IntegrationContentWitness, IntegrationOutcome, RevisionRef,
};
use serde::{Deserialize, Serialize};
use std::{fmt, future::Future, pin::Pin};

pub type AdapterFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, DeliveryAdapterError>> + Send + 'a>>;

/// Reason an on-demand pull refresh was triggered (enabling webhook-free or
/// missed-notification recovery).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterRefreshTrigger {
    Resume,
    PreMerge,
    ManualRefresh,
    ScheduledPoll,
    WebhookWakeup,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterInspectRequest {
    pub candidate: DeliveryCandidate,
    pub inspection_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<AdapterRefreshTrigger>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterContentRequest {
    pub candidate: DeliveryCandidate,
    pub inspection_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_result_revision: Option<RevisionRef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterObservationBatch {
    pub provider_id: String,
    pub adapter_id: String,
    pub inspection_id: String,
    pub observed_at_unix_ms: u64,
    pub report_artifact: ArtifactEntry,
    pub integration_outcome: IntegrationOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_witness: Option<IntegrationContentWitness>,
    pub records: Vec<DeliveryEnvelope>,
}

/// Finite, provider-neutral adapter error without provider stderr or secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryAdapterError {
    InvalidConfiguration,
    UnsupportedProviderCapability,
    BindingMismatch,
    ProviderUnavailable,
    ProviderAuthorizationUnavailable,
    RateLimited,
    TimedOut,
    OutputLimit,
    ReportUnavailable,
    ReportConflict,
    ContentProofUnavailable,
    PreconditionsChanged,
    DomainRejected,
    InvalidResponse,
}

impl fmt::Display for DeliveryAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for DeliveryAdapterError {}

impl From<LocalGitError> for DeliveryAdapterError {
    fn from(error: LocalGitError) -> Self {
        match error {
            LocalGitError::InvalidConfiguration => Self::InvalidConfiguration,
            LocalGitError::UnsupportedGitVersion => Self::UnsupportedProviderCapability,
            LocalGitError::BindingMismatch => Self::BindingMismatch,
            LocalGitError::RepositoryUnavailable | LocalGitError::StoreUnavailable => {
                Self::ProviderUnavailable
            }
            LocalGitError::TimedOut => Self::TimedOut,
            LocalGitError::OutputLimit => Self::OutputLimit,
            LocalGitError::ReportUnavailable => Self::ReportUnavailable,
            LocalGitError::ReportConflict => Self::ReportConflict,
            LocalGitError::AuthorizationUnavailable => Self::ProviderAuthorizationUnavailable,
            LocalGitError::PreconditionsChanged
            | LocalGitError::IdempotencyConflict
            | LocalGitError::Contention => Self::PreconditionsChanged,
            LocalGitError::DomainRejected => Self::DomainRejected,
            LocalGitError::InvalidStoreResponse => Self::InvalidResponse,
        }
    }
}

impl From<GitHubError> for DeliveryAdapterError {
    fn from(error: GitHubError) -> Self {
        match error {
            GitHubError::InvalidConfiguration => Self::InvalidConfiguration,
            GitHubError::ProviderPolicyUnsupported | GitHubError::UnsupportedGuarantee => {
                Self::UnsupportedProviderCapability
            }
            GitHubError::BindingMismatch => Self::BindingMismatch,
            GitHubError::ProviderUnavailable | GitHubError::StoreUnavailable => {
                Self::ProviderUnavailable
            }
            GitHubError::ProviderAuthorizationUnavailable
            | GitHubError::AuthorizationUnavailable => Self::ProviderAuthorizationUnavailable,
            GitHubError::RateLimited => Self::RateLimited,
            GitHubError::InvalidResponse => Self::InvalidResponse,
            GitHubError::TimedOut => Self::TimedOut,
            GitHubError::OutputLimit => Self::OutputLimit,
            GitHubError::ReportUnavailable => Self::ReportUnavailable,
            GitHubError::ReportConflict => Self::ReportConflict,
            GitHubError::PreconditionsChanged
            | GitHubError::IdempotencyConflict
            | GitHubError::Contention => Self::PreconditionsChanged,
            GitHubError::DomainRejected => Self::DomainRejected,
        }
    }
}

/// Provider-neutral delivery adapter interface implemented by both
/// `LocalGitAdapter` and `GitHubAdapter`.
pub trait DeliveryAdapter: Send + Sync {
    fn provider_id(&self) -> &'static str;

    fn capabilities(&self) -> AdapterCapabilities;

    /// Observe candidate verification and integration state for a specific
    /// inspection identifier (returning the immutable original snapshot if
    /// already recorded for that identifier).
    fn observe_candidate<'a>(
        &'a self,
        req: &'a AdapterInspectRequest,
    ) -> AdapterFuture<'a, AdapterObservationBatch>;

    /// Verify and return the structured integration content proof (exact,
    /// ancestor, matching snapshots, or moved-target equivalent diff).
    fn verify_integration_content<'a>(
        &'a self,
        req: &'a AdapterContentRequest,
    ) -> AdapterFuture<'a, IntegrationContentProof>;

    /// Perform an on-demand fresh pull observation (for resume, pre-merge,
    /// manual refresh, or missed-notification recovery) without mutating any
    /// previously published immutable report.
    fn poll_on_demand_refresh<'a>(
        &'a self,
        req: &'a AdapterInspectRequest,
    ) -> AdapterFuture<'a, AdapterObservationBatch>;
}

pub(super) fn extract_content_proof(
    batch: &AdapterObservationBatch,
    expected_result_revision: Option<&RevisionRef>,
) -> Result<IntegrationContentProof, DeliveryAdapterError> {
    let proof = batch
        .records
        .iter()
        .find_map(|env| match &env.record {
            awr_team::delivery::DeliveryRecord::IntegrationContentProof(proof) => Some(proof),
            _ => None,
        })
        .ok_or(DeliveryAdapterError::ContentProofUnavailable)?;
    proof
        .validate()
        .map_err(|_| DeliveryAdapterError::ContentProofUnavailable)?;
    if let Some(expected) = expected_result_revision
        && proof.result_revision.as_ref() != Some(expected)
    {
        return Err(DeliveryAdapterError::PreconditionsChanged);
    }
    Ok(proof.clone())
}

pub(super) fn fresh_inspection_id(
    base_id: &str,
    trigger: Option<AdapterRefreshTrigger>,
    existing_cached: bool,
) -> String {
    if !existing_cached {
        return base_id.to_owned();
    }
    let tag = match trigger {
        Some(AdapterRefreshTrigger::Resume) => "resume",
        Some(AdapterRefreshTrigger::PreMerge) => "premerge",
        Some(AdapterRefreshTrigger::ManualRefresh) => "manual",
        Some(AdapterRefreshTrigger::ScheduledPoll) => "poll",
        Some(AdapterRefreshTrigger::WebhookWakeup) => "wakeup",
        None => "refresh",
    };
    let nonce = awr_core::Id::new().to_string();
    let suffix = format!(":{tag}:{nonce}");
    let prefix_limit = 128usize.saturating_sub(suffix.len());
    let prefix: String = base_id.chars().take(prefix_limit).collect();
    format!("{prefix}{suffix}")
}
