//! Five-fact completion projection, release & rollback history, and durable
//! PostgreSQL webhook deduplication.
//!
//! Completion facts (`implemented`, `verified`, `approved`, `merged`,
//! `released_or_delivered`) remain strictly separate: a merged or completed
//! record never infers a release, and manual operator attestations can never
//! masquerade as automatically verified adapter observations.

use crate::error::{PgError, PgResult};
use crate::tx::{bind_workstream_scope, emit_event, new_id};
use awr_team::delivery::{
    DeliveryEnvelope, DeliveryRecord, FactSource, IntegrationContentWitness, IntegrationOutcome,
    VerificationOutcome,
};
use awr_team::{CompletionStage, WorkContract};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::{Row, Transaction};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostReleaseCheckStatus {
    Passed,
    Failed,
    Pending,
    NotRequired,
    Unknown,
}

impl PostReleaseCheckStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Pending => "pending",
            Self::NotRequired => "not_required",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "passed" => Ok(Self::Passed),
            "failed" => Ok(Self::Failed),
            "pending" => Ok(Self::Pending),
            "not_required" => Ok(Self::NotRequired),
            "unknown" => Ok(Self::Unknown),
            other => Err(PgError::Protocol(format!(
                "unknown post_release_check_status: {other}"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseTrustLevel {
    AdapterObservation,
    OperatorRecorded,
}

impl ReleaseTrustLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AdapterObservation => "adapter_observation",
            Self::OperatorRecorded => "operator_recorded",
        }
    }

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "adapter_observation" => Ok(Self::AdapterObservation),
            "operator_recorded" => Ok(Self::OperatorRecorded),
            other => Err(PgError::Protocol(format!(
                "unknown release trust_level: {other}"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReleaseRecord {
    pub release_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub work_id: String,
    pub completion_receipt_id: Option<String>,
    pub target_environment: String,
    pub recipient: Option<String>,
    pub release_version: String,
    pub artifact_digest: String,
    pub delivery_receipt_ref: String,
    pub post_release_check_status: PostReleaseCheckStatus,
    pub trust_level: ReleaseTrustLevel,
    pub automatically_verified: bool,
    pub rollback_of_release_id: Option<String>,
    pub is_current_effective: bool,
    pub recorded_by_actor_id: String,
    pub reason: Option<String>,
    pub created_at_unix_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordReleaseRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub work_id: String,
    pub completion_receipt_id: Option<String>,
    pub target_environment: String,
    pub recipient: Option<String>,
    pub release_version: String,
    pub artifact_digest: String,
    pub delivery_receipt_ref: String,
    pub post_release_check_status: PostReleaseCheckStatus,
    pub trust_level: ReleaseTrustLevel,
    pub automatically_verified: bool,
    pub recorded_by_actor_id: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordRollbackRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub work_id: String,
    pub rollback_of_release_id: String,
    pub restored_release_version: String,
    pub restored_artifact_digest: String,
    pub delivery_receipt_ref: String,
    pub post_release_check_status: PostReleaseCheckStatus,
    pub trust_level: ReleaseTrustLevel,
    pub automatically_verified: bool,
    pub recorded_by_actor_id: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookDedupOutcome {
    Accepted,
    Duplicate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookReceiptRecord {
    pub tenant_id: String,
    pub project_id: String,
    pub provider: String,
    pub event_id: String,
    pub event_kind: String,
    pub delivery_digest: String,
    pub authoritative_fact: bool,
    pub received_at_unix_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImplementedFactStatus {
    Satisfied,
    ReportedOnly,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplementedFact {
    pub status: ImplementedFactStatus,
    pub artifact_digest: Option<String>,
    pub execution_id: Option<String>,
    pub implementer_actor_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifiedFactStatus {
    Satisfied,
    Failed,
    Stale,
    NotExecuted,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRunSummary {
    pub check: String,
    pub run_id: String,
    pub outcome: String,
    pub input_digest: Option<String>,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFact {
    pub status: VerifiedFactStatus,
    pub required_checks: Vec<String>,
    pub runs: Vec<VerificationRunSummary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovedFactStatus {
    Satisfied,
    Invalidated,
    SimulatedOnly,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedFact {
    pub status: ApprovedFactStatus,
    pub reviewer_actor_id: Option<String>,
    pub independence_kind: Option<String>,
    pub approval_basis: Option<String>,
    pub round_id: Option<String>,
    pub round_index: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergedFactStatus {
    Satisfied,
    NotApplicable,
    Pending,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedFact {
    pub status: MergedFactStatus,
    pub target_commit: Option<String>,
    pub content_proof_kind: Option<String>,
    pub target_checks_verified: Option<bool>,
    pub trust_level: Option<String>,
    pub automatically_verified: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleasedFactStatus {
    Satisfied,
    NotApplicable,
    Pending,
    RolledBack,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasedOrDeliveredFact {
    pub status: ReleasedFactStatus,
    pub current_effective_release_id: Option<String>,
    pub current_effective_version: Option<String>,
    pub target_environment: Option<String>,
    pub trust_level: Option<ReleaseTrustLevel>,
    pub automatically_verified: bool,
    pub history: Vec<DeliveryReleaseRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostDeliveryRisk {
    pub has_risk: bool,
    pub revoked_export_ids: Vec<String>,
    pub invalidated_review_round_ids: Vec<String>,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiveFactCompletionProjection {
    pub work_id: String,
    pub contract_hash: String,
    pub required_completion_stages: Vec<CompletionStage>,
    pub implemented: ImplementedFact,
    pub verified: VerifiedFact,
    pub approved: ApprovedFact,
    pub merged: MergedFact,
    pub released_or_delivered: ReleasedOrDeliveredFact,
    pub goal_closable: bool,
    pub missing_required_stages: Vec<CompletionStage>,
    pub post_delivery_risk: PostDeliveryRisk,
}

pub struct DeliveryReleaseStore {
    pool: crate::PgPool,
}

impl DeliveryReleaseStore {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            pool: crate::PgPool::new(url),
        }
    }

    pub fn from_config(config: tokio_postgres::Config) -> Self {
        Self {
            pool: crate::PgPool::from_config(config),
        }
    }

    pub fn from_pool(pool: crate::PgPool) -> Self {
        Self { pool }
    }

    /// Record a release or delivery receipt for `(work_id, target_environment)`.
    ///
    /// Enforces contract-gated manual attestation: `OperatorRecorded` is only allowed
    /// when the active contract explicitly sets
    /// `manual_attestation_policy.allow_operator_recorded_release = true`, and
    /// `automatically_verified` MUST be `false`.
    pub async fn record_release(
        &self,
        req: &RecordReleaseRequest,
    ) -> PgResult<DeliveryReleaseRecord> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        let record = Self::record_release_in_tx(&tx, req).await?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn record_release_in_tx(
        tx: &Transaction<'_>,
        req: &RecordReleaseRequest,
    ) -> PgResult<DeliveryReleaseRecord> {
        validate_text(&req.tenant_id, 128, "tenant_id")?;
        validate_text(&req.project_id, 128, "project_id")?;
        validate_text(&req.work_id, 128, "work_id")?;
        validate_text(&req.target_environment, 128, "target_environment")?;
        validate_text(&req.release_version, 256, "release_version")?;
        validate_sha256(&req.artifact_digest, "artifact_digest")?;
        validate_text(&req.delivery_receipt_ref, 2048, "delivery_receipt_ref")?;
        validate_text(&req.recorded_by_actor_id, 128, "recorded_by_actor_id")?;
        if let Some(recipient) = &req.recipient {
            validate_text(recipient, 256, "recipient")?;
        }
        if let Some(receipt_id) = &req.completion_receipt_id {
            validate_text(receipt_id, 128, "completion_receipt_id")?;
        }
        if let Some(reason) = &req.reason
            && (reason.len() > 2048 || reason.chars().any(|c| c.is_control() && c != '\n'))
        {
            return Err(PgError::Protocol("invalid release reason".into()));
        }
        enforce_release_trust_policy(
            tx,
            &req.tenant_id,
            &req.project_id,
            &req.work_id,
            req.trust_level,
            req.automatically_verified,
        )
        .await?;

        lock_work_item(tx, &req.tenant_id, &req.project_id, &req.work_id).await?;
        tx.execute(
            "UPDATE awr_team.delivery_releases
             SET is_current_effective = FALSE
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
               AND target_environment = $4 AND is_current_effective = TRUE",
            &[
                &req.tenant_id,
                &req.project_id,
                &req.work_id,
                &req.target_environment.trim(),
            ],
        )
        .await?;

        let release_id = new_id();
        let recipient = req.recipient.as_deref().map(str::trim);
        let completion_receipt_id = req.completion_receipt_id.as_deref().map(str::trim);
        let reason = req.reason.as_deref().map(str::trim);
        let row = tx
            .query_one(
                "INSERT INTO awr_team.delivery_releases (
                    tenant_id, project_id, release_id, work_id, completion_receipt_id,
                    target_environment, recipient, release_version, artifact_digest,
                    delivery_receipt_ref, post_release_check_status, trust_level,
                    automatically_verified, rollback_of_release_id, is_current_effective,
                    recorded_by_actor_id, reason
                 ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,NULL,TRUE,$14,$15)
                 RETURNING release_id, tenant_id, project_id, work_id, completion_receipt_id,
                           target_environment, recipient, release_version, artifact_digest,
                           delivery_receipt_ref, post_release_check_status, trust_level,
                           automatically_verified, rollback_of_release_id, is_current_effective,
                           recorded_by_actor_id, reason,
                           (extract(epoch FROM created_at) * 1000)::bigint",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &release_id,
                    &req.work_id,
                    &completion_receipt_id,
                    &req.target_environment.trim(),
                    &recipient,
                    &req.release_version.trim(),
                    &req.artifact_digest,
                    &req.delivery_receipt_ref.trim(),
                    &req.post_release_check_status.as_str(),
                    &req.trust_level.as_str(),
                    &req.automatically_verified,
                    &req.recorded_by_actor_id.trim(),
                    &reason,
                ],
            )
            .await?;
        let record = release_from_row(&row)?;
        emit_event(
            tx,
            &req.tenant_id,
            &req.project_id,
            req.recorded_by_actor_id.trim(),
            &req.work_id,
            "delivery.release.recorded",
            json!({
                "release_id": record.release_id,
                "target_environment": record.target_environment,
                "release_version": record.release_version,
                "artifact_digest": record.artifact_digest,
                "post_release_check_status": record.post_release_check_status.as_str(),
                "trust_level": record.trust_level.as_str(),
                "automatically_verified": record.automatically_verified,
            }),
        )
        .await?;
        Ok(record)
    }

    /// Record a rollback of an earlier release while retaining complete chronological history.
    pub async fn record_rollback(
        &self,
        req: &RecordRollbackRequest,
    ) -> PgResult<DeliveryReleaseRecord> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        let record = Self::record_rollback_in_tx(&tx, req).await?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn record_rollback_in_tx(
        tx: &Transaction<'_>,
        req: &RecordRollbackRequest,
    ) -> PgResult<DeliveryReleaseRecord> {
        validate_text(&req.tenant_id, 128, "tenant_id")?;
        validate_text(&req.project_id, 128, "project_id")?;
        validate_text(&req.work_id, 128, "work_id")?;
        validate_text(&req.rollback_of_release_id, 128, "rollback_of_release_id")?;
        validate_text(
            &req.restored_release_version,
            256,
            "restored_release_version",
        )?;
        validate_sha256(&req.restored_artifact_digest, "restored_artifact_digest")?;
        validate_text(&req.delivery_receipt_ref, 2048, "delivery_receipt_ref")?;
        validate_text(&req.recorded_by_actor_id, 128, "recorded_by_actor_id")?;
        validate_text(&req.reason, 2048, "reason")?;

        enforce_release_trust_policy(
            tx,
            &req.tenant_id,
            &req.project_id,
            &req.work_id,
            req.trust_level,
            req.automatically_verified,
        )
        .await?;

        lock_work_item(tx, &req.tenant_id, &req.project_id, &req.work_id).await?;
        let target_row = tx
            .query_opt(
                "SELECT target_environment, recipient, completion_receipt_id
                 FROM awr_team.delivery_releases
                 WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3 AND release_id = $4",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &req.work_id,
                    &req.rollback_of_release_id,
                ],
            )
            .await?
            .ok_or(PgError::PreconditionsChanged)?;
        let target_environment: String = target_row.get(0);
        let recipient: Option<String> = target_row.get(1);
        let completion_receipt_id: Option<String> = target_row.get(2);

        tx.execute(
            "UPDATE awr_team.delivery_releases
             SET is_current_effective = FALSE
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
               AND target_environment = $4 AND is_current_effective = TRUE",
            &[
                &req.tenant_id,
                &req.project_id,
                &req.work_id,
                &target_environment,
            ],
        )
        .await?;

        let release_id = new_id();
        let row = tx
            .query_one(
                "INSERT INTO awr_team.delivery_releases (
                    tenant_id, project_id, release_id, work_id, completion_receipt_id,
                    target_environment, recipient, release_version, artifact_digest,
                    delivery_receipt_ref, post_release_check_status, trust_level,
                    automatically_verified, rollback_of_release_id, is_current_effective,
                    recorded_by_actor_id, reason
                 ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,TRUE,$15,$16)
                 RETURNING release_id, tenant_id, project_id, work_id, completion_receipt_id,
                           target_environment, recipient, release_version, artifact_digest,
                           delivery_receipt_ref, post_release_check_status, trust_level,
                           automatically_verified, rollback_of_release_id, is_current_effective,
                           recorded_by_actor_id, reason,
                           (extract(epoch FROM created_at) * 1000)::bigint",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &release_id,
                    &req.work_id,
                    &completion_receipt_id,
                    &target_environment,
                    &recipient,
                    &req.restored_release_version.trim(),
                    &req.restored_artifact_digest,
                    &req.delivery_receipt_ref.trim(),
                    &req.post_release_check_status.as_str(),
                    &req.trust_level.as_str(),
                    &req.automatically_verified,
                    &req.rollback_of_release_id,
                    &req.recorded_by_actor_id.trim(),
                    &req.reason.trim(),
                ],
            )
            .await?;
        let record = release_from_row(&row)?;
        emit_event(
            tx,
            &req.tenant_id,
            &req.project_id,
            req.recorded_by_actor_id.trim(),
            &req.work_id,
            "delivery.release.rolled_back",
            json!({
                "release_id": record.release_id,
                "rollback_of_release_id": record.rollback_of_release_id,
                "target_environment": record.target_environment,
                "restored_release_version": record.release_version,
                "trust_level": record.trust_level.as_str(),
                "automatically_verified": record.automatically_verified,
                "reason": record.reason,
            }),
        )
        .await?;
        Ok(record)
    }

    /// Return the full chronological release and rollback history for a work item.
    pub async fn list_releases(
        &self,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
        target_environment: Option<&str>,
    ) -> PgResult<Vec<DeliveryReleaseRecord>> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let records =
            Self::list_releases_in_tx(&tx, tenant_id, project_id, work_id, target_environment)
                .await?;
        tx.commit().await?;
        Ok(records)
    }

    pub async fn list_releases_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
        target_environment: Option<&str>,
    ) -> PgResult<Vec<DeliveryReleaseRecord>> {
        let rows = if let Some(env) = target_environment {
            tx.query(
                "SELECT release_id, tenant_id, project_id, work_id, completion_receipt_id,
                        target_environment, recipient, release_version, artifact_digest,
                        delivery_receipt_ref, post_release_check_status, trust_level,
                        automatically_verified, rollback_of_release_id, is_current_effective,
                        recorded_by_actor_id, reason,
                        (extract(epoch FROM created_at) * 1000)::bigint
                 FROM awr_team.delivery_releases
                 WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
                   AND target_environment = $4
                 ORDER BY created_at ASC, release_id ASC",
                &[&tenant_id, &project_id, &work_id, &env],
            )
            .await?
        } else {
            tx.query(
                "SELECT release_id, tenant_id, project_id, work_id, completion_receipt_id,
                        target_environment, recipient, release_version, artifact_digest,
                        delivery_receipt_ref, post_release_check_status, trust_level,
                        automatically_verified, rollback_of_release_id, is_current_effective,
                        recorded_by_actor_id, reason,
                        (extract(epoch FROM created_at) * 1000)::bigint
                 FROM awr_team.delivery_releases
                 WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
                 ORDER BY created_at ASC, release_id ASC",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
        };
        rows.iter().map(release_from_row).collect()
    }

    /// Compute the canonical five-fact completion projection for a work item.
    ///
    /// Evaluates `goal_closable` strictly against the work contract's
    /// `required_completion_stages` and never infers `released_or_delivered`
    /// from `merged` or from a completion receipt.
    pub async fn five_fact_projection(
        &self,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
    ) -> PgResult<FiveFactCompletionProjection> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let projection =
            Self::five_fact_projection_in_tx(&tx, tenant_id, project_id, work_id).await?;
        tx.commit().await?;
        Ok(projection)
    }

    pub async fn five_fact_projection_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
    ) -> PgResult<FiveFactCompletionProjection> {
        let (contract, contract_hash) =
            load_active_contract(tx, tenant_id, project_id, work_id).await?;
        let has_delivery_target: bool = tx
            .query_one(
                "SELECT EXISTS(
                    SELECT 1 FROM awr_team.delivery_selections
                    WHERE tenant_id = $1 AND project_id = $2 AND scope_id = 'main' AND work_id = $3
                 ) OR EXISTS(
                    SELECT 1 FROM awr_team.delivery_integration_intents
                    WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
                 )",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .get(0);
        let required_stages = effective_required_stages(&contract, has_delivery_target);

        let implemented =
            project_implemented(tx, tenant_id, project_id, work_id, &contract_hash).await?;
        let verified = project_verified(
            tx,
            tenant_id,
            project_id,
            work_id,
            &contract,
            &contract_hash,
        )
        .await?;
        let approved = project_approved(tx, tenant_id, project_id, work_id, &contract_hash).await?;
        let merged = project_merged(
            tx,
            tenant_id,
            project_id,
            work_id,
            &contract,
            &required_stages,
            has_delivery_target,
        )
        .await?;
        let releases = Self::list_releases_in_tx(tx, tenant_id, project_id, work_id, None).await?;
        let released_or_delivered =
            project_released(&required_stages, &implemented, &approved, &merged, releases);
        let post_delivery_risk = project_post_delivery_risk(
            tx,
            tenant_id,
            project_id,
            work_id,
            !released_or_delivered.history.is_empty(),
        )
        .await?;

        let mut missing_required_stages = Vec::new();
        for stage in &required_stages {
            let satisfied = match stage {
                CompletionStage::Implemented => {
                    implemented.status == ImplementedFactStatus::Satisfied
                }
                CompletionStage::Verified => verified.status == VerifiedFactStatus::Satisfied,
                CompletionStage::Approved => approved.status == ApprovedFactStatus::Satisfied,
                CompletionStage::Merged => merged.status == MergedFactStatus::Satisfied,
                CompletionStage::ReleasedOrDelivered => {
                    released_or_delivered.status == ReleasedFactStatus::Satisfied
                }
            };
            if !satisfied {
                missing_required_stages.push(*stage);
            }
        }
        let goal_closable = missing_required_stages.is_empty();

        Ok(FiveFactCompletionProjection {
            work_id: work_id.to_owned(),
            contract_hash,
            required_completion_stages: required_stages,
            implemented,
            verified,
            approved,
            merged,
            released_or_delivered,
            goal_closable,
            missing_required_stages,
            post_delivery_risk,
        })
    }

    /// Record a webhook delivery receipt with PostgreSQL `ON CONFLICT DO NOTHING`
    /// deduplication scoped by `(tenant_id, project_id, provider, event_id)`.
    ///
    /// Always records `authoritative_fact = FALSE`: webhooks only wake fresh
    /// authoritative queries and never create facts or authority by themselves.
    pub async fn record_webhook_receipt_dedup(
        &self,
        tenant_id: &str,
        project_id: &str,
        provider: &str,
        event_id: &str,
        event_kind: &str,
        delivery_digest: &str,
    ) -> PgResult<WebhookDedupOutcome> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let outcome = Self::record_webhook_receipt_dedup_in_tx(
            &tx,
            tenant_id,
            project_id,
            provider,
            event_id,
            event_kind,
            delivery_digest,
        )
        .await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn record_webhook_receipt_dedup_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        provider: &str,
        event_id: &str,
        event_kind: &str,
        delivery_digest: &str,
    ) -> PgResult<WebhookDedupOutcome> {
        validate_text(tenant_id, 128, "tenant_id")?;
        validate_text(project_id, 128, "project_id")?;
        validate_text(provider, 64, "provider")?;
        validate_text(event_id, 128, "event_id")?;
        validate_text(event_kind, 128, "event_kind")?;
        validate_sha256(delivery_digest, "delivery_digest")?;
        let inserted = tx
            .execute(
                "INSERT INTO awr_team.delivery_webhook_receipts (
                    tenant_id, project_id, provider, event_id, event_kind,
                    delivery_digest, authoritative_fact
                 ) VALUES ($1, $2, $3, $4, $5, $6, FALSE)
                 ON CONFLICT (tenant_id, project_id, provider, event_id) DO NOTHING",
                &[
                    &tenant_id,
                    &project_id,
                    &provider.trim(),
                    &event_id.trim(),
                    &event_kind.trim(),
                    &delivery_digest,
                ],
            )
            .await?;
        Ok(if inserted == 1 {
            WebhookDedupOutcome::Accepted
        } else {
            WebhookDedupOutcome::Duplicate
        })
    }

    pub async fn get_webhook_receipt(
        &self,
        tenant_id: &str,
        project_id: &str,
        provider: &str,
        event_id: &str,
    ) -> PgResult<Option<WebhookReceiptRecord>> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT tenant_id, project_id, provider, event_id, event_kind,
                        delivery_digest, authoritative_fact,
                        (extract(epoch FROM received_at) * 1000)::bigint
                 FROM awr_team.delivery_webhook_receipts
                 WHERE tenant_id = $1 AND project_id = $2 AND provider = $3 AND event_id = $4",
                &[&tenant_id, &project_id, &provider, &event_id],
            )
            .await?;
        tx.commit().await?;
        Ok(row.map(|r| WebhookReceiptRecord {
            tenant_id: r.get(0),
            project_id: r.get(1),
            provider: r.get(2),
            event_id: r.get(3),
            event_kind: r.get(4),
            delivery_digest: r.get(5),
            authoritative_fact: r.get(6),
            received_at_unix_ms: r.get(7),
        }))
    }
}

fn validate_text(value: &str, max_bytes: usize, field: &str) -> PgResult<()> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || value.len() > max_bytes
        || value.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(PgError::Protocol(format!("invalid {field}")));
    }
    Ok(())
}

fn validate_sha256(value: &str, field: &str) -> PgResult<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(PgError::Protocol(format!(
            "{field} must be a 64-character lowercase hexadecimal SHA-256 digest"
        )));
    }
    Ok(())
}

async fn lock_work_item(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
) -> PgResult<()> {
    tx.query_opt(
        "SELECT id FROM awr_team.work_items
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 FOR UPDATE",
        &[&tenant_id, &project_id, &work_id],
    )
    .await?
    .ok_or(PgError::PreconditionsChanged)?;
    Ok(())
}

async fn load_active_contract(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
) -> PgResult<(WorkContract, String)> {
    let row = tx
        .query_opt(
            "SELECT c.contract_json, c.contract_hash
             FROM awr_team.work_contracts c
             JOIN awr_team.projects p
               ON p.tenant_id = c.tenant_id AND p.id = c.project_id
              AND p.active_snapshot_id = c.snapshot_id
             WHERE c.tenant_id = $1 AND c.project_id = $2
               AND c.scope_id = 'main' AND c.work_id = $3",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
    let row = match row {
        Some(row) => row,
        None => tx
            .query_opt(
                "SELECT c.contract_json, c.contract_hash
                 FROM awr_team.work_contracts c
                 JOIN awr_team.source_snapshots s
                   ON s.tenant_id = c.tenant_id AND s.project_id = c.project_id AND s.id = c.snapshot_id
                 WHERE c.tenant_id = $1 AND c.project_id = $2
                   AND c.scope_id = 'main' AND c.work_id = $3
                 ORDER BY s.created_at DESC, c.snapshot_id DESC LIMIT 1",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .ok_or(PgError::PreconditionsChanged)?,
    };
    let contract_json: Value = row.get(0);
    let contract_hash: String = row.get(1);
    let contract: WorkContract =
        serde_json::from_value(contract_json).map_err(|_| PgError::SourceDivergence)?;
    Ok((contract, contract_hash))
}

async fn enforce_release_trust_policy(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    trust_level: ReleaseTrustLevel,
    automatically_verified: bool,
) -> PgResult<()> {
    if trust_level == ReleaseTrustLevel::OperatorRecorded {
        if automatically_verified {
            return Err(PgError::EvidenceInvalid);
        }
        let (contract, _) = load_active_contract(tx, tenant_id, project_id, work_id).await?;
        let allowed = contract
            .manual_attestation_policy
            .as_ref()
            .is_some_and(|policy| policy.allow_operator_recorded_release);
        if !allowed {
            return Err(PgError::Forbidden);
        }
    }
    Ok(())
}

fn release_from_row(row: &Row) -> PgResult<DeliveryReleaseRecord> {
    Ok(DeliveryReleaseRecord {
        release_id: row.get(0),
        tenant_id: row.get(1),
        project_id: row.get(2),
        work_id: row.get(3),
        completion_receipt_id: row.get(4),
        target_environment: row.get(5),
        recipient: row.get(6),
        release_version: row.get(7),
        artifact_digest: row.get(8),
        delivery_receipt_ref: row.get(9),
        post_release_check_status: PostReleaseCheckStatus::parse(row.get(10))?,
        trust_level: ReleaseTrustLevel::parse(row.get(11))?,
        automatically_verified: row.get(12),
        rollback_of_release_id: row.get(13),
        is_current_effective: row.get(14),
        recorded_by_actor_id: row.get(15),
        reason: row.get(16),
        created_at_unix_ms: row.get(17),
    })
}

fn effective_required_stages(
    contract: &WorkContract,
    has_delivery_target: bool,
) -> Vec<CompletionStage> {
    if !contract.required_completion_stages.is_empty() {
        return contract.required_completion_stages.clone();
    }
    let mut stages = vec![CompletionStage::Implemented];
    if !contract.verification_requirements.is_empty() {
        stages.push(CompletionStage::Verified);
    }
    if contract.completion_policy != "self_attest" {
        stages.push(CompletionStage::Approved);
    }
    if has_delivery_target {
        stages.push(CompletionStage::Merged);
    }
    stages
}

async fn project_implemented(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract_hash: &str,
) -> PgResult<ImplementedFact> {
    if let Some(exec) = tx
        .query_opt(
            "SELECT id, result_digest, executor_actor_id, state
             FROM awr_team.executions
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
               AND contract_hash = $4 AND state = 'succeeded'
             ORDER BY fence DESC, id DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id, &contract_hash],
        )
        .await?
    {
        let execution_id: String = exec.get(0);
        let result_digest: Option<String> = exec.get(1);
        let implementer_actor_id: String = exec.get(2);
        if let Some(digest) = result_digest {
            return Ok(ImplementedFact {
                status: ImplementedFactStatus::Satisfied,
                artifact_digest: Some(digest),
                execution_id: Some(execution_id),
                implementer_actor_id: Some(implementer_actor_id),
            });
        }
        return Ok(ImplementedFact {
            status: ImplementedFactStatus::ReportedOnly,
            artifact_digest: None,
            execution_id: Some(execution_id),
            implementer_actor_id: Some(implementer_actor_id),
        });
    }

    if let Some(ev) = tx
        .query_opt(
            "SELECT e.output_digest, e.execution_id, e.created_by, a.state
             FROM awr_team.evidence e
             LEFT JOIN awr_team.artifacts a
               ON a.tenant_id = e.tenant_id AND a.project_id = e.project_id AND a.id = e.artifact_id
             WHERE e.tenant_id = $1 AND e.project_id = $2 AND e.work_id = $3
               AND e.contract_hash = $4
             ORDER BY e.created_at DESC, e.id DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id, &contract_hash],
        )
        .await?
    {
        let output_digest: Option<String> = ev.get(0);
        let execution_id: Option<String> = ev.get(1);
        let created_by: String = ev.get(2);
        let artifact_state: Option<String> = ev.get(3);
        let status = if output_digest.is_some()
            && matches!(artifact_state.as_deref(), Some("finalized" | "retained"))
        {
            ImplementedFactStatus::Satisfied
        } else {
            ImplementedFactStatus::ReportedOnly
        };
        return Ok(ImplementedFact {
            status,
            artifact_digest: output_digest,
            execution_id,
            implementer_actor_id: Some(created_by),
        });
    }

    Ok(ImplementedFact {
        status: ImplementedFactStatus::Missing,
        artifact_digest: None,
        execution_id: None,
        implementer_actor_id: None,
    })
}

async fn project_verified(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract: &WorkContract,
    contract_hash: &str,
) -> PgResult<VerifiedFact> {
    let required_checks = contract.verification_requirements.clone();
    let mut runs = Vec::new();
    let mut current_outcomes: BTreeMap<String, String> = BTreeMap::new();
    let mut any_failed = false;
    let mut any_stale = false;

    let fact_rows = tx
        .query(
            "SELECT f.envelope_json
             FROM awr_team.delivery_fact_heads h
             JOIN awr_team.delivery_facts f
               ON f.tenant_id = h.tenant_id AND f.project_id = h.project_id AND f.id = h.fact_id
             WHERE h.tenant_id = $1 AND h.project_id = $2 AND h.work_id = $3
               AND f.envelope_json->'record'->>'kind' = 'verification'
             ORDER BY h.generation DESC, h.slot ASC",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
    for row in fact_rows {
        let envelope_val: Value = row.get(0);
        if let Ok(envelope) = serde_json::from_value::<DeliveryEnvelope>(envelope_val)
            && let DeliveryRecord::Verification(run) = envelope.record
        {
            let outcome = match run.outcome {
                VerificationOutcome::Passed => "passed",
                VerificationOutcome::Failed => "failed",
                VerificationOutcome::Running => "running",
                VerificationOutcome::Unknown => "unknown",
            };
            if run.binding.contract_hash == contract_hash {
                if run.outcome == VerificationOutcome::Failed {
                    any_failed = true;
                }
                current_outcomes
                    .entry(run.check.clone())
                    .or_insert_with(|| outcome.to_owned());
                runs.push(VerificationRunSummary {
                    check: run.check,
                    run_id: run.run_id,
                    outcome: outcome.to_owned(),
                    input_digest: run.binding.source_revision.map(|r| r.value),
                    source: run.provenance.source.as_str().to_owned(),
                });
            } else {
                any_stale = true;
            }
        }
    }

    let ev_rows = tx
        .query(
            "SELECT id, contract_hash, input_digest, trust_basis, payload_json
             FROM awr_team.evidence
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
               AND evidence_kind IN ('report', 'artifact')
             ORDER BY created_at DESC, id DESC LIMIT 32",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
    let mut current_evidence_passed = false;
    for row in ev_rows {
        let ev_id: String = row.get(0);
        let ev_hash: String = row.get(1);
        let input_digest: Option<String> = row.get(2);
        let trust_basis: String = row.get(3);
        let payload: Value = row.get(4);
        if ev_hash != contract_hash {
            any_stale = true;
            continue;
        }
        let passed = payload.get("passed").and_then(Value::as_bool);
        if passed == Some(false) {
            any_failed = true;
            runs.push(VerificationRunSummary {
                check: payload
                    .get("check")
                    .and_then(Value::as_str)
                    .unwrap_or("evidence.report")
                    .to_owned(),
                run_id: ev_id,
                outcome: "failed".into(),
                input_digest,
                source: trust_basis,
            });
        } else if passed == Some(true) {
            current_evidence_passed = true;
            if let Some(check) = payload.get("check").and_then(Value::as_str) {
                current_outcomes
                    .entry(check.to_owned())
                    .or_insert_with(|| "passed".into());
            }
            if let Some(checks) = payload.get("verified_checks").and_then(Value::as_array) {
                for c in checks.iter().filter_map(Value::as_str) {
                    current_outcomes
                        .entry(c.to_owned())
                        .or_insert_with(|| "passed".into());
                }
            }
            runs.push(VerificationRunSummary {
                check: payload
                    .get("check")
                    .and_then(Value::as_str)
                    .unwrap_or("evidence.report")
                    .to_owned(),
                run_id: ev_id,
                outcome: "passed".into(),
                input_digest,
                source: trust_basis,
            });
        }
    }

    let status = if any_failed {
        VerifiedFactStatus::Failed
    } else if !required_checks.is_empty() {
        let all_checks_passed = required_checks
            .iter()
            .all(|req| current_outcomes.get(req).map(String::as_str) == Some("passed"));
        if all_checks_passed || (current_outcomes.is_empty() && current_evidence_passed) {
            VerifiedFactStatus::Satisfied
        } else if any_stale && runs.is_empty() {
            VerifiedFactStatus::Stale
        } else if runs.is_empty() {
            VerifiedFactStatus::NotExecuted
        } else {
            VerifiedFactStatus::NotExecuted
        }
    } else if current_evidence_passed
        || current_outcomes.values().any(|outcome| outcome == "passed")
    {
        VerifiedFactStatus::Satisfied
    } else if any_stale {
        VerifiedFactStatus::Stale
    } else {
        VerifiedFactStatus::Missing
    };

    Ok(VerifiedFact {
        status,
        required_checks,
        runs,
    })
}

async fn project_approved(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract_hash: &str,
) -> PgResult<ApprovedFact> {
    let round = tx
        .query_opt(
            "SELECT id, round_index, state, contract_hash
             FROM awr_team.review_rounds
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
             ORDER BY round_index DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
    let Some(round) = round else {
        return Ok(ApprovedFact {
            status: ApprovedFactStatus::Missing,
            reviewer_actor_id: None,
            independence_kind: None,
            approval_basis: None,
            round_id: None,
            round_index: None,
        });
    };
    let round_id: String = round.get(0);
    let round_index: i32 = round.get(1);
    let round_state: String = round.get(2);
    let round_contract_hash: String = round.get(3);

    let decision = tx
        .query_opt(
            "SELECT reviewer_actor_id, decision, independence_kind, approval_basis
             FROM awr_team.review_decisions
             WHERE tenant_id = $1 AND project_id = $2 AND review_round_id = $3
             ORDER BY created_at DESC, id DESC LIMIT 1",
            &[&tenant_id, &project_id, &round_id],
        )
        .await?;
    let (reviewer_actor_id, decision_kind, independence_kind, approval_basis) = match decision {
        Some(row) => (
            Some(row.get::<_, String>(0)),
            Some(row.get::<_, String>(1)),
            Some(row.get::<_, String>(2)),
            Some(row.get::<_, String>(3)),
        ),
        None => (None, None, None, None),
    };

    let status = if round_state == "invalidated" || round_contract_hash != contract_hash {
        ApprovedFactStatus::Invalidated
    } else if round_state == "approved" && decision_kind.as_deref() == Some("approve") {
        if independence_kind.as_deref() == Some(crate::review::simulated_member::INDEPENDENCE) {
            ApprovedFactStatus::SimulatedOnly
        } else {
            ApprovedFactStatus::Satisfied
        }
    } else {
        ApprovedFactStatus::Missing
    };

    Ok(ApprovedFact {
        status,
        reviewer_actor_id,
        independence_kind,
        approval_basis,
        round_id: Some(round_id),
        round_index: Some(round_index),
    })
}

async fn project_merged(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract: &WorkContract,
    required_stages: &[CompletionStage],
    has_delivery_target: bool,
) -> PgResult<MergedFact> {
    let allow_operator_integration = contract
        .manual_attestation_policy
        .as_ref()
        .is_some_and(|policy| policy.allow_operator_recorded_integration);

    // 1. Prefer confirmed integration intents with bound confirmation facts.
    if let Some(row) = tx
        .query_opt(
            "SELECT f.envelope_json, f.inbox_id
             FROM awr_team.delivery_integration_intents d
             JOIN awr_team.delivery_facts f
               ON f.tenant_id = d.tenant_id AND f.project_id = d.project_id
              AND f.id = d.confirmation_fact_id
             WHERE d.tenant_id = $1 AND d.project_id = $2 AND d.work_id = $3
               AND d.state = 'confirmed'
             ORDER BY d.created_at DESC, d.id DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
        && let Some(merged) = evaluate_integration_observation_row(
            tx,
            tenant_id,
            project_id,
            row.get(0),
            row.get(1),
            allow_operator_integration,
        )
        .await?
    {
        return Ok(merged);
    }

    // 2. Otherwise inspect current integration_observation heads (e.g. pull-only / external merge).
    let heads = tx
        .query(
            "SELECT f.envelope_json, f.inbox_id
             FROM awr_team.delivery_fact_heads h
             JOIN awr_team.delivery_facts f
               ON f.tenant_id = h.tenant_id AND f.project_id = h.project_id AND f.id = h.fact_id
             WHERE h.tenant_id = $1 AND h.project_id = $2 AND h.work_id = $3
               AND f.envelope_json->'record'->>'kind' = 'integration_observation'
             ORDER BY h.generation DESC, h.slot ASC LIMIT 8",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
    for row in heads {
        if let Some(merged) = evaluate_integration_observation_row(
            tx,
            tenant_id,
            project_id,
            row.get(0),
            row.get(1),
            allow_operator_integration,
        )
        .await?
        {
            return Ok(merged);
        }
    }

    let status = if has_delivery_target {
        MergedFactStatus::Pending
    } else if !required_stages.contains(&CompletionStage::Merged) {
        MergedFactStatus::NotApplicable
    } else {
        MergedFactStatus::Missing
    };
    Ok(MergedFact {
        status,
        target_commit: None,
        content_proof_kind: None,
        target_checks_verified: None,
        trust_level: None,
        automatically_verified: false,
    })
}

async fn evaluate_integration_observation_row(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    envelope_val: Value,
    inbox_id: String,
    allow_operator_integration: bool,
) -> PgResult<Option<MergedFact>> {
    let Ok(envelope) = serde_json::from_value::<DeliveryEnvelope>(envelope_val) else {
        return Ok(None);
    };
    let DeliveryRecord::IntegrationObservation(obs) = envelope.record else {
        return Ok(None);
    };
    if obs.outcome != IntegrationOutcome::Applied {
        return Ok(None);
    }
    let Some(result_rev) = obs.result_revision.as_ref() else {
        return Ok(None);
    };

    if obs.provenance.source == FactSource::OperatorRecorded {
        if !allow_operator_integration {
            return Ok(None);
        }
        return Ok(Some(MergedFact {
            status: MergedFactStatus::Satisfied,
            target_commit: Some(result_rev.value.clone()),
            content_proof_kind: Some("operator_recorded".into()),
            target_checks_verified: None,
            trust_level: Some("operator_recorded".into()),
            automatically_verified: false,
        }));
    }

    if obs.provenance.source != FactSource::AdapterObservation {
        return Ok(None);
    }

    if obs.binding.source_revision.as_ref() == Some(result_rev) {
        return Ok(Some(MergedFact {
            status: MergedFactStatus::Satisfied,
            target_commit: Some(result_rev.value.clone()),
            content_proof_kind: Some("exact_revision".into()),
            target_checks_verified: Some(true),
            trust_level: Some("adapter_observation".into()),
            automatically_verified: true,
        }));
    }

    let proof_rows = tx
        .query(
            "SELECT envelope_json FROM awr_team.delivery_facts
             WHERE tenant_id = $1 AND project_id = $2 AND inbox_id = $3
               AND envelope_json->'record'->>'kind' = 'integration_content_proof'
             ORDER BY id ASC LIMIT 16",
            &[&tenant_id, &project_id, &inbox_id],
        )
        .await?;
    for row in proof_rows {
        let Ok(proof_env) = serde_json::from_value::<DeliveryEnvelope>(row.get(0)) else {
            continue;
        };
        let DeliveryRecord::IntegrationContentProof(proof) = proof_env.record else {
            continue;
        };
        if proof.observation_reference != obs.external_reference {
            continue;
        }
        if proof.proves_observation(&obs).unwrap_or(false) {
            let target_checks_verified = match &proof.witness {
                IntegrationContentWitness::EquivalentMovedTargetDiff {
                    target_checks_verified,
                    ..
                } => Some(*target_checks_verified),
                _ => Some(true),
            };
            return Ok(Some(MergedFact {
                status: MergedFactStatus::Satisfied,
                target_commit: Some(result_rev.value.clone()),
                content_proof_kind: Some(proof.witness.kind().to_owned()),
                target_checks_verified,
                trust_level: Some("adapter_observation".into()),
                automatically_verified: true,
            }));
        }
    }
    Ok(None)
}

fn project_released(
    required_stages: &[CompletionStage],
    implemented: &ImplementedFact,
    approved: &ApprovedFact,
    merged: &MergedFact,
    history: Vec<DeliveryReleaseRecord>,
) -> ReleasedOrDeliveredFact {
    let required = required_stages.contains(&CompletionStage::ReleasedOrDelivered);
    if history.is_empty() {
        let status = if !required {
            ReleasedFactStatus::NotApplicable
        } else if implemented.status == ImplementedFactStatus::Satisfied
            || approved.status == ApprovedFactStatus::Satisfied
            || merged.status == MergedFactStatus::Satisfied
        {
            ReleasedFactStatus::Pending
        } else {
            ReleasedFactStatus::Missing
        };
        return ReleasedOrDeliveredFact {
            status,
            current_effective_release_id: None,
            current_effective_version: None,
            target_environment: None,
            trust_level: None,
            automatically_verified: false,
            history,
        };
    }

    let current = history
        .iter()
        .rev()
        .find(|r| r.is_current_effective)
        .or_else(|| history.last())
        .cloned();
    if let Some(effective) = current {
        let status = if effective.rollback_of_release_id.is_some() {
            ReleasedFactStatus::RolledBack
        } else if matches!(
            effective.post_release_check_status,
            PostReleaseCheckStatus::Passed | PostReleaseCheckStatus::NotRequired
        ) {
            ReleasedFactStatus::Satisfied
        } else {
            ReleasedFactStatus::Pending
        };
        ReleasedOrDeliveredFact {
            status,
            current_effective_release_id: Some(effective.release_id),
            current_effective_version: Some(effective.release_version),
            target_environment: Some(effective.target_environment),
            trust_level: Some(effective.trust_level),
            automatically_verified: effective.automatically_verified,
            history,
        }
    } else {
        ReleasedOrDeliveredFact {
            status: ReleasedFactStatus::Missing,
            current_effective_release_id: None,
            current_effective_version: None,
            target_environment: None,
            trust_level: None,
            automatically_verified: false,
            history,
        }
    }
}

async fn project_post_delivery_risk(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    has_releases: bool,
) -> PgResult<PostDeliveryRisk> {
    let has_completion: bool = tx
        .query_one(
            "SELECT EXISTS(
                SELECT 1 FROM awr_team.completion_receipts
                WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
             )",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
        .get(0);
    let revoked_export_ids: Vec<String> = tx
        .query(
            "SELECT id FROM awr_team.workstream_artifact_exports
             WHERE tenant_id = $1 AND project_id = $2
               AND provider_work_id = $3 AND status = 'revoked'
             ORDER BY created_at ASC, id ASC",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    let invalidated_review_round_ids: Vec<String> = tx
        .query(
            "SELECT id FROM awr_team.review_rounds
             WHERE tenant_id = $1 AND project_id = $2
               AND work_id = $3 AND state = 'invalidated'
             ORDER BY round_index ASC, id ASC",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect();

    let mut reasons = Vec::new();
    let mut seen = BTreeSet::new();
    if !revoked_export_ids.is_empty() && seen.insert("revoked_export") {
        reasons.push(format!(
            "{} exported artifact disclosure(s) revoked after delivery",
            revoked_export_ids.len()
        ));
    }
    let post_delivery_invalidated =
        (has_completion || has_releases) && !invalidated_review_round_ids.is_empty();
    if post_delivery_invalidated && seen.insert("invalidated_approval") {
        reasons.push(format!(
            "{} review round(s) invalidated after completion or delivery",
            invalidated_review_round_ids.len()
        ));
    }
    let has_risk = !revoked_export_ids.is_empty() || post_delivery_invalidated;
    Ok(PostDeliveryRisk {
        has_risk,
        revoked_export_ids,
        invalidated_review_round_ids,
        reasons,
    })
}
