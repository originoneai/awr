//! Optional Gitea / Forgejo REST API v1 observations translated into provider-neutral
//! delivery facts. Produces immutable observations and content proofs only; never grants
//! approval or completion.

use super::{
    LocalGitError, REPORT_LIMIT, digest,
    gitea_http::{GiteaHttpsTransport, GiteaTransport},
    local_git::{ArtifactObservation, ArtifactState},
    publish, read_file, text,
    trait_adapter::{
        AdapterContentRequest, AdapterFuture, AdapterInspectRequest, AdapterObservationBatch,
        AdapterReleaseObservation, AdapterReleaseRequest, DeliveryAdapter, DeliveryAdapterError,
        extract_content_proof, fresh_inspection_id,
    },
    tree_proof::{valid_branch_name, valid_git_sha1, valid_repo_path},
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

#[path = "gitea_content.rs"]
mod content;

pub const MANIFEST_CHECK: &str = "gitea.manifest";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GiteaError {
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

impl From<LocalGitError> for GiteaError {
    fn from(e: LocalGitError) -> Self {
        match e {
            LocalGitError::ReportConflict => Self::ReportConflict,
            LocalGitError::OutputLimit => Self::OutputLimit,
            _ => Self::ReportUnavailable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiteaCheckMapping {
    pub check: String,
    /// Exact Gitea / Forgejo commit status `context` string.
    pub context: String,
    /// Optional numeric status creator ID to bind the check producer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_id: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiteaConfig {
    pub version: u32,
    pub adapter_id: String,
    pub connector_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub workstream_id: String,
    pub work_id: String,
    pub resource: String,
    /// HTTPS Gitea / Forgejo API v1 base URL (e.g. `https://gitea.example/api/v1` or subpath `/git/api/v1`).
    pub api_base_url: String,
    pub repository_id: u64,
    pub owner: String,
    pub repository: String,
    pub target_branch: String,
    /// Optional same-repository PR index for external PR observation.
    pub pull_number: Option<u64>,
    pub checks: Vec<GiteaCheckMapping>,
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
pub struct GiteaCheckObservation {
    pub check: String,
    pub creator_id: Option<u64>,
    pub status_id: Option<u64>,
    pub outcome: VerificationOutcome,
}

/// External Gitea / Forgejo PR review observation only; never grants AWR approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiteaReviewSummary {
    pub approved: bool,
    pub approvals_count: u64,
    pub changes_requested_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiteaPullObservation {
    pub number: u64,
    pub head: String,
    pub base: String,
    pub closed: bool,
    pub merged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<GiteaReviewSummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiteaReport {
    pub version: u32,
    pub adapter_id: String,
    pub inspection_id: String,
    pub config_digest: String,
    pub binding_digest: String,
    pub observed_at_unix_ms: u64,
    pub repository_id: u64,
    pub source_revision: RevisionRef,
    pub source_artifacts: Vec<ArtifactObservation>,
    pub manifest_outcome: VerificationOutcome,
    pub checks: Vec<GiteaCheckObservation>,
    pub unsupported_required_checks: Vec<String>,
    pub pull: Option<GiteaPullObservation>,
    pub pull_stable: bool,
    pub target_revision: Option<RevisionRef>,
    pub target_artifacts: Vec<ArtifactObservation>,
    pub graph_contains_source: Option<bool>,
    pub target_stable: bool,
    pub target_precondition_matches: bool,
    pub integration_outcome: IntegrationOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_witness: Option<IntegrationContentWitness>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_checks: Vec<GiteaCheckObservation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiteaSnapshot {
    pub report: GiteaReport,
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
pub struct GiteaAdapter {
    pub(super) config: GiteaConfig,
    pub(super) config_digest: String,
    api: Arc<dyn GiteaTransport>,
    gate: Arc<Semaphore>,
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn valid_gitea_api_base(base: &Url) -> bool {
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
    if !trimmed.ends_with("/api/v1") {
        return false;
    }
    let segments: Vec<&str> = trimmed.trim_start_matches('/').split('/').collect();
    segments.len() <= 8
        && segments
            .iter()
            .all(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
}

pub(super) fn sha(value: &Value) -> Result<String, GiteaError> {
    let s = value.as_str().ok_or(GiteaError::InvalidResponse)?;
    if !valid_git_sha1(s) {
        return Err(GiteaError::InvalidResponse);
    }
    Ok(s.to_owned())
}

fn optional_sha(value: &Value) -> Result<Option<String>, GiteaError> {
    if value.is_null() {
        return Ok(None);
    }
    sha(value).map(Some)
}

impl GiteaAdapter {
    /// Configuration is operator-owned. Opening an adapter makes no network request.
    pub fn open(
        config: GiteaConfig,
        credential: Option<Zeroizing<String>>,
    ) -> Result<Self, GiteaError> {
        Self::from_transport(config, Arc::new(GiteaHttpsTransport::new(credential)?))
    }

    /// Trusted library injection for synthetic fixtures or managed transports.
    pub fn from_transport(
        mut config: GiteaConfig,
        api: Arc<dyn GiteaTransport>,
    ) -> Result<Self, GiteaError> {
        let base =
            Url::parse(&config.api_base_url).map_err(|_| GiteaError::InvalidConfiguration)?;
        if config.version != 1
            || !valid_gitea_api_base(&base)
            || config.repository_id == 0
            || !identifier(&config.owner)
            || !identifier(&config.repository)
            || !valid_branch_name(&config.target_branch)
            || config.pull_number == Some(0)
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
            return Err(GiteaError::InvalidConfiguration);
        }
        let mut keys = BTreeSet::new();
        let mut producers = BTreeSet::new();
        for c in &config.checks {
            if !text(&c.check, 128)
                || c.check == MANIFEST_CHECK
                || !text(&c.context, 128)
                || c.creator_id == Some(0)
                || !keys.insert(&c.check)
                || !producers.insert((c.context.as_str(), c.creator_id))
            {
                return Err(GiteaError::InvalidConfiguration);
            }
        }
        config.api_base_url = base.as_str().trim_end_matches('/').into();
        config.report_directory = fs::canonicalize(&config.report_directory)
            .map_err(|_| GiteaError::InvalidConfiguration)?;
        if !config.report_directory.is_dir() {
            return Err(GiteaError::InvalidConfiguration);
        }
        let config_digest =
            digest(&serde_json::to_vec(&config).map_err(|_| GiteaError::InvalidConfiguration)?);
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
            change_requests: self.config.pull_number.is_some(),
            verification: true,
            integration_requests: false,
            integration_observations: true,
            notifications: false,
            polling: true,
        }
    }

    pub(super) fn validate_candidate(&self, c: &DeliveryCandidate) -> Result<(), GiteaError> {
        DeliveryRecord::Candidate(c.clone())
            .validate()
            .map_err(|_| GiteaError::BindingMismatch)?;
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
            return Err(GiteaError::BindingMismatch);
        }
        Ok(())
    }

    async fn probe(
        &self,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<GiteaReport, GiteaError> {
        self.validate_candidate(c)?;
        let deadline = Instant::now() + Duration::from_millis(self.config.inspection_timeout_ms);
        let permit = tokio::time::timeout_at(deadline.into(), self.gate.clone().acquire_owned())
            .await
            .map_err(|_| GiteaError::TimedOut)?
            .map_err(|_| GiteaError::ProviderUnavailable)?;
        let adapter = self.clone();
        let candidate = c.clone();
        let inspection = inspection.to_owned();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Query::new(&adapter, deadline).observe(&candidate, &inspection)
        })
        .await
        .map_err(|_| GiteaError::ProviderUnavailable)?
    }

    pub async fn inspect(
        &self,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<GiteaSnapshot, GiteaError> {
        self.validate_candidate(c)?;
        if !text(inspection, 128) {
            return Err(GiteaError::BindingMismatch);
        }
        let index = self.inspection_index(inspection);
        if let Some(s) = self.cached(&index, c, inspection)? {
            return Ok(s);
        }
        let report = self.probe(c, inspection).await?;
        let bytes = serde_json::to_vec(&report).map_err(|_| GiteaError::ReportUnavailable)?;
        let report_sha256 = digest(&bytes);
        publish(
            &self
                .config
                .report_directory
                .join(format!("gitea-report-{report_sha256}.json")),
            &bytes,
        )?;
        let pointer = InspectionIndex {
            config_digest: self.config_digest.clone(),
            binding_digest: c
                .binding
                .digest()
                .map_err(|_| GiteaError::BindingMismatch)?,
            report_sha256,
        };
        match publish(&index, &serde_json::to_vec(&pointer).unwrap()) {
            Ok(()) | Err(LocalGitError::ReportConflict) => self
                .cached(&index, c, inspection)?
                .ok_or(GiteaError::ReportUnavailable),
            Err(e) => Err(e.into()),
        }
    }

    pub fn report_bytes(&self, hash: &str) -> Result<Vec<u8>, GiteaError> {
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(GiteaError::ReportUnavailable);
        }
        let bytes = read_file(
            &self
                .config
                .report_directory
                .join(format!("gitea-report-{hash}.json")),
        )?
        .ok_or(GiteaError::ReportUnavailable)?;
        if digest(&bytes) != hash {
            return Err(GiteaError::ReportConflict);
        }
        Ok(bytes)
    }

    pub(super) fn inspection_index(&self, inspection: &str) -> PathBuf {
        let key = digest(&serde_json::to_vec(&(&self.config.adapter_id, inspection)).unwrap());
        self.config
            .report_directory
            .join(format!("gitea-inspection-{key}.json"))
    }

    fn cached(
        &self,
        index: &Path,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<Option<GiteaSnapshot>, GiteaError> {
        let Some(bytes) = read_file(index)? else {
            return Ok(None);
        };
        let pointer: InspectionIndex =
            serde_json::from_slice(&bytes).map_err(|_| GiteaError::ReportUnavailable)?;
        if pointer.config_digest != self.config_digest
            || pointer.binding_digest != c.binding.digest().unwrap()
        {
            return Err(GiteaError::ReportConflict);
        }
        let bytes = self.report_bytes(&pointer.report_sha256)?;
        let report: GiteaReport =
            serde_json::from_slice(&bytes).map_err(|_| GiteaError::ReportUnavailable)?;
        if report.version != 1
            || report.config_digest != self.config_digest
            || report.binding_digest != pointer.binding_digest
            || report.inspection_id != inspection
            || report.adapter_id != self.config.adapter_id
        {
            return Err(GiteaError::ReportConflict);
        }
        let artifact = ArtifactEntry {
            artifact_id: format!("gitea-report-{}", pointer.report_sha256),
            sha256: pointer.report_sha256,
            byte_length: bytes.len().to_string(),
            locator: format!(
                "awr-gitea-report:{}:{}",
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
                    "gitea-{}-{}",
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
        if let Some(pull) = &report.pull {
            records.push(wrap(DeliveryRecord::ChangeRequest(ChangeRequest {
                binding: c.binding.clone(),
                provider: "gitea".into(),
                resource_id: format!("{}:{}", self.config.repository_id, pull.number),
                locator: Some(artifact.locator.clone()),
                provenance: provenance.clone(),
            })));
        }
        let observation = IntegrationObservation {
            binding: c.binding.clone(),
            request_id: None,
            external_reference: format!(
                "gitea-target:{}:{}",
                self.config.repository_id, self.config.target_branch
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
            r.validate().map_err(|_| GiteaError::ReportConflict)?;
        }
        Ok(Some(GiteaSnapshot {
            report,
            report_artifact: artifact,
            records,
        }))
    }

    fn snapshot_to_batch(snapshot: GiteaSnapshot) -> AdapterObservationBatch {
        AdapterObservationBatch {
            provider_id: "gitea".into(),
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

impl DeliveryAdapter for GiteaAdapter {
    fn provider_id(&self) -> &'static str {
        "gitea"
    }

    fn capabilities(&self) -> AdapterCapabilities {
        GiteaAdapter::capabilities(self)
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
    pub(super) adapter: &'a GiteaAdapter,
    pub(super) deadline: Instant,
    requests: usize,
    remaining_blobs: usize,
    remaining_responses: usize,
    trees: BTreeMap<String, Value>,
}

impl<'a> Query<'a> {
    fn new(adapter: &'a GiteaAdapter, deadline: Instant) -> Self {
        Self {
            adapter,
            deadline,
            requests: 0,
            remaining_blobs: adapter.config.max_total_blob_bytes,
            remaining_responses: adapter.config.max_total_response_bytes,
            trees: BTreeMap::new(),
        }
    }

    pub(super) fn get(
        &mut self,
        tail: &[&str],
        query: &[(&str, String)],
    ) -> Result<Option<Value>, GiteaError> {
        if self.requests >= self.adapter.config.max_requests {
            return Err(GiteaError::OutputLimit);
        }
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(GiteaError::TimedOut)?;
        let mut url = Url::parse(&self.adapter.config.api_base_url).unwrap();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| GiteaError::InvalidConfiguration)?;
            segments
                .pop_if_empty()
                .extend([
                    "repos",
                    &self.adapter.config.owner,
                    &self.adapter.config.repository,
                ])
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
            return Err(GiteaError::OutputLimit);
        }
        let response = self.adapter.api.get(
            &url,
            remaining.min(Duration::from_millis(
                self.adapter.config.request_timeout_ms,
            )),
            limit,
        )?;
        if Instant::now() >= self.deadline {
            return Err(GiteaError::TimedOut);
        }
        if response.body.len() > limit {
            return Err(GiteaError::OutputLimit);
        }
        self.remaining_responses -= response.body.len();
        match response.status {
            200 => serde_json::from_slice(&response.body)
                .map(Some)
                .map_err(|_| GiteaError::InvalidResponse),
            404 => Ok(None),
            401 | 403 => Err(GiteaError::ProviderAuthorizationUnavailable),
            429 => Err(GiteaError::RateLimited),
            _ => Err(GiteaError::ProviderUnavailable),
        }
    }

    pub(super) fn required(&mut self, tail: &[&str]) -> Result<Value, GiteaError> {
        self.get(tail, &[])?.ok_or(GiteaError::ProviderUnavailable)
    }

    pub(super) fn repository(&mut self) -> Result<Value, GiteaError> {
        let repo = self.required(&[])?;
        if repo["id"].as_u64() != Some(self.adapter.config.repository_id)
            || !repo["full_name"].as_str().is_some_and(|s| {
                s.eq_ignore_ascii_case(&format!(
                    "{}/{}",
                    self.adapter.config.owner, self.adapter.config.repository
                ))
            })
        {
            return Err(GiteaError::BindingMismatch);
        }
        Ok(repo)
    }

    fn revision(&self, value: String) -> RevisionRef {
        RevisionRef {
            resource: self.adapter.config.resource.clone(),
            format: RevisionFormat::GitSha1,
            value,
        }
    }

    fn target(&mut self) -> Result<Option<RevisionRef>, GiteaError> {
        let branch = self.adapter.config.target_branch.clone();
        let Some(target) = self.get(&["branches", &branch], &[])? else {
            return Ok(None);
        };
        if target["name"].as_str() != Some(branch.as_str()) {
            return Err(GiteaError::BindingMismatch);
        }
        let commit_sha = sha(&target["commit"]["id"])?;
        Ok(Some(self.revision(commit_sha)))
    }

    pub(super) fn commit(&mut self, revision: &str) -> Result<String, GiteaError> {
        self.commit_with_parents(revision).map(|(tree, _)| tree)
    }

    pub(super) fn commit_with_parents(
        &mut self,
        revision: &str,
    ) -> Result<(String, Vec<String>), GiteaError> {
        let commit = self.required(&["git", "commits", revision])?;
        if sha(&commit["sha"])? != revision {
            return Err(GiteaError::BindingMismatch);
        }
        // Gitea / Forgejo returns `commit.tree.sha`; also support top-level `tree.sha`.
        let tree_val = if !commit["commit"]["tree"]["sha"].is_null() {
            &commit["commit"]["tree"]["sha"]
        } else {
            &commit["tree"]["sha"]
        };
        let tree = sha(tree_val)?;
        let mut parents = Vec::new();
        if let Some(items) = commit["parents"].as_array() {
            for parent in items {
                parents.push(sha(&parent["sha"])?);
            }
        }
        Ok((tree, parents))
    }

    fn pull(&mut self, source: &str) -> Result<Option<GiteaPullObservation>, GiteaError> {
        let Some(number) = self.adapter.config.pull_number else {
            return Ok(None);
        };
        let num_str = number.to_string();
        let pull = self.required(&["pulls", &num_str])?;
        if pull["number"].as_u64() != Some(number)
            || pull["head"]["repo"]["id"].as_u64() != Some(self.adapter.config.repository_id)
            || pull["base"]["repo"]["id"].as_u64() != Some(self.adapter.config.repository_id)
            || pull["base"]["ref"].as_str() != Some(self.adapter.config.target_branch.as_str())
            || sha(&pull["head"]["sha"])? != source
        {
            return Err(GiteaError::BindingMismatch);
        }
        let closed = match pull["state"].as_str() {
            Some("open") => false,
            Some("closed") => true,
            _ => return Err(GiteaError::InvalidResponse),
        };
        let merged = pull["merged"]
            .as_bool()
            .ok_or(GiteaError::InvalidResponse)?;
        let merge_commit_sha = optional_sha(&pull["merge_commit_sha"])?;
        let reviews = self.pull_reviews(&num_str, source)?;
        Ok(Some(GiteaPullObservation {
            number,
            head: source.into(),
            base: sha(&pull["base"]["sha"])?,
            closed,
            merged,
            merge_commit_sha,
            reviews,
        }))
    }

    fn pull_reviews(
        &mut self,
        num_str: &str,
        source: &str,
    ) -> Result<Option<GiteaReviewSummary>, GiteaError> {
        let Some(value) = self.get(
            &["pulls", num_str, "reviews"],
            &[("limit", "50".into()), ("page", "1".into())],
        )?
        else {
            return Ok(None);
        };
        let items = value.as_array().ok_or(GiteaError::InvalidResponse)?;
        // Track the latest non-stale, non-dismissed review state per user on the exact source commit.
        let mut latest_by_user: BTreeMap<u64, (u64, String)> = BTreeMap::new();
        for review in items {
            let id = review["id"]
                .as_u64()
                .filter(|v| *v > 0)
                .ok_or(GiteaError::InvalidResponse)?;
            if review["stale"].as_bool() == Some(true)
                || review["dismissed"].as_bool() == Some(true)
            {
                continue;
            }
            if let Some(commit_id) = review["commit_id"].as_str()
                && commit_id != source
            {
                continue;
            }
            let Some(user_id) = review["user"]["id"].as_u64().filter(|v| *v > 0) else {
                continue;
            };
            let Some(state) = review["state"].as_str() else {
                continue;
            };
            if !matches!(state, "APPROVED" | "REQUEST_CHANGES") {
                continue;
            }
            match latest_by_user.get(&user_id) {
                Some((prev_id, _)) if *prev_id >= id => {}
                _ => {
                    latest_by_user.insert(user_id, (id, state.to_owned()));
                }
            }
        }
        let approvals_count = latest_by_user
            .values()
            .filter(|(_, s)| s == "APPROVED")
            .count() as u64;
        let changes_requested_count = latest_by_user
            .values()
            .filter(|(_, s)| s == "REQUEST_CHANGES")
            .count() as u64;
        Ok(Some(GiteaReviewSummary {
            approved: approvals_count > 0 && changes_requested_count == 0,
            approvals_count,
            changes_requested_count,
        }))
    }

    pub(super) fn tree(&mut self, id: &str) -> Result<Value, GiteaError> {
        if let Some(tree) = self.trees.get(id) {
            return Ok(tree.clone());
        }
        let tree = self.required(&["git", "trees", id])?;
        if sha(&tree["sha"])? != id || tree["truncated"] != false || !tree["tree"].is_array() {
            return Err(GiteaError::InvalidResponse);
        }
        self.trees.insert(id.into(), tree.clone());
        Ok(tree)
    }

    fn artifact(
        &mut self,
        entry: &ArtifactEntry,
        root: &str,
    ) -> Result<ArtifactObservation, GiteaError> {
        let mut result = ArtifactObservation {
            artifact_id: entry.artifact_id.clone(),
            state: ArtifactState::Unsupported,
            observed_sha256: None,
            observed_byte_length: None,
        };
        let Some(parts) = entry
            .locator
            .strip_prefix("git-blob:")
            .and_then(valid_repo_path)
        else {
            return Ok(result);
        };
        let mut id = root.to_owned();
        for (index, part) in parts.iter().enumerate() {
            let tree = self.tree(&id)?;
            let entries: Vec<_> = tree["tree"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["path"] == *part)
                .collect();
            if entries.is_empty() {
                result.state = ArtifactState::Unavailable;
                return Ok(result);
            }
            if entries.len() != 1 {
                return Err(GiteaError::InvalidResponse);
            }
            let item = entries[0];
            id = sha(&item["sha"])?;
            if index + 1 < parts.len() {
                if item["type"] != "tree" || item["mode"] != "040000" {
                    return Ok(result);
                }
                continue;
            }
            if item["type"] != "blob" || !matches!(item["mode"].as_str(), Some("100644" | "100755"))
            {
                return Ok(result);
            }
            let size = item["size"].as_u64().ok_or(GiteaError::InvalidResponse)?;
            if size > self.adapter.config.max_blob_bytes as u64
                || size > self.remaining_blobs as u64
            {
                result.state = ArtifactState::TooLarge;
                return Ok(result);
            }
            let Some(blob) = self.get(&["git", "blobs", &id], &[])? else {
                result.state = ArtifactState::Unavailable;
                return Ok(result);
            };
            if sha(&blob["sha"])? != id
                || blob["size"].as_u64() != Some(size)
                || blob["encoding"] != "base64"
            {
                return Err(GiteaError::InvalidResponse);
            }
            let encoded = blob["content"]
                .as_str()
                .ok_or(GiteaError::InvalidResponse)?;
            let encoded: Vec<u8> = encoded
                .bytes()
                .filter(|b| !matches!(b, b'\r' | b'\n'))
                .collect();
            if encoded.len() != (size as usize).div_ceil(3) * 4 {
                return Err(GiteaError::InvalidResponse);
            }
            let bytes = STANDARD
                .decode(&encoded)
                .map_err(|_| GiteaError::InvalidResponse)?;
            if bytes.len() as u64 != size {
                return Err(GiteaError::InvalidResponse);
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
        }
        Ok(result)
    }

    fn artifacts(
        &mut self,
        c: &DeliveryCandidate,
        root: &str,
    ) -> Result<Vec<ArtifactObservation>, GiteaError> {
        c.manifest
            .entries
            .iter()
            .map(|e| self.artifact(e, root))
            .collect()
    }

    fn status_outcome(status: Option<&str>) -> VerificationOutcome {
        match status {
            Some("success") => VerificationOutcome::Passed,
            Some("failure" | "error") => VerificationOutcome::Failed,
            Some("pending") => VerificationOutcome::Running,
            _ => VerificationOutcome::Unknown,
        }
    }

    fn fetch_combined_statuses(
        &mut self,
        commit_sha: &str,
        missing_is_unknown: bool,
    ) -> Result<Option<Vec<Value>>, GiteaError> {
        let Some(combined) = self.get(&["commits", commit_sha, "status"], &[])? else {
            return if missing_is_unknown {
                Ok(None)
            } else {
                Err(GiteaError::ProviderUnavailable)
            };
        };
        // Reject stale or mismatched commit SHA immediately.
        if sha(&combined["sha"])? != commit_sha {
            return Err(GiteaError::InvalidResponse);
        }
        let total = combined["total_count"]
            .as_u64()
            .ok_or(GiteaError::InvalidResponse)?;
        if total > self.adapter.config.max_checks as u64 {
            return Err(GiteaError::OutputLimit);
        }
        let statuses = combined["statuses"]
            .as_array()
            .ok_or(GiteaError::InvalidResponse)?;
        if statuses.len() as u64 != total {
            return Err(GiteaError::InvalidResponse);
        }
        let mut ids = BTreeSet::new();
        for item in statuses {
            let id = item["id"]
                .as_u64()
                .filter(|v| *v > 0)
                .ok_or(GiteaError::InvalidResponse)?;
            if !ids.insert(id) {
                return Err(GiteaError::InvalidResponse);
            }
        }
        Ok(Some(statuses.clone()))
    }

    fn checks(
        &mut self,
        c: &DeliveryCandidate,
        source: &str,
    ) -> Result<Vec<GiteaCheckObservation>, GiteaError> {
        self.checks_inner(c, source, false)
    }

    pub(super) fn checks_on_revision(
        &mut self,
        c: &DeliveryCandidate,
        revision: &str,
    ) -> Result<Vec<GiteaCheckObservation>, GiteaError> {
        self.checks_inner(c, revision, true)
    }

    fn checks_inner(
        &mut self,
        c: &DeliveryCandidate,
        commit_sha: &str,
        missing_is_unknown: bool,
    ) -> Result<Vec<GiteaCheckObservation>, GiteaError> {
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
        let Some(first) = self.fetch_combined_statuses(commit_sha, missing_is_unknown)? else {
            return Ok(mappings
                .into_iter()
                .map(|m| GiteaCheckObservation {
                    check: m.check,
                    creator_id: m.creator_id,
                    status_id: None,
                    outcome: VerificationOutcome::Unknown,
                })
                .collect());
        };
        // Re-observe combined status to prevent mid-inspection status drift.
        let Some(second) = self.fetch_combined_statuses(commit_sha, missing_is_unknown)? else {
            return Ok(mappings
                .into_iter()
                .map(|m| GiteaCheckObservation {
                    check: m.check,
                    creator_id: m.creator_id,
                    status_id: None,
                    outcome: VerificationOutcome::Unknown,
                })
                .collect());
        };

        let mut results = Vec::with_capacity(mappings.len());
        for mapping in mappings {
            let m1: Vec<&Value> = first
                .iter()
                .filter(|s| {
                    s["context"].as_str() == Some(mapping.context.as_str())
                        && mapping
                            .creator_id
                            .is_none_or(|cid| s["creator"]["id"].as_u64() == Some(cid))
                })
                .collect();
            let m2: Vec<&Value> = second
                .iter()
                .filter(|s| {
                    s["context"].as_str() == Some(mapping.context.as_str())
                        && mapping
                            .creator_id
                            .is_none_or(|cid| s["creator"]["id"].as_u64() == Some(cid))
                })
                .collect();
            let mut observed = GiteaCheckObservation {
                check: mapping.check,
                creator_id: mapping.creator_id,
                status_id: None,
                outcome: VerificationOutcome::Unknown,
            };
            if m1.len() == 1 && m2.len() == 1 {
                let s1 = m1[0];
                let s2 = m2[0];
                observed.status_id = s1["id"].as_u64();
                if s1["id"] == s2["id"]
                    && s1["status"] == s2["status"]
                    && s1["context"] == s2["context"]
                    && s1["creator"]["id"] == s2["creator"]["id"]
                {
                    observed.outcome = Self::status_outcome(s2["status"].as_str());
                }
            }
            results.push(observed);
        }
        Ok(results)
    }

    fn observe(
        &mut self,
        c: &DeliveryCandidate,
        inspection: &str,
    ) -> Result<GiteaReport, GiteaError> {
        self.repository()?;
        let source = c.binding.source_revision.as_ref().unwrap();
        let pull = self.pull(&source.value)?;
        let root = self.commit(&source.value)?;
        let source_artifacts = self.artifacts(c, &root)?;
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
        let (mut content_witness, target_checks) =
            self.content_witness(c, &root, target.as_ref(), contains)?;
        let witness_has_content = !matches!(
            content_witness,
            IntegrationContentWitness::Unavailable { .. }
        );
        let target_artifacts = if (contains == Some(true) || witness_has_content)
            && manifest_outcome == VerificationOutcome::Passed
        {
            let target_root = self.commit(&target.as_ref().unwrap().value)?;
            self.artifacts(c, &target_root)?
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
        let pull_stable = pull == self.pull(&source.value)?;
        self.repository()?;
        let target_stable = target == self.target()?;
        if !target_stable || !pull_stable {
            content_witness = IntegrationContentWitness::Unavailable {
                reason: ContentProofUnavailableReason::TargetUnstable,
            };
        }
        let manifest_outcome = if pull_stable {
            manifest_outcome
        } else {
            VerificationOutcome::Unknown
        };
        if !pull_stable {
            for check in &mut checks {
                check.outcome = VerificationOutcome::Unknown;
            }
        }
        let integration_outcome = if !target_stable || !pull_stable {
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
        let report = GiteaReport {
            version: 1,
            adapter_id: self.adapter.config.adapter_id.clone(),
            inspection_id: inspection.into(),
            config_digest: self.adapter.config_digest.clone(),
            binding_digest: c.binding.digest().unwrap(),
            observed_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| GiteaError::ProviderUnavailable)?
                .as_millis() as u64,
            repository_id: self.adapter.config.repository_id,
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
            pull,
            pull_stable,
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
            .map_err(|_| GiteaError::ReportUnavailable)?
            .len()
            > REPORT_LIMIT
        {
            return Err(GiteaError::OutputLimit);
        }
        Ok(report)
    }
}
