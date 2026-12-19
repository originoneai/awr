//! Opt-in fast-forward effects. Recovery observes the original request only.
use super::{
    LocalGitAdapter, LocalGitConfig, LocalGitError, LocalGitReport, REPORT_LIMIT, digest,
    domain_error, git_process::GitCancelHandle, publish, publish_once, read_file, text,
};
use awr_team::delivery::*;
use awr_team_pg::{
    ConfirmDeliveryIntegration, DeliveryIntegrationPermit, DeliveryReadSet, DeliveryScheduleQuery,
    DeliverySyncStore, DispatchDeliveryIntegration, IngestDeliveryFacts, ReserveDeliveryInspection,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc, time::Duration};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalGitIntegrationConfig {
    pub enabled: bool,
    pub repository: LocalGitConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalGitIntegrationPollRequest {
    /// Retry this ID for the same immutable observation; use a new ID to requery.
    pub request_id: String,
    pub integration_id: String,
    /// Current admission, distinct from the original candidate's historical set.
    pub read_set: DeliveryReadSet,
    pub connector_version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalGitAttemptOutcome {
    NotStarted { diagnostic: LocalGitError },
    Exited { code: i32 },
    Uncertain { diagnostic: LocalGitError },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalGitIntegrationReport {
    pub version: u32,
    pub config_digest: String,
    pub candidate_digest: String,
    pub request_digest: String,
    pub integration_id: String,
    pub inspection_id: String,
    pub attempt_recorded: bool,
    pub command_outcome: Option<LocalGitAttemptOutcome>,
    pub observation: Option<LocalGitReport>,
    pub diagnostic: Option<LocalGitError>,
    pub outcome: IntegrationOutcome,
    pub observed_at_unix_ms: u64,
    /// Explicitly absent in legacy reports; never reconstructed from a flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_witness: Option<IntegrationContentWitness>,
    /// Bounded offending diff paths when merge-time write-scope preflight rejected the candidate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_scope_paths: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalGitIntegrationSnapshot {
    pub report: LocalGitIntegrationReport,
    pub report_artifact: ArtifactEntry,
    pub records: Vec<DeliveryEnvelope>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    version: u32,
    config_digest: String,
    candidate: DeliveryCandidate,
    request: IntegrationRequest,
    read_set: DeliveryReadSet,
    connector_version: String,
    eligibility_digest: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scope_paths: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandResult {
    request_digest: String,
    outcome: LocalGitAttemptOutcome,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    out_of_scope_paths: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct PreflightFailure {
    diagnostic: LocalGitError,
    out_of_scope_paths: Vec<String>,
}

impl From<LocalGitError> for PreflightFailure {
    fn from(diagnostic: LocalGitError) -> Self {
        Self {
            diagnostic,
            out_of_scope_paths: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportIndex {
    request_digest: String,
    report_sha256: String,
}

fn bytes(value: &impl Serialize) -> Result<Vec<u8>, LocalGitError> {
    let encoded = serde_json::to_vec(value).map_err(|_| LocalGitError::ReportUnavailable)?;
    if encoded.len() > REPORT_LIMIT {
        return Err(LocalGitError::OutputLimit);
    }
    Ok(encoded)
}

pub struct LocalGitIntegrator {
    observer: LocalGitAdapter,
    scope_paths: Vec<String>,
}

impl LocalGitIntegrator {
    /// Opt-in mechanical support alone grants no AWR authority.
    pub async fn open(config: LocalGitIntegrationConfig) -> Result<Self, LocalGitError> {
        if !config.enabled {
            return Err(LocalGitError::InvalidConfiguration);
        }
        Ok(Self {
            observer: LocalGitAdapter::open(config.repository).await?,
            scope_paths: Vec::new(),
        })
    }

    /// Enforce merge-time `git diff-tree` and symlink (`120000`) scope rechecks
    /// against `scope_paths` during `preflight` before any ref update runs.
    pub fn with_scope_paths(mut self, scope_paths: Vec<String>) -> Self {
        self.scope_paths = scope_paths;
        self
    }

    pub fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            integration_requests: true,
            ..self.observer.capabilities()
        }
    }

    fn paths(&self, id: &str) -> (PathBuf, PathBuf) {
        let config = &self.observer.config;
        let key =
            digest(&serde_json::to_vec(&(&config.tenant_id, &config.project_id, id)).unwrap());
        (
            config
                .report_directory
                .join(format!("integration-{key}-attempt.json")),
            config
                .report_directory
                .join(format!("integration-{key}-result.json")),
        )
    }

    fn validate(&self, attempt: &Attempt) -> Result<(), LocalGitError> {
        self.observer.validate_candidate(&attempt.candidate)?;
        DeliveryRecord::IntegrationRequest(attempt.request.clone())
            .validate_against(&attempt.candidate.binding)
            .map_err(|_| LocalGitError::BindingMismatch)?;
        let config = &self.observer.config;
        if attempt.version != 1
            || attempt.config_digest != self.observer.config_digest
            || attempt.read_set.work_id != config.work_id
            || attempt.read_set.workstream_id.to_string() != config.workstream_id
            || attempt.read_set.contract_hash != attempt.candidate.binding.contract_hash
        {
            return Err(LocalGitError::BindingMismatch);
        }
        Ok(())
    }

    async fn original(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        id: &str,
    ) -> Result<(Attempt, Value), LocalGitError> {
        let config = &self.observer.config;
        let view = store
            .inspect_integration(
                &config.tenant_id,
                &config.project_id,
                credential,
                &config.work_id,
                id,
            )
            .await
            .map_err(domain_error)?;
        if view["connector_id"] != config.connector_id {
            return Err(LocalGitError::BindingMismatch);
        }
        let scope_paths: Vec<String> = match view.get("scope_paths") {
            Some(value) if !value.is_null() => serde_json::from_value(value.clone())
                .map_err(|_| LocalGitError::InvalidStoreResponse)?,
            _ => Vec::new(),
        };
        let attempt = Attempt {
            version: 1,
            config_digest: self.observer.config_digest.clone(),
            candidate: serde_json::from_value(view["candidate"].clone())
                .map_err(|_| LocalGitError::InvalidStoreResponse)?,
            request: serde_json::from_value(view["integration_request"].clone())
                .map_err(|_| LocalGitError::InvalidStoreResponse)?,
            read_set: serde_json::from_value(view["original_read_set"].clone())
                .map_err(|_| LocalGitError::InvalidStoreResponse)?,
            connector_version: view["connector_version"]
                .as_str()
                .ok_or(LocalGitError::InvalidStoreResponse)?
                .into(),
            eligibility_digest: view["eligibility_digest"]
                .as_str()
                .ok_or(LocalGitError::InvalidStoreResponse)?
                .into(),
            scope_paths,
        };
        self.validate(&attempt)?;
        if attempt.request.request_id.as_str() != id {
            return Err(LocalGitError::InvalidStoreResponse);
        }
        Ok((attempt, view))
    }

    /// Obtain the first dispatch's sealed capability from the actual store.
    /// Replays can only observe; a public receipt is never an execution input.
    pub async fn execute(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        request: DispatchDeliveryIntegration,
    ) -> Result<LocalGitIntegrationSnapshot, LocalGitError> {
        self.execute_with_scope_paths(store, credential, request, &[])
            .await
    }

    /// Execute a dispatched integration while enforcing per-intent allowed write scopes.
    pub async fn execute_with_scope_paths(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        request: DispatchDeliveryIntegration,
        allowed_scope_paths: &[String],
    ) -> Result<LocalGitIntegrationSnapshot, LocalGitError> {
        let (original, _) = self
            .original(store, credential, &request.integration_id)
            .await?;
        if original.request.operation != IntegrationOperation::FastForward
            || request.read_set.work_id != self.observer.config.work_id
            || request.read_set.workstream_id.to_string() != self.observer.config.workstream_id
        {
            return Err(LocalGitError::BindingMismatch);
        }
        let inspection = format!("dispatch:{}", digest(request.request_id.as_bytes()));
        let dispatch = store
            .dispatch_integration(
                &self.observer.config.tenant_id,
                &self.observer.config.project_id,
                credential,
                request,
            )
            .await
            .map_err(domain_error)?;
        match dispatch.permit {
            Some(permit) => {
                self.execute_permit_with_scope_paths(
                    store,
                    credential,
                    permit,
                    &inspection,
                    allowed_scope_paths,
                )
                .await
            }
            None => self.query_attempt(&original, &inspection).await,
        }
    }

    /// Consumes the unique non-deserializable capability. Persist the marker
    /// before preflight/command so a cancelled future cannot initiate a retry.
    pub async fn execute_permit(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        permit: DeliveryIntegrationPermit,
        inspection_id: &str,
    ) -> Result<LocalGitIntegrationSnapshot, LocalGitError> {
        self.execute_permit_with_scope_paths(store, credential, permit, inspection_id, &[])
            .await
    }

    async fn execute_permit_with_scope_paths(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        permit: DeliveryIntegrationPermit,
        inspection_id: &str,
        allowed_scope_paths: &[String],
    ) -> Result<LocalGitIntegrationSnapshot, LocalGitError> {
        let attempt = Attempt {
            version: 1,
            config_digest: self.observer.config_digest.clone(),
            candidate: permit.candidate().clone(),
            request: permit.request().clone(),
            read_set: permit.read_set().clone(),
            connector_version: permit.connector_version().into(),
            eligibility_digest: permit.eligibility_digest().into(),
            scope_paths: permit.scope_paths().to_vec(),
        };
        self.validate(&attempt)?;
        if permit.connector_id() != self.observer.config.connector_id || !text(inspection_id, 128) {
            return Err(LocalGitError::BindingMismatch);
        }
        self.directories()?;
        let (marker, result) = self.paths(attempt.request.request_id.as_str());
        let encoded = bytes(&attempt)?;
        if publish_once(&marker, &encoded)? {
            let config = &self.observer.config;
            let cancel = GitCancelHandle::new();
            let cancel_cb = Arc::clone(&cancel);
            let mut effective_watch_scopes: Vec<String> = allowed_scope_paths.to_vec();
            for path in &self.scope_paths {
                if !effective_watch_scopes.contains(path) {
                    effective_watch_scopes.push(path.clone());
                }
            }
            let freeze_watch_res = store
                .watch_integration_freeze(
                    &config.tenant_id,
                    &config.project_id,
                    &permit,
                    &effective_watch_scopes,
                    Arc::new(move || cancel_cb.cancel()),
                )
                .await;
            let admission: Result<awr_team_pg::WriteFreezeWatchGuard, PreflightFailure> = async {
                let watch =
                    freeze_watch_res.map_err(|e| PreflightFailure::from(domain_error(e)))?;
                self.preflight(&attempt, allowed_scope_paths).await?;
                store
                    .recheck_integration(&config.tenant_id, &config.project_id, credential, &permit)
                    .await
                    .map_err(|e| {
                        if matches!(e, awr_team_pg::PgError::ProjectNotAvailable) {
                            eprintln!(
                                "{}",
                                json!({
                                    "service": "awr-local-git-integrator",
                                    "tenant_id": config.tenant_id,
                                    "project_id": config.project_id,
                                    "work_id": config.work_id,
                                    "integration_id": attempt.request.request_id.as_str(),
                                    "event": "integration_blocked_by_freeze",
                                    "stage": "recheck",
                                })
                            );
                        }
                        PreflightFailure::from(domain_error(e))
                    })?;
                if cancel.is_cancelled() {
                    eprintln!(
                        "{}",
                        json!({
                            "service": "awr-local-git-integrator",
                            "tenant_id": config.tenant_id,
                            "project_id": config.project_id,
                            "work_id": config.work_id,
                            "integration_id": attempt.request.request_id.as_str(),
                            "event": "integration_blocked_by_freeze",
                            "stage": "before_exec",
                        })
                    );
                    return Err(PreflightFailure::from(
                        LocalGitError::AuthorizationUnavailable,
                    ));
                }
                Ok(watch)
            }
            .await;
            let (outcome, out_of_scope_paths) = match admission {
                Err(failure) => (
                    LocalGitAttemptOutcome::NotStarted {
                        diagnostic: failure.diagnostic,
                    },
                    failure.out_of_scope_paths,
                ),
                Ok(_freeze_watch) => {
                    let source = attempt
                        .candidate
                        .binding
                        .source_revision
                        .as_ref()
                        .ok_or(LocalGitError::BindingMismatch)?;
                    let old = match &attempt.candidate.binding.target.precondition {
                        TargetPrecondition::Exact(revision) => revision.value.clone(),
                        TargetPrecondition::Missing => "0".repeat(source.value.len()),
                    };
                    // Fixed CAS of this named ref only. No push, helpers, working
                    // tree edits, merge/squash/rebase, caller shell or hooks.
                    let outcome = match self
                        .observer
                        .git
                        .run_cancellable(
                            &[
                                "update-ref",
                                "--no-deref",
                                &config.target_reference,
                                &source.value,
                                &old,
                            ],
                            4096,
                            &cancel,
                        )
                        .await
                    {
                        Ok(output) => LocalGitAttemptOutcome::Exited { code: output.code },
                        Err(diagnostic) => {
                            if cancel.is_cancelled() {
                                eprintln!(
                                    "{}",
                                    json!({
                                        "service": "awr-local-git-integrator",
                                        "tenant_id": config.tenant_id,
                                        "project_id": config.project_id,
                                        "work_id": config.work_id,
                                        "integration_id": attempt.request.request_id.as_str(),
                                        "event": "integration_blocked_by_freeze",
                                        "stage": "in_flight_cancelled",
                                    })
                                );
                            }
                            LocalGitAttemptOutcome::Uncertain { diagnostic }
                        }
                    };
                    (outcome, Vec::new())
                }
            };
            publish(
                &result,
                &bytes(&CommandResult {
                    request_digest: digest(&encoded),
                    outcome,
                    out_of_scope_paths,
                })?,
            )?;
        }
        self.query_attempt(&attempt, inspection_id).await
    }

    fn directories(&self) -> Result<(), LocalGitError> {
        for path in [
            &self.observer.config.repository,
            &self.observer.config.report_directory,
        ] {
            if fs::canonicalize(path).map_err(|_| LocalGitError::RepositoryUnavailable)? != *path
                || !fs::symlink_metadata(path)
                    .map_err(|_| LocalGitError::RepositoryUnavailable)?
                    .is_dir()
            {
                return Err(LocalGitError::RepositoryUnavailable);
            }
        }
        Ok(())
    }

    async fn preflight(
        &self,
        attempt: &Attempt,
        allowed_scope_paths: &[String],
    ) -> Result<(), PreflightFailure> {
        if attempt.request.operation != IntegrationOperation::FastForward
            || attempt
                .candidate
                .binding
                .source_revision
                .as_ref()
                .is_none_or(|s| s.format != self.observer.format)
            || matches!(&attempt.candidate.binding.target.precondition,
                TargetPrecondition::Exact(r) if r.format != self.observer.format)
        {
            return Err(LocalGitError::BindingMismatch.into());
        }
        // The configured total budget must cover both source and target bytes;
        // otherwise an effect could be launched that its recovery cannot verify.
        let total = attempt
            .candidate
            .manifest
            .entries
            .iter()
            .try_fold(0usize, |sum, entry| {
                entry
                    .byte_length
                    .parse::<usize>()
                    .ok()
                    .and_then(|size| sum.checked_add(size))
            })
            .ok_or(LocalGitError::OutputLimit)?;
        if total > self.observer.config.max_total_blob_bytes / 2 {
            return Err(LocalGitError::OutputLimit.into());
        }
        let report = tokio::time::timeout(
            Duration::from_millis(self.observer.config.inspection_timeout_ms),
            self.observer.observe(
                &attempt.candidate,
                "integration-preflight",
                attempt.candidate.binding.digest().unwrap(),
            ),
        )
        .await
        .map_err(|_| LocalGitError::TimedOut)??;
        if report.manifest_outcome != VerificationOutcome::Passed
            || !report.target_stable
            || !report.target_precondition_matches
        {
            return Err(LocalGitError::PreconditionsChanged.into());
        }
        if let Some(target) = &report.target_revision {
            let source = attempt.candidate.binding.source_revision.as_ref().unwrap();
            if self
                .observer
                .git
                .run(
                    &["merge-base", "--is-ancestor", &target.value, &source.value],
                    4096,
                )
                .await?
                .code
                != 0
            {
                return Err(LocalGitError::PreconditionsChanged.into());
            }
        }
        let source = attempt
            .candidate
            .binding
            .source_revision
            .as_ref()
            .ok_or(LocalGitError::BindingMismatch)?;
        let base_rev = report.target_revision.as_ref().map(|r| r.value.as_str());
        for scope_list in [
            attempt.scope_paths.as_slice(),
            allowed_scope_paths,
            self.scope_paths.as_slice(),
        ] {
            if !scope_list.is_empty() {
                verify_actual_diff_with_git_detailed(
                    &self.observer.git,
                    base_rev,
                    &source.value,
                    scope_list,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Read-only recovery from the actual original intent, including historical
    /// candidates. It never asks the store for a new lease or executable permit.
    pub async fn query(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        integration_id: &str,
        inspection_id: &str,
    ) -> Result<LocalGitIntegrationSnapshot, LocalGitError> {
        let (attempt, view) = self.original(store, credential, integration_id).await?;
        if view["dispatched_at"].is_null() {
            return Err(LocalGitError::PreconditionsChanged);
        }
        self.query_attempt(&attempt, inspection_id).await
    }

    async fn query_attempt(
        &self,
        attempt: &Attempt,
        inspection_id: &str,
    ) -> Result<LocalGitIntegrationSnapshot, LocalGitError> {
        if !text(inspection_id, 128) {
            return Err(LocalGitError::BindingMismatch);
        }
        self.directories()?;
        let request_digest = digest(&bytes(attempt)?);
        let index = self.report_index(attempt, inspection_id);
        if let Some(snapshot) = self.cached(&index, attempt, inspection_id, &request_digest)? {
            return Ok(snapshot);
        }
        let report = self.probe_attempt(attempt, inspection_id).await?;
        self.publish_probe(attempt, report, inspection_id)
    }

    fn report_index(&self, attempt: &Attempt, inspection_id: &str) -> PathBuf {
        let key = digest(
            &serde_json::to_vec(&(
                attempt.request.request_id.as_str(),
                inspection_id,
                &self.observer.config.adapter_id,
            ))
            .unwrap(),
        );
        self.observer
            .config
            .report_directory
            .join(format!("integration-inspection-{key}.json"))
    }

    /// Fresh bounded reads without publishing an observation or effect marker.
    async fn probe_attempt(
        &self,
        attempt: &Attempt,
        inspection_id: &str,
    ) -> Result<LocalGitIntegrationReport, LocalGitError> {
        self.directories()?;
        let encoded = bytes(attempt)?;
        let request_digest = digest(&encoded);
        let (marker, result) = self.paths(attempt.request.request_id.as_str());
        let recorded = read_file(&marker)?;
        if recorded.as_ref().is_some_and(|b| *b != encoded) {
            return Err(LocalGitError::ReportConflict);
        }
        let (outcome, out_of_scope_paths) = match read_file(&result)? {
            Some(encoded) => {
                let result: CommandResult = serde_json::from_slice(&encoded)
                    .map_err(|_| LocalGitError::ReportUnavailable)?;
                if recorded.is_none() || result.request_digest != request_digest {
                    return Err(LocalGitError::ReportConflict);
                }
                (Some(result.outcome), result.out_of_scope_paths)
            }
            None => (None, Vec::new()),
        };
        let observation = tokio::time::timeout(
            Duration::from_millis(self.observer.config.inspection_timeout_ms),
            self.observer.observe(
                &attempt.candidate,
                inspection_id,
                attempt.candidate.binding.digest().unwrap(),
            ),
        )
        .await
        .map_err(|_| LocalGitError::TimedOut)
        .and_then(|r| r);
        let (observed, diagnostic) = match observation {
            Ok(report) => (Some(report), None),
            Err(error) => (None, Some(error)),
        };
        let terminal = if observed
            .as_ref()
            .is_some_and(|r| r.integration_outcome == IntegrationOutcome::Applied)
        {
            IntegrationOutcome::Applied
        } else if observed.as_ref().is_some_and(|r| r.target_stable)
            && matches!(outcome, Some(LocalGitAttemptOutcome::NotStarted { .. }))
        {
            IntegrationOutcome::Rejected
        } else {
            // Missing/unchanged target, a failed process or an absent report do
            // not establish no effect. Keep the durable target guard unresolved.
            IntegrationOutcome::Unknown
        };
        let content_witness = Some(
            observed
                .as_ref()
                .and_then(|r| r.content_witness.clone())
                .unwrap_or(IntegrationContentWitness::Unavailable {
                    reason: ContentProofUnavailableReason::NotObserved,
                }),
        );
        Ok(LocalGitIntegrationReport {
            version: 1,
            config_digest: self.observer.config_digest.clone(),
            candidate_digest: attempt.candidate.binding.digest().unwrap(),
            request_digest: request_digest.clone(),
            integration_id: attempt.request.request_id.as_str().into(),
            inspection_id: inspection_id.into(),
            attempt_recorded: recorded.is_some(),
            command_outcome: outcome,
            observed_at_unix_ms: observed
                .as_ref()
                .map(|r| r.observed_at_unix_ms)
                .unwrap_or_else(now_ms),
            observation: observed,
            diagnostic,
            outcome: terminal,
            content_witness,
            out_of_scope_paths,
        })
    }

    fn publish_probe(
        &self,
        attempt: &Attempt,
        mut report: LocalGitIntegrationReport,
        inspection_id: &str,
    ) -> Result<LocalGitIntegrationSnapshot, LocalGitError> {
        if !text(inspection_id, 128) {
            return Err(LocalGitError::BindingMismatch);
        }
        report.inspection_id = inspection_id.into();
        if let Some(observation) = &mut report.observation {
            observation.inspection_id = inspection_id.into();
        }
        let request_digest = digest(&bytes(attempt)?);
        let index = self.report_index(attempt, inspection_id);
        let encoded = bytes(&report)?;
        let report_sha256 = digest(&encoded);
        publish(
            &self
                .observer
                .config
                .report_directory
                .join(format!("integration-report-{report_sha256}.json")),
            &encoded,
        )?;
        match publish(
            &index,
            &bytes(&ReportIndex {
                request_digest: request_digest.clone(),
                report_sha256,
            })?,
        ) {
            Ok(()) | Err(LocalGitError::ReportConflict) => self
                .cached(&index, attempt, inspection_id, &request_digest)?
                .ok_or(LocalGitError::ReportUnavailable),
            Err(error) => Err(error),
        }
    }

    pub fn report_bytes(&self, sha256: &str) -> Result<Vec<u8>, LocalGitError> {
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(LocalGitError::ReportUnavailable);
        }
        let encoded = read_file(
            &self
                .observer
                .config
                .report_directory
                .join(format!("integration-report-{sha256}.json")),
        )?
        .ok_or(LocalGitError::ReportUnavailable)?;
        if digest(&encoded) != sha256 {
            return Err(LocalGitError::ReportConflict);
        }
        Ok(encoded)
    }

    fn cached(
        &self,
        path: &std::path::Path,
        attempt: &Attempt,
        inspection_id: &str,
        request_digest: &str,
    ) -> Result<Option<LocalGitIntegrationSnapshot>, LocalGitError> {
        let Some(encoded) = read_file(path)? else {
            return Ok(None);
        };
        let index: ReportIndex =
            serde_json::from_slice(&encoded).map_err(|_| LocalGitError::ReportUnavailable)?;
        if index.request_digest != request_digest {
            return Err(LocalGitError::ReportConflict);
        }
        let encoded = self.report_bytes(&index.report_sha256)?;
        let report: LocalGitIntegrationReport =
            serde_json::from_slice(&encoded).map_err(|_| LocalGitError::ReportUnavailable)?;
        if report.version != 1
            || report.request_digest != request_digest
            || report.config_digest != self.observer.config_digest
            || report.candidate_digest != attempt.candidate.binding.digest().unwrap()
            || report.integration_id != attempt.request.request_id.as_str()
            || report.inspection_id != inspection_id
            || report.content_witness.as_ref().is_some_and(|w| {
                report
                    .observation
                    .as_ref()
                    .is_some_and(|r| r.content_witness.as_ref() != Some(w))
            })
        {
            return Err(LocalGitError::ReportConflict);
        }
        let artifact = ArtifactEntry {
            artifact_id: format!("local-git-integration-{}", index.report_sha256),
            sha256: index.report_sha256.clone(),
            byte_length: encoded.len().to_string(),
            locator: format!(
                "awr-local-git-integration:{}:{}",
                self.observer.config.adapter_id, index.report_sha256
            ),
        };
        let observation = IntegrationObservation {
            binding: attempt.candidate.binding.clone(),
            request_id: Some(attempt.request.request_id.clone()),
            external_reference: format!("local-git-target:{}", self.observer.config.adapter_id),
            outcome: report.outcome.clone(),
            result_revision: report
                .observation
                .as_ref()
                .and_then(|r| r.target_revision.clone()),
            contains_manifest_digest: (report.outcome == IntegrationOutcome::Applied)
                .then(|| attempt.candidate.binding.manifest_digest.clone()),
            provenance: FactProvenance {
                source: FactSource::AdapterObservation,
                reference: artifact.locator.clone(),
                observed_at_unix_ms: Some(report.observed_at_unix_ms),
                recorded_at_unix_ms: report.observed_at_unix_ms,
            },
        };
        let record = DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record: DeliveryRecord::IntegrationObservation(observation.clone()),
        };
        let mut records = vec![record];
        if let Some(witness) = &report.content_witness {
            records.push(super::local_git::content_record(
                &observation,
                witness.clone(),
            ));
        }
        for record in &records {
            record
                .validate()
                .map_err(|_| LocalGitError::ReportConflict)?;
        }
        Ok(Some(LocalGitIntegrationSnapshot {
            report,
            report_artifact: artifact,
            records,
        }))
    }

    /// Reserve and ingest through the existing neutral inbox, then confirm only
    /// this original effect. Task acceptance and source finalization stay separate.
    pub async fn reconcile(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        request: LocalGitIntegrationPollRequest,
    ) -> Result<Value, LocalGitError> {
        if !text(&request.request_id, 80)
            || request.read_set.work_id != self.observer.config.work_id
            || request.read_set.workstream_id.to_string() != self.observer.config.workstream_id
        {
            return Err(LocalGitError::BindingMismatch);
        }
        let (original, _) = self
            .original(store, credential, &request.integration_id)
            .await?;
        let config = &self.observer.config;
        let reserved = store
            .reserve_integration_inspection(
                &config.tenant_id,
                &config.project_id,
                credential,
                &request.integration_id,
                ReserveDeliveryInspection {
                    request_id: format!("{}:reserve", request.request_id),
                    read_set: request.read_set.clone(),
                    connector_id: config.connector_id.clone(),
                    connector_version: request.connector_version.clone(),
                    candidate_digest: original.candidate.binding.digest().unwrap(),
                    lease_seconds: 120,
                },
            )
            .await
            .map_err(domain_error)?;
        self.reconcile_reserved(store, credential, request, original, &reserved)
            .await
    }

    async fn reconcile_reserved(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        request: LocalGitIntegrationPollRequest,
        original: Attempt,
        reserved: &Value,
    ) -> Result<Value, LocalGitError> {
        let config = &self.observer.config;
        let inspection = reserved["data"]["inspection_id"]
            .as_str()
            .ok_or(LocalGitError::InvalidStoreResponse)?;
        let snapshot = self.query_attempt(&original, inspection).await?;
        let ingested = store
            .ingest_facts(
                &config.tenant_id,
                &config.project_id,
                credential,
                IngestDeliveryFacts {
                    request_id: format!("{}:ingest", request.request_id),
                    read_set: request.read_set.clone(),
                    connector_id: config.connector_id.clone(),
                    inspection_id: inspection.into(),
                    event_id: format!("{}:observation", request.request_id),
                    records: snapshot.records,
                },
            )
            .await
            .map_err(domain_error)?;
        let fact = ingested["data"]["observation_receipt"]["fact_ids"][0]
            .as_str()
            .ok_or(LocalGitError::InvalidStoreResponse)?;
        let id = request.integration_id.clone();
        let confirmed = store
            .confirm_integration(
                &config.tenant_id,
                &config.project_id,
                credential,
                ConfirmDeliveryIntegration {
                    request_id: format!("{}:confirm", request.request_id),
                    read_set: request.read_set,
                    integration_id: request.integration_id,
                    fact_id: fact.into(),
                },
            )
            .await;
        let confirmed = match confirmed {
            Ok(receipt) => receipt,
            Err(awr_team_pg::PgError::RecoveryBlocked) => {
                let view = store
                    .inspect_integration(
                        &config.tenant_id,
                        &config.project_id,
                        credential,
                        &config.work_id,
                        &id,
                    )
                    .await
                    .map_err(domain_error)?;
                if !matches!(view["state"].as_str(), Some("confirmed" | "rejected")) {
                    return Err(LocalGitError::PreconditionsChanged);
                }
                view
            }
            Err(error) => return Err(domain_error(error)),
        };
        let mut response = json!({"observation":ingested,"integration":confirmed,"unchanged":false,
            "read_only":false,"execution_authorized":false,"acceptance_ready":false,"source_synchronized":false});
        if !snapshot.report.out_of_scope_paths.is_empty() {
            response["out_of_scope_paths"] = json!(snapshot.report.out_of_scope_paths);
        }
        Ok(response)
    }

    fn previous_original_report(
        &self,
        attempt: &Attempt,
        view: &Value,
        connector_version: &Value,
    ) -> Option<LocalGitIntegrationReport> {
        let proof = &view["confirmation"];
        if proof["connector_version"] != *connector_version
            || proof["candidate_digest"] != attempt.candidate.binding.digest().ok()?
            || proof["receipt"]["connector_id"] != self.observer.config.connector_id
            || !matches!(
                proof["receipt"]["state"].as_str(),
                Some("applied" | "superseded")
            )
        {
            return None;
        }
        let envelope: DeliveryEnvelope = serde_json::from_value(proof["envelope"].clone()).ok()?;
        envelope.validate().ok()?;
        let DeliveryRecord::IntegrationObservation(observation) = &envelope.record else {
            return None;
        };
        let prefix = format!(
            "awr-local-git-integration:{}:",
            self.observer.config.adapter_id
        );
        let hash = observation.provenance.reference.strip_prefix(&prefix)?;
        let report: LocalGitIntegrationReport =
            serde_json::from_slice(&self.report_bytes(hash).ok()?).ok()?;
        let snapshot = self
            .cached(
                &self.report_index(attempt, &report.inspection_id),
                attempt,
                &report.inspection_id,
                &digest(&bytes(attempt).ok()?),
            )
            .ok()??;
        // Ingest owns the recording time. Normalize the locally reconstructed
        // envelope to that exact receipt value before comparing every field.
        // Observation time and all request/report bindings remain unchanged.
        let mut expected = snapshot.records.first()?.clone();
        let DeliveryRecord::IntegrationObservation(observation) = &mut expected.record else {
            return None;
        };
        observation.provenance.recorded_at_unix_ms =
            proof["receipt"]["recorded_at_unix_ms"].as_u64()?;
        if snapshot.report_artifact.sha256 != hash
            || proof["inspection_id"] != report.inspection_id
            || json!(expected) != json!(envelope)
        {
            return None;
        }
        let actual = proof["content_proof_facts"].as_array()?;
        if actual.len() != snapshot.records.len() - 1 {
            return None;
        }
        for expected in snapshot.records.iter().skip(1) {
            let mut expected = expected.clone();
            let DeliveryRecord::IntegrationContentProof(content) = &mut expected.record else {
                return None;
            };
            content.provenance.recorded_at_unix_ms =
                proof["receipt"]["recorded_at_unix_ms"].as_u64()?;
            if !actual
                .iter()
                .any(|fact| fact["envelope"] == json!(expected))
            {
                return None;
            }
        }
        Some(snapshot.report)
    }

    /// Fresh service polling of the original request, independent of the current
    /// selection. An unchanged verified query publishes no fact or confirmation.
    pub async fn reconcile_original_current(
        &self,
        store: &DeliverySyncStore,
        credential: &str,
        integration_id: &str,
    ) -> Result<Value, LocalGitError> {
        let config = &self.observer.config;
        let schedule = store
            .schedule(
                &config.tenant_id,
                &config.project_id,
                credential,
                DeliveryScheduleQuery {
                    work_id: config.work_id.clone(),
                    connector_id: config.connector_id.clone(),
                    cursor: None,
                    limit: 1,
                },
            )
            .await
            .map_err(domain_error)?;
        if schedule["connector"]["provider"] != "local_git"
            || schedule["connector"]["resource"] != config.resource
        {
            return Err(LocalGitError::BindingMismatch);
        }
        let (original, view) = self.original(store, credential, integration_id).await?;
        if matches!(view["state"].as_str(), Some("confirmed" | "rejected")) {
            return Ok(
                json!({"unchanged":true,"terminal":true,"read_only":true,"state_basis":"at_read", "integration":view,
                "observation":null,"execution_authorized":false,"acceptance_ready":false,"source_synchronized":false}),
            );
        }
        if view["dispatched_at"].is_null() {
            return Err(LocalGitError::PreconditionsChanged);
        }
        let set: DeliveryReadSet = serde_json::from_value(schedule["read_set"].clone())
            .map_err(|_| LocalGitError::InvalidStoreResponse)?;
        let previous = self.previous_original_report(
            &original,
            &view,
            &schedule["connector"]["connector_version"],
        );
        let probe = self.probe_attempt(&original, "scheduled-probe").await?;
        if previous
            .as_ref()
            .is_some_and(|p| original_semantics(p) == original_semantics(&probe))
        {
            return Ok(
                json!({"unchanged":true,"terminal":false,"read_only":true,"state_basis":"at_read", "integration":view,
                "observation":null,"execution_authorized":false,"acceptance_ready":false,"source_synchronized":false}),
            );
        }
        let key = digest(&bytes(&json!([
            "local-git-original-v1",
            self.observer.config_digest,
            set,
            schedule["connector"]["connector_version"],
            original.request,
            view["confirmation_fact_id"],
            original_semantics(&probe)
        ]))?);
        let mut prefix = format!("original:{key}");
        for retry in 0..2 {
            let request = LocalGitIntegrationPollRequest {
                request_id: prefix.clone(),
                integration_id: integration_id.into(),
                read_set: set.clone(),
                connector_version: schedule["connector"]["connector_version"]
                    .as_str()
                    .ok_or(LocalGitError::InvalidStoreResponse)?
                    .into(),
            };
            let reserved = store
                .reserve_integration_inspection(
                    &config.tenant_id,
                    &config.project_id,
                    credential,
                    integration_id,
                    ReserveDeliveryInspection {
                        request_id: format!("{prefix}:reserve"),
                        read_set: set.clone(),
                        connector_id: config.connector_id.clone(),
                        connector_version: request.connector_version.clone(),
                        candidate_digest: original.candidate.binding.digest().unwrap(),
                        lease_seconds: 120,
                    },
                )
                .await
                .map_err(domain_error)?;
            if reserved["inspection_lease"]["live"] != true {
                if retry == 0 {
                    prefix = format!("renew:{}", awr_core::Id::new());
                    continue;
                }
                return Err(LocalGitError::PreconditionsChanged);
            }
            // Reobserve after domain admission; the preliminary probe is never ingested.
            match self
                .reconcile_reserved(store, credential, request, original.clone(), &reserved)
                .await
            {
                Ok(result) => return Ok(result),
                Err(LocalGitError::PreconditionsChanged) if retry == 0 => {
                    // Renew only after PG proves this observation reservation expired.
                    let replay = store
                        .reserve_integration_inspection(
                            &config.tenant_id,
                            &config.project_id,
                            credential,
                            integration_id,
                            ReserveDeliveryInspection {
                                request_id: format!("{prefix}:reserve"),
                                read_set: set.clone(),
                                connector_id: config.connector_id.clone(),
                                connector_version: schedule["connector"]["connector_version"]
                                    .as_str()
                                    .unwrap()
                                    .into(),
                                candidate_digest: original.candidate.binding.digest().unwrap(),
                                lease_seconds: 120,
                            },
                        )
                        .await
                        .map_err(domain_error)?;
                    if replay["inspection_lease"]["live"] == true {
                        return Err(LocalGitError::PreconditionsChanged);
                    }
                    prefix = format!("renew:{}", awr_core::Id::new());
                }
                Err(error) => return Err(error),
            }
        }
        Err(LocalGitError::PreconditionsChanged)
    }
}

fn original_semantics(report: &LocalGitIntegrationReport) -> Value {
    let mut value = json!(report);
    for name in ["inspection_id", "observed_at_unix_ms"] {
        value.as_object_mut().unwrap().remove(name);
        if let Some(observation) = value["observation"].as_object_mut() {
            observation.remove(name);
        }
    }
    value
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const DIFF_TREE_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const MAX_SYMLINK_CHAIN_DEPTH: usize = 8;
const MAX_DIAGNOSTIC_OFFENDING_PATHS: usize = 32;
const MAX_DIAGNOSTIC_PATH_BYTES: usize = 512;

fn sanitize_diagnostic_entry(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(MAX_DIAGNOSTIC_PATH_BYTES)
        .collect();
    if cleaned.is_empty() {
        "<invalid-path>".into()
    } else {
        cleaned
    }
}

fn valid_git_rev(rev: &str) -> bool {
    !rev.is_empty()
        && rev.len() <= 128
        && !rev.starts_with('-')
        && rev.bytes().all(|b| b.is_ascii_hexdigit())
}

fn normalize_scope_path_segments(raw: &str) -> Option<Vec<String>> {
    if raw.trim().is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return None;
    }
    let mut segments = Vec::new();
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return None;
        }
        segments.push(segment.to_lowercase());
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments)
}

/// Parse an actual Git tree entry path strictly on Git's `/` separator.
/// Rejects literal backslashes (`\`) so Unix filenames such as `src\adjacent.rs`
/// are never misinterpreted as children of `src/` and ambiguous Windows separators
/// fail closed.
fn normalize_git_tree_path_segments(raw: &str) -> Option<Vec<String>> {
    if raw.trim().is_empty()
        || raw.chars().any(char::is_control)
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.contains(':')
    {
        return None;
    }
    let mut segments = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return None;
        }
        segments.push(segment.to_lowercase());
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments)
}

fn segments_within_any_scope(path: &[String], scopes: &[Vec<String>]) -> bool {
    scopes
        .iter()
        .any(|scope| path.len() >= scope.len() && path[..scope.len()] == scope[..])
}

const MAX_SYMLINK_WALK_STEPS: usize = 512;

#[derive(Default)]
struct TreeSymlinkIndex {
    /// Lowercased `/`-separated Git tree path -> `Some(blob_oid)`, or `None` if
    /// distinct case-variant entries collide on that path (fail closed).
    by_lower_path: std::collections::HashMap<String, Option<String>>,
    /// Cache of `blob_oid -> raw target string`.
    targets: std::collections::HashMap<String, String>,
}

impl TreeSymlinkIndex {
    fn insert_symlink(&mut self, path: &str, oid: &str) {
        let lower = path
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
            .join("/");
        self.by_lower_path
            .entry(lower)
            .and_modify(|existing| {
                if existing.as_deref() != Some(oid) {
                    *existing = None;
                }
            })
            .or_insert_with(|| Some(oid.to_owned()));
    }
}

async fn load_tree_symlink_index(
    git: &super::git_process::GitProcess,
    source_rev: &str,
) -> Result<TreeSymlinkIndex, LocalGitError> {
    let output = git
        .run(&["ls-tree", "-r", "-z", source_rev], DIFF_TREE_OUTPUT_LIMIT)
        .await?;
    if output.code != 0 {
        return Err(LocalGitError::RepositoryUnavailable);
    }
    let mut index = TreeSymlinkIndex::default();
    for entry in output.bytes.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let Some(tab_pos) = entry.iter().position(|&b| b == b'\t') else {
            return Err(LocalGitError::RepositoryUnavailable);
        };
        let (header_bytes, path_bytes) = (&entry[..tab_pos], &entry[tab_pos + 1..]);
        let header =
            std::str::from_utf8(header_bytes).map_err(|_| LocalGitError::DomainRejected)?;
        let fields: Vec<&str> = header.split_ascii_whitespace().collect();
        if fields.len() != 3 {
            return Err(LocalGitError::RepositoryUnavailable);
        }
        let (mode, obj_type, oid) = (fields[0], fields[1], fields[2]);
        if mode == "120000" && obj_type == "blob" {
            let path =
                std::str::from_utf8(path_bytes).map_err(|_| LocalGitError::DomainRejected)?;
            index.insert_symlink(path, oid);
        }
    }
    Ok(index)
}

async fn load_symlink_target(
    git: &super::git_process::GitProcess,
    blob_oid: &str,
    index: &mut TreeSymlinkIndex,
) -> Result<String, LocalGitError> {
    if let Some(cached) = index.targets.get(blob_oid) {
        return Ok(cached.clone());
    }
    if !valid_git_rev(blob_oid) {
        return Err(LocalGitError::DomainRejected);
    }
    let blob = git.run(&["cat-file", "blob", blob_oid], 4096).await?;
    if blob.code != 0 {
        return Err(LocalGitError::RepositoryUnavailable);
    }
    let target = std::str::from_utf8(&blob.bytes).map_err(|_| LocalGitError::DomainRejected)?;
    if target.is_empty()
        || target.chars().any(char::is_control)
        || target.starts_with('/')
        || target.contains('\\')
        || target.contains(':')
    {
        return Err(LocalGitError::DomainRejected);
    }
    index.targets.insert(blob_oid.to_owned(), target.to_owned());
    Ok(target.to_owned())
}

/// Resolve a symlink component-by-component in Git-tree order so intermediate
/// symlinks are expanded BEFORE subsequent `..` parent traversals are applied,
/// enforcing repository-root and allowed-scope boundaries at every step.
async fn verify_symlink_target_within_scope(
    git: &super::git_process::GitProcess,
    link_path: &str,
    blob_oid: &str,
    scopes: &[Vec<String>],
    index: &mut TreeSymlinkIndex,
) -> Result<(), (LocalGitError, Option<String>)> {
    let initial_target = load_symlink_target(git, blob_oid, index)
        .await
        .map_err(|e| (e, None))?;
    let mut current_dir: Vec<String> = link_path
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(str::to_owned)
        .collect();
    if current_dir.pop().is_none() {
        return Err((LocalGitError::DomainRejected, Some(initial_target)));
    }
    let mut queue: std::collections::VecDeque<String> = initial_target
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(str::to_owned)
        .collect();
    let mut hops: usize = 1;
    let mut steps: usize = 0;

    while let Some(segment) = queue.pop_front() {
        steps += 1;
        if steps > MAX_SYMLINK_WALK_STEPS {
            return Err((
                LocalGitError::DomainRejected,
                Some("<symlink-cycle>".into()),
            ));
        }
        if segment == ".." {
            if current_dir.pop().is_none() {
                // Escaped above repository root.
                return Err((LocalGitError::DomainRejected, Some(initial_target)));
            }
            continue;
        }
        current_dir.push(segment);
        let candidate_lower = current_dir
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join("/");
        if let Some(maybe_oid) = index.by_lower_path.get(&candidate_lower).cloned() {
            let Some(next_oid) = maybe_oid else {
                return Err((LocalGitError::DomainRejected, Some(initial_target)));
            };
            hops += 1;
            if hops > MAX_SYMLINK_CHAIN_DEPTH {
                return Err((
                    LocalGitError::DomainRejected,
                    Some("<symlink-cycle>".into()),
                ));
            }
            let next_target = load_symlink_target(git, &next_oid, index)
                .await
                .map_err(|e| (e, Some(initial_target.clone())))?;
            // Resolve intermediate/chained symlink relative to its own parent directory.
            current_dir.pop();
            let expanded: Vec<String> = next_target
                .split('/')
                .filter(|s| !s.is_empty() && *s != ".")
                .map(str::to_owned)
                .collect();
            if expanded.len() + queue.len() > MAX_SYMLINK_WALK_STEPS {
                return Err((
                    LocalGitError::DomainRejected,
                    Some("<symlink-cycle>".into()),
                ));
            }
            for seg in expanded.into_iter().rev() {
                queue.push_front(seg);
            }
        }
    }

    if current_dir.is_empty() {
        return Err((LocalGitError::DomainRejected, Some(initial_target)));
    }
    let resolved_folded: Vec<String> = current_dir.iter().map(|s| s.to_lowercase()).collect();
    if !segments_within_any_scope(&resolved_folded, scopes) {
        return Err((LocalGitError::DomainRejected, Some(initial_target)));
    }
    Ok(())
}

async fn verify_actual_diff_with_git_detailed(
    git: &super::git_process::GitProcess,
    base_rev: Option<&str>,
    source_rev: &str,
    scope_paths: &[String],
) -> Result<(), PreflightFailure> {
    if scope_paths.is_empty() {
        return Ok(());
    }
    if !valid_git_rev(source_rev) || base_rev.is_some_and(|b| !valid_git_rev(b)) {
        return Err(LocalGitError::BindingMismatch.into());
    }
    let normalized_scopes = scope_paths
        .iter()
        .map(|s| normalize_scope_path_segments(s).ok_or(LocalGitError::InvalidConfiguration))
        .collect::<Result<Vec<_>, _>>()?;
    let mut offending_paths = Vec::new();
    match base_rev {
        Some(base) => {
            let output = git
                .run(
                    &[
                        "diff-tree",
                        "-r",
                        "--raw",
                        "--no-renames",
                        "--no-commit-id",
                        "-z",
                        base,
                        source_rev,
                    ],
                    DIFF_TREE_OUTPUT_LIMIT,
                )
                .await?;
            if output.code != 0 {
                return Err(LocalGitError::RepositoryUnavailable.into());
            }
            let mut symlink_index: Option<TreeSymlinkIndex> = None;
            let mut parts = output.bytes.split(|&b| b == 0);
            while let Some(meta_bytes) = parts.next() {
                if meta_bytes.is_empty() {
                    continue;
                }
                let Some(path_bytes) = parts.next() else {
                    return Err(LocalGitError::RepositoryUnavailable.into());
                };
                let meta =
                    std::str::from_utf8(meta_bytes).map_err(|_| LocalGitError::DomainRejected)?;
                let path = match std::str::from_utf8(path_bytes) {
                    Ok(p) => p,
                    Err(_) => {
                        if offending_paths.len() < MAX_DIAGNOSTIC_OFFENDING_PATHS {
                            offending_paths.push("<non-utf8-path>".into());
                        }
                        continue;
                    }
                };
                let Some(meta) = meta.strip_prefix(':') else {
                    return Err(LocalGitError::RepositoryUnavailable.into());
                };
                let fields: Vec<&str> = meta.split_ascii_whitespace().collect();
                if fields.len() != 5 {
                    return Err(LocalGitError::RepositoryUnavailable.into());
                }
                let (_old_mode, new_mode, _old_oid, new_oid, _status) =
                    (fields[0], fields[1], fields[2], fields[3], fields[4]);
                let in_scope = normalize_git_tree_path_segments(path).is_some_and(|segments| {
                    segments_within_any_scope(&segments, &normalized_scopes)
                });
                if !in_scope {
                    if offending_paths.len() < MAX_DIAGNOSTIC_OFFENDING_PATHS {
                        offending_paths.push(sanitize_diagnostic_entry(path));
                    }
                    continue;
                }
                if new_mode == "120000" {
                    let index = match symlink_index.as_mut() {
                        Some(idx) => idx,
                        None => {
                            let loaded = load_tree_symlink_index(git, source_rev).await?;
                            symlink_index.insert(loaded)
                        }
                    };
                    if let Err((err, target)) = verify_symlink_target_within_scope(
                        git,
                        path,
                        new_oid,
                        &normalized_scopes,
                        index,
                    )
                    .await
                    {
                        if err != LocalGitError::DomainRejected {
                            return Err(err.into());
                        }
                        if offending_paths.len() < MAX_DIAGNOSTIC_OFFENDING_PATHS {
                            let detail = match target {
                                Some(t) => format!("{path} -> {t}"),
                                None => path.to_owned(),
                            };
                            offending_paths.push(sanitize_diagnostic_entry(&detail));
                        }
                    }
                }
            }
        }
        None => {
            // When the target ref does not exist yet (`TargetPrecondition::Missing`),
            // creating the branch introduces the ENTIRE tree of `source_rev`, including
            // files inherited from single-parent or multi-parent history. `ls-tree -r -z`
            // enumerates every blob and symlink in the tree regardless of parent count.
            let output = git
                .run(&["ls-tree", "-r", "-z", source_rev], DIFF_TREE_OUTPUT_LIMIT)
                .await?;
            if output.code != 0 {
                return Err(LocalGitError::RepositoryUnavailable.into());
            }
            let mut symlink_index = TreeSymlinkIndex::default();
            let mut symlinks_to_check: Vec<(&str, &str)> = Vec::new();
            for entry in output.bytes.split(|&b| b == 0) {
                if entry.is_empty() {
                    continue;
                }
                let Some(tab_pos) = entry.iter().position(|&b| b == b'\t') else {
                    return Err(LocalGitError::RepositoryUnavailable.into());
                };
                let (header_bytes, path_bytes) = (&entry[..tab_pos], &entry[tab_pos + 1..]);
                let header =
                    std::str::from_utf8(header_bytes).map_err(|_| LocalGitError::DomainRejected)?;
                let path = match std::str::from_utf8(path_bytes) {
                    Ok(p) => p,
                    Err(_) => {
                        if offending_paths.len() < MAX_DIAGNOSTIC_OFFENDING_PATHS {
                            offending_paths.push("<non-utf8-path>".into());
                        }
                        continue;
                    }
                };
                let fields: Vec<&str> = header.split_ascii_whitespace().collect();
                if fields.len() != 3 {
                    return Err(LocalGitError::RepositoryUnavailable.into());
                }
                let (mode, obj_type, oid) = (fields[0], fields[1], fields[2]);
                if mode == "120000" && obj_type == "blob" {
                    symlink_index.insert_symlink(path, oid);
                }
                let in_scope = normalize_git_tree_path_segments(path).is_some_and(|segments| {
                    segments_within_any_scope(&segments, &normalized_scopes)
                });
                if !in_scope {
                    if offending_paths.len() < MAX_DIAGNOSTIC_OFFENDING_PATHS {
                        offending_paths.push(sanitize_diagnostic_entry(path));
                    }
                    continue;
                }
                if mode == "120000" {
                    symlinks_to_check.push((path, oid));
                }
            }
            for (path, oid) in symlinks_to_check {
                if let Err((err, target)) = verify_symlink_target_within_scope(
                    git,
                    path,
                    oid,
                    &normalized_scopes,
                    &mut symlink_index,
                )
                .await
                {
                    if err != LocalGitError::DomainRejected {
                        return Err(err.into());
                    }
                    if offending_paths.len() < MAX_DIAGNOSTIC_OFFENDING_PATHS {
                        let detail = match target {
                            Some(t) => format!("{path} -> {t}"),
                            None => path.to_owned(),
                        };
                        offending_paths.push(sanitize_diagnostic_entry(&detail));
                    }
                }
            }
        }
    }
    if !offending_paths.is_empty() {
        return Err(PreflightFailure {
            diagnostic: LocalGitError::DomainRejected,
            out_of_scope_paths: offending_paths,
        });
    }
    Ok(())
}

async fn verify_actual_diff_with_git(
    git: &super::git_process::GitProcess,
    base_rev: Option<&str>,
    source_rev: &str,
    scope_paths: &[String],
) -> Result<(), LocalGitError> {
    verify_actual_diff_with_git_detailed(git, base_rev, source_rev, scope_paths)
        .await
        .map_err(|e| e.diagnostic)
}

/// Inspect the actual Git tree diff (`git diff-tree -r --raw --no-renames`)
/// between `base_rev` and `source_rev` in `repo_path` (supporting both bare and
/// working-tree repositories) and reject if any changed path falls outside
/// `scope_paths` (segment-boundary + case-folded) or if any added/modified
/// symlink (`120000`) escapes `scope_paths` or the repository root.
pub async fn verify_actual_diff_within_scope(
    repo_path: &std::path::Path,
    base_rev: Option<&str>,
    source_rev: &str,
    scope_paths: &[String],
) -> Result<(), LocalGitError> {
    if scope_paths.is_empty() {
        return Ok(());
    }
    let git_dir = if repo_path.join(".git").is_dir() {
        repo_path.join(".git")
    } else {
        repo_path.to_path_buf()
    };
    let canonical = fs::canonicalize(&git_dir).map_err(|_| LocalGitError::RepositoryUnavailable)?;
    let git = super::git_process::GitProcess {
        executable: PathBuf::from("git"),
        repository: canonical,
        timeout_ms: 10_000,
    };
    verify_actual_diff_with_git(&git, base_rev, source_rev, scope_paths).await
}

#[cfg(test)]
mod diff_scope_tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    struct TempGitRepo(PathBuf);

    impl Drop for TempGitRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .expect("git command should run");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn init_repo() -> (TempGitRepo, String) {
        let root = std::env::temp_dir().join(format!("awr-diff-scope-{}", awr_core::Id::new()));
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.name", "AWR Test"]);
        git(&root, &["config", "user.email", "awr-test@example.invalid"]);
        fs::create_dir_all(root.join("src/api")).unwrap();
        fs::write(root.join("src/api/mod.rs"), "pub fn base() {}\n").unwrap();
        fs::write(root.join("README.md"), "root\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "base"]);
        let base = git(&root, &["rev-parse", "HEAD"]);
        (TempGitRepo(root), base)
    }

    fn commit_symlink_tree_entry(
        root: &Path,
        base_rev: &str,
        link_path: &str,
        target: &str,
    ) -> String {
        // Use git hash-object + update-index so the symlink entry (mode 120000)
        // is committed deterministically on every platform regardless of FS flags.
        let mut child = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(target.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let oid = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        git(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{oid},{link_path}"),
            ],
        );
        let tree = git(root, &["write-tree"]);
        let commit = git(
            root,
            &["commit-tree", &tree, "-p", base_rev, "-m", "add symlink"],
        );
        git(root, &["reset", "--hard", "-q", base_rev]);
        commit
    }

    #[tokio::test]
    async fn allows_in_scope_and_case_folded_changes_and_rejects_out_of_scope() {
        let (repo, base) = init_repo();
        let scopes = vec!["src/api".to_string()];

        // In-scope edit (case-folded match under src/api).
        fs::create_dir_all(repo.0.join("src/API")).unwrap();
        fs::write(repo.0.join("src/API/handler.rs"), "pub fn ok() {}\n").unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", "in-scope"]);
        let ok_rev = git(&repo.0, &["rev-parse", "HEAD"]);
        verify_actual_diff_within_scope(&repo.0, Some(&base), &ok_rev, &scopes)
            .await
            .expect("in-scope change must pass");
        // Trailing-slash scope normalization (`src/api/`) must behave identically.
        verify_actual_diff_within_scope(&repo.0, Some(&base), &ok_rev, &["src/api/".to_string()])
            .await
            .expect("trailing-slash scope must accept in-scope change");

        // Segment-boundary prefix trick (`src/apiv2` must NOT match `src/api` or `src/api/`).
        git(&repo.0, &["reset", "--hard", "-q", &base]);
        fs::create_dir_all(repo.0.join("src/apiv2")).unwrap();
        fs::write(repo.0.join("src/apiv2/leak.rs"), "pub fn leak() {}\n").unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", "segment-trick"]);
        let trick_rev = git(&repo.0, &["rev-parse", "HEAD"]);
        assert_eq!(
            verify_actual_diff_within_scope(&repo.0, Some(&base), &trick_rev, &scopes).await,
            Err(LocalGitError::DomainRejected),
            "src/apiv2 must be rejected for scope src/api"
        );
        assert_eq!(
            verify_actual_diff_within_scope(
                &repo.0,
                Some(&base),
                &trick_rev,
                &["src/api/".to_string()],
            )
            .await,
            Err(LocalGitError::DomainRejected),
            "src/apiv2 must be rejected for scope src/api/"
        );

        // Out-of-scope file (including case-variant path) alongside in-scope file.
        git(&repo.0, &["reset", "--hard", "-q", &base]);
        fs::write(repo.0.join("src/api/mod.rs"), "pub fn v2() {}\n").unwrap();
        fs::create_dir_all(repo.0.join("SRC/Billing")).unwrap();
        fs::write(
            repo.0.join("SRC/Billing/Ledger.rs"),
            "unreported case-variant out-of-scope edit\n",
        )
        .unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", "out-of-scope"]);
        let oos_rev = git(&repo.0, &["rev-parse", "HEAD"]);
        assert_eq!(
            verify_actual_diff_within_scope(&repo.0, Some(&base), &oos_rev, &scopes).await,
            Err(LocalGitError::DomainRejected),
            "out-of-scope file edit must be rejected"
        );
    }

    #[tokio::test]
    async fn rejects_symlink_120000_escaping_scope_or_repo_root_and_allows_internal_symlink() {
        let (repo, base) = init_repo();
        let scopes = vec!["src/api".to_string()];

        // Safe internal symlink staying within src/api -> allowed.
        let safe_link = commit_symlink_tree_entry(&repo.0, &base, "src/api/alias.rs", "./mod.rs");
        verify_actual_diff_within_scope(&repo.0, Some(&base), &safe_link, &scopes)
            .await
            .expect("symlink staying inside scope_paths must pass");

        // Relative symlink escaping scope_paths (points to ../secret.rs).
        let escape_scope =
            commit_symlink_tree_entry(&repo.0, &base, "src/api/escape.rs", "../other/secret.rs");
        assert_eq!(
            verify_actual_diff_within_scope(&repo.0, Some(&base), &escape_scope, &scopes).await,
            Err(LocalGitError::DomainRejected),
            "symlink escaping scope_paths must be rejected"
        );

        // Relative symlink escaping repository root.
        let escape_root =
            commit_symlink_tree_entry(&repo.0, &base, "src/api/root_escape", "../../../etc/passwd");
        assert_eq!(
            verify_actual_diff_within_scope(&repo.0, Some(&base), &escape_root, &scopes).await,
            Err(LocalGitError::DomainRejected),
            "symlink escaping repository root must be rejected"
        );

        // Absolute symlink target.
        let abs_link =
            commit_symlink_tree_entry(&repo.0, &base, "src/api/abs_escape", "/etc/passwd");
        assert_eq!(
            verify_actual_diff_within_scope(&repo.0, Some(&base), &abs_link, &scopes).await,
            Err(LocalGitError::DomainRejected),
            "absolute symlink must be rejected"
        );
    }

    #[tokio::test]
    async fn preflight_rejects_out_of_scope_and_symlink_escape_before_ref_update() {
        use sha2::{Digest, Sha256};

        let root =
            std::env::temp_dir().join(format!("awr-preflight-scope-{}", awr_core::Id::new()));
        let _guard = TempGitRepo(root.clone());
        let work = root.join("work");
        let bare = root.join("remote.git");
        let reports = root.join("reports");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&reports).unwrap();
        git(&root, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
        git(
            &root,
            &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        );
        git(&work, &["config", "user.name", "AWR Test"]);
        git(&work, &["config", "user.email", "awr-test@example.invalid"]);
        fs::create_dir_all(work.join("src/api")).unwrap();
        fs::write(work.join("src/api/mod.rs"), b"pub fn base() {}\n").unwrap();
        fs::write(work.join("README.md"), b"base\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "base"]);
        let base = git(&work, &["rev-parse", "HEAD"]);
        git(
            &work,
            &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"],
        );

        // Commit 1: in-scope change only.
        let in_scope_bytes = b"pub fn ok() {}\n";
        fs::write(work.join("src/api/mod.rs"), in_scope_bytes).unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "in-scope"]);
        let ok_rev = git(&work, &["rev-parse", "HEAD"]);
        git(
            &work,
            &[
                "push",
                "-q",
                bare.to_str().unwrap(),
                &format!("{ok_rev}:refs/heads/ok"),
            ],
        );

        // Commit 2: claims only src/api/mod.rs in manifest, but secretly edits README.md too.
        git(&work, &["reset", "--hard", "-q", &base]);
        fs::write(work.join("src/api/mod.rs"), in_scope_bytes).unwrap();
        fs::write(work.join("README.md"), b"secret out-of-scope edit\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "sneaky-oos"]);
        let oos_rev = git(&work, &["rev-parse", "HEAD"]);
        git(
            &work,
            &[
                "push",
                "-q",
                bare.to_str().unwrap(),
                &format!("{oos_rev}:refs/heads/oos"),
            ],
        );

        // Commit 3: adds symlink 120000 escaping src/api.
        git(&work, &["reset", "--hard", "-q", &base]);
        let sym_rev = commit_symlink_tree_entry(&work, &base, "src/api/link.rs", "../secret.rs");
        git(
            &work,
            &[
                "push",
                "-q",
                bare.to_str().unwrap(),
                &format!("{sym_rev}:refs/heads/sym"),
            ],
        );

        let git_name = if cfg!(windows) { "git.exe" } else { "git" };
        let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|p| p.join(git_name))
            .find(|p| p.is_file())
            .map(|p| fs::canonicalize(p).unwrap())
            .expect("git executable");

        let config = LocalGitConfig {
            version: 1,
            adapter_id: "local-preflight".into(),
            connector_id: "local-connector".into(),
            tenant_id: "t".into(),
            project_id: "p".into(),
            workstream_id: awr_core::Id::from(1).to_string(),
            work_id: "w".into(),
            resource: "fixture://local-git".into(),
            repository: fs::canonicalize(&bare).unwrap(),
            git_executable: executable,
            target_reference: "refs/heads/main".into(),
            report_directory: fs::canonicalize(&reports).unwrap(),
            command_timeout_ms: 5000,
            inspection_timeout_ms: 15000,
            max_blob_bytes: 1_048_576,
            max_total_blob_bytes: 4_194_304,
        };
        let integrator = LocalGitIntegrator::open(LocalGitIntegrationConfig {
            enabled: true,
            repository: config.clone(),
        })
        .await
        .unwrap()
        .with_scope_paths(vec!["src/api".into()]);

        let build_attempt = |source_rev: &str, blob_bytes: &[u8]| -> Attempt {
            let manifest = ArtifactManifest {
                entries: vec![ArtifactEntry {
                    artifact_id: "api-mod".into(),
                    sha256: format!("{:x}", Sha256::digest(blob_bytes)),
                    byte_length: blob_bytes.len().to_string(),
                    locator: "git-blob:src/api/mod.rs".into(),
                }],
            };
            let candidate: DeliveryCandidate = serde_json::from_value(json!({
                "binding": {
                    "tenant_id": config.tenant_id,
                    "project_id": config.project_id,
                    "scope_id": "main",
                    "workstream_id": config.workstream_id,
                    "work_id": config.work_id,
                    "candidate_id": "cand-1",
                    "candidate_version": "1",
                    "contract_hash": "c".repeat(64),
                    "manifest_digest": manifest.digest().unwrap(),
                    "source_revision": {
                        "resource": config.resource,
                        "format": RevisionFormat::GitSha1,
                        "value": source_rev
                    },
                    "required_checks": ["local_git.manifest"],
                    "target": {
                        "resource": config.resource,
                        "reference": config.target_reference,
                        "precondition": {
                            "kind": "exact",
                            "revision": {
                                "resource": config.resource,
                                "format": RevisionFormat::GitSha1,
                                "value": base
                            }
                        }
                    }
                },
                "manifest": manifest
            }))
            .unwrap();
            let request: IntegrationRequest = serde_json::from_value(json!({
                "binding": candidate.binding,
                "request_id": "req-1",
                "operation": "fast_forward",
                "review_round_id": "round-1",
                "review_decision_id": "dec-1",
                "verified_checks": [],
            }))
            .unwrap();
            Attempt {
                version: 1,
                config_digest: integrator.observer.config_digest.clone(),
                candidate,
                request,
                read_set: DeliveryReadSet {
                    work_id: config.work_id.clone(),
                    workstream_id: awr_core::Id::from(1),
                    contract_hash: "c".repeat(64),
                    ownership_version: "1".into(),
                    source_snapshot_id: "snap-1".into(),
                    authority_version: "1".into(),
                    coordinator_epoch: "epoch-1".into(),
                },
                connector_version: "1".into(),
                eligibility_digest: "d".repeat(64),
                scope_paths: Vec::new(),
            }
        };

        // In-scope commit passes preflight cleanly.
        integrator
            .preflight(&build_attempt(&ok_rev, in_scope_bytes), &[])
            .await
            .expect("in-scope commit must pass integrator preflight");

        // Out-of-scope commit (with matching in-scope manifest!) is caught and rejected at preflight.
        let oos_err = integrator
            .preflight(&build_attempt(&oos_rev, in_scope_bytes), &[])
            .await
            .unwrap_err();
        assert_eq!(oos_err.diagnostic, LocalGitError::DomainRejected);
        assert_eq!(oos_err.out_of_scope_paths, vec!["README.md".to_string()]);

        // Symlink 120000 escaping scope_paths is caught and rejected at preflight.
        let sym_err = integrator
            .preflight(&build_attempt(&sym_rev, b"pub fn base() {}\n"), &[])
            .await
            .unwrap_err();
        assert_eq!(sym_err.diagnostic, LocalGitError::DomainRejected);
        assert_eq!(
            sym_err.out_of_scope_paths,
            vec!["src/api/link.rs -> ../secret.rs".to_string()]
        );
        // Target ref was never mutated.
        assert_eq!(git(&bare, &["rev-parse", "refs/heads/main"]), base);
    }
}
