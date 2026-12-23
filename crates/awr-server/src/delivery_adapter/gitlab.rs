//! Optional GitLab REST API v4 observations translated into provider-neutral delivery facts.
//! Produces immutable observations and content proofs only; never grants approval or completion.

use super::{
    LocalGitError, REPORT_LIMIT, digest,
    gitlab_http::{GitLabHttpsTransport, GitLabResponse, GitLabTransport},
    local_git::{ArtifactObservation, ArtifactState},
    publish, read_file, text,
    trait_adapter::{
        AdapterContentRequest, AdapterFuture, AdapterInspectRequest, AdapterObservationBatch,
        AdapterReleaseObservation, AdapterReleaseRequest, DeliveryAdapter, DeliveryAdapterError,
        extract_content_proof, fresh_inspection_id,
    },
    tree_proof::{TreeEntryLeaf, valid_branch_name, valid_git_sha1, valid_repo_path},
};
use awr_team::delivery::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;
use url::Url;
use zeroize::Zeroizing;

#[path = "gitlab_content.rs"]
mod content;

pub const MANIFEST_CHECK: &str = "gitlab.manifest";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitLabError {
    InvalidConfiguration,
    BindingMismatch,
    ProviderUnavailable,
    ProviderAuthorizationUnavailable,
    RateLimited,
    InvalidResponse,
    TimedOut,
    OutputLimit,
    ReportUnavailable,
    ReportConflict,
    AuthorizationUnavailable,
    PreconditionsChanged,
    IdempotencyConflict,
    Contention,
    StoreUnavailable,
    DomainRejected,
}

impl From<LocalGitError> for GitLabError {
    fn from(e: LocalGitError) -> Self {
        match e {
            LocalGitError::ReportConflict => Self::ReportConflict,
            LocalGitError::OutputLimit => Self::OutputLimit,
            _ => Self::ReportUnavailable,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitLabAuthScheme {
    #[default]
    PrivateToken,
    Bearer,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitLabCheckKind {
    #[default]
    CommitStatus,
    Pipeline,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCheckMapping {
    pub check: String,
    /// Exact commit status `name` (for `commit_status`) or pipeline label/job identifier
    /// (for `pipeline`; use `"*"` to bind the commit's pipeline status itself).
    pub name: String,
    #[serde(default)]
    pub kind: GitLabCheckKind,
    /// Optional pipeline `source` constraint (e.g. `"merge_request_event"`, `"push"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabConfig {
    pub version: u32,
    pub adapter_id: String,
    pub connector_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub workstream_id: String,
    pub work_id: String,
    pub resource: String,
    /// HTTPS GitLab API v4 base URL (e.g. `https://gitlab.example/api/v4` or subpath `/gitlab/api/v4`).
    pub api_base_url: String,
    /// Numeric GitLab project ID pinned across every inspection.
    pub gitlab_project_id: u64,
    /// Full namespace path pinned against project renames/transfers (e.g. `group/sub/repo`).
    pub path_with_namespace: String,
    pub target_branch: String,
    /// Optional same-project merge request IID for external MR observation.
    pub merge_request_iid: Option<u64>,
    #[serde(default)]
    pub auth_scheme: GitLabAuthScheme,
    pub checks: Vec<GitLabCheckMapping>,
    pub report_directory: PathBuf,
    pub request_timeout_ms: u64,
    pub inspection_timeout_ms: u64,
    pub max_response_bytes: usize,
    pub max_total_response_bytes: usize,
    pub max_blob_bytes: usize,
    pub max_total_blob_bytes: usize,
    pub max_checks: usize,
    pub max_requests: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCheckObservation {
    pub check: String,
    pub kind: GitLabCheckKind,
    pub external_id: Option<u64>,
    pub outcome: VerificationOutcome,
}

/// External GitLab MR approval observation only; never grants AWR approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabApprovalObservation {
    pub approved: bool,
    pub approvals_count: u64,
    pub approvals_required: Option<u64>,
    pub approvals_left: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabMergeRequestObservation {
    pub iid: u64,
    pub head: String,
    pub base: Option<String>,
    pub state: String,
    pub merged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squash_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<GitLabApprovalObservation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabReport {
    pub version: u32,
    pub adapter_id: String,
    pub inspection_id: String,
    pub config_digest: String,
    pub binding_digest: String,
    pub observed_at_unix_ms: u64,
    pub gitlab_project_id: u64,
    pub source_revision: RevisionRef,
    pub source_artifacts: Vec<ArtifactObservation>,
    pub manifest_outcome: VerificationOutcome,
    pub checks: Vec<GitLabCheckObservation>,
    pub unsupported_required_checks: Vec<String>,
    pub merge_request: Option<GitLabMergeRequestObservation>,
    pub merge_request_stable: bool,
    pub target_revision: Option<RevisionRef>,
    pub target_artifacts: Vec<ArtifactObservation>,
    pub graph_contains_source: Option<bool>,
    pub target_stable: bool,
    pub target_precondition_matches: bool,
    pub integration_outcome: IntegrationOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_witness: Option<IntegrationContentWitness>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_checks: Vec<GitLabCheckObservation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabSnapshot {
    pub report: GitLabReport,
    pub report_artifact: ArtifactEntry,
    pub records: Vec<DeliveryEnvelope>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectionIndex {
    config_digest: String,
    binding_digest: String,
    report_sha256: String,
}

#[derive(Clone)]
pub struct GitLabAdapter {
    pub(super) config: GitLabConfig,
    pub(super) config_digest: String,
    api: Arc<dyn GitLabTransport>,
    gate: Arc<Semaphore>,
}

fn valid_namespace_path(path: &str) -> bool {
    if !text(path, 512) || path.contains(['\\', ':', '?', '#', ' ']) {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    parts.len() >= 2
        && parts.len() <= 20
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 100
                && *part != "."
                && *part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}

fn valid_gitlab_api_base(base: &Url) -> bool {
    if base.scheme() != "https"
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return false;
    }
    let trimmed = base.path().trim_end_matches('/');
    if !trimmed.ends_with("/api/v4") {
        return false;
    }
    let segments: Vec<&str> = trimmed.trim_start_matches('/').split('/').collect();
    segments.len() <= 8
        && segments
            .iter()
            .all(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
}

pub(super) fn sha(value: &Value) -> Result<String, GitLabError> {
    let s = value.as_str().ok_or(GitLabError::InvalidResponse)?;
    if !valid_git_sha1(s) {
        return Err(GitLabError::InvalidResponse);
    }
    Ok(s.to_owned())
}

fn optional_sha(value: &Value) -> Result<Option<String>, GitLabError> {
    if value.is_null() {
        return Ok(None);
    }
    sha(value).map(Some)
}

impl GitLabAdapter {
    /// Configuration is operator-owned. Opening an adapter makes no network request.
    pub fn open(
        config: GitLabConfig,
        credential: Option<Zeroizing<String>>,
    ) -> Result<Self, GitLabError> {
        let auth_scheme = config.auth_scheme;
        Self::from_transport(
            config,
            Arc::new(GitLabHttpsTransport::new(credential, auth_scheme)?),
        )
    }

    /// Trusted library injection for tests or managed transports; unavailable via HTTP/MCP.
    pub fn from_transport(
        mut config: GitLabConfig,
        api: Arc<dyn GitLabTransport>,
    ) -> Result<Self, GitLabError> {
        let base =
            Url::parse(&config.api_base_url).map_err(|_| GitLabError::InvalidConfiguration)?;
        if config.version != 1
            || !valid_gitlab_api_base(&base)
            || config.gitlab_project_id == 0
            || !valid_namespace_path(&config.path_with_namespace)
            || !valid_branch_name(&config.target_branch)
            || config.merge_request_iid == Some(0)
            || [
                &config.adapter_id,
                &config.connector_id,
                &config.tenant_id,
                &config.project_id,
                &config.workstream_id,
                &config.work_id,
            ]
            .iter()
            .any(|s| !text(s, 128))
            || config.workstream_id.parse::<awr_core::Id>().is_err()
            || !text(&config.resource, 1024)
            || !(100..=10000).contains(&config.request_timeout_ms)
            || !(config.request_timeout_ms..=60000).contains(&config.inspection_timeout_ms)
            || !(1024..=16 * 1024 * 1024).contains(&config.max_response_bytes)
            || !(config.max_response_bytes..=64 * 1024 * 1024)
                .contains(&config.max_total_response_bytes)
            || !(1..=8 * 1024 * 1024).contains(&config.max_blob_bytes)
            || !(config.max_blob_bytes..=32 * 1024 * 1024).contains(&config.max_total_blob_bytes)
            || !(1..=2000).contains(&config.max_checks)
            || !(1..=2048).contains(&config.max_requests)
            || config.checks.len() > 28
            || !config.report_directory.is_absolute()
        {
            return Err(GitLabError::InvalidConfiguration);
        }
        let mut keys = BTreeSet::new();
        let mut producers = BTreeSet::new();
        for c in &config.checks {
            if !text(&c.check, 128)
                || c.check == MANIFEST_CHECK
                || !text(&c.name, 128)
                || c.source.as_deref().is_some_and(|s| !text(s, 64))
                || !keys.insert(&c.check)
                || !producers.insert((c.kind as u8, c.name.as_str(), c.source.as_deref()))
            {
                return Err(GitLabError::InvalidConfiguration);
            }
        }
        config.api_base_url = base.as_str().trim_end_matches('/').into();
        config.report_directory = fs::canonicalize(&config.report_directory)
            .map_err(|_| GitLabError::InvalidConfiguration)?;
        if !config.report_directory.is_dir() {
            return Err(GitLabError::InvalidConfiguration);
        }
        let config_digest =
            digest(&serde_json::to_vec(&config).map_err(|_| GitLabError::InvalidConfiguration)?);
        Ok(Self {
            config,
            config_digest,
            api,
            gate: Arc::new(Semaphore::new(1)),
        })
    }

    pub fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            adapter_id: self.config.adapter_id.clone(),
            inspection: true,
            change_requests: self.config.merge_request_iid.is_some(),
            verification: true,
            integration_requests: false,
            integration_observations: true,
            notifications: false,
            polling: true,
        }
    }

    pub(super) fn validate_candidate(&self, c: &DeliveryCandidate) -> Result<(), GitLabError> {
        DeliveryRecord::Candidate(c.clone())
            .validate()
            .map_err(|_| GitLabError::BindingMismatch)?;
        let b = &c.binding;
        let reference = format!("refs/heads/{}", self.config.target_branch);
        if b.tenant_id.as_str() != self.config.tenant_id
            || b.project_id.as_str() != self.config.project_id
            || b.scope_id.as_str() != "main"
            || b.work_id.as_str() != self.config.work_id
            || b.workstream_id != self.config.workstream_id
            || b.target.resource != self.config.resource
            || b.target.reference.as_deref() != Some(&reference)
            || !b.source_revision.as_ref().is_some_and(|s| {
                s.resource == self.config.resource && s.format == RevisionFormat::GitSha1
            })
            || matches!(&b.target.precondition, TargetPrecondition::Exact(s) if s.format != RevisionFormat::GitSha1)
        {
            return Err(GitLabError::BindingMismatch);
        }
        Ok(())
    }

    async fn probe(
        &self,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<GitLabReport, GitLabError> {
        self.validate_candidate(c)?;
        let deadline = Instant::now() + Duration::from_millis(self.config.inspection_timeout_ms);
        let permit = tokio::time::timeout_at(deadline.into(), self.gate.clone().acquire_owned())
            .await
            .map_err(|_| GitLabError::TimedOut)?
            .map_err(|_| GitLabError::ProviderUnavailable)?;
        let adapter = self.clone();
        let candidate = c.clone();
        let inspection = inspection.to_owned();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Query::new(&adapter, deadline).observe(&candidate, &inspection)
        })
        .await
        .map_err(|_| GitLabError::ProviderUnavailable)?
    }

    pub async fn inspect(
        &self,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<GitLabSnapshot, GitLabError> {
        self.validate_candidate(c)?;
        if !text(inspection, 128) {
            return Err(GitLabError::BindingMismatch);
        }
        let index = self.inspection_index(inspection);
        if let Some(s) = self.cached(&index, c, inspection)? {
            return Ok(s);
        }
        let report = self.probe(c, inspection).await?;
        let bytes = serde_json::to_vec(&report).map_err(|_| GitLabError::ReportUnavailable)?;
        let report_sha256 = digest(&bytes);
        publish(
            &self
                .config
                .report_directory
                .join(format!("gitlab-report-{report_sha256}.json")),
            &bytes,
        )?;
        let pointer = InspectionIndex {
            config_digest: self.config_digest.clone(),
            binding_digest: c
                .binding
                .digest()
                .map_err(|_| GitLabError::BindingMismatch)?,
            report_sha256,
        };
        match publish(&index, &serde_json::to_vec(&pointer).unwrap()) {
            Ok(()) | Err(LocalGitError::ReportConflict) => self
                .cached(&index, c, inspection)?
                .ok_or(GitLabError::ReportUnavailable),
            Err(e) => Err(e.into()),
        }
    }

    pub fn report_bytes(&self, hash: &str) -> Result<Vec<u8>, GitLabError> {
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(GitLabError::ReportUnavailable);
        }
        let bytes = read_file(
            &self
                .config
                .report_directory
                .join(format!("gitlab-report-{hash}.json")),
        )?
        .ok_or(GitLabError::ReportUnavailable)?;
        if digest(&bytes) != hash {
            return Err(GitLabError::ReportConflict);
        }
        Ok(bytes)
    }

    pub(super) fn inspection_index(&self, inspection: &str) -> PathBuf {
        let key = digest(&serde_json::to_vec(&(&self.config.adapter_id, inspection)).unwrap());
        self.config
            .report_directory
            .join(format!("gitlab-inspection-{key}.json"))
    }

    fn cached(
        &self,
        index: &Path,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<Option<GitLabSnapshot>, GitLabError> {
        let Some(bytes) = read_file(index)? else {
            return Ok(None);
        };
        let pointer: InspectionIndex =
            serde_json::from_slice(&bytes).map_err(|_| GitLabError::ReportUnavailable)?;
        if pointer.config_digest != self.config_digest
            || pointer.binding_digest != c.binding.digest().unwrap()
        {
            return Err(GitLabError::ReportConflict);
        }
        let bytes = self.report_bytes(&pointer.report_sha256)?;
        let report: GitLabReport =
            serde_json::from_slice(&bytes).map_err(|_| GitLabError::ReportUnavailable)?;
        if report.version != 1
            || report.config_digest != self.config_digest
            || report.binding_digest != pointer.binding_digest
            || report.inspection_id != inspection
            || report.adapter_id != self.config.adapter_id
        {
            return Err(GitLabError::ReportConflict);
        }
        let artifact = ArtifactEntry {
            artifact_id: format!("gitlab-report-{}", pointer.report_sha256),
            sha256: pointer.report_sha256,
            byte_length: bytes.len().to_string(),
            locator: format!(
                "awr-gitlab-report:{}:{}",
                self.config.adapter_id,
                digest(&bytes)
            ),
        };
        let provenance = FactProvenance {
            source: FactSource::AdapterObservation,
            reference: artifact.locator.clone(),
            observed_at_unix_ms: Some(report.observed_at_unix_ms),
            recorded_at_unix_ms: report.observed_at_unix_ms,
        };
        let wrap = |record| DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record,
        };
        let verification = |check: String, outcome| {
            wrap(DeliveryRecord::Verification(VerificationRun {
                binding: c.binding.clone(),
                run_id: format!(
                    "gitlab-{}-{}",
                    digest(check.as_bytes()),
                    &artifact.sha256[..32]
                ),
                check,
                outcome,
                result_artifact: Some(artifact.clone()),
                provenance: provenance.clone(),
            }))
        };
        let mut records = vec![verification(
            MANIFEST_CHECK.into(),
            report.manifest_outcome.clone(),
        )];
        records.extend(
            report
                .checks
                .iter()
                .map(|check| verification(check.check.clone(), check.outcome.clone())),
        );
        if let Some(mr) = &report.merge_request {
            records.push(wrap(DeliveryRecord::ChangeRequest(ChangeRequest {
                binding: c.binding.clone(),
                provider: "gitlab".into(),
                resource_id: format!("{}:!{}", self.config.gitlab_project_id, mr.iid),
                locator: Some(artifact.locator.clone()),
                provenance: provenance.clone(),
            })));
        }
        let observation = IntegrationObservation {
            binding: c.binding.clone(),
            request_id: None,
            external_reference: format!(
                "gitlab-target:{}:{}",
                self.config.gitlab_project_id, self.config.target_branch
            ),
            outcome: report.integration_outcome.clone(),
            result_revision: report.target_revision.clone(),
            contains_manifest_digest: (report.integration_outcome == IntegrationOutcome::Applied)
                .then(|| c.binding.manifest_digest.clone()),
            provenance,
        };
        records.push(wrap(DeliveryRecord::IntegrationObservation(
            observation.clone(),
        )));
        if let Some(witness) = &report.content_witness {
            records.push(wrap(DeliveryRecord::IntegrationContentProof(
                IntegrationContentProof {
                    binding: observation.binding.clone(),
                    request_id: observation.request_id.clone(),
                    observation_reference: observation.external_reference.clone(),
                    result_revision: observation.result_revision.clone(),
                    witness: witness.clone(),
                    provenance: observation.provenance.clone(),
                },
            )));
        }
        for r in &records {
            r.validate().map_err(|_| GitLabError::ReportConflict)?;
        }
        Ok(Some(GitLabSnapshot {
            report,
            report_artifact: artifact,
            records,
        }))
    }

    fn snapshot_to_batch(snapshot: GitLabSnapshot) -> AdapterObservationBatch {
        AdapterObservationBatch {
            provider_id: "gitlab".into(),
            adapter_id: snapshot.report.adapter_id,
            inspection_id: snapshot.report.inspection_id,
            observed_at_unix_ms: snapshot.report.observed_at_unix_ms,
            report_artifact: snapshot.report_artifact,
            integration_outcome: snapshot.report.integration_outcome,
            content_witness: snapshot.report.content_witness,
            records: snapshot.records,
        }
    }
}

impl DeliveryAdapter for GitLabAdapter {
    fn provider_id(&self) -> &'static str {
        "gitlab"
    }

    fn capabilities(&self) -> AdapterCapabilities {
        GitLabAdapter::capabilities(self)
    }

    fn observe_candidate<'a>(
        &'a self,
        req: &'a AdapterInspectRequest,
    ) -> AdapterFuture<'a, AdapterObservationBatch> {
        Box::pin(async move {
            let snapshot = self
                .inspect(&req.candidate, &req.inspection_id)
                .await
                .map_err(DeliveryAdapterError::from)?;
            Ok(Self::snapshot_to_batch(snapshot))
        })
    }

    fn verify_integration_content<'a>(
        &'a self,
        req: &'a AdapterContentRequest,
    ) -> AdapterFuture<'a, IntegrationContentProof> {
        Box::pin(async move {
            let inspect_req = AdapterInspectRequest {
                candidate: req.candidate.clone(),
                inspection_id: req.inspection_id.clone(),
                trigger: None,
            };
            let batch = self.observe_candidate(&inspect_req).await?;
            extract_content_proof(&batch, req.expected_result_revision.as_ref())
        })
    }

    fn poll_on_demand_refresh<'a>(
        &'a self,
        req: &'a AdapterInspectRequest,
    ) -> AdapterFuture<'a, AdapterObservationBatch> {
        Box::pin(async move {
            if !text(&req.inspection_id, 128) {
                return Err(DeliveryAdapterError::BindingMismatch);
            }
            let existing = self.inspection_index(&req.inspection_id).exists();
            let effective_id = fresh_inspection_id(&req.inspection_id, req.trigger, existing);
            let snapshot = self
                .inspect(&req.candidate, &effective_id)
                .await
                .map_err(DeliveryAdapterError::from)?;
            Ok(Self::snapshot_to_batch(snapshot))
        })
    }

    fn observe_release<'a>(
        &'a self,
        req: &'a AdapterReleaseRequest,
    ) -> AdapterFuture<'a, Option<AdapterReleaseObservation>> {
        Box::pin(async move {
            let deadline =
                Instant::now() + Duration::from_millis(self.config.inspection_timeout_ms);
            let permit =
                tokio::time::timeout_at(deadline.into(), self.gate.clone().acquire_owned())
                    .await
                    .map_err(|_| DeliveryAdapterError::TimedOut)?
                    .map_err(|_| DeliveryAdapterError::ProviderUnavailable)?;
            let adapter = self.clone();
            let req = req.clone();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                Query::new(&adapter, deadline).observe_release(&req)
            })
            .await
            .map_err(|_| DeliveryAdapterError::ProviderUnavailable)?
        })
    }
}

pub(super) struct Query<'a> {
    pub(super) adapter: &'a GitLabAdapter,
    pub(super) deadline: Instant,
    requests: usize,
    remaining_blobs: usize,
    remaining_responses: usize,
    pub(super) trees: BTreeMap<String, (String, BTreeMap<String, TreeEntryLeaf>)>,
}

impl<'a> Query<'a> {
    fn new(adapter: &'a GitLabAdapter, deadline: Instant) -> Self {
        Self {
            adapter,
            deadline,
            requests: 0,
            remaining_blobs: adapter.config.max_total_blob_bytes,
            remaining_responses: adapter.config.max_total_response_bytes,
            trees: BTreeMap::new(),
        }
    }

    pub(super) fn get_with_meta(
        &mut self,
        tail: &[&str],
        query: &[(&str, String)],
    ) -> Result<(Option<Value>, Option<u32>), GitLabError> {
        if self.requests >= self.adapter.config.max_requests {
            return Err(GitLabError::OutputLimit);
        }
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(GitLabError::TimedOut)?;
        let project_id = self.adapter.config.gitlab_project_id.to_string();
        let mut url = Url::parse(&self.adapter.config.api_base_url).unwrap();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| GitLabError::InvalidConfiguration)?;
            segments
                .pop_if_empty()
                .extend(["projects", project_id.as_str()])
                .extend(tail);
        }
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v)));
        }
        self.requests += 1;
        let limit = self
            .adapter
            .config
            .max_response_bytes
            .min(self.remaining_responses);
        if limit == 0 {
            return Err(GitLabError::OutputLimit);
        }
        let GitLabResponse {
            status,
            body,
            next_page,
        } = self.adapter.api.get(
            &url,
            remaining.min(Duration::from_millis(
                self.adapter.config.request_timeout_ms,
            )),
            limit,
        )?;
        if Instant::now() >= self.deadline {
            return Err(GitLabError::TimedOut);
        }
        if body.len() > limit {
            return Err(GitLabError::OutputLimit);
        }
        self.remaining_responses -= body.len();
        match status {
            200 => {
                let parsed =
                    serde_json::from_slice(&body).map_err(|_| GitLabError::InvalidResponse)?;
                Ok((Some(parsed), next_page))
            }
            404 => Ok((None, None)),
            401 | 403 => Err(GitLabError::ProviderAuthorizationUnavailable),
            429 => Err(GitLabError::RateLimited),
            _ => Err(GitLabError::ProviderUnavailable),
        }
    }

    pub(super) fn get(
        &mut self,
        tail: &[&str],
        query: &[(&str, String)],
    ) -> Result<Option<Value>, GitLabError> {
        self.get_with_meta(tail, query).map(|(v, _)| v)
    }

    fn required(&mut self, tail: &[&str]) -> Result<Value, GitLabError> {
        self.get(tail, &[])?.ok_or(GitLabError::ProviderUnavailable)
    }

    pub(super) fn project(&mut self) -> Result<Value, GitLabError> {
        let project = self.required(&[])?;
        if project["id"].as_u64() != Some(self.adapter.config.gitlab_project_id)
            || !project["path_with_namespace"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&self.adapter.config.path_with_namespace))
        {
            return Err(GitLabError::BindingMismatch);
        }
        Ok(project)
    }

    fn revision(&self, value: String) -> RevisionRef {
        RevisionRef {
            resource: self.adapter.config.resource.clone(),
            format: RevisionFormat::GitSha1,
            value,
        }
    }

    fn target(&mut self) -> Result<Option<RevisionRef>, GitLabError> {
        let branch = self.adapter.config.target_branch.clone();
        let Some(target) = self.get(&["repository", "branches", &branch], &[])? else {
            return Ok(None);
        };
        if target["name"].as_str() != Some(branch.as_str()) {
            return Err(GitLabError::BindingMismatch);
        }
        Ok(Some(self.revision(sha(&target["commit"]["id"])?)))
    }

    pub(super) fn commit_parents(&mut self, revision: &str) -> Result<Vec<String>, GitLabError> {
        let commit = self.required(&["repository", "commits", revision])?;
        if sha(&commit["id"])? != revision {
            return Err(GitLabError::BindingMismatch);
        }
        let mut parents = Vec::new();
        if let Some(items) = commit["parent_ids"].as_array() {
            for parent in items {
                parents.push(sha(parent)?);
            }
        }
        Ok(parents)
    }

    fn merge_request(
        &mut self,
        source: &str,
    ) -> Result<Option<GitLabMergeRequestObservation>, GitLabError> {
        let Some(iid) = self.adapter.config.merge_request_iid else {
            return Ok(None);
        };
        let iid_str = iid.to_string();
        let mr = self.required(&["merge_requests", &iid_str])?;
        let head_sha = sha(&mr["sha"])?;
        if mr["iid"].as_u64() != Some(iid)
            || mr["project_id"].as_u64() != Some(self.adapter.config.gitlab_project_id)
            || mr["source_project_id"].as_u64() != Some(self.adapter.config.gitlab_project_id)
            || mr["target_project_id"].as_u64() != Some(self.adapter.config.gitlab_project_id)
            || mr["target_branch"].as_str() != Some(self.adapter.config.target_branch.as_str())
            || head_sha != source
        {
            return Err(GitLabError::BindingMismatch);
        }
        let state = match mr["state"].as_str() {
            Some(s @ ("opened" | "closed" | "merged" | "locked")) => s.to_owned(),
            _ => return Err(GitLabError::InvalidResponse),
        };
        let merged = state == "merged";
        let base = optional_sha(&mr["diff_refs"]["base_sha"])?;
        let merge_commit_sha = optional_sha(&mr["merge_commit_sha"])?;
        let squash_commit_sha = optional_sha(&mr["squash_commit_sha"])?;
        let approvals = self.merge_request_approvals(&iid_str, iid)?;
        Ok(Some(GitLabMergeRequestObservation {
            iid,
            head: head_sha,
            base,
            state,
            merged,
            merge_commit_sha,
            squash_commit_sha,
            approvals,
        }))
    }

    fn merge_request_approvals(
        &mut self,
        iid_str: &str,
        iid: u64,
    ) -> Result<Option<GitLabApprovalObservation>, GitLabError> {
        let Some(value) = self.get(&["merge_requests", iid_str, "approvals"], &[])? else {
            return Ok(None);
        };
        if value["iid"].as_u64().is_some_and(|v| v != iid)
            || value["project_id"]
                .as_u64()
                .is_some_and(|v| v != self.adapter.config.gitlab_project_id)
        {
            return Err(GitLabError::BindingMismatch);
        }
        let approved = value["approved"]
            .as_bool()
            .ok_or(GitLabError::InvalidResponse)?;
        let approvals_required = value["approvals_required"].as_u64();
        let approvals_left = value["approvals_left"].as_u64();
        let mut approvers = BTreeSet::new();
        if let Some(items) = value["approved_by"].as_array() {
            for entry in items {
                let user_id = entry["user"]["id"]
                    .as_u64()
                    .filter(|id| *id > 0)
                    .ok_or(GitLabError::InvalidResponse)?;
                approvers.insert(user_id);
            }
        }
        Ok(Some(GitLabApprovalObservation {
            approved,
            approvals_count: approvers.len() as u64,
            approvals_required,
            approvals_left,
        }))
    }

    fn artifact(
        &mut self,
        entry: &ArtifactEntry,
        leaves: &BTreeMap<String, TreeEntryLeaf>,
    ) -> Result<ArtifactObservation, GitLabError> {
        let mut result = ArtifactObservation {
            artifact_id: entry.artifact_id.clone(),
            state: ArtifactState::Unsupported,
            observed_sha256: None,
            observed_byte_length: None,
        };
        let Some(path) = entry
            .locator
            .strip_prefix("git-blob:")
            .filter(|p| valid_repo_path(p).is_some())
        else {
            return Ok(result);
        };
        let Some(leaf) = leaves.get(path) else {
            result.state = ArtifactState::Unavailable;
            return Ok(result);
        };
        if leaf.kind != "blob" || !matches!(leaf.mode.as_str(), "100644" | "100755") {
            return Ok(result);
        }
        let Some(blob) = self.get(&["repository", "blobs", &leaf.sha], &[])? else {
            result.state = ArtifactState::Unavailable;
            return Ok(result);
        };
        if sha(&blob["sha"])? != leaf.sha || blob["encoding"].as_str() != Some("base64") {
            return Err(GitLabError::InvalidResponse);
        }
        let size = blob["size"].as_u64().ok_or(GitLabError::InvalidResponse)?;
        if size > self.adapter.config.max_blob_bytes as u64 || size > self.remaining_blobs as u64 {
            result.state = ArtifactState::TooLarge;
            return Ok(result);
        }
        let encoded = blob["content"]
            .as_str()
            .ok_or(GitLabError::InvalidResponse)?;
        let encoded: Vec<u8> = encoded
            .bytes()
            .filter(|b| !matches!(b, b'\r' | b'\n'))
            .collect();
        if encoded.len() != (size as usize).div_ceil(3) * 4 {
            return Err(GitLabError::InvalidResponse);
        }
        let bytes = STANDARD
            .decode(&encoded)
            .map_err(|_| GitLabError::InvalidResponse)?;
        if bytes.len() as u64 != size {
            return Err(GitLabError::InvalidResponse);
        }
        self.remaining_blobs -= bytes.len();
        let hash = digest(&bytes);
        result.state = if hash == entry.sha256 && size.to_string() == entry.byte_length {
            ArtifactState::Passed
        } else {
            ArtifactState::Mismatch
        };
        result.observed_sha256 = Some(hash);
        result.observed_byte_length = Some(size.to_string());
        Ok(result)
    }

    fn artifacts(
        &mut self,
        c: &DeliveryCandidate,
        leaves: &BTreeMap<String, TreeEntryLeaf>,
    ) -> Result<Vec<ArtifactObservation>, GitLabError> {
        c.manifest
            .entries
            .iter()
            .map(|e| self.artifact(e, leaves))
            .collect()
    }

    fn status_outcome(status: Option<&str>, allow_failure: Option<bool>) -> VerificationOutcome {
        match status {
            Some("success") => VerificationOutcome::Passed,
            Some("failed" | "canceled") => {
                if allow_failure == Some(true) {
                    VerificationOutcome::Unknown
                } else {
                    VerificationOutcome::Failed
                }
            }
            Some(
                "running"
                | "pending"
                | "created"
                | "waiting_for_resource"
                | "preparing"
                | "scheduled",
            ) => VerificationOutcome::Running,
            _ => VerificationOutcome::Unknown,
        }
    }

    fn fetch_commit_statuses(
        &mut self,
        commit_sha: &str,
        missing_is_empty: bool,
    ) -> Result<Vec<Value>, GitLabError> {
        let mut statuses = Vec::new();
        let mut ids = BTreeSet::new();
        let mut page: u32 = 1;
        let max_pages = self.adapter.config.max_checks.div_ceil(100) as u32;
        while page <= max_pages {
            let (maybe_value, next_page) = self.get_with_meta(
                &["repository", "commits", commit_sha, "statuses"],
                &[("per_page", "100".into()), ("page", page.to_string())],
            )?;
            let Some(value) = maybe_value else {
                if missing_is_empty {
                    return Ok(Vec::new());
                }
                return Err(GitLabError::ProviderUnavailable);
            };
            let items = value.as_array().ok_or(GitLabError::InvalidResponse)?;
            if items.len() > 100 || statuses.len() + items.len() > self.adapter.config.max_checks {
                return Err(GitLabError::OutputLimit);
            }
            for item in items {
                let id = item["id"]
                    .as_u64()
                    .filter(|i| *i > 0)
                    .ok_or(GitLabError::InvalidResponse)?;
                // Stale or mismatched commit SHA on a status entry is rejected immediately.
                if !ids.insert(id) || sha(&item["sha"])? != commit_sha {
                    return Err(GitLabError::InvalidResponse);
                }
                statuses.push(item.clone());
            }
            match next_page {
                Some(next) if next == page + 1 => page = next,
                Some(_) => return Err(GitLabError::InvalidResponse),
                None if items.len() == 100 => page += 1,
                None => break,
            }
        }
        Ok(statuses)
    }

    fn fetch_pipelines(
        &mut self,
        commit_sha: &str,
        missing_is_empty: bool,
    ) -> Result<Vec<Value>, GitLabError> {
        let mut pipelines = Vec::new();
        let mut ids = BTreeSet::new();
        let mut page: u32 = 1;
        let max_pages = self.adapter.config.max_checks.div_ceil(100) as u32;
        while page <= max_pages {
            let (maybe_value, next_page) = self.get_with_meta(
                &["pipelines"],
                &[
                    ("sha", commit_sha.to_owned()),
                    ("order_by", "id".into()),
                    ("sort", "desc".into()),
                    ("per_page", "100".into()),
                    ("page", page.to_string()),
                ],
            )?;
            let Some(value) = maybe_value else {
                if missing_is_empty {
                    return Ok(Vec::new());
                }
                return Err(GitLabError::ProviderUnavailable);
            };
            let items = value.as_array().ok_or(GitLabError::InvalidResponse)?;
            if items.len() > 100 || pipelines.len() + items.len() > self.adapter.config.max_checks {
                return Err(GitLabError::OutputLimit);
            }
            for item in items {
                let id = item["id"]
                    .as_u64()
                    .filter(|i| *i > 0)
                    .ok_or(GitLabError::InvalidResponse)?;
                if !ids.insert(id) || sha(&item["sha"])? != commit_sha {
                    return Err(GitLabError::InvalidResponse);
                }
                if item["project_id"]
                    .as_u64()
                    .is_some_and(|p| p != self.adapter.config.gitlab_project_id)
                {
                    return Err(GitLabError::BindingMismatch);
                }
                pipelines.push(item.clone());
            }
            match next_page {
                Some(next) if next == page + 1 => page = next,
                Some(_) => return Err(GitLabError::InvalidResponse),
                None if items.len() == 100 => page += 1,
                None => break,
            }
        }
        Ok(pipelines)
    }

    fn checks(
        &mut self,
        c: &DeliveryCandidate,
        commit_sha: &str,
    ) -> Result<Vec<GitLabCheckObservation>, GitLabError> {
        self.checks_inner(c, commit_sha, false)
    }

    pub(super) fn checks_on_revision(
        &mut self,
        c: &DeliveryCandidate,
        commit_sha: &str,
    ) -> Result<Vec<GitLabCheckObservation>, GitLabError> {
        self.checks_inner(c, commit_sha, true)
    }

    fn checks_inner(
        &mut self,
        c: &DeliveryCandidate,
        commit_sha: &str,
        missing_is_unknown: bool,
    ) -> Result<Vec<GitLabCheckObservation>, GitLabError> {
        let mappings: Vec<_> = self
            .adapter
            .config
            .checks
            .iter()
            .filter(|m| c.binding.required_checks.contains(&m.check))
            .cloned()
            .collect();
        if mappings.is_empty() {
            return Ok(Vec::new());
        }
        let needs_statuses = mappings
            .iter()
            .any(|m| m.kind == GitLabCheckKind::CommitStatus);
        let needs_pipelines = mappings.iter().any(|m| m.kind == GitLabCheckKind::Pipeline);
        let statuses = if needs_statuses {
            self.fetch_commit_statuses(commit_sha, missing_is_unknown)?
        } else {
            Vec::new()
        };
        let pipelines = if needs_pipelines {
            self.fetch_pipelines(commit_sha, missing_is_unknown)?
        } else {
            Vec::new()
        };

        let mut results = Vec::with_capacity(mappings.len());
        for mapping in mappings {
            match mapping.kind {
                GitLabCheckKind::CommitStatus => {
                    let matching: Vec<_> = statuses
                        .iter()
                        .filter(|s| s["name"].as_str() == Some(mapping.name.as_str()))
                        .collect();
                    let mut observed = GitLabCheckObservation {
                        check: mapping.check,
                        kind: GitLabCheckKind::CommitStatus,
                        external_id: None,
                        outcome: VerificationOutcome::Unknown,
                    };
                    if matching.len() == 1 {
                        let status = matching[0];
                        observed.external_id = status["id"].as_u64();
                        observed.outcome = Self::status_outcome(
                            status["status"].as_str(),
                            status["allow_failure"].as_bool(),
                        );
                    }
                    results.push(observed);
                }
                GitLabCheckKind::Pipeline => {
                    let matching: Vec<_> = pipelines
                        .iter()
                        .filter(|p| {
                            mapping
                                .source
                                .as_deref()
                                .is_none_or(|src| p["source"].as_str() == Some(src))
                        })
                        .collect();
                    let mut observed = GitLabCheckObservation {
                        check: mapping.check,
                        kind: GitLabCheckKind::Pipeline,
                        external_id: None,
                        outcome: VerificationOutcome::Unknown,
                    };
                    if let Some(latest) = matching
                        .iter()
                        .max_by_key(|p| p["id"].as_u64().unwrap_or(0))
                    {
                        let id = latest["id"].as_u64().unwrap();
                        observed.external_id = Some(id);
                        // Re-observe the exact pipeline by ID to reject mid-inspection drift.
                        if let Some(current) = self.get(&["pipelines", &id.to_string()], &[])?
                            && current["id"].as_u64() == Some(id)
                            && sha(&current["sha"])? == commit_sha
                            && current["status"] == latest["status"]
                        {
                            if mapping.name == "*" {
                                observed.outcome =
                                    Self::status_outcome(current["status"].as_str(), None);
                            } else if let Some(jobs_val) = self.get(
                                &["pipelines", &id.to_string(), "jobs"],
                                &[("per_page", "100".into())],
                            )? {
                                let jobs =
                                    jobs_val.as_array().ok_or(GitLabError::InvalidResponse)?;
                                let matched_jobs: Vec<_> = jobs
                                    .iter()
                                    .filter(|j| j["name"].as_str() == Some(mapping.name.as_str()))
                                    .collect();
                                if matched_jobs.len() == 1 {
                                    let job = matched_jobs[0];
                                    if sha(&job["commit"]["id"])? != commit_sha {
                                        return Err(GitLabError::InvalidResponse);
                                    }
                                    observed.external_id = job["id"].as_u64().or(Some(id));
                                    observed.outcome = Self::status_outcome(
                                        job["status"].as_str(),
                                        job["allow_failure"].as_bool(),
                                    );
                                }
                            }
                        }
                    }
                    results.push(observed);
                }
            }
        }
        Ok(results)
    }

    fn observe(
        &mut self,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<GitLabReport, GitLabError> {
        self.project()?;
        let source = c.binding.source_revision.as_ref().unwrap();
        let merge_request = self.merge_request(&source.value)?;
        let _source_parents = self.commit_parents(&source.value)?;
        let (source_tree_sha, source_leaves) = self.collect_complete_tree(&source.value)?;
        let source_artifacts = self.artifacts(c, &source_leaves)?;
        let manifest_outcome = if source_artifacts
            .iter()
            .all(|a| a.state == ArtifactState::Passed)
        {
            VerificationOutcome::Passed
        } else if source_artifacts
            .iter()
            .any(|a| a.state == ArtifactState::Mismatch)
        {
            VerificationOutcome::Failed
        } else {
            VerificationOutcome::Unknown
        };
        let mut checks = self.checks(c, &source.value)?;
        let target = self.target()?;
        let contains = if let Some(target_rev) = &target {
            Some(self.contains(&source.value, &target_rev.value)?)
        } else {
            None
        };
        let (mut content_witness, target_checks) = self.content_witness(
            c,
            &source_tree_sha,
            &source_leaves,
            target.as_ref(),
            contains,
        )?;
        let witness_has_content = !matches!(
            content_witness,
            IntegrationContentWitness::Unavailable { .. }
        );
        let target_artifacts = if (contains == Some(true) || witness_has_content)
            && manifest_outcome == VerificationOutcome::Passed
        {
            let target_sha = &target.as_ref().unwrap().value;
            let (_, target_leaves) = self.collect_complete_tree(target_sha)?;
            self.artifacts(c, &target_leaves)?
        } else {
            Vec::new()
        };
        let target_manifest_passed = !target_artifacts.is_empty()
            && target_artifacts
                .iter()
                .all(|a| a.state == ArtifactState::Passed);
        if let IntegrationContentWitness::EquivalentMovedTargetDiff {
            target_checks_verified,
            ..
        } = &mut content_witness
            && !target_manifest_passed
        {
            *target_checks_verified = false;
        }
        let usable_content = match &content_witness {
            IntegrationContentWitness::Unavailable { .. } => false,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_checks_verified,
                ..
            } => c.binding.required_checks.is_empty() || *target_checks_verified,
            _ => true,
        };
        let merge_request_stable = merge_request == self.merge_request(&source.value)?;
        self.project()?;
        let target_stable = target == self.target()?;
        if !target_stable || !merge_request_stable {
            content_witness = IntegrationContentWitness::Unavailable {
                reason: ContentProofUnavailableReason::TargetUnstable,
            };
        }
        let manifest_outcome = if merge_request_stable {
            manifest_outcome
        } else {
            VerificationOutcome::Unknown
        };
        if !merge_request_stable {
            for check in &mut checks {
                check.outcome = VerificationOutcome::Unknown;
            }
        }
        let integration_outcome = if !target_stable || !merge_request_stable {
            IntegrationOutcome::Unknown
        } else if usable_content
            && manifest_outcome == VerificationOutcome::Passed
            && target_manifest_passed
        {
            IntegrationOutcome::Applied
        } else if target.is_none() || contains == Some(false) {
            IntegrationOutcome::Pending
        } else {
            IntegrationOutcome::Unknown
        };
        let precondition = match &c.binding.target.precondition {
            TargetPrecondition::Missing => target.is_none(),
            TargetPrecondition::Exact(e) => target.as_ref() == Some(e),
        };
        let report = GitLabReport {
            version: 1,
            adapter_id: self.adapter.config.adapter_id.clone(),
            inspection_id: inspection.into(),
            config_digest: self.adapter.config_digest.clone(),
            binding_digest: c.binding.digest().unwrap(),
            observed_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| GitLabError::ProviderUnavailable)?
                .as_millis() as u64,
            gitlab_project_id: self.adapter.config.gitlab_project_id,
            source_revision: source.clone(),
            source_artifacts,
            manifest_outcome,
            checks,
            unsupported_required_checks: c
                .binding
                .required_checks
                .iter()
                .filter(|s| {
                    s.as_str() != MANIFEST_CHECK
                        && !self.adapter.config.checks.iter().any(|m| &m.check == *s)
                })
                .cloned()
                .collect(),
            merge_request,
            merge_request_stable,
            target_revision: target,
            target_artifacts,
            graph_contains_source: contains,
            target_stable,
            target_precondition_matches: precondition,
            integration_outcome,
            content_witness: Some(content_witness),
            target_checks,
        };
        if serde_json::to_vec(&report)
            .map_err(|_| GitLabError::ReportUnavailable)?
            .len()
            > REPORT_LIMIT
        {
            return Err(GitLabError::OutputLimit);
        }
        Ok(report)
    }
}
