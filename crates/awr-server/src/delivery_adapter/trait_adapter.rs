//! Unified provider-neutral `DeliveryAdapter` trait for observation, rewritten
//! content-equivalence verification, and pull-only / on-demand refresh recovery.
//!
//! Implementations (`LocalGitAdapter`, `GitHubAdapter`, `GitLabAdapter`, `GiteaAdapter`)
//! produce immutable observations and content proofs only; they never grant approval or completion.

use super::{GitHubError, GitLabError, GiteaError, LocalGitError};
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterReleaseRequest {
    pub work_id: String,
    pub target_environment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_artifact_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<AdapterRefreshTrigger>,
}

/// Provider-neutral observation of an external deployment / release receipt.
/// Converts into arguments for the authorized `delivery.release.record` command
/// with `trust_level = "adapter_observation"` (never self-approving work).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterReleaseObservation {
    pub provider_id: String,
    pub work_id: String,
    pub target_environment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    pub release_version: String,
    pub artifact_digest: String,
    pub delivery_receipt_ref: String,
    pub post_release_check_status: String,
    pub automatically_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_receipt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub observed_at_unix_ms: u64,
}

impl AdapterReleaseObservation {
    pub fn validate(&self) -> Result<(), DeliveryAdapterError> {
        let valid_digest = self.artifact_digest.len() == 64
            && self
                .artifact_digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let valid_post_check = matches!(
            self.post_release_check_status.as_str(),
            "passed" | "failed" | "pending" | "not_required" | "unknown"
        );
        if self.provider_id.trim().is_empty()
            || self.work_id.trim().is_empty()
            || self.target_environment.trim().is_empty()
            || self.release_version.trim().is_empty()
            || self.delivery_receipt_ref.trim().is_empty()
            || !valid_digest
            || !valid_post_check
        {
            return Err(DeliveryAdapterError::InvalidResponse);
        }
        Ok(())
    }

    /// Build arguments for the authorized `delivery.release.record` command.
    pub fn to_record_release_command_args(
        &self,
        session_id: &str,
        expected_session_version: &str,
    ) -> Result<serde_json::Value, DeliveryAdapterError> {
        self.validate()?;
        let mut args = serde_json::json!({
            "session_id": session_id,
            "expected_session_version": expected_session_version,
            "target_environment": self.target_environment,
            "release_version": self.release_version,
            "artifact_digest": self.artifact_digest,
            "delivery_receipt_ref": self.delivery_receipt_ref,
            "post_release_check_status": self.post_release_check_status,
            "trust_level": "adapter_observation",
            "automatically_verified": self.automatically_verified,
        });
        if let Some(recipient) = &self.recipient {
            args["recipient"] = serde_json::json!(recipient);
        }
        if let Some(receipt_id) = &self.completion_receipt_id {
            args["completion_receipt_id"] = serde_json::json!(receipt_id);
        }
        if let Some(reason) = &self.reason {
            args["reason"] = serde_json::json!(reason);
        }
        Ok(args)
    }
}

/// Provider-neutral observation of an external rollback receipt.
/// Converts into arguments for the authorized `delivery.release.rollback` command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterRollbackObservation {
    pub provider_id: String,
    pub work_id: String,
    pub rollback_of_release_id: String,
    pub restored_release_version: String,
    pub restored_artifact_digest: String,
    pub delivery_receipt_ref: String,
    pub post_release_check_status: String,
    pub automatically_verified: bool,
    pub reason: String,
    pub observed_at_unix_ms: u64,
}

impl AdapterRollbackObservation {
    pub fn validate(&self) -> Result<(), DeliveryAdapterError> {
        let valid_digest = self.restored_artifact_digest.len() == 64
            && self
                .restored_artifact_digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let valid_post_check = matches!(
            self.post_release_check_status.as_str(),
            "passed" | "failed" | "pending" | "not_required" | "unknown"
        );
        if self.provider_id.trim().is_empty()
            || self.work_id.trim().is_empty()
            || self.rollback_of_release_id.trim().is_empty()
            || self.restored_release_version.trim().is_empty()
            || self.delivery_receipt_ref.trim().is_empty()
            || self.reason.trim().is_empty()
            || !valid_digest
            || !valid_post_check
        {
            return Err(DeliveryAdapterError::InvalidResponse);
        }
        Ok(())
    }

    /// Build arguments for the authorized `delivery.release.rollback` command.
    pub fn to_record_rollback_command_args(
        &self,
        session_id: &str,
        expected_session_version: &str,
    ) -> Result<serde_json::Value, DeliveryAdapterError> {
        self.validate()?;
        Ok(serde_json::json!({
            "session_id": session_id,
            "expected_session_version": expected_session_version,
            "rollback_of_release_id": self.rollback_of_release_id,
            "restored_release_version": self.restored_release_version,
            "restored_artifact_digest": self.restored_artifact_digest,
            "delivery_receipt_ref": self.delivery_receipt_ref,
            "post_release_check_status": self.post_release_check_status,
            "trust_level": "adapter_observation",
            "automatically_verified": self.automatically_verified,
            "reason": self.reason,
        }))
    }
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

impl From<GitLabError> for DeliveryAdapterError {
    fn from(error: GitLabError) -> Self {
        match error {
            GitLabError::InvalidConfiguration => Self::InvalidConfiguration,
            GitLabError::BindingMismatch => Self::BindingMismatch,
            GitLabError::ProviderUnavailable | GitLabError::StoreUnavailable => {
                Self::ProviderUnavailable
            }
            GitLabError::ProviderAuthorizationUnavailable
            | GitLabError::AuthorizationUnavailable => Self::ProviderAuthorizationUnavailable,
            GitLabError::RateLimited => Self::RateLimited,
            GitLabError::InvalidResponse => Self::InvalidResponse,
            GitLabError::TimedOut => Self::TimedOut,
            GitLabError::OutputLimit => Self::OutputLimit,
            GitLabError::ReportUnavailable => Self::ReportUnavailable,
            GitLabError::ReportConflict => Self::ReportConflict,
            GitLabError::PreconditionsChanged
            | GitLabError::IdempotencyConflict
            | GitLabError::Contention => Self::PreconditionsChanged,
            GitLabError::DomainRejected => Self::DomainRejected,
        }
    }
}

impl From<GiteaError> for DeliveryAdapterError {
    fn from(error: GiteaError) -> Self {
        match error {
            GiteaError::InvalidConfiguration => Self::InvalidConfiguration,
            GiteaError::BindingMismatch => Self::BindingMismatch,
            GiteaError::ProviderUnavailable | GiteaError::StoreUnavailable => {
                Self::ProviderUnavailable
            }
            GiteaError::ProviderAuthorizationUnavailable | GiteaError::AuthorizationUnavailable => {
                Self::ProviderAuthorizationUnavailable
            }
            GiteaError::RateLimited => Self::RateLimited,
            GiteaError::InvalidResponse => Self::InvalidResponse,
            GiteaError::TimedOut => Self::TimedOut,
            GiteaError::OutputLimit => Self::OutputLimit,
            GiteaError::ReportUnavailable => Self::ReportUnavailable,
            GiteaError::ReportConflict => Self::ReportConflict,
            GiteaError::PreconditionsChanged
            | GiteaError::IdempotencyConflict
            | GiteaError::Contention => Self::PreconditionsChanged,
            GiteaError::DomainRejected => Self::DomainRejected,
        }
    }
}

/// Provider-neutral delivery adapter interface implemented by `LocalGitAdapter`,
/// `GitHubAdapter`, `GitLabAdapter`, and `GiteaAdapter`.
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

    /// Observe an external deployment / release receipt for a target environment.
    /// Providers that only manage source repositories return
    /// `UnsupportedProviderCapability` by default; release-channel adapters
    /// override this hook to feed `delivery.release.record`.
    fn observe_release<'a>(
        &'a self,
        _req: &'a AdapterReleaseRequest,
    ) -> AdapterFuture<'a, Option<AdapterReleaseObservation>> {
        Box::pin(async { Err(DeliveryAdapterError::UnsupportedProviderCapability) })
    }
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
