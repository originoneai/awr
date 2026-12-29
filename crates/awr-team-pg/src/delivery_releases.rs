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
    DeliveryCandidate, DeliveryEnvelope, DeliveryRecord, FactSource, IntegrationContentWitness,
    IntegrationOutcome, VerificationOutcome,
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
    Revoked,
    Stale,
    NotExecuted,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRunSummary {
    pub check: String,
    /// The check label describes a report, not an individually attributed check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summary_only: bool,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub runs_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_runs: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_required_checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_checks: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed_checks_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_evidence_ids: Vec<String>,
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
    /// A current receipt meets the default simulated-member policy. This
    /// grants neither formal approval nor permission to close the goal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub simulated_review_completion: bool,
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
        let record = Self::record_release_core_in_tx(tx, req).await?;
        emit_event(
            tx,
            &req.tenant_id,
            &req.project_id,
            req.recorded_by_actor_id.trim(),
            &req.work_id,
            "delivery.release.recorded",
            release_recorded_event_payload(&record),
        )
        .await?;
        Ok(record)
    }

    pub(crate) async fn record_release_core_in_tx(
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
        let completion_receipt_id = req.completion_receipt_id.as_deref().map(str::trim);
        if let Some(receipt_id) = completion_receipt_id {
            validate_text(receipt_id, 128, "completion_receipt_id")?;
            let receipt_row = tx
                .query_opt(
                    "SELECT work_id FROM awr_team.completion_receipts
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    &[&req.tenant_id, &req.project_id, &receipt_id],
                )
                .await?
                .ok_or(PgError::EvidenceInvalid)?;
            let receipt_work_id: String = receipt_row.get(0);
            if receipt_work_id != req.work_id {
                return Err(PgError::EvidenceInvalid);
            }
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
        release_from_row(&row)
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
        let record = Self::record_rollback_core_in_tx(tx, req).await?;
        emit_event(
            tx,
            &req.tenant_id,
            &req.project_id,
            req.recorded_by_actor_id.trim(),
            &req.work_id,
            "delivery.release.rolled_back",
            release_rolled_back_event_payload(&record),
        )
        .await?;
        Ok(record)
    }

    pub(crate) async fn record_rollback_core_in_tx(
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
                "SELECT target_environment, recipient, completion_receipt_id, is_current_effective
                 FROM awr_team.delivery_releases
                 WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3 AND release_id = $4
                 FOR UPDATE",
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
        let raw_completion_receipt_id: Option<String> = target_row.get(2);
        let is_current_effective: bool = target_row.get(3);
        if !is_current_effective {
            return Err(PgError::PreconditionsChanged);
        }
        // Never propagate a historical cross-work or missing completion receipt
        // onto a newly created effective rollback row.
        let completion_receipt_id = match raw_completion_receipt_id {
            Some(rid) => {
                let belongs = tx
                    .query_opt(
                        "SELECT work_id FROM awr_team.completion_receipts
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        &[&req.tenant_id, &req.project_id, &rid],
                    )
                    .await?
                    .is_some_and(|r| r.get::<_, String>(0) == req.work_id);
                if belongs { Some(rid) } else { None }
            }
            None => None,
        };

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
        release_from_row(&row)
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
    /// Closure requires the contract's completion stages and no open wait.
    /// Never infer `released_or_delivered` from `merged` or a completion receipt.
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
        let (mut contract, contract_hash, is_live_snapshot) =
            load_active_contract(tx, tenant_id, project_id, work_id).await?;
        if !is_live_snapshot {
            // Historical snapshots may still be read for diagnostics, but their
            // manual attestation opt-ins are never active release/integration policy.
            contract.manual_attestation_policy = None;
        }
        Self::five_fact_projection_with_contract_in_tx(
            tx,
            tenant_id,
            project_id,
            work_id,
            contract,
            contract_hash,
        )
        .await
    }

    /// Compute the five-fact projection pinned to a specific source snapshot inside
    /// an existing transaction (for live `work.observe` / `work.snapshot` /
    /// `delivery.inspect` / `completion.inspect` reads). Returns `Ok(None)` when
    /// no contract exists for `(snapshot_id, work_id)`.
    pub(crate) async fn five_fact_projection_for_snapshot_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        snapshot_id: &str,
        work_id: &str,
    ) -> PgResult<Option<FiveFactCompletionProjection>> {
        let Some((contract, contract_hash)) =
            load_contract_for_snapshot(tx, tenant_id, project_id, snapshot_id, work_id).await?
        else {
            return Ok(None);
        };
        Ok(Some(
            Self::five_fact_projection_with_contract_in_tx(
                tx,
                tenant_id,
                project_id,
                work_id,
                contract,
                contract_hash,
            )
            .await?,
        ))
    }

    /// Validate an evidence payload and execution epoch against any active
    /// Validate an evidence row against the active `delivery_selections` +
    /// `delivery_candidates` binding (when present) and the current project
    /// `coordinator_epoch` (both selected and unselected).
    /// Used by legacy `ReviewStore::complete` and non-agent completion/admission
    /// gates so stale/rotated selections, prior-epoch executions/events, and
    /// contradictory declared candidate fields fail closed consistently.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn validate_evidence_against_active_selection_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
        contract_hash: &str,
        evidence_id: &str,
        payload: &Value,
        exec_epoch: Option<&str>,
    ) -> PgResult<()> {
        let current_epoch: String = tx
            .query_opt(
                "SELECT coordinator_epoch FROM awr_team.projects
                 WHERE tenant_id = $1 AND id = $2",
                &[&tenant_id, &project_id],
            )
            .await?
            .map(|r| r.get(0))
            .unwrap_or_default();
        let exec_epoch = exec_epoch.filter(|s| !s.is_empty());
        if let Some(sel) =
            load_active_selection(tx, tenant_id, project_id, work_id, contract_hash).await?
        {
            if !sel.is_current {
                return Err(PgError::PreconditionsChanged);
            }
            if !evidence_payload_matches_candidate(payload, &sel.candidate, &sel.binding_digest) {
                return Err(PgError::EvidenceInvalid);
            }
            let ev_art = tx
                .query_opt(
                    "SELECT execution_id, artifact_id, output_digest FROM awr_team.evidence
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    &[&tenant_id, &project_id, &evidence_id],
                )
                .await?;
            let (ev_execution_id, ev_artifact_id, ev_output_digest): (
                Option<String>,
                Option<String>,
                Option<String>,
            ) = match ev_art {
                Some(r) => (r.get(0), r.get(1), r.get(2)),
                None => return Err(PgError::EvidenceInvalid),
            };
            if !current_epoch.is_empty() {
                if ev_execution_id.is_some() {
                    if exec_epoch != Some(current_epoch.as_str()) {
                        return Err(PgError::EvidenceInvalid);
                    }
                } else {
                    let event_epoch: Option<String> = tx
                        .query_opt(
                            "SELECT payload_json->>'coordinator_epoch'
                             FROM awr_team.events
                             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
                               AND event_type = 'evidence.recorded'
                               AND payload_json->>'evidence_id' = $4
                               AND payload_json ? 'coordinator_epoch'
                               AND jsonb_typeof(payload_json->'coordinator_epoch') = 'string'
                               AND COALESCE(payload_json->>'coordinator_epoch', '') <> ''
                             ORDER BY project_revision DESC, event_index DESC
                             LIMIT 1",
                            &[&tenant_id, &project_id, &work_id, &evidence_id],
                        )
                        .await?
                        .and_then(|r| r.get::<_, Option<String>>(0))
                        .filter(|s| !s.is_empty());
                    if event_epoch.as_deref() != Some(current_epoch.as_str()) {
                        return Err(PgError::EvidenceInvalid);
                    }
                }
            }
            Box::pin(crate::delivery_sync::completion::artifact_refs(
                tx,
                tenant_id,
                project_id,
                &sel.candidate,
                &sel.binding_digest,
                crate::delivery_sync::completion::AcceptedEvidence {
                    payload,
                    artifact_id: ev_artifact_id.as_deref(),
                    output_digest: ev_output_digest.as_deref(),
                },
                (!current_epoch.is_empty()).then_some(current_epoch.as_str()),
            ))
            .await?;
            return Ok(());
        }
        // Unselected work: reject explicitly candidate-bound evidence when no
        // active selection exists, and validate known execution/event epochs.
        if payload.get("delivery_candidate_digest").is_some() {
            return Err(PgError::EvidenceInvalid);
        }
        if !current_epoch.is_empty() {
            if let Some(ep) = exec_epoch {
                if ep != current_epoch.as_str() {
                    return Err(PgError::EvidenceInvalid);
                }
            } else {
                let event_epoch: Option<String> = tx
                    .query_opt(
                        "SELECT payload_json->>'coordinator_epoch'
                         FROM awr_team.events
                         WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
                           AND event_type = 'evidence.recorded'
                           AND payload_json->>'evidence_id' = $4
                           AND payload_json ? 'coordinator_epoch'
                           AND jsonb_typeof(payload_json->'coordinator_epoch') = 'string'
                           AND COALESCE(payload_json->>'coordinator_epoch', '') <> ''
                         ORDER BY project_revision DESC, event_index DESC
                         LIMIT 1",
                        &[&tenant_id, &project_id, &work_id, &evidence_id],
                    )
                    .await?
                    .and_then(|r| r.get::<_, Option<String>>(0))
                    .filter(|s| !s.is_empty());
                if let Some(ep) = event_epoch.as_deref()
                    && ep != current_epoch.as_str()
                {
                    return Err(PgError::EvidenceInvalid);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn has_unrecovered_verification_failure_with_contract_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
        contract: &WorkContract,
        contract_hash: &str,
        target_artifact_digest: Option<&str>,
        target_execution_id: Option<&str>,
    ) -> PgResult<bool> {
        let current_epoch: String = tx
            .query_opt(
                "SELECT coordinator_epoch FROM awr_team.projects
                 WHERE tenant_id = $1 AND id = $2",
                &[&tenant_id, &project_id],
            )
            .await?
            .map(|r| r.get(0))
            .unwrap_or_default();
        let selected = Box::pin(load_active_selection_with_mode(
            tx,
            tenant_id,
            project_id,
            work_id,
            contract_hash,
            true,
        ))
        .await?;
        let reopened =
            crate::workstream_command::reopen::last_reopen(tx, tenant_id, project_id, work_id)
                .await?;
        let (eval_artifact_digest, eval_execution_id) = if target_artifact_digest.is_some()
            || target_execution_id.is_some()
        {
            (
                target_artifact_digest.map(str::to_owned),
                target_execution_id.map(str::to_owned),
            )
        } else {
            let implemented =
                project_implemented(tx, tenant_id, project_id, work_id, contract_hash, reopened)
                    .await?;
            (implemented.artifact_digest, implemented.execution_id)
        };
        let (verified, has_non_passing_required_rerun) = Box::pin(project_verified_detailed(
            tx,
            tenant_id,
            project_id,
            work_id,
            contract,
            contract_hash,
            &current_epoch,
            selected.as_ref(),
            eval_artifact_digest.as_deref(),
            eval_execution_id.as_deref(),
            reopened,
        ))
        .await?;
        Ok(verified.status == VerifiedFactStatus::Failed || has_non_passing_required_rerun)
    }

    /// Legacy-compatible entry point for `ReviewStore::complete`, where the
    /// loaded contract JSON may include an injected `contract_hash` field or
    /// minimal legacy schema fields.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn has_unrecovered_verification_failure_for_raw_contract_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
        raw_contract_json: &Value,
        contract_hash: &str,
        target_artifact_digest: Option<&str>,
        target_execution_id: Option<&str>,
    ) -> PgResult<bool> {
        let mut cleaned = raw_contract_json.clone();
        if let Some(obj) = cleaned.as_object_mut() {
            obj.remove("contract_hash");
        }
        let contract = match serde_json::from_value::<WorkContract>(cleaned) {
            Ok(parsed) => parsed,
            Err(_) => {
                let verification_requirements: Vec<String> = raw_contract_json
                    .get("verification_requirements")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                if verification_requirements.is_empty() {
                    return Ok(false);
                }
                let completion_policy = raw_contract_json
                    .get("completion_policy")
                    .and_then(Value::as_str)
                    .unwrap_or("trusted_execution_and_review")
                    .to_owned();
                WorkContract {
                    codec: WorkContract::CODEC.into(),
                    work_id: awr_team::WorkId::new(work_id)
                        .unwrap_or_else(|_| awr_team::WorkId::new("legacy-work").unwrap()),
                    external_key: work_id.to_owned(),
                    goals: vec![],
                    hard_rules: vec![],
                    scope_paths: vec![],
                    acceptance: vec![],
                    required_dependencies: vec![],
                    completion_policy,
                    verification_requirements,
                    dependency_acceptance: BTreeMap::new(),
                    execution_settlement: None,
                    examples: None,
                    logical_resources: vec![],
                    required_completion_stages: vec![],
                    manual_attestation_policy: None,
                }
            }
        };
        Self::has_unrecovered_verification_failure_with_contract_in_tx(
            tx,
            tenant_id,
            project_id,
            work_id,
            &contract,
            contract_hash,
            target_artifact_digest,
            target_execution_id,
        )
        .await
    }

    async fn five_fact_projection_with_contract_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
        mut contract: WorkContract,
        contract_hash: String,
    ) -> PgResult<FiveFactCompletionProjection> {
        let contract_body_valid = contract.work_id.as_str() == work_id
            && contract.hash().ok().as_deref() == Some(contract_hash.as_str());
        if !contract_body_valid {
            // A stored contract body that no longer matches its recorded hash cannot
            // activate manual attestation opt-ins or grant live completion eligibility.
            contract.manual_attestation_policy = None;
        }
        let default_simulation = contract_body_valid
            && contract.completion_policy == crate::review::simulated_member::POLICY
            && contract.required_completion_stages.is_empty();
        let work_state = tx
            .query_one(
                "SELECT EXISTS(
                    SELECT 1 FROM awr_team.delivery_selections
                    WHERE tenant_id = $1 AND project_id = $2 AND scope_id = 'main' AND work_id = $3
                 ) OR EXISTS(
                    SELECT 1 FROM awr_team.delivery_integration_intents
                    WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
                 ), EXISTS(
                    SELECT 1 FROM awr_team.wait_items
                    WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3 AND state = 'open'
                 ), CASE WHEN $4 THEN (
                    SELECT r.id FROM awr_team.work_runtime w
                    JOIN awr_team.completion_receipts r
                      ON r.tenant_id=w.tenant_id AND r.project_id=w.project_id
                     AND r.scope_id=w.scope_id AND r.work_id=w.work_id AND r.id=w.selected_completion_id
                    WHERE w.tenant_id=$1 AND w.project_id=$2 AND w.scope_id='main' AND w.work_id=$3
                      AND w.state='completed' AND NOT w.recovery_blocked
                      AND EXISTS (SELECT 1 FROM awr_team.completion_evidence link
                           WHERE link.tenant_id=r.tenant_id AND link.project_id=r.project_id
                             AND link.completion_id=r.id AND link.evidence_id=r.evidence_id)
                 ) END",
                &[&tenant_id, &project_id, &work_id, &default_simulation],
            )
            .await?;
        let has_delivery_target: bool = work_state.get(0);
        let waiting: bool = work_state.get(1);
        let linked_completion: Option<String> = work_state.get(2);
        let required_stages = effective_required_stages(&contract, has_delivery_target);
        let reopened =
            crate::workstream_command::reopen::last_reopen(tx, tenant_id, project_id, work_id)
                .await?;

        let current_epoch: String = tx
            .query_opt(
                "SELECT coordinator_epoch FROM awr_team.projects
                 WHERE tenant_id = $1 AND id = $2",
                &[&tenant_id, &project_id],
            )
            .await?
            .map(|r| r.get(0))
            .unwrap_or_default();
        let mut selected =
            load_active_selection(tx, tenant_id, project_id, work_id, &contract_hash).await?;
        if !contract_body_valid && let Some(sel) = selected.as_mut() {
            sel.is_current = false;
        }
        let mut implemented =
            project_implemented(tx, tenant_id, project_id, work_id, &contract_hash, reopened)
                .await?;
        let ProjectedReview {
            mut approved,
            reviewed_target,
            approved_not_closable,
            decision_id,
        } = Box::pin(project_approved_detailed(
            tx,
            tenant_id,
            project_id,
            work_id,
            &contract,
            &contract_hash,
            &current_epoch,
            selected.as_ref(),
            reopened,
        ))
        .await?;
        let (verify_artifact_digest, verify_execution_id) = match reviewed_target {
            Some((digest, exec_id)) => (digest, exec_id),
            None => (
                implemented.artifact_digest.clone(),
                implemented.execution_id.clone(),
            ),
        };
        let mut verified = Box::pin(project_verified(
            tx,
            tenant_id,
            project_id,
            work_id,
            &contract,
            &contract_hash,
            &current_epoch,
            selected.as_ref(),
            verify_artifact_digest.as_deref(),
            verify_execution_id.as_deref(),
            reopened,
        ))
        .await?;
        let mut merged = Box::pin(project_merged(
            tx,
            tenant_id,
            project_id,
            work_id,
            &contract,
            &contract_hash,
            &current_epoch,
            selected.as_ref(),
            &required_stages,
            has_delivery_target,
        ))
        .await?;
        let releases = Self::list_releases_in_tx(tx, tenant_id, project_id, work_id, None).await?;
        let mut released_or_delivered = project_released(
            &contract,
            &required_stages,
            &implemented,
            &approved,
            &merged,
            releases,
        );
        // Keep the effective deployment and rollback history visible. Credit a
        // correction only for a new release and, when cited, a new completion.
        if let Some(boundary) = reopened
            && released_or_delivered.status == ReleasedFactStatus::Satisfied
        {
            let fresh: bool = tx.query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM awr_team.events e JOIN awr_team.delivery_releases r
                      ON (r.tenant_id,r.project_id,r.work_id)=(e.tenant_id,e.project_id,e.work_id)
                     AND r.release_id=e.payload_json->>'release_id'
                    WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=$3 AND e.project_revision>$4
                      AND e.event_type='delivery.release.recorded' AND r.release_id=$5
                      AND (r.completion_receipt_id IS NULL OR EXISTS (
                          SELECT 1 FROM awr_team.events c
                          WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.work_id=$3
                            AND c.project_revision>$4 AND c.project_revision<e.project_revision
                            AND c.event_type='work.completed' AND c.payload_json->>'receipt_id'=r.completion_receipt_id)))",
                &[&tenant_id, &project_id, &work_id, &boundary, &released_or_delivered.current_effective_release_id],
            ).await?.get(0);
            if !fresh {
                released_or_delivered.status = ReleasedFactStatus::Pending;
            }
        }
        if !contract_body_valid {
            if approved.status == ApprovedFactStatus::Satisfied {
                approved.status = ApprovedFactStatus::Invalidated;
            }
            if verified.status == VerifiedFactStatus::Satisfied {
                verified.status = VerifiedFactStatus::Stale;
            }
            if merged.status == MergedFactStatus::Satisfied {
                merged.status = if has_delivery_target {
                    MergedFactStatus::Pending
                } else {
                    MergedFactStatus::Missing
                };
                merged.target_commit = None;
                merged.content_proof_kind = None;
                merged.target_checks_verified = None;
                merged.trust_level = None;
                merged.automatically_verified = false;
            }
            if released_or_delivered.status == ReleasedFactStatus::Satisfied {
                released_or_delivered.status = ReleasedFactStatus::Pending;
            }
            if implemented.status == ImplementedFactStatus::Satisfied
                && required_stages.as_slice() == [CompletionStage::Implemented]
            {
                implemented.status = ImplementedFactStatus::Missing;
            }
        }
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
                CompletionStage::Approved => {
                    approved.status == ApprovedFactStatus::Satisfied && !approved_not_closable
                }
                CompletionStage::Merged => merged.status == MergedFactStatus::Satisfied,
                CompletionStage::ReleasedOrDelivered => {
                    released_or_delivered.status == ReleasedFactStatus::Satisfied
                }
            };
            if !satisfied {
                missing_required_stages.push(*stage);
            }
        }
        let goal_closable = !waiting && missing_required_stages.is_empty();

        // The default formal approval gate stays closed for simulations. Only
        // describe a policy-level completion after finalization, with the same
        // authenticated receipt used to accept this result as a dependency.
        let simulated_review_completion = linked_completion.is_some()
            && !waiting
            && !approved_not_closable
            && !post_delivery_risk.has_risk
            && released_or_delivered.status != ReleasedFactStatus::RolledBack
            && approved.status == ApprovedFactStatus::SimulatedOnly
            && missing_required_stages.as_slice() == [CompletionStage::Approved]
            && Box::pin(crate::review::current_dependency_receipt(
                tx,
                tenant_id,
                project_id,
                work_id,
                "main",
                Some(awr_team::DependencyAcceptanceMode::SimulatedMemberIndependent),
            ))
            .await?
            .is_some_and(|receipt| {
                let basis: Value = receipt.get("approved_by_json");
                Some(receipt.get::<_, String>("id")) == linked_completion
                    && receipt.get::<_, String>("contract_hash") == contract_hash
                    && basis["review_round_id"].as_str() == approved.round_id.as_deref()
                    && basis["review_decision_id"].as_str() == decision_id.as_deref()
            });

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
            simulated_review_completion,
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

fn release_recorded_event_payload(record: &DeliveryReleaseRecord) -> Value {
    json!({
        "release_id": record.release_id,
        "target_environment": record.target_environment,
        "release_version": record.release_version,
        "artifact_digest": record.artifact_digest,
        "post_release_check_status": record.post_release_check_status.as_str(),
        "trust_level": record.trust_level.as_str(),
        "automatically_verified": record.automatically_verified,
    })
}

fn release_rolled_back_event_payload(record: &DeliveryReleaseRecord) -> Value {
    json!({
        "release_id": record.release_id,
        "rollback_of_release_id": record.rollback_of_release_id,
        "target_environment": record.target_environment,
        "restored_release_version": record.release_version,
        "trust_level": record.trust_level.as_str(),
        "automatically_verified": record.automatically_verified,
        "reason": record.reason,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseRecordArgs {
    pub(crate) session_id: String,
    pub(crate) expected_session_version: String,
    #[serde(default)]
    pub(crate) completion_receipt_id: Option<String>,
    pub(crate) target_environment: String,
    #[serde(default)]
    pub(crate) recipient: Option<String>,
    pub(crate) release_version: String,
    pub(crate) artifact_digest: String,
    pub(crate) delivery_receipt_ref: String,
    pub(crate) post_release_check_status: PostReleaseCheckStatus,
    pub(crate) trust_level: ReleaseTrustLevel,
    pub(crate) automatically_verified: bool,
    #[serde(default)]
    pub(crate) reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseRollbackArgs {
    pub(crate) session_id: String,
    pub(crate) expected_session_version: String,
    pub(crate) rollback_of_release_id: String,
    pub(crate) restored_release_version: String,
    pub(crate) restored_artifact_digest: String,
    pub(crate) delivery_receipt_ref: String,
    pub(crate) post_release_check_status: PostReleaseCheckStatus,
    pub(crate) trust_level: ReleaseTrustLevel,
    pub(crate) automatically_verified: bool,
    pub(crate) reason: String,
}

pub(crate) enum ReleaseCommandAction {
    Record(ReleaseRecordArgs),
    Rollback(ReleaseRollbackArgs),
}

fn valid_cmd_identity(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
}

fn valid_cmd_positive_version(s: &str) -> bool {
    !s.is_empty()
        && !(s.len() > 1 && s.starts_with('0'))
        && s.bytes().all(|b| b.is_ascii_digit())
        && s.parse::<i64>().is_ok_and(|v| v > 0)
}

fn valid_cmd_text(value: &str, max_bytes: usize) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && value.len() <= max_bytes
        && !value.chars().any(|c| c.is_control() && c != '\n')
}

impl ReleaseCommandAction {
    pub(crate) fn parse(op: &str, args: Value) -> PgResult<Self> {
        let invalid = PgError::invalid_command_fields;
        match op {
            "delivery.release.record" => {
                let a: ReleaseRecordArgs = serde_json::from_value(args).map_err(|_| invalid())?;
                if !valid_cmd_identity(&a.session_id)
                    || !valid_cmd_positive_version(&a.expected_session_version)
                    || !valid_cmd_text(&a.target_environment, 128)
                    || !valid_cmd_text(&a.release_version, 256)
                    || validate_sha256(&a.artifact_digest, "artifact_digest").is_err()
                    || !valid_cmd_text(&a.delivery_receipt_ref, 2048)
                    || a.completion_receipt_id
                        .as_deref()
                        .is_some_and(|id| !valid_cmd_identity(id))
                    || a.recipient
                        .as_deref()
                        .is_some_and(|r| !valid_cmd_text(r, 256))
                    || a.reason
                        .as_deref()
                        .is_some_and(|r| !valid_cmd_text(r, 2048))
                {
                    return Err(invalid());
                }
                Ok(Self::Record(a))
            }
            "delivery.release.rollback" => {
                let a: ReleaseRollbackArgs = serde_json::from_value(args).map_err(|_| invalid())?;
                if !valid_cmd_identity(&a.session_id)
                    || !valid_cmd_positive_version(&a.expected_session_version)
                    || !valid_cmd_identity(&a.rollback_of_release_id)
                    || !valid_cmd_text(&a.restored_release_version, 256)
                    || validate_sha256(&a.restored_artifact_digest, "restored_artifact_digest")
                        .is_err()
                    || !valid_cmd_text(&a.delivery_receipt_ref, 2048)
                    || !valid_cmd_text(&a.reason, 2048)
                {
                    return Err(invalid());
                }
                Ok(Self::Rollback(a))
            }
            _ => Err(invalid()),
        }
    }
}

fn can_record_adapter_release(auth: &crate::workstream_auth::ReaderAuthority) -> bool {
    auth.actor_kind == "system"
        || auth.role == "admin"
        || auth.business_roles.as_ref().is_some_and(|roles| {
            roles.contains(&awr_team::BusinessRole::Deliverer)
                || roles.contains(&awr_team::BusinessRole::Supervisor)
        })
}

pub(crate) async fn apply_release_command(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &crate::workstream_auth::ReaderAuthority,
    command: &crate::workstream_command::WorkstreamCommand,
    ownership: i64,
    action: ReleaseCommandAction,
) -> PgResult<(Value, (&'static str, Value))> {
    let (session_id, expected_session_version, trust_level) = match &action {
        ReleaseCommandAction::Record(a) => (
            a.session_id.as_str(),
            a.expected_session_version.as_str(),
            a.trust_level,
        ),
        ReleaseCommandAction::Rollback(a) => (
            a.session_id.as_str(),
            a.expected_session_version.as_str(),
            a.trust_level,
        ),
    };
    crate::workstream_command::session(
        tx,
        tenant,
        project,
        auth,
        command,
        session_id,
        expected_session_version,
        ownership,
    )
    .await?;
    if trust_level == ReleaseTrustLevel::AdapterObservation && !can_record_adapter_release(auth) {
        return Err(PgError::Forbidden);
    }

    let (record, event) = match action {
        ReleaseCommandAction::Record(a) => {
            let record = DeliveryReleaseStore::record_release_core_in_tx(
                tx,
                &RecordReleaseRequest {
                    tenant_id: tenant.to_owned(),
                    project_id: project.to_owned(),
                    work_id: command.work_id.clone(),
                    completion_receipt_id: a.completion_receipt_id,
                    target_environment: a.target_environment,
                    recipient: a.recipient,
                    release_version: a.release_version,
                    artifact_digest: a.artifact_digest,
                    delivery_receipt_ref: a.delivery_receipt_ref,
                    post_release_check_status: a.post_release_check_status,
                    trust_level: a.trust_level,
                    automatically_verified: a.automatically_verified,
                    recorded_by_actor_id: auth.actor_id.clone(),
                    reason: a.reason,
                },
            )
            .await?;
            let payload = release_recorded_event_payload(&record);
            (record, ("delivery.release.recorded", payload))
        }
        ReleaseCommandAction::Rollback(a) => {
            let record = DeliveryReleaseStore::record_rollback_core_in_tx(
                tx,
                &RecordRollbackRequest {
                    tenant_id: tenant.to_owned(),
                    project_id: project.to_owned(),
                    work_id: command.work_id.clone(),
                    rollback_of_release_id: a.rollback_of_release_id,
                    restored_release_version: a.restored_release_version,
                    restored_artifact_digest: a.restored_artifact_digest,
                    delivery_receipt_ref: a.delivery_receipt_ref,
                    post_release_check_status: a.post_release_check_status,
                    trust_level: a.trust_level,
                    automatically_verified: a.automatically_verified,
                    recorded_by_actor_id: auth.actor_id.clone(),
                    reason: a.reason,
                },
            )
            .await?;
            let payload = release_rolled_back_event_payload(&record);
            (record, ("delivery.release.rolled_back", payload))
        }
    };

    let data = json!({
        "release_id": record.release_id,
        "work_id": record.work_id,
        "completion_receipt_id": record.completion_receipt_id,
        "target_environment": record.target_environment,
        "recipient": record.recipient,
        "release_version": record.release_version,
        "artifact_digest": record.artifact_digest,
        "delivery_receipt_ref": record.delivery_receipt_ref,
        "post_release_check_status": record.post_release_check_status,
        "trust_level": record.trust_level,
        "automatically_verified": record.automatically_verified,
        "rollback_of_release_id": record.rollback_of_release_id,
        "is_current_effective": record.is_current_effective,
        "recorded_by_actor_id": record.recorded_by_actor_id,
        "created_at_unix_ms": record.created_at_unix_ms,
        "execution_authorized": false,
    });
    Ok((data, event))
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

async fn load_contract_for_snapshot(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    snapshot_id: &str,
    work_id: &str,
) -> PgResult<Option<(WorkContract, String)>> {
    let Some(row) = tx
        .query_opt(
            "SELECT contract_json::text, contract_hash
             FROM awr_team.work_contracts
             WHERE tenant_id = $1 AND project_id = $2
               AND snapshot_id = $3 AND scope_id = 'main' AND work_id = $4",
            &[&tenant_id, &project_id, &snapshot_id, &work_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let contract_text: String = row.get(0);
    let contract_hash: String = row.get(1);
    let contract: WorkContract =
        serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
    Ok(Some((contract, contract_hash)))
}

async fn load_live_active_contract(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    verify_body_hash: bool,
) -> PgResult<Option<(WorkContract, String)>> {
    let Some(row) = tx
        .query_opt(
            "SELECT c.contract_json::text, c.contract_hash
             FROM awr_team.work_contracts c
             JOIN awr_team.projects p
               ON p.tenant_id = c.tenant_id AND p.id = c.project_id
              AND p.active_snapshot_id = c.snapshot_id
             WHERE c.tenant_id = $1 AND c.project_id = $2
               AND c.scope_id = 'main' AND c.work_id = $3",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let contract_text: String = row.get(0);
    let contract_hash: String = row.get(1);
    let contract: WorkContract =
        serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
    if verify_body_hash
        && (contract.work_id.as_str() != work_id
            || contract.hash().map_err(|_| PgError::SourceDivergence)? != contract_hash)
    {
        return Err(PgError::SourceDivergence);
    }
    Ok(Some((contract, contract_hash)))
}

async fn load_active_contract(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
) -> PgResult<(WorkContract, String, bool)> {
    if let Some((contract, contract_hash)) =
        load_live_active_contract(tx, tenant_id, project_id, work_id, false).await?
    {
        return Ok((contract, contract_hash, true));
    }
    let row = tx
        .query_opt(
            "SELECT c.contract_json::text, c.contract_hash
             FROM awr_team.work_contracts c
             JOIN awr_team.source_snapshots s
               ON s.tenant_id = c.tenant_id AND s.project_id = c.project_id AND s.id = c.snapshot_id
             WHERE c.tenant_id = $1 AND c.project_id = $2
               AND c.scope_id = 'main' AND c.work_id = $3
             ORDER BY s.created_at DESC, c.snapshot_id DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
        .ok_or(PgError::PreconditionsChanged)?;
    let contract_text: String = row.get(0);
    let contract_hash: String = row.get(1);
    let contract: WorkContract =
        serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
    Ok((contract, contract_hash, false))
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
        let Some((contract, _)) =
            load_live_active_contract(tx, tenant_id, project_id, work_id, true).await?
        else {
            return Err(PgError::Forbidden);
        };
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

fn is_intact_personal_history_import_evidence(
    created_by: &str,
    payload: &Value,
    execution_id: Option<&str>,
    ev_digest: &str,
    art_intact_sha: Option<&str>,
) -> bool {
    created_by == "awr-migration-operator"
        && execution_id.is_none()
        && payload.get("origin").and_then(Value::as_str) == Some("personal_history_import")
        && art_intact_sha.is_some_and(|sha| sha == ev_digest)
}

fn personal_history_evidence_is_verified(payload: &Value) -> bool {
    matches!(
        payload
            .get("original_evidence")
            .and_then(|oe| oe.get("level"))
            .and_then(Value::as_str),
        Some("locally_verified" | "real_environment_validated" | "release_candidate" | "released")
    )
}

fn personal_history_evidence_check_name(payload: &Value) -> String {
    payload
        .get("original_evidence")
        .and_then(|oe| oe.get("evidence_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| "personal.verification".to_owned())
}

async fn project_implemented(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract_hash: &str,
    reopened: Option<i64>,
) -> PgResult<ImplementedFact> {
    if let Some(exec) = tx
        .query_opt(
            "SELECT id, result_digest, executor_actor_id, state
             FROM awr_team.executions
             WHERE tenant_id = $1 AND project_id = $2 AND scope_id = 'main' AND work_id = $3
               AND contract_hash = $4 AND state = 'succeeded'
               AND ($5::bigint IS NULL OR id IN (
                    SELECT payload_json->>'execution_id' FROM awr_team.events
                    WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                      AND event_type='execution.prepare' AND project_revision>$5))
             ORDER BY fence DESC, id DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id, &contract_hash, &reopened],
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

    // A successful execution since reopening would have been selected above.
    // Only fresh standalone evidence can still supply an artifact here.
    let ev_rows = tx
        .query(
            "SELECT e.output_digest, e.execution_id, e.created_by, e.input_digest,
                    e.execution_result_digest, e.payload_json, e.digest, e.artifact_id,
                    a.state, a.sha256, a.content, a.byte_length,
                    ex.scope_id, ex.work_id
             FROM awr_team.evidence e
             LEFT JOIN awr_team.artifacts a
               ON a.tenant_id = e.tenant_id AND a.project_id = e.project_id AND a.id = e.artifact_id
             LEFT JOIN awr_team.executions ex
               ON ex.tenant_id = e.tenant_id AND ex.project_id = e.project_id AND ex.id = e.execution_id
             WHERE e.tenant_id = $1 AND e.project_id = $2 AND e.work_id = $3
               AND e.contract_hash = $4
               AND e.status = 'active'
               AND e.revoked_at IS NULL
               AND ($5::bigint IS NULL OR (e.execution_id IS NULL AND e.id IN (
                    SELECT payload_json->>'evidence_id' FROM awr_team.events
                    WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                      AND event_type='evidence.recorded' AND project_revision>$5
                      AND payload_json->>'execution_id' IS NULL)))
             ORDER BY e.created_at DESC, e.id DESC",
            &[&tenant_id, &project_id, &work_id, &contract_hash, &reopened],
        )
        .await?;
    let mut first_reported: Option<(Option<String>, String)> = None;
    for ev in ev_rows {
        let output_digest: Option<String> = ev.get(0);
        let execution_id: Option<String> = ev.get(1);
        let created_by: String = ev.get(2);
        let input_digest: Option<String> = ev.get(3);
        let execution_result_digest: Option<String> = ev.get(4);
        let payload: Value = ev.get(5);
        let ev_digest: String = ev.get(6);
        let ev_artifact_id: Option<String> = ev.get(7);
        let artifact_state: Option<String> = ev.get(8);
        let artifact_sha256: Option<String> = ev.get(9);
        let artifact_content: Option<Vec<u8>> = ev.get(10);
        let artifact_byte_length: Option<i64> = ev.get(11);
        let exec_scope_id: Option<String> = ev.get(12);
        let exec_work_id: Option<String> = ev.get(13);
        if execution_id.is_some()
            && (exec_scope_id.as_deref() != Some("main")
                || exec_work_id.as_deref() != Some(work_id))
        {
            continue;
        }
        if first_reported.is_none() {
            first_reported = Some((execution_id.clone(), created_by.clone()));
        }
        // Plain supplemental notes carrying neither an artifact nor an output
        // digest must not hide an intact artifact-only implementation.
        if ev_artifact_id.is_none() && output_digest.is_none() {
            continue;
        }
        let art_intact_sha: Option<String> = if ev_artifact_id.is_some()
            && matches!(artifact_state.as_deref(), Some("finalized" | "retained"))
        {
            artifact_content.as_deref().and_then(|bytes| {
                let actual_sha = crate::source::sha256_hex(bytes);
                (artifact_byte_length == Some(bytes.len() as i64)
                    && artifact_sha256.as_deref() == Some(actual_sha.as_str()))
                .then_some(actual_sha)
            })
        } else {
            None
        };
        let personal_history_intact = is_intact_personal_history_import_evidence(
            &created_by,
            &payload,
            execution_id.as_deref(),
            &ev_digest,
            art_intact_sha.as_deref(),
        );
        let expected_ev_digest = crate::review::evidence_digest(
            work_id,
            contract_hash,
            input_digest.as_deref(),
            output_digest.as_deref(),
            execution_result_digest.as_deref(),
            &payload,
        )?;
        let artifact_intact = personal_history_intact
            || (ev_digest == expected_ev_digest
                && output_digest.is_some()
                && art_intact_sha.as_deref() == output_digest.as_deref());
        let status = if artifact_intact {
            ImplementedFactStatus::Satisfied
        } else {
            ImplementedFactStatus::ReportedOnly
        };
        return Ok(ImplementedFact {
            status,
            artifact_digest: if artifact_intact {
                output_digest.or(art_intact_sha)
            } else {
                None
            },
            execution_id,
            implementer_actor_id: Some(created_by),
        });
    }
    if let Some((execution_id, created_by)) = first_reported {
        return Ok(ImplementedFact {
            status: ImplementedFactStatus::ReportedOnly,
            artifact_digest: None,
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedCheckOutcome {
    recorded_at_us: i64,
    generation: i64,
    record_id: String,
    outcome: &'static str,
}

impl ObservedCheckOutcome {
    fn recency_key(&self) -> (i64, i64, &str) {
        (
            self.recorded_at_us,
            self.generation,
            self.record_id.as_str(),
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CheckOutcomeTracker {
    latest: Option<ObservedCheckOutcome>,
    latest_failed: Option<ObservedCheckOutcome>,
    latest_passed: Option<ObservedCheckOutcome>,
    has_pending_rerun: bool,
}

impl CheckOutcomeTracker {
    fn record(&mut self, candidate: ObservedCheckOutcome) {
        if matches!(candidate.outcome, "running" | "unknown") {
            self.has_pending_rerun = true;
        }
        let replace_latest = match &self.latest {
            None => true,
            Some(existing) if candidate.recency_key() > existing.recency_key() => true,
            Some(existing)
                if candidate.recency_key() == existing.recency_key()
                    && candidate.outcome == "failed"
                    && existing.outcome != "failed" =>
            {
                true
            }
            _ => false,
        };
        if replace_latest {
            self.latest = Some(candidate.clone());
        }
        if candidate.outcome == "failed" {
            let replace_failed = self
                .latest_failed
                .as_ref()
                .is_none_or(|e| candidate.recency_key() > e.recency_key());
            if replace_failed {
                self.latest_failed = Some(candidate);
            }
        } else if candidate.outcome == "passed" {
            let replace_passed = self
                .latest_passed
                .as_ref()
                .is_none_or(|e| candidate.recency_key() > e.recency_key());
            if replace_passed {
                self.latest_passed = Some(candidate);
            }
        }
    }

    /// Record a superseded passing outcome from a connector whose latest
    /// generation is now a pending rerun (`running` / `unknown`). Updating only
    /// `latest_passed` preserves cross-source failure recovery history without
    /// altering `latest` (even across backward clock steps).
    fn record_superseded_pass(&mut self, candidate: ObservedCheckOutcome) {
        if self
            .latest_passed
            .as_ref()
            .is_none_or(|e| candidate.recency_key() > e.recency_key())
        {
            self.latest_passed = Some(candidate);
        }
    }

    /// An earlier failure remains unresolved until a strictly newer `"passed"`
    /// outcome arrives for the same check; `"running"` and `"unknown"` reruns
    /// never clear a failure.
    fn has_unresolved_failure(&self) -> bool {
        self.latest_failed.as_ref().is_some_and(|fail| {
            self.latest_passed
                .as_ref()
                .is_none_or(|pass| pass.recency_key() <= fail.recency_key())
        })
    }

    fn effective_passed(&self) -> Option<&ObservedCheckOutcome> {
        if self.has_unresolved_failure() {
            return None;
        }
        self.latest.as_ref().filter(|obs| obs.outcome == "passed")
    }

    fn is_non_passing_rerun(&self) -> bool {
        self.has_pending_rerun
            || self
                .latest
                .as_ref()
                .is_some_and(|obs| matches!(obs.outcome, "running" | "unknown"))
    }
}

#[derive(Clone, Debug, Default)]
struct ConnectorCheckTracker {
    observations: Vec<(ObservedCheckOutcome, i64)>,
}

impl ConnectorCheckTracker {
    fn gen_key(obs: &ObservedCheckOutcome) -> (i64, &str) {
        (obs.generation, obs.record_id.as_str())
    }

    fn record(&mut self, candidate: ObservedCheckOutcome, causal_hint_us: i64) {
        self.observations.push((candidate, causal_hint_us));
    }

    /// Emit only the non-superseded effective outcome(s) of this `(connector, check)`
    /// monotonic generation stream into the cross-source tracker.
    /// Passing observations always retain their true unmodified SQL `recorded_at_us`
    /// (so a backdated pass or inflated receipt clock never clears a newer failure),
    /// while contributing their known receipt/inbox watermark to `running_max_us` so
    /// subsequent non-passing generations (`failed` / `running` / `unknown`) inherit
    /// the full upstream causal lower bound across backward wall-clock steps.
    fn emit_into(mut self, target: &mut CheckOutcomeTracker) {
        self.observations.sort_by(|a, b| {
            Self::gen_key(&a.0)
                .cmp(&Self::gen_key(&b.0))
                .then_with(|| (a.0.outcome == "failed").cmp(&(b.0.outcome == "failed")))
        });
        let mut running_max_us: Option<i64> = None;
        let mut latest: Option<ObservedCheckOutcome> = None;
        let mut latest_failed: Option<ObservedCheckOutcome> = None;
        let mut latest_passed: Option<ObservedCheckOutcome> = None;
        let mut best_recovery_pass: Option<ObservedCheckOutcome> = None;
        for (mut obs, causal_hint_us) in self.observations {
            let sample_watermark = causal_hint_us.max(obs.recorded_at_us);
            let causal_floor = match running_max_us {
                Some(prev) => prev.max(sample_watermark),
                None => sample_watermark,
            };
            running_max_us = Some(causal_floor);
            if obs.outcome != "passed" {
                obs.recorded_at_us = causal_floor;
            }
            let replace_latest = match &latest {
                None => true,
                Some(existing) if Self::gen_key(&obs) > Self::gen_key(existing) => true,
                Some(existing)
                    if Self::gen_key(&obs) == Self::gen_key(existing)
                        && obs.outcome == "failed"
                        && existing.outcome != "failed" =>
                {
                    true
                }
                _ => false,
            };
            if replace_latest {
                latest = Some(obs.clone());
            }
            if obs.outcome == "failed" {
                if latest_failed
                    .as_ref()
                    .is_none_or(|e| Self::gen_key(&obs) > Self::gen_key(e))
                {
                    latest_failed = Some(obs);
                    best_recovery_pass = None;
                }
            } else if obs.outcome == "passed" {
                if best_recovery_pass
                    .as_ref()
                    .is_none_or(|best| obs.recency_key() > best.recency_key())
                {
                    best_recovery_pass = Some(obs.clone());
                }
                if latest_passed
                    .as_ref()
                    .is_none_or(|e| Self::gen_key(&obs) > Self::gen_key(e))
                {
                    latest_passed = Some(obs);
                }
            }
        }
        let has_unresolved = latest_failed.as_ref().is_some_and(|fail| {
            latest_passed
                .as_ref()
                .is_none_or(|pass| Self::gen_key(pass) <= Self::gen_key(fail))
        });
        if has_unresolved {
            if let Some(fail) = latest_failed {
                target.record(fail);
            }
            if let Some(latest) = latest
                && matches!(latest.outcome, "running" | "unknown")
            {
                target.record(latest);
            }
        } else if let Some(latest) = latest {
            if matches!(latest.outcome, "running" | "unknown") {
                if let Some(pass) = best_recovery_pass.or(latest_passed) {
                    target.record_superseded_pass(pass);
                }
                target.record(latest);
            } else {
                if let Some(best) = best_recovery_pass
                    && best.recency_key() > latest.recency_key()
                {
                    target.record(best);
                }
                target.record(latest);
            }
        }
    }
}

fn record_latest_outcome(
    outcomes: &mut BTreeMap<String, CheckOutcomeTracker>,
    check: &str,
    candidate: ObservedCheckOutcome,
) {
    if check.trim().is_empty() {
        return;
    }
    outcomes
        .entry(check.to_owned())
        .or_default()
        .record(candidate);
}

fn named_check(payload: &Value) -> Option<&str> {
    payload
        .get("check")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Describe the submitted names only. Verification is computed separately over
/// all current evidence, including failures, revocations and superseded runs.
pub(crate) fn verification_reporting(payload: &Value, required: &[String], field: &str) -> Value {
    let expected: BTreeSet<&str> = required.iter().map(String::as_str).collect();
    let mut names = named_check(payload)
        .into_iter()
        .chain(check_names(payload, "verified_checks"))
        .peekable();
    let scope = if names.peek().is_none() {
        "summary_only"
    } else if names.any(|name| expected.contains(name)) {
        "named"
    } else {
        "unmatched"
    };
    json!({
        "scope": scope,
        "unrecognized_checks_field": payload.get("checks").is_some(),
        "next_action": format!("Scope compares names to the work contract only. Read completion.inspect data.five_facts.verified for actual coverage including candidate checks. Neither a summary label nor {field}.checks covers named requirements. Use {field}.check for one exact name or {field}.verified_checks for checks actually passed. Keep the same execution, input and result binding. For later failures on successful execution, submit {field}.failed_checks with exact names and omit {field}.passed.")
    })
}

fn check_names<'a>(payload: &'a Value, array_field: &str) -> impl Iterator<Item = &'a str> {
    payload
        .get(array_field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_check_names(payload: &Value, array_field: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    check_names(payload, array_field)
        .filter(|name| seen.insert(*name))
        .map(str::to_owned)
        .collect()
}

/// Extract failed check names from `payload["failed_checks"]`, supporting both
/// plain string items (e.g. `"report"`) and structured objects (e.g.
/// `{"check": "report", "reason": "..."}`). Returns `(named_checks, has_unstructured)`
/// where `has_unstructured` is `true` if any non-blank array element lacks a check
/// name or if `failed_checks` is a malformed non-null non-array collection.
fn extract_failed_checks(payload: &Value) -> (Vec<String>, bool) {
    let mut names = Vec::new();
    let mut has_unstructured = false;
    let Some(raw) = payload.get("failed_checks") else {
        return (names, has_unstructured);
    };
    match raw {
        Value::Null => {}
        Value::Array(checks) => {
            for item in checks {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && !names.iter().any(|existing| existing == trimmed) {
                        names.push(trimmed.to_owned());
                    }
                } else if let Some(obj) = item.as_object() {
                    let extracted = ["check", "name", "id"]
                        .into_iter()
                        .find_map(|key| obj.get(key).and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(name) = extracted {
                        if !names.iter().any(|existing| existing == name) {
                            names.push(name.to_owned());
                        }
                    } else {
                        has_unstructured = true;
                    }
                } else {
                    has_unstructured = true;
                }
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                names.push(trimmed.to_owned());
                has_unstructured = true;
            }
        }
        Value::Object(obj) => {
            let extracted = ["check", "name", "id"]
                .into_iter()
                .find_map(|key| obj.get(key).and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(name) = extracted {
                names.push(name.to_owned());
            }
            has_unstructured = true;
        }
        Value::Bool(_) | Value::Number(_) => {
            has_unstructured = true;
        }
    }
    (names, has_unstructured)
}

struct ActiveCandidateSelection {
    binding_digest: String,
    selection_version: i64,
    source_snapshot_id: String,
    ownership_version: i64,
    is_current: bool,
    candidate: DeliveryCandidate,
}

fn source_revision_matches(
    payload_val: &Value,
    expected: Option<&awr_team::delivery::RevisionRef>,
) -> bool {
    let Some(expected) = expected else {
        return false;
    };
    if let Some(raw_str) = payload_val.as_str() {
        return raw_str == expected.value;
    }
    let Some(obj) = payload_val.as_object() else {
        return false;
    };
    if obj.get("value").and_then(Value::as_str) != Some(expected.value.as_str()) {
        return false;
    }
    if let Some(resource) = obj.get("resource")
        && resource.as_str() != Some(expected.resource.as_str())
    {
        return false;
    }
    if let Some(format_val) = obj.get("format") {
        let Ok(expected_format) = serde_json::to_value(&expected.format) else {
            return false;
        };
        if format_val != &expected_format {
            return false;
        }
    }
    true
}

/// Returns `true` when an evidence payload explicitly declares verification
/// failure — either via `"passed": false` or via a non-empty / malformed
/// `"failed_checks"` value (even when `"passed"` is omitted, null, or
/// inconsistently `true`).
pub(crate) fn evidence_payload_declares_failure(payload: &Value) -> bool {
    if payload.get("passed").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    let (named, has_unstructured) = extract_failed_checks(payload);
    !named.is_empty() || has_unstructured
}

/// Shared strict check verifying that an evidence payload binds positively to
/// `candidate` (identified by `binding_digest`) and does not contradict any
/// declared candidate field (`candidate_id`, `candidate_version`,
/// `manifest_digest`, `target.{resource,reference,precondition}`,
/// `source_revision`). Used identically across projection, integration
/// admission, and completion/receipt binding.
pub(crate) fn evidence_payload_matches_candidate(
    payload: &Value,
    candidate: &DeliveryCandidate,
    binding_digest: &str,
) -> bool {
    let has_cand_digest = payload.get("delivery_candidate_digest").is_some();
    if has_cand_digest
        && payload
            .get("delivery_candidate_digest")
            .and_then(Value::as_str)
            != Some(binding_digest)
    {
        return false;
    }
    if let Some(cand_id_val) = payload.get("candidate_id")
        && cand_id_val.as_str() != Some(candidate.binding.candidate_id.as_str())
    {
        return false;
    }
    if let Some(version_val) = payload.get("candidate_version")
        && version_val.as_str() != Some(candidate.binding.candidate_version.as_str())
    {
        return false;
    }
    let has_manifest = payload.get("manifest_digest").is_some();
    if has_manifest
        && payload.get("manifest_digest").and_then(Value::as_str)
            != Some(candidate.binding.manifest_digest.as_str())
    {
        return false;
    }
    for res_field in ["resource", "target_resource"] {
        if let Some(res_val) = payload.get(res_field)
            && res_val.as_str() != Some(candidate.binding.target.resource.as_str())
        {
            return false;
        }
    }
    if let Some(ref_val) = payload.get("target_reference")
        && ref_val.as_str() != candidate.binding.target.reference.as_deref()
    {
        return false;
    }
    if !evidence_target_matches_candidate(payload, candidate) {
        return false;
    }
    let has_source_rev = payload.get("source_revision").is_some();
    let sel_source_rev = candidate.binding.source_revision.as_ref();
    if has_source_rev
        && !source_revision_matches(payload.get("source_revision").unwrap(), sel_source_rev)
    {
        return false;
    }
    // Positive binding to the full selected candidate identity:
    // either the cryptographic `delivery_candidate_digest`, or `manifest_digest`
    // paired with `source_revision` (whenever the selected candidate carries one).
    if has_cand_digest {
        return true;
    }
    has_manifest && (sel_source_rev.is_none() || has_source_rev)
}

/// Keep review feedback aligned with the optional target check used at every gate.
pub(crate) fn evidence_target_matches_candidate(
    payload: &Value,
    candidate: &DeliveryCandidate,
) -> bool {
    if let Some(target_val) = payload.get("target") {
        let Some(target_obj) = target_val.as_object() else {
            return false;
        };
        if let Some(res_val) = target_obj.get("resource")
            && res_val.as_str() != Some(candidate.binding.target.resource.as_str())
        {
            return false;
        }
        if let Some(ref_val) = target_obj.get("reference")
            && ref_val.as_str() != candidate.binding.target.reference.as_deref()
        {
            return false;
        }
        if let Some(precond_val) = target_obj.get("precondition") {
            let Ok(expected_precond) = serde_json::to_value(&candidate.binding.target.precondition)
            else {
                return false;
            };
            if precond_val != &expected_precond {
                return false;
            }
        }
    }
    true
}

fn evidence_matches_selected(payload: &Value, sel: &ActiveCandidateSelection) -> bool {
    sel.is_current
        && evidence_payload_matches_candidate(payload, &sel.candidate, &sel.binding_digest)
}

async fn load_active_selection(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract_hash: &str,
) -> PgResult<Option<ActiveCandidateSelection>> {
    load_active_selection_with_mode(tx, tenant_id, project_id, work_id, contract_hash, false).await
}

async fn load_active_selection_with_mode(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract_hash: &str,
    allow_equal_contract_across_snapshots: bool,
) -> PgResult<Option<ActiveCandidateSelection>> {
    let Some(row) = tx
        .query_opt(
            "SELECT s.binding_digest, s.selection_version, s.source_snapshot_id,
                    s.ownership_version, c.body_json::text,
                    COALESCE(w.last_fence = s.fence, FALSE) AS fence_current,
                    p.active_snapshot_id,
                    COALESCE(o.ownership_version = s.ownership_version, FALSE) AS ownership_current,
                    COALESCE(p.coordinator_epoch = '' OR cl.coordinator_epoch = p.coordinator_epoch, FALSE) AS epoch_current,
                    c.work_id, c.candidate_id, c.candidate_version
             FROM awr_team.delivery_selections s
             JOIN awr_team.delivery_candidates c
               ON c.tenant_id = s.tenant_id AND c.project_id = s.project_id
              AND c.binding_digest = s.binding_digest
             LEFT JOIN awr_team.work_runtime w
               ON w.tenant_id = s.tenant_id AND w.project_id = s.project_id
              AND w.scope_id = s.scope_id AND w.work_id = s.work_id
             LEFT JOIN awr_team.projects p
               ON p.tenant_id = s.tenant_id AND p.id = s.project_id
             LEFT JOIN awr_team.claims cl
               ON cl.tenant_id = s.tenant_id AND cl.project_id = s.project_id
              AND cl.id = s.claim_id
             LEFT JOIN awr_team.workstream_snapshot_ownership o
               ON o.tenant_id = s.tenant_id AND o.project_id = s.project_id
              AND o.scope_id = s.scope_id AND o.work_id = s.work_id
              AND o.snapshot_id = p.active_snapshot_id
             WHERE s.tenant_id = $1 AND s.project_id = $2
               AND s.scope_id = 'main' AND s.work_id = $3",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let binding_digest: String = row.get(0);
    let selection_version: i64 = row.get(1);
    let source_snapshot_id: String = row.get(2);
    let ownership_version: i64 = row.get(3);
    let body_text: String = row.get(4);
    let fence_current: bool = row.get(5);
    let active_snapshot_id: Option<String> = row.get(6);
    let ownership_current: bool = row.get(7);
    let epoch_current: bool = row.get(8);
    let cand_work: String = row.get(9);
    let cand_id: String = row.get(10);
    let cand_ver: String = row.get(11);
    let snapshot_current = match active_snapshot_id.as_deref() {
        Some(current_snap) if allow_equal_contract_across_snapshots => {
            if source_snapshot_id == current_snap {
                true
            } else {
                crate::delivery_sync::completion::require_contracts(
                    tx,
                    tenant_id,
                    project_id,
                    work_id,
                    &source_snapshot_id,
                    current_snap,
                    contract_hash,
                )
                .await
                .is_ok()
            }
        }
        Some(current_snap) => {
            crate::delivery_sync::completion::carried_across_snapshots(
                tx,
                tenant_id,
                project_id,
                work_id,
                &source_snapshot_id,
                current_snap,
            )
            .await?
        }
        None => false,
    };
    let candidate: DeliveryCandidate =
        serde_json::from_str(&body_text).map_err(|_| PgError::SourceDivergence)?;
    let candidate_valid = crate::delivery_sync::inbox::validate_candidate_row(
        &cand_work,
        &cand_id,
        &cand_ver,
        &binding_digest,
        &body_text,
    )
    .is_ok()
        && cand_work == work_id;
    let is_current = fence_current
        && snapshot_current
        && ownership_current
        && epoch_current
        && candidate_valid
        && candidate.binding.contract_hash == contract_hash;
    Ok(Some(ActiveCandidateSelection {
        binding_digest,
        selection_version,
        source_snapshot_id,
        ownership_version,
        is_current,
        candidate,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn project_verified(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract: &WorkContract,
    contract_hash: &str,
    current_epoch: &str,
    selected: Option<&ActiveCandidateSelection>,
    current_artifact_digest: Option<&str>,
    current_execution_id: Option<&str>,
    reopened: Option<i64>,
) -> PgResult<VerifiedFact> {
    let (fact, _) = project_verified_detailed(
        tx,
        tenant_id,
        project_id,
        work_id,
        contract,
        contract_hash,
        current_epoch,
        selected,
        current_artifact_digest,
        current_execution_id,
        reopened,
    )
    .await?;
    Ok(fact)
}

#[allow(clippy::too_many_arguments)]
async fn project_verified_detailed(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract: &WorkContract,
    contract_hash: &str,
    current_epoch: &str,
    selected: Option<&ActiveCandidateSelection>,
    current_artifact_digest: Option<&str>,
    current_execution_id: Option<&str>,
    reopened: Option<i64>,
) -> PgResult<(VerifiedFact, bool)> {
    let mut required_checks = contract.verification_requirements.clone();
    if let Some(sel) = selected {
        for check in &sel.candidate.binding.required_checks {
            if !required_checks.iter().any(|existing| existing == check) {
                required_checks.push(check.clone());
            }
        }
    }
    let allow_operator_integration = contract
        .manual_attestation_policy
        .as_ref()
        .is_some_and(|policy| policy.allow_operator_recorded_integration);
    let mut runs = Vec::new();
    let mut latest_check_outcomes: BTreeMap<String, CheckOutcomeTracker> = BTreeMap::new();
    let mut latest_unscoped_evidence: Option<ObservedCheckOutcome> = None;
    let mut latest_unnamed_failure: Option<(i64, i64, String)> = None;
    let mut any_stale = false;

    let slot_to_required_check: std::collections::HashMap<String, String> = required_checks
        .iter()
        .filter_map(|check| {
            awr_team::request_hash(&json!(["verification", check]))
                .ok()
                .map(|slot| (slot, check.clone()))
        })
        .collect();
    let required_slots: Vec<String> = slot_to_required_check.keys().cloned().collect();

    // Query ALL applied verification observations in `delivery_facts` (not just
    // the overwritten single head row in `delivery_fact_heads`) and first reduce
    // each `(connector_id, check)` stream strictly by monotonic generation before
    // combining with other connectors and JSON evidence using true receipt times:
    // 1. an earlier adapter failure is never erased by a newer `running`/`unknown` rerun,
    // 2. a backward receipt-clock step within a `(connector, check)` stream never lets
    //    an older generation override a higher generation head, and
    // 3. timestamps on unrelated checks never contaminate cross-source ordering.
    let fact_rows = tx
        .query(
            "SELECT f.envelope_json::text, (extract(epoch FROM i.recorded_at) * 1000000)::bigint,
                    x.generation, f.id,
                    x.binding_digest, x.selection_version, x.connector_version,
                    dc.enabled, dc.version, dc.fact_source,
                    x.source_snapshot_id, x.ownership_version,
                    x.coordinator_epoch, dc.coordinator_epoch,
                    dc.id,
                    i.receipt_json->>'recorded_at_unix_ms',
                    f.envelope_json#>>'{record,data,check}',
                    f.envelope_json#>>'{record,data,outcome}',
                    f.envelope_json#>>'{record,data,binding,contract_hash}',
                    f.envelope_json#>>'{record,data,provenance,source}',
                    f.slot,
                    i.id, i.connector_id, i.state, i.receipt_json::text,
                    x.id, x.connector_id,
                    i.event_id, i.input_digest, dc.workstream_id
             FROM awr_team.delivery_facts f
             JOIN awr_team.delivery_inbox i
               ON i.tenant_id = f.tenant_id AND i.project_id = f.project_id AND i.id = f.inbox_id
             JOIN awr_team.delivery_inspections x
               ON x.tenant_id = i.tenant_id AND x.project_id = i.project_id AND x.id = i.inspection_id
             JOIN awr_team.delivery_connectors dc
               ON dc.tenant_id = i.tenant_id AND dc.project_id = i.project_id AND dc.id = i.connector_id
             WHERE f.tenant_id = $1 AND f.project_id = $2 AND dc.work_id = $3
               AND x.connector_id = i.connector_id
               AND i.state = 'applied'
               AND (f.envelope_json->'record'->>'kind' = 'verification' OR f.slot = ANY($4))
             ORDER BY x.generation DESC, i.recorded_at DESC, f.slot ASC, f.id DESC",
            &[&tenant_id, &project_id, &work_id, &required_slots],
        )
        .await?;
    let mut per_connector_check: BTreeMap<(String, String), ConnectorCheckTracker> =
        BTreeMap::new();
    for row in fact_rows {
        let envelope_text: String = row.get(0);
        let recorded_at_us: i64 = row.get(1);
        let generation: i64 = row.get(2);
        let fact_id: String = row.get(3);
        let inspection_binding_digest: String = row.get(4);
        let inspection_selection_version: i64 = row.get(5);
        let inspection_connector_version: i64 = row.get(6);
        let connector_enabled: bool = row.get(7);
        let connector_version: i64 = row.get(8);
        let connector_fact_source: String = row.get(9);
        let inspection_snapshot_id: String = row.get(10);
        let inspection_ownership_version: i64 = row.get(11);
        let inspection_epoch: String = row.get(12);
        let connector_epoch: String = row.get(13);
        let connector_id: String = row.get(14);
        let receipt_recorded_at_us: Option<i64> = row
            .get::<_, Option<String>>(15)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .and_then(|ms| ms.checked_mul(1000));
        let raw_check: Option<String> = row.get(16);
        let raw_outcome: Option<String> = row.get(17);
        let raw_contract_hash: Option<String> = row.get(18);
        let _raw_source: Option<String> = row.get(19);
        let fact_slot: String = row.get(20);
        let inbox_id: String = row.get(21);
        let inbox_conn: String = row.get(22);
        let inbox_state: String = row.get(23);
        let receipt_text: String = row.get(24);
        let insp_id: String = row.get(25);
        let insp_conn: String = row.get(26);
        let inbox_event_id: String = row.get(27);
        let inbox_input_digest: String = row.get(28);
        let dc_workstream_id: String = row.get(29);
        let required_check_for_slot = slot_to_required_check.get(&fact_slot).cloned();
        let epoch_current = current_epoch.is_empty()
            || (inspection_epoch == current_epoch && connector_epoch == current_epoch);
        let inspection_selection_matches = match selected {
            Some(sel) => {
                sel.is_current
                    && inspection_binding_digest == sel.binding_digest
                    && inspection_selection_version == sel.selection_version
                    && inspection_snapshot_id == sel.source_snapshot_id
                    && inspection_ownership_version == sel.ownership_version
            }
            None => true,
        };
        let connector_source_allowed = connector_fact_source == "adapter_observation"
            || (allow_operator_integration && connector_fact_source == "operator_recorded");
        let immutable_binding_current = connector_enabled
            && inspection_connector_version == connector_version
            && connector_source_allowed
            && epoch_current
            && inspection_selection_matches
            && (selected.is_some() || raw_contract_hash.as_deref() == Some(contract_hash));
        let parsed = serde_json::from_str::<DeliveryEnvelope>(&envelope_text).ok();
        let envelope_valid = parsed.as_ref().is_some_and(|env| env.validate().is_ok());
        if let Some(envelope) = parsed
            && envelope_valid
            && let DeliveryRecord::Verification(run) = &envelope.record
        {
            let outcome = match run.outcome {
                VerificationOutcome::Passed => "passed",
                VerificationOutcome::Failed => "failed",
                VerificationOutcome::Running => "running",
                VerificationOutcome::Unknown => "unknown",
            };
            let source_allowed = run.provenance.source == FactSource::AdapterObservation
                || (allow_operator_integration
                    && run.provenance.source == FactSource::OperatorRecorded);
            let connector_current = connector_enabled
                && inspection_connector_version == connector_version
                && run.provenance.source.as_str() == connector_fact_source
                && source_allowed
                && epoch_current;
            let selection_current = match selected {
                Some(sel) => {
                    inspection_selection_matches
                        && dc_workstream_id == sel.candidate.binding.workstream_id.to_string()
                        && run.binding.digest().ok().as_deref() == Some(sel.binding_digest.as_str())
                        && envelope
                            .record
                            .validate_against(&sel.candidate.binding)
                            .is_ok()
                }
                None => true,
            };
            let slot_matches_check = crate::delivery_sync::inbox::validate_inbox_fact(
                &crate::delivery_sync::inbox::InboxFactValidation {
                    inbox_id: &inbox_id,
                    inbox_connector_id: &inbox_conn,
                    inbox_event_id: &inbox_event_id,
                    inbox_input_digest: &inbox_input_digest,
                    inbox_state: &inbox_state,
                    inspection_id: &insp_id,
                    inspection_connector_id: &insp_conn,
                    inspection_generation: generation,
                    inspection_binding_digest: &inspection_binding_digest,
                    inspection_selection_version,
                    inspection_source_snapshot_id: &inspection_snapshot_id,
                    receipt_text: &receipt_text,
                    fact_id: &fact_id,
                    fact_slot: &fact_slot,
                    envelope: &envelope,
                    expected_fact_source: Some(&connector_fact_source),
                    head_connector_id: None,
                    head_slot: None,
                    head_generation: None,
                    require_applied: true,
                    allow_string_recorded_at: true,
                },
            )
                && crate::delivery_sync::inbox::validate_inbox_receipt_batch_in_tx(
                    tx,
                    tenant_id,
                    project_id,
                    &inbox_id,
                    work_id,
                    &receipt_text,
                )
                .await?;
            if connector_current
                && run.binding.contract_hash == contract_hash
                && selection_current
                && slot_matches_check
            {
                if !run.check.trim().is_empty() {
                    let causal_hint_us =
                        receipt_recorded_at_us.map_or(recorded_at_us, |r| recorded_at_us.max(r));
                    per_connector_check
                        .entry((connector_id, run.check.clone()))
                        .or_default()
                        .record(
                            ObservedCheckOutcome {
                                recorded_at_us,
                                generation,
                                record_id: fact_id,
                                outcome,
                            },
                            causal_hint_us,
                        );
                }
                runs.push(VerificationRunSummary {
                    check: run.check.clone(),
                    summary_only: false,
                    run_id: run.run_id.clone(),
                    outcome: outcome.to_owned(),
                    input_digest: run
                        .binding
                        .source_revision
                        .as_ref()
                        .map(|r| r.value.clone()),
                    source: run.provenance.source.as_str().to_owned(),
                });
            } else {
                any_stale = true;
                // A current-inspection non-passing observation whose envelope copy
                // drifted (e.g. target reference, contract_hash, source, or check
                // name mismatch) can never grant passing credit, nor silently disappear
                // to revive an older pass. Attribute it to its immutable slot's check
                // when occupying a required slot so a renamed check neither loses
                // blocking effect nor leaves a phantom check behind after a valid rerun.
                let attributed_check = required_check_for_slot.or_else(|| {
                    let trimmed = run.check.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                });
                if immutable_binding_current
                    && outcome != "passed"
                    && let Some(check_name) = attributed_check
                {
                    let causal_hint_us =
                        receipt_recorded_at_us.map_or(recorded_at_us, |r| recorded_at_us.max(r));
                    per_connector_check
                        .entry((connector_id, check_name))
                        .or_default()
                        .record(
                            ObservedCheckOutcome {
                                recorded_at_us,
                                generation,
                                record_id: fact_id,
                                outcome,
                            },
                            causal_hint_us,
                        );
                }
            }
        } else {
            // An invalid/corrupted verification record can never grant passing credit,
            // but any current-inspection non-passing observation (`failed`, `running`,
            // `unknown`) must still supersede older passes until a fresh valid pass
            // replaces it. Resolve the original check from the immutable slot whenever
            // the envelope's check name or record kind has drifted.
            any_stale = true;
            let preserved_non_pass = match raw_outcome.as_deref() {
                Some("failed") => Some("failed"),
                Some("running") => Some("running"),
                Some("unknown") => Some("unknown"),
                Some("passed") => None,
                _ if required_check_for_slot.is_some() => Some("unknown"),
                _ => None,
            };
            let attributed_check = required_check_for_slot.or_else(|| {
                raw_check
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
            if let Some(non_pass_outcome) = preserved_non_pass
                && immutable_binding_current
                && let Some(check_name) = attributed_check
            {
                let causal_hint_us =
                    receipt_recorded_at_us.map_or(recorded_at_us, |r| recorded_at_us.max(r));
                per_connector_check
                    .entry((connector_id, check_name))
                    .or_default()
                    .record(
                        ObservedCheckOutcome {
                            recorded_at_us,
                            generation,
                            record_id: fact_id,
                            outcome: non_pass_outcome,
                        },
                        causal_hint_us,
                    );
            }
        }
    }
    for ((_, check), tracker) in per_connector_check {
        tracker.emit_into(latest_check_outcomes.entry(check).or_default());
    }

    // Resolve originating coordinator epochs recorded on `evidence.recorded`
    // events in one O(N) scan so reports submitted without an `execution_id`
    // cannot regain credit after a coordinator epoch rotation.
    let evidence_event_epochs: std::collections::HashMap<String, String> =
        if current_epoch.is_empty() {
            std::collections::HashMap::new()
        } else {
            tx.query(
                "SELECT payload_json->>'evidence_id', payload_json->>'coordinator_epoch'
             FROM awr_team.events
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
               AND event_type = 'evidence.recorded'
               AND payload_json ? 'coordinator_epoch'
               AND jsonb_typeof(payload_json->'coordinator_epoch') = 'string'
               AND COALESCE(payload_json->>'coordinator_epoch', '') <> ''
             ORDER BY project_revision ASC, event_index ASC",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .into_iter()
            .filter_map(|r| {
                let eid: Option<String> = r.get(0);
                let ep: Option<String> = r.get(1);
                eid.zip(ep).filter(|(_, ep)| !ep.is_empty())
            })
            .collect()
        };

    // Read the execution links once per reopened work. The same bytes may pass
    // again, but an old report cannot count as that new verification.
    let fresh_evidence = if let Some(boundary) = reopened {
        let rows = tx.query(
            "WITH fresh AS (
                SELECT project_revision AS rev, event_type, payload_json->>'execution_id' AS execution_id,
                       payload_json->>'evidence_id' AS evidence_id
                FROM awr_team.events WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                  AND project_revision>$4 AND event_type IN ('execution.prepare','evidence.recorded'))
             SELECT e.evidence_id, e.execution_id FROM fresh e
             WHERE e.event_type='evidence.recorded' AND e.evidence_id IS NOT NULL
               AND (e.execution_id IS NULL OR EXISTS (
                  SELECT 1 FROM fresh x WHERE x.event_type='execution.prepare'
                    AND x.execution_id=e.execution_id AND x.rev<e.rev))",
            &[&tenant_id, &project_id, &work_id, &boundary],
        ).await?;
        Some(
            rows.into_iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect::<BTreeMap<String, Option<String>>>(),
        )
    } else {
        None
    };

    // Strictly evaluate ALL active, non-revoked evidence rows for this work item
    // (never truncating at LIMIT 64 so unrelated passing reports cannot push a
    // failed required check out of the window and resurrect an older pass).
    // Diagnostic run summaries returned in `VerifiedFact::runs` are bounded
    // separately below so large histories never exhaust observation budgets.
    let ev_rows = tx
        .query(
            "SELECT e.id, e.contract_hash, e.execution_id, e.artifact_id, e.input_digest,
                    e.output_digest, e.execution_result_digest, e.trust_basis, e.payload_json,
                    (extract(epoch FROM e.created_at) * 1000000)::bigint,
                    ex.coordinator_epoch, ex.result_digest, ex.state,
                    e.digest, ex.work_id, ex.scope_id, ex.contract_hash, ex.input_digest,
                    a.state, a.sha256, a.content, a.byte_length, e.created_by
             FROM awr_team.evidence e
             LEFT JOIN awr_team.executions ex
               ON ex.tenant_id = e.tenant_id AND ex.project_id = e.project_id
              AND ex.id = e.execution_id
             LEFT JOIN awr_team.artifacts a
               ON a.tenant_id = e.tenant_id AND a.project_id = e.project_id
              AND a.id = e.artifact_id
             WHERE e.tenant_id = $1 AND e.project_id = $2 AND e.work_id = $3
               AND e.evidence_kind IN ('report', 'artifact')
               AND e.status = 'active'
               AND e.revoked_at IS NULL
             ORDER BY e.created_at DESC, e.id DESC",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
    let manifest_matches = |digest: &str| {
        selected.is_some_and(|sel| {
            sel.candidate
                .manifest
                .entries
                .iter()
                .any(|entry| entry.sha256 == digest)
        })
    };
    for row in ev_rows {
        let ev_id: String = row.get(0);
        let ev_hash: String = row.get(1);
        let ev_execution_id: Option<String> = row.get(2);
        let ev_artifact_id: Option<String> = row.get(3);
        let input_digest: Option<String> = row.get(4);
        let output_digest: Option<String> = row.get(5);
        let execution_result_digest: Option<String> = row.get(6);
        let trust_basis: String = row.get(7);
        let payload: Value = row.get(8);
        let recorded_at_us: i64 = row.get(9);
        let exec_epoch: Option<String> = row.get(10);
        let exec_result_digest: Option<String> = row.get(11);
        let exec_state: Option<String> = row.get(12);
        let ev_digest: String = row.get(13);
        let exec_work_id: Option<String> = row.get(14);
        let exec_scope_id: Option<String> = row.get(15);
        let exec_contract_hash: Option<String> = row.get(16);
        let exec_input_digest: Option<String> = row.get(17);
        let art_state: Option<String> = row.get(18);
        let art_sha256: Option<String> = row.get(19);
        let art_content: Option<Vec<u8>> = row.get(20);
        let art_byte_length: Option<i64> = row.get(21);
        let ev_created_by: String = row.get(22);
        if ev_hash != contract_hash {
            any_stale = true;
            continue;
        }
        let historical = fresh_evidence
            .as_ref()
            .is_some_and(|events| events.get(&ev_id) != Some(&ev_execution_id));
        let art_intact_sha_early: Option<String> =
            if ev_artifact_id.is_some() && art_state.as_deref() == Some("finalized") {
                art_content.as_deref().and_then(|bytes| {
                    let actual_sha = crate::source::sha256_hex(bytes);
                    (art_byte_length == Some(bytes.len() as i64)
                        && art_sha256.as_deref() == Some(actual_sha.as_str()))
                    .then_some(actual_sha)
                })
            } else {
                None
            };
        // Legacy personal-history migrations stored finalized artifact SHA-256
        // directly in `evidence.digest` (with `output_digest = NULL`). Validate
        // integrity against the finalized artifact bytes instead of falsely
        // flagging intact migrated records as tampered failures.
        if selected.is_none()
            && is_intact_personal_history_import_evidence(
                &ev_created_by,
                &payload,
                ev_execution_id.as_deref(),
                &ev_digest,
                art_intact_sha_early.as_deref(),
            )
        {
            if !historical && personal_history_evidence_is_verified(&payload) {
                let pass_candidate = ObservedCheckOutcome {
                    recorded_at_us,
                    generation: 0,
                    record_id: ev_id.clone(),
                    outcome: "passed",
                };
                if latest_unscoped_evidence
                    .as_ref()
                    .is_none_or(|existing| existing.recency_key() < pass_candidate.recency_key())
                {
                    latest_unscoped_evidence = Some(pass_candidate);
                }
                runs.push(VerificationRunSummary {
                    check: personal_history_evidence_check_name(&payload),
                    summary_only: true,
                    run_id: ev_id,
                    outcome: "passed".into(),
                    input_digest,
                    source: "personal_locally_verified".into(),
                });
            }
            continue;
        }
        let origin_epoch = exec_epoch
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| evidence_event_epochs.get(&ev_id).map(String::as_str));
        if !current_epoch.is_empty() {
            let epoch_mismatch = match origin_epoch {
                Some(ep) => ep != current_epoch,
                // For candidate-bound selections, fail closed when a report
                // cannot establish its originating coordinator epoch so
                // untagged pre-rotation reports cannot regain credit after
                // rotating and re-selecting the same candidate.
                None => selected.is_some(),
            };
            if epoch_mismatch {
                any_stale = true;
                continue;
            }
        }
        // Distinguish the declared deliverable digest (`execution_result_digest` /
        // `payload_json->>'output_digest'`) from an auxiliary attachment hash (`output_digest`).
        // Rows admitted solely via a failure-retention fallback (a failure on a selected
        // manifest member when the primary target is an off-repo report, a diagnostic-only
        // failure without execution/result binding, a failure whose execution result
        // differs, or an integrity-drifted negative row) can only record failures and never
        // grant passing credit.
        let declares_failure = evidence_payload_declares_failure(&payload);
        let declared_deliverable_digest = execution_result_digest
            .as_deref()
            .or_else(|| payload.get("output_digest").and_then(Value::as_str));
        let mut failure_only_exception = false;
        let expected_ev_digest = crate::review::evidence_digest(
            work_id,
            &ev_hash,
            input_digest.as_deref(),
            output_digest.as_deref(),
            execution_result_digest.as_deref(),
            &payload,
        )?;
        let digest_tampered = ev_digest != expected_ev_digest;
        if historical {
            any_stale = true;
            if !declares_failure && !digest_tampered {
                continue;
            }
            // Reopening cannot undo a failed check on the same deliverable.
            failure_only_exception = true;
        }
        // When a delivery candidate is selected, evidence must positively bind to
        // that selection and never contradict any declared candidate field,
        // regardless of when the report was submitted. When no selection exists,
        // explicitly candidate-bound evidence cannot supply passing credit.
        if let Some(sel) = selected {
            if !evidence_matches_selected(&payload, sel) {
                let names_other_candidate = payload
                    .get("delivery_candidate_digest")
                    .and_then(Value::as_str)
                    .is_some_and(|d| d != sel.binding_digest);
                if digest_tampered && (!names_other_candidate || declares_failure) {
                    any_stale = true;
                    failure_only_exception = true;
                } else {
                    any_stale = true;
                    continue;
                }
            }
        } else if payload.get("delivery_candidate_digest").is_some()
            && !declares_failure
            && !digest_tampered
        {
            any_stale = true;
            continue;
        }
        let exec_contradicts_passing = ev_execution_id.is_some()
            && (exec_state.as_deref() != Some("succeeded")
                || exec_work_id.as_deref() != Some(work_id)
                || exec_scope_id.as_deref() != Some("main")
                || exec_contract_hash.as_deref() != Some(contract_hash)
                || exec_input_digest != input_digest
                || match (exec_result_digest.as_deref(), declared_deliverable_digest) {
                    (Some(recorded), Some(declared)) => recorded != declared,
                    _ => false,
                }
                || match (exec_result_digest.as_deref(), current_artifact_digest) {
                    (Some(recorded), Some(expected)) => recorded != expected,
                    _ => false,
                });
        let art_intact_sha: Option<String> =
            if ev_artifact_id.is_some() && art_state.as_deref() == Some("finalized") {
                art_content.as_deref().and_then(|bytes| {
                    let actual_sha = crate::source::sha256_hex(bytes);
                    (art_byte_length == Some(bytes.len() as i64)
                        && art_sha256.as_deref() == Some(actual_sha.as_str()))
                    .then_some(actual_sha)
                })
            } else {
                None
            };
        let secondary_artifact_valid = if ev_artifact_id.is_some() {
            art_intact_sha.is_some() && output_digest.as_deref() == art_intact_sha.as_deref()
        } else {
            output_digest.is_none()
        };
        let art_bytes_match_expected =
            current_artifact_digest.is_some_and(|exp| art_intact_sha.as_deref() == Some(exp));
        if digest_tampered {
            any_stale = true;
            failure_only_exception = true;
        }
        if !secondary_artifact_valid || exec_contradicts_passing {
            if !declares_failure && !digest_tampered {
                any_stale = true;
                continue;
            }
            failure_only_exception = true;
        }
        if let Some(expected_digest) = current_artifact_digest {
            let expected_in_manifest = manifest_matches(expected_digest);
            if let Some(declared) = declared_deliverable_digest {
                if declared != expected_digest {
                    let payload_output_matches =
                        payload.get("output_digest").and_then(Value::as_str)
                            == Some(expected_digest);
                    if (!expected_in_manifest
                        && (declares_failure || digest_tampered)
                        && manifest_matches(declared))
                        || (digest_tampered
                            && (payload_output_matches
                                || (declares_failure
                                    && (selected.is_some() || art_bytes_match_expected))))
                    {
                        failure_only_exception = true;
                    } else {
                        any_stale = true;
                        continue;
                    }
                }
            } else {
                let bound_to_current_exec = current_execution_id.is_some()
                    && ev_execution_id.as_deref() == current_execution_id;
                let att_matches_expected =
                    output_digest.as_deref() == Some(expected_digest) || art_bytes_match_expected;
                let att_valid_match =
                    secondary_artifact_valid && output_digest.as_deref() == Some(expected_digest);
                if !bound_to_current_exec && !att_valid_match {
                    if (declares_failure || digest_tampered)
                        && (selected.is_some() || att_matches_expected)
                    {
                        failure_only_exception = true;
                    } else {
                        any_stale = true;
                        continue;
                    }
                }
            }
        }

        let passed = payload.get("passed").and_then(Value::as_bool);
        let single_check = named_check(&payload);
        let verified_checks = extract_check_names(&payload, "verified_checks");
        let (explicit_failed_checks, has_unstructured_failure) = extract_failed_checks(&payload);
        let declares_any_failure =
            passed == Some(false) || !explicit_failed_checks.is_empty() || has_unstructured_failure;

        if passed == Some(false) {
            let candidate = ObservedCheckOutcome {
                recorded_at_us,
                generation: 0,
                record_id: ev_id.clone(),
                outcome: "failed",
            };
            if latest_unscoped_evidence
                .as_ref()
                .is_none_or(|existing| existing.recency_key() < candidate.recency_key())
            {
                latest_unscoped_evidence = Some(candidate.clone());
            }
            let mut named_failures = explicit_failed_checks;
            if let Some(check) = single_check
                && !named_failures.iter().any(|c| c == check)
            {
                named_failures.push(check.to_owned());
            }
            if named_failures.is_empty() || has_unstructured_failure {
                let fail_key = (recorded_at_us, 0_i64, ev_id.clone());
                if latest_unnamed_failure
                    .as_ref()
                    .is_none_or(|existing| existing < &fail_key)
                {
                    latest_unnamed_failure = Some(fail_key);
                }
            }
            for failed_check in &named_failures {
                record_latest_outcome(&mut latest_check_outcomes, failed_check, candidate.clone());
            }
            runs.push(VerificationRunSummary {
                check: single_check.unwrap_or("evidence.report").to_owned(),
                summary_only: single_check.is_none(),
                run_id: ev_id,
                outcome: "failed".into(),
                input_digest,
                source: trust_basis,
            });
        } else if passed == Some(true) {
            if !failure_only_exception {
                let pass_candidate = ObservedCheckOutcome {
                    recorded_at_us,
                    generation: 0,
                    record_id: ev_id.clone(),
                    outcome: "passed",
                };
                if !declares_any_failure
                    && latest_unscoped_evidence.as_ref().is_none_or(|existing| {
                        existing.recency_key() < pass_candidate.recency_key()
                    })
                {
                    latest_unscoped_evidence = Some(pass_candidate.clone());
                }
                if let Some(check) = single_check
                    && !has_unstructured_failure
                    && !explicit_failed_checks.iter().any(|f| f == check)
                {
                    record_latest_outcome(
                        &mut latest_check_outcomes,
                        check,
                        pass_candidate.clone(),
                    );
                }
                for check in &verified_checks {
                    if !has_unstructured_failure
                        && !explicit_failed_checks.iter().any(|f| f == check)
                    {
                        record_latest_outcome(
                            &mut latest_check_outcomes,
                            check,
                            pass_candidate.clone(),
                        );
                    }
                }
            }
            if digest_tampered && explicit_failed_checks.is_empty() && !has_unstructured_failure {
                // An integrity-corrupted evidence row cannot silently erase a prior
                // failure by mutating `passed` to `true`; keep affected checks failing
                // until a fresh, digest-valid rerun supersedes it.
                let fail_candidate = ObservedCheckOutcome {
                    recorded_at_us,
                    generation: 0,
                    record_id: ev_id.clone(),
                    outcome: "failed",
                };
                let mut tampered_checks: Vec<&str> = Vec::new();
                if let Some(check) = single_check
                    && (required_checks.is_empty() || required_checks.iter().any(|r| r == check))
                {
                    tampered_checks.push(check);
                }
                for check in &verified_checks {
                    if (required_checks.is_empty() || required_checks.iter().any(|r| r == check))
                        && !tampered_checks.contains(&check.as_str())
                    {
                        tampered_checks.push(check.as_str());
                    }
                }
                if !tampered_checks.is_empty() {
                    if latest_unscoped_evidence.as_ref().is_none_or(|existing| {
                        existing.recency_key() < fail_candidate.recency_key()
                    }) {
                        latest_unscoped_evidence = Some(fail_candidate.clone());
                    }
                    for check in tampered_checks {
                        record_latest_outcome(
                            &mut latest_check_outcomes,
                            check,
                            fail_candidate.clone(),
                        );
                    }
                } else {
                    let fail_key = (recorded_at_us, 0_i64, ev_id.clone());
                    if latest_unnamed_failure
                        .as_ref()
                        .is_none_or(|existing| existing < &fail_key)
                    {
                        latest_unnamed_failure = Some(fail_key);
                    }
                }
            }
            if !explicit_failed_checks.is_empty() || has_unstructured_failure {
                let fail_candidate = ObservedCheckOutcome {
                    recorded_at_us,
                    generation: 0,
                    record_id: ev_id.clone(),
                    outcome: "failed",
                };
                if latest_unscoped_evidence
                    .as_ref()
                    .is_none_or(|existing| existing.recency_key() < fail_candidate.recency_key())
                {
                    latest_unscoped_evidence = Some(fail_candidate.clone());
                }
                for failed_check in &explicit_failed_checks {
                    record_latest_outcome(
                        &mut latest_check_outcomes,
                        failed_check,
                        fail_candidate.clone(),
                    );
                }
                if has_unstructured_failure {
                    if let Some(check) = single_check {
                        record_latest_outcome(&mut latest_check_outcomes, check, fail_candidate);
                    } else {
                        let fail_key = (recorded_at_us, 0_i64, ev_id.clone());
                        if latest_unnamed_failure
                            .as_ref()
                            .is_none_or(|existing| existing < &fail_key)
                        {
                            latest_unnamed_failure = Some(fail_key);
                        }
                    }
                }
            }
            runs.push(VerificationRunSummary {
                check: single_check.unwrap_or("evidence.report").to_owned(),
                summary_only: single_check.is_none(),
                run_id: ev_id,
                outcome: if declares_any_failure || failure_only_exception {
                    "failed".into()
                } else {
                    "passed".into()
                },
                input_digest,
                source: trust_basis,
            });
        } else if !explicit_failed_checks.is_empty() || has_unstructured_failure {
            let fail_candidate = ObservedCheckOutcome {
                recorded_at_us,
                generation: 0,
                record_id: ev_id.clone(),
                outcome: "failed",
            };
            if latest_unscoped_evidence
                .as_ref()
                .is_none_or(|existing| existing.recency_key() < fail_candidate.recency_key())
            {
                latest_unscoped_evidence = Some(fail_candidate.clone());
            }
            for failed_check in &explicit_failed_checks {
                record_latest_outcome(
                    &mut latest_check_outcomes,
                    failed_check,
                    fail_candidate.clone(),
                );
            }
            if has_unstructured_failure {
                if let Some(check) = single_check {
                    record_latest_outcome(&mut latest_check_outcomes, check, fail_candidate);
                } else {
                    let fail_key = (recorded_at_us, 0_i64, ev_id.clone());
                    if latest_unnamed_failure
                        .as_ref()
                        .is_none_or(|existing| existing < &fail_key)
                    {
                        latest_unnamed_failure = Some(fail_key);
                    }
                }
            }
            runs.push(VerificationRunSummary {
                check: single_check
                    .or_else(|| explicit_failed_checks.first().map(String::as_str))
                    .unwrap_or("evidence.report")
                    .to_owned(),
                summary_only: single_check.is_none() && explicit_failed_checks.is_empty(),
                run_id: ev_id,
                outcome: "failed".into(),
                input_digest,
                source: trust_basis,
            });
        } else if digest_tampered {
            // Rewriting a negative evidence row to a non-boolean `passed` value or
            // stripping `passed` entirely still breaks canonical digest integrity and
            // must continue blocking affected checks until a fresh valid rerun arrives.
            let fail_candidate = ObservedCheckOutcome {
                recorded_at_us,
                generation: 0,
                record_id: ev_id.clone(),
                outcome: "failed",
            };
            let mut tampered_checks: Vec<&str> = Vec::new();
            if let Some(check) = single_check
                && (required_checks.is_empty() || required_checks.iter().any(|r| r == check))
            {
                tampered_checks.push(check);
            }
            for check in &verified_checks {
                if (required_checks.is_empty() || required_checks.iter().any(|r| r == check))
                    && !tampered_checks.contains(&check.as_str())
                {
                    tampered_checks.push(check.as_str());
                }
            }
            if !tampered_checks.is_empty() {
                if latest_unscoped_evidence
                    .as_ref()
                    .is_none_or(|existing| existing.recency_key() < fail_candidate.recency_key())
                {
                    latest_unscoped_evidence = Some(fail_candidate.clone());
                }
                for check in tampered_checks {
                    record_latest_outcome(
                        &mut latest_check_outcomes,
                        check,
                        fail_candidate.clone(),
                    );
                }
            } else {
                let fail_key = (recorded_at_us, 0_i64, ev_id.clone());
                if latest_unnamed_failure
                    .as_ref()
                    .is_none_or(|existing| existing < &fail_key)
                {
                    latest_unnamed_failure = Some(fail_key);
                }
            }
            runs.push(VerificationRunSummary {
                check: single_check.unwrap_or("evidence.report").to_owned(),
                summary_only: single_check.is_none(),
                run_id: ev_id,
                outcome: "failed".into(),
                input_digest,
                source: trust_basis,
            });
        }
    }

    // Query revoked current-contract evidence strictly for diagnostics and to
    // distinguish Revoked from Missing when no active verification satisfies checks.
    let revoked_rows = tx
        .query(
            "SELECT id, payload_json
             FROM awr_team.evidence
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
               AND evidence_kind IN ('report', 'artifact')
               AND contract_hash = $4
               AND (status = 'revoked' OR revoked_at IS NOT NULL)
             ORDER BY created_at DESC, id DESC LIMIT 32",
            &[&tenant_id, &project_id, &work_id, &contract_hash],
        )
        .await?;
    let mut revoked_evidence_ids = Vec::with_capacity(revoked_rows.len());
    let mut revoked_checks = BTreeSet::new();
    for row in revoked_rows {
        let ev_id: String = row.get(0);
        let payload: Value = row.get(1);
        revoked_evidence_ids.push(ev_id);
        if let Some(check) = payload
            .get("check")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            revoked_checks.insert(check.to_owned());
        }
        for check in extract_check_names(&payload, "verified_checks") {
            revoked_checks.insert(check);
        }
    }

    // Single deterministic rule across initial verification, missing checks,
    // failures, revocations, non-passing reruns, and fresh active re-runs.
    let mut missing_required_set = BTreeSet::new();
    let mut missing_required_checks = Vec::new();
    let mut missing_bytes: usize = 2;
    let mut failed_checks = Vec::new();
    let mut failed_bytes: usize = 2;
    let mut failed_checks_truncated = false;
    let mut failed_set = BTreeSet::new();
    let mut has_non_passing_required_rerun = false;

    let mut push_failed = |raw_name: &str| {
        if failed_checks.len() >= MAX_PROJECTED_FAILED_CHECKS {
            failed_checks_truncated = true;
            return;
        }
        let (display, was_trunc) =
            truncate_diagnostic_str(raw_name, MAX_DIAGNOSTIC_CHECK_NAME_BYTES);
        let item_bytes = serde_json::to_vec(&display)
            .map(|b| b.len() + 1)
            .unwrap_or(MAX_DIAGNOSTIC_CHECK_NAME_BYTES + 4);
        if !failed_checks.is_empty()
            && failed_bytes + item_bytes > MAX_PROJECTED_FAILED_CHECKS_BYTES
        {
            failed_checks_truncated = true;
            return;
        }
        if was_trunc {
            failed_checks_truncated = true;
        }
        failed_bytes += item_bytes;
        failed_checks.push(display);
    };

    for req in &required_checks {
        match latest_check_outcomes.get(req) {
            Some(tracker) if tracker.has_unresolved_failure() => {
                if failed_set.insert(req.clone()) {
                    push_failed(req);
                }
            }
            Some(tracker) if tracker.effective_passed().is_some() => {
                let obs = tracker.effective_passed().unwrap();
                let superseded_by_unnamed_failure =
                    latest_unnamed_failure
                        .as_ref()
                        .is_some_and(|(fail_us, fail_gen, fail_id)| {
                            (*fail_us, *fail_gen, fail_id.as_str()) > obs.recency_key()
                        });
                if superseded_by_unnamed_failure {
                    if failed_set.insert(req.clone()) {
                        push_failed(req);
                    }
                }
            }
            maybe_tracker => {
                if maybe_tracker.is_some_and(CheckOutcomeTracker::is_non_passing_rerun) {
                    has_non_passing_required_rerun = true;
                }
                if missing_required_set.insert(req.clone())
                    && missing_required_checks.len() < MAX_PROJECTED_FAILED_CHECKS
                {
                    let (display, _) =
                        truncate_diagnostic_str(req, MAX_DIAGNOSTIC_CHECK_NAME_BYTES);
                    let item_bytes = serde_json::to_vec(&display)
                        .map(|b| b.len() + 1)
                        .unwrap_or(MAX_DIAGNOSTIC_CHECK_NAME_BYTES + 4);
                    if missing_required_checks.is_empty()
                        || missing_bytes + item_bytes <= MAX_PROJECTED_FAILED_CHECKS_BYTES
                    {
                        missing_bytes += item_bytes;
                        missing_required_checks.push(display);
                    }
                }
            }
        }
    }
    for (check, tracker) in &latest_check_outcomes {
        if tracker.has_unresolved_failure() && failed_set.insert(check.clone()) {
            push_failed(check);
        }
    }

    let all_required_recovered_unnamed = !required_checks.is_empty()
        && missing_required_set.is_empty()
        && failed_set.is_empty()
        && latest_unnamed_failure
            .as_ref()
            .is_some_and(|(fail_us, fail_gen, fail_id)| {
                required_checks.iter().all(|req| {
                    latest_check_outcomes
                        .get(req)
                        .and_then(CheckOutcomeTracker::effective_passed)
                        .is_some_and(|obs| {
                            obs.recency_key() > (*fail_us, *fail_gen, fail_id.as_str())
                        })
                })
            });
    let unnamed_failure_active = !all_required_recovered_unnamed
        && latest_unnamed_failure
            .as_ref()
            .is_some_and(|(fail_us, fail_gen, fail_id)| {
                if !required_checks.is_empty() {
                    true
                } else {
                    latest_unscoped_evidence.as_ref().is_none_or(|ev| {
                        ev.outcome == "failed"
                            || (*fail_us, *fail_gen, fail_id.as_str()) >= ev.recency_key()
                    })
                }
            });

    let status = if !failed_set.is_empty() || unnamed_failure_active {
        VerifiedFactStatus::Failed
    } else if !required_checks.is_empty() {
        if missing_required_set.is_empty() {
            VerifiedFactStatus::Satisfied
        } else if !revoked_evidence_ids.is_empty()
            && (runs.is_empty()
                || missing_required_set
                    .iter()
                    .any(|missing| revoked_checks.contains(missing)))
        {
            VerifiedFactStatus::Revoked
        } else if any_stale && runs.is_empty() {
            VerifiedFactStatus::Stale
        } else {
            VerifiedFactStatus::Missing
        }
    } else if latest_unscoped_evidence
        .as_ref()
        .is_some_and(|ev| ev.outcome == "passed")
        || latest_check_outcomes
            .values()
            .any(|tracker| tracker.effective_passed().is_some())
    {
        VerifiedFactStatus::Satisfied
    } else if !revoked_evidence_ids.is_empty() {
        VerifiedFactStatus::Revoked
    } else if any_stale {
        VerifiedFactStatus::Stale
    } else {
        VerifiedFactStatus::Missing
    };

    let (runs, runs_truncated, total_runs) = bound_diagnostic_runs(runs, &required_checks);

    Ok((
        VerifiedFact {
            status,
            required_checks,
            runs,
            runs_truncated,
            total_runs,
            missing_required_checks,
            failed_checks,
            failed_checks_truncated,
            revoked_evidence_ids,
        },
        has_non_passing_required_rerun,
    ))
}

const MAX_DIAGNOSTIC_CHECK_NAME_BYTES: usize = 256;
const MAX_PROJECTED_FAILED_CHECKS: usize = 64;
const MAX_PROJECTED_FAILED_CHECKS_BYTES: usize = 8_192;
const MAX_PROJECTED_VERIFICATION_RUNS: usize = 32;
const MAX_PROJECTED_RUNS_BYTES: usize = 16_384;

fn truncate_diagnostic_str(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_owned(), false);
    }
    let suffix = "...";
    let budget = max_bytes.saturating_sub(suffix.len());
    let mut end = budget.min(raw.len());
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}{suffix}", &raw[..end]), true)
}

fn sanitize_run_summary(mut run: VerificationRunSummary) -> (VerificationRunSummary, bool) {
    let mut truncated = false;
    let (check, t1) = truncate_diagnostic_str(&run.check, MAX_DIAGNOSTIC_CHECK_NAME_BYTES);
    let (run_id, t2) = truncate_diagnostic_str(&run.run_id, MAX_DIAGNOSTIC_CHECK_NAME_BYTES);
    let (source, t3) = truncate_diagnostic_str(&run.source, 128);
    run.check = check;
    run.run_id = run_id;
    run.source = source;
    truncated |= t1 || t2 || t3;
    if let Some(digest) = run.input_digest.take() {
        let (d, t4) = truncate_diagnostic_str(&digest, MAX_DIAGNOSTIC_CHECK_NAME_BYTES);
        run.input_digest = Some(d);
        truncated |= t4;
    }
    (run, truncated)
}

fn bound_diagnostic_runs(
    runs: Vec<VerificationRunSummary>,
    required_checks: &[String],
) -> (Vec<VerificationRunSummary>, bool, Option<usize>) {
    let total = runs.len();
    let required_set: BTreeSet<&str> = required_checks.iter().map(String::as_str).collect();
    let mut any_field_truncated = false;
    let mut sanitized = Vec::with_capacity(total);
    let mut is_required = Vec::with_capacity(total);
    for run in runs {
        let req = !run.summary_only && required_set.contains(run.check.as_str());
        let (clean, field_trunc) = sanitize_run_summary(run);
        any_field_truncated |= field_trunc;
        sanitized.push(clean);
        is_required.push(req);
    }

    if total <= MAX_PROJECTED_VERIFICATION_RUNS
        && serde_json::to_vec(&sanitized).is_ok_and(|b| b.len() <= MAX_PROJECTED_RUNS_BYTES)
    {
        return (
            sanitized,
            any_field_truncated,
            any_field_truncated.then_some(total),
        );
    }

    // Preserve full-history correctness in aggregate status/failed_checks while
    // keeping diagnostic summaries strictly bounded in both count and byte size
    // so `work.observe` and `work.snapshot` stay within context budgets.
    // Prioritize failed runs, then required checks, then most recent remaining runs.
    let mut ranked: Vec<(u8, usize)> = sanitized
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            let tier = if r.outcome == "failed" {
                0
            } else if is_required[idx] {
                1
            } else {
                2
            };
            (tier, idx)
        })
        .collect();
    ranked.sort_unstable();

    let mut chosen_indices = Vec::with_capacity(MAX_PROJECTED_VERIFICATION_RUNS.min(total));
    let mut approx_bytes: usize = 2; // "[]"
    for (_, idx) in ranked {
        if chosen_indices.len() >= MAX_PROJECTED_VERIFICATION_RUNS {
            break;
        }
        let item_bytes = serde_json::to_vec(&sanitized[idx])
            .map(|b| b.len() + 1)
            .unwrap_or(1024);
        if approx_bytes + item_bytes > MAX_PROJECTED_RUNS_BYTES {
            continue;
        }
        approx_bytes += item_bytes;
        chosen_indices.push(idx);
    }
    // Preserve original relative recency ordering among selected entries.
    chosen_indices.sort_unstable();
    let bounded: Vec<VerificationRunSummary> = chosen_indices
        .into_iter()
        .map(|idx| sanitized[idx].clone())
        .collect();
    let truncated = bounded.len() < total || any_field_truncated;
    (bounded, truncated, truncated.then_some(total))
}

struct ProjectedReview {
    approved: ApprovedFact,
    reviewed_target: Option<(Option<String>, Option<String>)>,
    approved_not_closable: bool,
    decision_id: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn project_approved_detailed(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract: &WorkContract,
    contract_hash: &str,
    current_epoch: &str,
    selected: Option<&ActiveCandidateSelection>,
    reopened: Option<i64>,
) -> PgResult<ProjectedReview> {
    let round = tx
        .query_opt(
            "SELECT id, round_index, state, contract_hash, evidence_id, bundle_hash,
                    execution_id, artifact_digest, execution_result_digest,
                    author_actor_id, author_person_id, author_client_id, governance_binding
             FROM awr_team.review_rounds
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
             ORDER BY round_index DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
    let Some(round) = round else {
        return Ok(ProjectedReview {
            approved: ApprovedFact {
                status: ApprovedFactStatus::Missing,
                reviewer_actor_id: None,
                independence_kind: None,
                approval_basis: None,
                round_id: None,
                round_index: None,
            },
            reviewed_target: None,
            approved_not_closable: false,
            decision_id: None,
        });
    };
    let round_id: String = round.get(0);
    let round_index: i32 = round.get(1);
    let round_state: String = round.get(2);
    let round_contract_hash: String = round.get(3);
    let round_evidence_id: Option<String> = round.get(4);
    let round_bundle_hash: String = round.get(5);
    let round_execution_id: Option<String> = round.get(6);
    let round_artifact_digest: Option<String> = round.get(7);
    let round_execution_result_digest: Option<String> = round.get(8);
    let round_author_actor: String = round.get(9);
    let round_author_person: Option<String> = round.get(10);
    let round_author_client: Option<String> = round.get(11);
    let round_governance_binding: Option<String> = round.get(12);
    let active_snapshot_id: String = tx
        .query_opt(
            "SELECT COALESCE(active_snapshot_id, '') FROM awr_team.projects
             WHERE tenant_id = $1 AND id = $2",
            &[&tenant_id, &project_id],
        )
        .await?
        .map(|r| r.get(0))
        .unwrap_or_default();
    let workstream_enabled: bool = tx
        .query_opt(
            "SELECT enabled FROM awr_team.workstream_modes
             WHERE tenant_id = $1 AND project_id = $2",
            &[&tenant_id, &project_id],
        )
        .await?
        .map(|r| r.get(0))
        .unwrap_or(false);
    let is_ordinary_confirm = contract.completion_policy == "ordinary_confirm";
    let is_legacy_review_policy = contract.completion_policy == "review";
    let execution_required_for_closure = !is_ordinary_confirm;
    let execution_invalidates_status = execution_required_for_closure && !is_legacy_review_policy;
    let simulated_policy = contract.completion_policy == crate::review::simulated_member::POLICY;
    let agent_policy =
        contract.completion_policy == crate::review::AGENT_REVIEW_POLICY || simulated_policy;
    let strict_round_pins = agent_policy || (workstream_enabled && selected.is_some());
    let approved_evidence_execution_valid = |ev_contract: &str,
                                             ev_trust_basis: &str,
                                             ev_created_by: &str,
                                             ev_input: Option<&str>,
                                             ev_artifact_id: Option<&str>,
                                             ev_exec_id: Option<&str>,
                                             ev_exec_result_digest: Option<&str>,
                                             exec_state: Option<&str>,
                                             exec_contract: Option<&str>,
                                             exec_scope: Option<&str>,
                                             exec_work: Option<&str>,
                                             exec_executor: Option<&str>,
                                             exec_input: Option<&str>,
                                             exec_result_digest: Option<&str>|
     -> bool {
        if !execution_required_for_closure {
            return true;
        }
        if ev_contract != contract_hash {
            return false;
        }
        let trust_ok = if agent_policy {
            ev_trust_basis == "caller_asserted" && ev_artifact_id.is_some() && ev_input.is_some()
        } else {
            ev_trust_basis == "trusted_executor"
        };
        if !trust_ok {
            return false;
        }
        if ev_exec_id.is_none()
            || exec_state != Some("succeeded")
            || exec_contract != Some(contract_hash)
            || exec_scope != Some("main")
            || exec_work != Some(work_id)
        {
            return false;
        }
        if !simulated_policy && exec_executor != Some(ev_created_by) {
            return false;
        }
        if exec_input != ev_input {
            return false;
        }
        match (ev_exec_result_digest, exec_result_digest) {
            (Some(declared), Some(recorded)) => declared == recorded,
            _ => false,
        }
    };
    let round_pins_match = |ev_exec_id: Option<&str>,
                            ev_output_digest: Option<&str>,
                            ev_exec_result_digest: Option<&str>|
     -> bool {
        if strict_round_pins {
            round_execution_id.as_deref() == ev_exec_id
                && round_artifact_digest.as_deref() == ev_output_digest
                && round_execution_result_digest.as_deref() == ev_exec_result_digest
        } else {
            round_execution_id
                .as_deref()
                .is_none_or(|x| Some(x) == ev_exec_id)
                && round_artifact_digest
                    .as_deref()
                    .is_none_or(|x| Some(x) == ev_output_digest)
                && round_execution_result_digest
                    .as_deref()
                    .is_none_or(|x| Some(x) == ev_exec_result_digest)
        }
    };
    let artifact_content_valid = |ev_artifact_id: Option<&str>,
                                  ev_output_digest: Option<&str>,
                                  art_state: Option<&str>,
                                  art_sha256: Option<&str>,
                                  art_content: Option<&[u8]>,
                                  art_byte_length: Option<i64>|
     -> bool {
        if ev_artifact_id.is_none() {
            return ev_output_digest.is_none();
        }
        art_state == Some("finalized")
            && art_content.is_some_and(|bytes| {
                let actual_sha = crate::source::sha256_hex(bytes);
                art_byte_length == Some(bytes.len() as i64)
                    && art_sha256 == Some(actual_sha.as_str())
                    && ev_output_digest == Some(actual_sha.as_str())
            })
    };

    let evidence_event_epochs: std::collections::HashMap<String, String> =
        if current_epoch.is_empty() {
            std::collections::HashMap::new()
        } else {
            tx.query(
                "SELECT payload_json->>'evidence_id', payload_json->>'coordinator_epoch'
                 FROM awr_team.events
                 WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
                   AND event_type = 'evidence.recorded'
                   AND payload_json ? 'coordinator_epoch'
                   AND jsonb_typeof(payload_json->'coordinator_epoch') = 'string'
                   AND COALESCE(payload_json->>'coordinator_epoch', '') <> ''
                 ORDER BY project_revision ASC, event_index ASC",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .into_iter()
            .filter_map(|r| {
                let eid: Option<String> = r.get(0);
                let ep: Option<String> = r.get(1);
                eid.zip(ep).filter(|(_, ep)| !ep.is_empty())
            })
            .collect()
        };
    let approved_evidence_epoch_valid =
        |ev_id: &str, ev_exec_id: Option<&str>, exec_epoch: Option<&str>| -> bool {
            if current_epoch.is_empty() {
                return true;
            }
            let exec_epoch = exec_epoch.filter(|s| !s.is_empty());
            let event_epoch = evidence_event_epochs.get(ev_id).map(String::as_str);
            if selected.is_some() {
                // Mirror completion validation: execution-bound reviewed evidence
                // on a selected candidate must carry a matching execution epoch
                // (never letting an event fallback credit an untagged execution).
                if ev_exec_id.is_some() {
                    exec_epoch == Some(current_epoch)
                } else {
                    event_epoch == Some(current_epoch)
                }
            } else if let Some(ep) = exec_epoch {
                ep == current_epoch
            } else if let Some(ep) = event_epoch {
                ep == current_epoch
            } else {
                true
            }
        };

    let mut evidence_invalidated = selected.is_some_and(|sel| !sel.is_current);
    if reopened.is_some() {
        // A fresh round must pin fresh evidence even when the corrected bytes
        // hash to the same digest as the previous delivery.
        match round_evidence_id.as_deref() {
            Some(evidence) => match crate::workstream_command::require_after_reopen(
                tx,
                tenant_id,
                project_id,
                work_id,
                round_execution_id.as_deref(),
                evidence,
                Some(&round_id),
            )
            .await
            {
                Ok(()) => {}
                Err(PgError::EvidenceInvalid) => evidence_invalidated = true,
                Err(error) => return Err(error),
            },
            None => evidence_invalidated = true,
        }
    }
    let mut approved_not_closable = false;
    let mut reviewed_target: Option<(Option<String>, Option<String>)> = None;
    let mut approved_ev_created_by: Option<String> = None;
    let mut approved_ev_output_digest: Option<String> = None;
    let mut approved_exec_id: Option<String> = None;
    let mut approved_exec_client: Option<String> = None;
    let required_manifest_epoch = (!current_epoch.is_empty()).then_some(current_epoch);
    if !active_snapshot_id.is_empty() {
        match Box::pin(crate::governance::current_binding(
            tx,
            tenant_id,
            project_id,
            &active_snapshot_id,
            work_id,
        ))
        .await
        {
            Ok(expected_binding) => {
                if expected_binding != round_governance_binding {
                    evidence_invalidated = true;
                }
            }
            Err(_) => {
                evidence_invalidated = true;
            }
        }
        if Box::pin(crate::review_findings::require_none_open(
            tx,
            tenant_id,
            project_id,
            &active_snapshot_id,
            work_id,
        ))
        .await
        .is_err()
        {
            approved_not_closable = true;
        }
    } else if round_governance_binding.is_some() {
        evidence_invalidated = true;
    }
    if let Some(eid) = round_evidence_id.as_deref() {
        let ev_row = tx
            .query_opt(
                "SELECT e.status, e.revoked_at IS NOT NULL, e.payload_json,
                        e.execution_id, ex.coordinator_epoch, ex.state,
                        e.execution_result_digest, e.output_digest,
                        e.trust_basis, e.created_by, e.input_digest, e.artifact_id, e.contract_hash,
                        ex.contract_hash, ex.scope_id, ex.work_id, ex.executor_actor_id,
                        ex.input_digest, ex.result_digest,
                        e.work_id, e.digest, a.state, a.sha256, a.content, a.byte_length,
                        ex.executor_client_id
                 FROM awr_team.evidence e
                 LEFT JOIN awr_team.executions ex
                   ON ex.tenant_id = e.tenant_id AND ex.project_id = e.project_id
                  AND ex.id = e.execution_id
                 LEFT JOIN awr_team.artifacts a
                   ON a.tenant_id = e.tenant_id AND a.project_id = e.project_id
                  AND a.id = e.artifact_id
                 WHERE e.tenant_id = $1 AND e.project_id = $2 AND e.id = $3",
                &[&tenant_id, &project_id, &eid],
            )
            .await?;
        match ev_row {
            None => evidence_invalidated = true,
            Some(row) => {
                let ev_status: String = row.get(0);
                let ev_revoked: bool = row.get(1);
                let ev_payload: Value = row.get(2);
                let ev_exec_id: Option<String> = row.get(3);
                let exec_epoch: Option<String> = row.get(4);
                let exec_state: Option<String> = row.get(5);
                let ev_exec_result_digest: Option<String> = row.get(6);
                let ev_output_digest: Option<String> = row.get(7);
                let ev_trust_basis: String = row.get(8);
                let ev_created_by: String = row.get(9);
                let ev_input_digest: Option<String> = row.get(10);
                let ev_artifact_id: Option<String> = row.get(11);
                let ev_contract_hash: String = row.get(12);
                let exec_contract_hash: Option<String> = row.get(13);
                let exec_scope_id: Option<String> = row.get(14);
                let exec_work_id: Option<String> = row.get(15);
                let exec_executor_actor_id: Option<String> = row.get(16);
                let exec_input_digest: Option<String> = row.get(17);
                let exec_result_digest: Option<String> = row.get(18);
                let ev_work_id: String = row.get(19);
                let ev_digest: String = row.get(20);
                let art_state: Option<String> = row.get(21);
                let art_sha256: Option<String> = row.get(22);
                let art_content: Option<Vec<u8>> = row.get(23);
                let art_byte_length: Option<i64> = row.get(24);
                let exec_executor_client_id: Option<String> = row.get(25);
                let expected_ev_digest = crate::review::evidence_digest(
                    &ev_work_id,
                    &ev_contract_hash,
                    ev_input_digest.as_deref(),
                    ev_output_digest.as_deref(),
                    ev_exec_result_digest.as_deref(),
                    &ev_payload,
                )?;
                let exec_valid = approved_evidence_execution_valid(
                    &ev_contract_hash,
                    &ev_trust_basis,
                    &ev_created_by,
                    ev_input_digest.as_deref(),
                    ev_artifact_id.as_deref(),
                    ev_exec_id.as_deref(),
                    ev_exec_result_digest.as_deref(),
                    exec_state.as_deref(),
                    exec_contract_hash.as_deref(),
                    exec_scope_id.as_deref(),
                    exec_work_id.as_deref(),
                    exec_executor_actor_id.as_deref(),
                    exec_input_digest.as_deref(),
                    exec_result_digest.as_deref(),
                );
                let manifest_ok = if let Some(sel) = selected {
                    evidence_matches_selected(&ev_payload, sel)
                        && (evidence_payload_declares_failure(&ev_payload)
                            || Box::pin(crate::delivery_sync::completion::artifact_refs(
                                tx,
                                tenant_id,
                                project_id,
                                &sel.candidate,
                                &sel.binding_digest,
                                crate::delivery_sync::completion::AcceptedEvidence {
                                    payload: &ev_payload,
                                    artifact_id: ev_artifact_id.as_deref(),
                                    output_digest: ev_output_digest.as_deref(),
                                },
                                required_manifest_epoch,
                            ))
                            .await
                            .is_ok())
                } else {
                    ev_payload.get("delivery_candidate_digest").is_none()
                };
                if ev_status != "active"
                    || ev_revoked
                    || ev_work_id != work_id
                    || ev_contract_hash != contract_hash
                    || ev_digest != round_bundle_hash
                    || ev_digest != expected_ev_digest
                    || !artifact_content_valid(
                        ev_artifact_id.as_deref(),
                        ev_output_digest.as_deref(),
                        art_state.as_deref(),
                        art_sha256.as_deref(),
                        art_content.as_deref(),
                        art_byte_length,
                    )
                    || !round_pins_match(
                        ev_exec_id.as_deref(),
                        ev_output_digest.as_deref(),
                        ev_exec_result_digest.as_deref(),
                    )
                    || (execution_invalidates_status && !exec_valid)
                    || !manifest_ok
                    || !approved_evidence_epoch_valid(
                        eid,
                        ev_exec_id.as_deref(),
                        exec_epoch.as_deref(),
                    )
                {
                    evidence_invalidated = true;
                } else {
                    approved_ev_created_by = Some(ev_created_by);
                    approved_ev_output_digest = ev_output_digest.clone();
                    approved_exec_id = ev_exec_id.clone();
                    approved_exec_client = exec_executor_client_id;
                    let declares_failure = execution_required_for_closure
                        && evidence_payload_declares_failure(&ev_payload);
                    if declares_failure || (execution_required_for_closure && !exec_valid) {
                        approved_not_closable = true;
                    }
                    if !execution_required_for_closure || exec_valid {
                        let target_digest = if execution_required_for_closure {
                            ev_exec_result_digest
                        } else {
                            ev_exec_result_digest
                                .or_else(|| {
                                    ev_payload
                                        .get("output_digest")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                })
                                .or(ev_output_digest)
                        };
                        if target_digest.is_some() || ev_exec_id.is_some() {
                            reviewed_target = Some((target_digest, ev_exec_id));
                        }
                    }
                }
            }
        }
    } else if !round_bundle_hash.is_empty() {
        // Legacy ReviewStore rounds bind by `bundle_hash` with `evidence_id = NULL`.
        // Verify that no matching evidence row has been revoked and that an active
        // row satisfies the current candidate binding, integrity, execution, pin,
        // and epoch requirements.
        let bundle_rows = tx
            .query(
                "SELECT e.id, e.status, e.revoked_at IS NOT NULL, e.payload_json,
                        e.execution_id, ex.coordinator_epoch, ex.state,
                        e.execution_result_digest, e.output_digest,
                        e.trust_basis, e.created_by, e.input_digest, e.artifact_id, e.contract_hash,
                        ex.contract_hash, ex.scope_id, ex.work_id, ex.executor_actor_id,
                        ex.input_digest, ex.result_digest,
                        e.digest, a.state, a.sha256, a.content, a.byte_length,
                        ex.executor_client_id
                 FROM awr_team.evidence e
                 LEFT JOIN awr_team.executions ex
                   ON ex.tenant_id = e.tenant_id AND ex.project_id = e.project_id
                  AND ex.id = e.execution_id
                 LEFT JOIN awr_team.artifacts a
                   ON a.tenant_id = e.tenant_id AND a.project_id = e.project_id
                  AND a.id = e.artifact_id
                 WHERE e.tenant_id = $1 AND e.project_id = $2 AND e.work_id = $3
                   AND e.digest = $4
                 ORDER BY e.created_at DESC, e.id DESC",
                &[&tenant_id, &project_id, &work_id, &round_bundle_hash],
            )
            .await?;
        let any_revoked = bundle_rows
            .iter()
            .any(|r| r.get::<_, String>(1) != "active" || r.get::<_, bool>(2));
        let mut first_valid_target: Option<(Option<String>, Option<String>)> = None;
        let mut any_active_valid = false;
        let mut any_active_closable = false;
        for r in &bundle_rows {
            let ev_id: String = r.get(0);
            let active = r.get::<_, String>(1) == "active" && !r.get::<_, bool>(2);
            if !active {
                continue;
            }
            let payload: Value = r.get(3);
            let ev_exec_id: Option<String> = r.get(4);
            let exec_epoch: Option<String> = r.get(5);
            let exec_state: Option<String> = r.get(6);
            let ev_exec_result_digest: Option<String> = r.get(7);
            let ev_output_digest: Option<String> = r.get(8);
            let ev_trust_basis: String = r.get(9);
            let ev_created_by: String = r.get(10);
            let ev_input_digest: Option<String> = r.get(11);
            let ev_artifact_id: Option<String> = r.get(12);
            let ev_contract_hash: String = r.get(13);
            let exec_contract_hash: Option<String> = r.get(14);
            let exec_scope_id: Option<String> = r.get(15);
            let exec_work_id: Option<String> = r.get(16);
            let exec_executor_actor_id: Option<String> = r.get(17);
            let exec_input_digest: Option<String> = r.get(18);
            let exec_result_digest: Option<String> = r.get(19);
            let ev_digest: String = r.get(20);
            let art_state: Option<String> = r.get(21);
            let art_sha256: Option<String> = r.get(22);
            let art_content: Option<Vec<u8>> = r.get(23);
            let art_byte_length: Option<i64> = r.get(24);
            let exec_executor_client_id: Option<String> = r.get(25);
            let expected_ev_digest = crate::review::evidence_digest(
                work_id,
                &ev_contract_hash,
                ev_input_digest.as_deref(),
                ev_output_digest.as_deref(),
                ev_exec_result_digest.as_deref(),
                &payload,
            )?;
            if ev_contract_hash != contract_hash
                || ev_digest != expected_ev_digest
                || !artifact_content_valid(
                    ev_artifact_id.as_deref(),
                    ev_output_digest.as_deref(),
                    art_state.as_deref(),
                    art_sha256.as_deref(),
                    art_content.as_deref(),
                    art_byte_length,
                )
                || !round_pins_match(
                    ev_exec_id.as_deref(),
                    ev_output_digest.as_deref(),
                    ev_exec_result_digest.as_deref(),
                )
            {
                continue;
            }
            let exec_valid = approved_evidence_execution_valid(
                &ev_contract_hash,
                &ev_trust_basis,
                &ev_created_by,
                ev_input_digest.as_deref(),
                ev_artifact_id.as_deref(),
                ev_exec_id.as_deref(),
                ev_exec_result_digest.as_deref(),
                exec_state.as_deref(),
                exec_contract_hash.as_deref(),
                exec_scope_id.as_deref(),
                exec_work_id.as_deref(),
                exec_executor_actor_id.as_deref(),
                exec_input_digest.as_deref(),
                exec_result_digest.as_deref(),
            );
            if execution_invalidates_status && !exec_valid {
                continue;
            }
            if !approved_evidence_epoch_valid(&ev_id, ev_exec_id.as_deref(), exec_epoch.as_deref())
            {
                continue;
            }
            if let Some(sel) = selected {
                if !evidence_matches_selected(&payload, sel) {
                    continue;
                }
                if !evidence_payload_declares_failure(&payload)
                    && Box::pin(crate::delivery_sync::completion::artifact_refs(
                        tx,
                        tenant_id,
                        project_id,
                        &sel.candidate,
                        &sel.binding_digest,
                        crate::delivery_sync::completion::AcceptedEvidence {
                            payload: &payload,
                            artifact_id: ev_artifact_id.as_deref(),
                            output_digest: ev_output_digest.as_deref(),
                        },
                        required_manifest_epoch,
                    ))
                    .await
                    .is_err()
                {
                    continue;
                }
            } else if payload.get("delivery_candidate_digest").is_some() {
                continue;
            }
            if !any_active_valid {
                approved_ev_created_by = Some(ev_created_by);
                approved_ev_output_digest = ev_output_digest.clone();
                approved_exec_id = ev_exec_id.clone();
                approved_exec_client = exec_executor_client_id;
            }
            any_active_valid = true;
            let row_closable = (!execution_required_for_closure || exec_valid)
                && !evidence_payload_declares_failure(&payload);
            if row_closable {
                any_active_closable = true;
            }
            if first_valid_target.is_none() && (!execution_required_for_closure || exec_valid) {
                let target_digest = if execution_required_for_closure {
                    ev_exec_result_digest
                } else {
                    ev_exec_result_digest
                        .or_else(|| {
                            payload
                                .get("output_digest")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                        .or(ev_output_digest)
                };
                if target_digest.is_some() || ev_exec_id.is_some() {
                    first_valid_target = Some((target_digest, ev_exec_id));
                }
            }
        }
        if any_revoked || !any_active_valid {
            evidence_invalidated = true;
        } else if strict_round_pins {
            // Selected workstream delivery and agent review require an explicit
            // `evidence_id` pin on the review round; keep historical `approved.status`
            // visible while preventing closure and verification retargeting.
            approved_not_closable = true;
        } else {
            if execution_required_for_closure && any_active_valid && !any_active_closable {
                approved_not_closable = true;
            }
            reviewed_target = first_valid_target;
        }
    } else {
        evidence_invalidated = true;
    }

    // For agent/simulated policies, run the exact same execution ownership,
    // settlement, and reconciliation verifier used at completion and integration.
    if agent_policy && !evidence_invalidated {
        let mut agent_exec_ok = false;
        if !active_snapshot_id.is_empty()
            && let Some(exec_id) = approved_exec_id.as_deref()
            && let Some(own) = tx
                .query_opt(
                    "SELECT workstream_id, ownership_version
                     FROM awr_team.workstream_snapshot_ownership
                     WHERE tenant_id = $1 AND project_id = $2
                       AND snapshot_id = $3 AND work_id = $4",
                    &[&tenant_id, &project_id, &active_snapshot_id, &work_id],
                )
                .await?
            && let Some(exec_row) = tx
                .query_opt(
                    "SELECT state, contract_hash, input_digest, executor_actor_id, scope_id,
                            result_digest, id, work_id, executor_client_id, session_id,
                            workstream_id, ownership_version, environment_digest,
                            observed_paths_json, coordinator_epoch, execution_version,
                            claim_id, fence, declared_scope_json, settlement_policy_json,
                            admission_mode, admission_lease_version, terminal_reported,
                            workspace_effects_settled
                     FROM awr_team.executions
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    &[&tenant_id, &project_id, &exec_id],
                )
                .await?
        {
            let cur_ws: String = own.get(0);
            let cur_ov: i64 = own.get(1);
            let cur_ov_str = cur_ov.to_string();
            let ctx = crate::workstream_command::reviews::ProjectionExecutionContext {
                work_id,
                workstream_id: &cur_ws,
                ownership_version: &cur_ov_str,
                contract_hash,
                coordinator_epoch: current_epoch,
                snapshot_id: &active_snapshot_id,
            };
            agent_exec_ok = Box::pin(
                crate::workstream_command::reviews::verify_projection_execution(
                    tx,
                    tenant_id,
                    project_id,
                    &ctx,
                    &exec_row,
                    approved_ev_output_digest.as_deref(),
                ),
            )
            .await
            .is_ok();
        }
        if !agent_exec_ok {
            evidence_invalidated = true;
        }
    }

    let decision = tx
        .query_opt(
            "SELECT reviewer_actor_id, decision, independence_kind, approval_basis,
                    work_id, bundle_hash, id, reviewer_person_id, reviewer_client_id
             FROM awr_team.review_decisions
             WHERE tenant_id = $1 AND project_id = $2 AND review_round_id = $3
             ORDER BY created_at DESC, id DESC LIMIT 1",
            &[&tenant_id, &project_id, &round_id],
        )
        .await?;
    let (
        reviewer_actor_id,
        decision_kind,
        independence_kind,
        approval_basis,
        decision_id,
        reviewer_person_id,
        reviewer_client_id,
        decision_binding_mismatch,
    ) = match decision {
        Some(row) => {
            let dec_work: String = row.get(4);
            let dec_bundle: String = row.get(5);
            let mismatch = dec_work != work_id || dec_bundle != round_bundle_hash;
            (
                Some(row.get::<_, String>(0)),
                Some(row.get::<_, String>(1)),
                Some(row.get::<_, String>(2)),
                Some(row.get::<_, String>(3)),
                Some(row.get::<_, String>(6)),
                row.get::<_, Option<String>>(7),
                row.get::<_, Option<String>>(8),
                mismatch,
            )
        }
        None => (None, None, None, None, None, None, None, false),
    };

    let mut policy_decision_invalid = false;
    if !evidence_invalidated
        && !decision_binding_mismatch
        && round_state == "approved"
        && decision_kind.as_deref() == Some("approve")
    {
        if simulated_policy {
            let simulated_ok = independence_kind.as_deref()
                == Some(crate::review::simulated_member::INDEPENDENCE)
                && approval_basis.as_deref()
                    == Some(crate::review::simulated_member::APPROVAL_BASIS)
                && if let (Some(eid), Some(did)) =
                    (round_evidence_id.as_deref(), decision_id.as_deref())
                {
                    Box::pin(crate::review::simulated_member::verify_completion(
                        tx,
                        tenant_id,
                        project_id,
                        crate::review::simulated_member::CompletionBind {
                            work: work_id,
                            contract_hash,
                            evidence: eid,
                            round: &round_id,
                            decision: did,
                            snapshot: &active_snapshot_id,
                        },
                    ))
                    .await
                    .is_ok()
                } else {
                    false
                };
            if !simulated_ok {
                policy_decision_invalid = true;
            }
        } else if agent_policy {
            let agent_ok = independence_kind.as_deref() == Some("agent_review")
                && approval_basis.as_deref() == Some("agent_review")
                && reviewer_actor_id.as_deref() != approved_ev_created_by.as_deref()
                && reviewer_actor_id.as_deref() != Some(round_author_actor.as_str())
                && round_author_client.is_some()
                && reviewer_client_id.as_deref().is_some_and(|c| {
                    Some(c) != round_author_client.as_deref()
                        && Some(c) != approved_exec_client.as_deref()
                });
            if !agent_ok {
                policy_decision_invalid = true;
            }
        } else if independence_kind.as_deref()
            != Some(crate::review::simulated_member::INDEPENDENCE)
        {
            let author_conflict_or_match =
                Box::pin(crate::review::author_matches_or_ambiguous_readonly(
                    tx,
                    tenant_id,
                    project_id,
                    &round_author_actor,
                    round_author_person.as_deref(),
                    reviewer_actor_id.as_deref().unwrap_or(""),
                    reviewer_person_id.as_deref(),
                ))
                .await?;
            let human_ok = matches!(
                independence_kind.as_deref(),
                Some("team_independent" | "personal_self_review")
            ) && approval_basis.as_deref()
                == independence_kind
                    .as_deref()
                    .map(crate::review::approval_basis)
                && !(independence_kind.as_deref() == Some("personal_self_review")
                    && !crate::review::self_review_permitted(&contract.completion_policy))
                && !(independence_kind.as_deref() == Some("team_independent")
                    && (reviewer_person_id.is_none() || author_conflict_or_match));
            if !human_ok {
                policy_decision_invalid = true;
            }
        }
    }

    let status = if round_state == "invalidated"
        || round_contract_hash != contract_hash
        || evidence_invalidated
        || decision_binding_mismatch
        || policy_decision_invalid
    {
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

    let effective_target = matches!(
        status,
        ApprovedFactStatus::Satisfied | ApprovedFactStatus::SimulatedOnly
    )
    .then_some(reviewed_target)
    .flatten();

    Ok(ProjectedReview {
        approved: ApprovedFact {
            status,
            reviewer_actor_id,
            independence_kind,
            approval_basis,
            round_id: Some(round_id),
            round_index: Some(round_index),
        },
        reviewed_target: effective_target,
        approved_not_closable,
        decision_id,
    })
}

#[allow(clippy::too_many_arguments)]
async fn project_merged(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract: &WorkContract,
    contract_hash: &str,
    current_epoch: &str,
    selected: Option<&ActiveCandidateSelection>,
    required_stages: &[CompletionStage],
    has_delivery_target: bool,
) -> PgResult<MergedFact> {
    let allow_operator_integration = contract
        .manual_attestation_policy
        .as_ref()
        .is_some_and(|policy| policy.allow_operator_recorded_integration);

    // If a selection exists but is no longer current (e.g. successor claim fence
    // or snapshot/ownership drift), historical integration records cannot satisfy Merged.
    let selection_allows_merge = selected.is_none_or(|sel| sel.is_current);
    if selection_allows_merge {
        // 1. Prefer confirmed integration intents bound to the exact current selection.
        let confirmed_rows = tx
            .query(
                "SELECT f.envelope_json::text, f.inbox_id, d.confirmation_current,
                        d.id,
                        COALESCE(x.created_at >= d.dispatched_at AND di.recorded_at >= d.dispatched_at, FALSE),
                        d.connector_id,
                        d.request_json::text,
                        d.eligibility_json::text,
                        d.eligibility_digest,
                        di.state,
                        di.connector_id,
                        x.binding_digest,
                        x.selection_version,
                        x.source_snapshot_id,
                        x.ownership_version,
                        x.coordinator_epoch,
                        x.connector_version,
                        d.dispatch_receipt_json::text,
                        dc.body_json::text,
                        d.lease_id,
                        f.id,
                        f.slot,
                        di.receipt_json::text,
                        x.id,
                        x.connector_id,
                        x.generation,
                        di.event_id,
                        di.input_digest,
                        dc.work_id,
                        dc.candidate_id,
                        dc.candidate_version,
                        conn.fact_source,
                        conn.work_id,
                        conn.workstream_id
                 FROM awr_team.delivery_integration_intents d
                 JOIN awr_team.delivery_facts f
                   ON f.tenant_id = d.tenant_id AND f.project_id = d.project_id
                  AND f.id = d.confirmation_fact_id
                 LEFT JOIN awr_team.delivery_candidates dc
                   ON dc.tenant_id = d.tenant_id AND dc.project_id = d.project_id
                  AND dc.work_id = d.work_id
                  AND dc.binding_digest = d.request_json#>>'{prepare,candidate_digest}'
                 LEFT JOIN awr_team.delivery_connectors conn
                   ON conn.tenant_id = d.tenant_id AND conn.project_id = d.project_id
                  AND conn.id = d.connector_id
                 LEFT JOIN awr_team.delivery_inbox di
                   ON di.tenant_id = f.tenant_id AND di.project_id = f.project_id
                  AND di.id = f.inbox_id
                 LEFT JOIN awr_team.delivery_inspections x
                   ON x.tenant_id = di.tenant_id AND x.project_id = di.project_id
                  AND x.id = di.inspection_id
                 WHERE d.tenant_id = $1 AND d.project_id = $2 AND d.work_id = $3
                   AND d.state = 'confirmed'
                   AND d.confirmation_current = TRUE
                 ORDER BY d.created_at DESC, d.id DESC",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?;
        let sel_workstream = selected.map(|sel| sel.candidate.binding.workstream_id.to_string());
        for row in confirmed_rows {
            let envelope_text: String = row.get(0);
            let inbox_id: String = row.get(1);
            let confirmation_current: Option<bool> = row.get(2);
            let intent_id: String = row.get(3);
            let after_dispatch: bool = row.get(4);
            let intent_connector_id: String = row.get(5);
            let request_text: String = row.get(6);
            let eligibility_text: String = row.get(7);
            let eligibility_digest: String = row.get(8);
            let inbox_state: Option<String> = row.get(9);
            let inbox_connector_id: Option<String> = row.get(10);
            let insp_binding_digest: Option<String> = row.get(11);
            let insp_selection_version: Option<i64> = row.get(12);
            let insp_source_snapshot_id: Option<String> = row.get(13);
            let insp_ownership_version: Option<i64> = row.get(14);
            let insp_coordinator_epoch: Option<String> = row.get(15);
            let insp_connector_version: Option<i64> = row.get(16);
            let dispatch_receipt_text: Option<String> = row.get(17);
            let candidate_text: Option<String> = row.get(18);
            let lease_id: Option<String> = row.get(19);
            let fact_id: String = row.get(20);
            let fact_slot: String = row.get(21);
            let inbox_receipt_text: Option<String> = row.get(22);
            let insp_id: Option<String> = row.get(23);
            let insp_connector_id: Option<String> = row.get(24);
            let insp_generation: Option<i64> = row.get(25);
            let inbox_event_id: Option<String> = row.get(26);
            let inbox_input_digest: Option<String> = row.get(27);
            let cand_work_id: Option<String> = row.get(28);
            let cand_id: Option<String> = row.get(29);
            let cand_ver: Option<String> = row.get(30);
            let conn_fact_source: Option<String> = row.get(31);
            let conn_work_id: Option<String> = row.get(32);
            let conn_workstream_id: Option<String> = row.get(33);
            if confirmation_current != Some(true) || !after_dispatch {
                continue;
            }
            let (Some(candidate_text), Some(cand_work_id), Some(cand_id), Some(cand_ver)) =
                (candidate_text, cand_work_id, cand_id, cand_ver)
            else {
                continue;
            };
            let sel_tuple = selected.zip(sel_workstream.as_deref()).map(|(sel, ws)| {
                (
                    sel.binding_digest.as_str(),
                    sel.selection_version,
                    sel.source_snapshot_id.as_str(),
                    sel.ownership_version,
                    ws,
                    contract_hash,
                )
            });
            if !crate::delivery_sync::integration::recovery::validate_confirmed_intent_records(
                &crate::delivery_sync::integration::recovery::ConfirmedIntentRecords {
                    work_id,
                    intent_id: &intent_id,
                    intent_connector_id: &intent_connector_id,
                    lease_id: lease_id.as_deref(),
                    request_text: &request_text,
                    eligibility_text: &eligibility_text,
                    eligibility_digest: &eligibility_digest,
                    dispatch_receipt_text: dispatch_receipt_text.as_deref(),
                    candidate_work_id: &cand_work_id,
                    candidate_id: &cand_id,
                    candidate_version: &cand_ver,
                    candidate_text: &candidate_text,
                    fact_id: &fact_id,
                    fact_slot: &fact_slot,
                    fact_envelope_text: &envelope_text,
                    inbox_id: Some(inbox_id.as_str()),
                    inbox_event_id: inbox_event_id.as_deref(),
                    inbox_input_digest: inbox_input_digest.as_deref(),
                    inbox_state: inbox_state.as_deref(),
                    inbox_connector_id: inbox_connector_id.as_deref(),
                    inbox_receipt_text: inbox_receipt_text.as_deref(),
                    insp_id: insp_id.as_deref(),
                    insp_connector_id: insp_connector_id.as_deref(),
                    insp_generation,
                    insp_binding_digest: insp_binding_digest.as_deref(),
                    insp_selection_version,
                    insp_source_snapshot_id: insp_source_snapshot_id.as_deref(),
                    insp_ownership_version,
                    insp_coordinator_epoch: insp_coordinator_epoch.as_deref(),
                    insp_connector_version,
                    conn_fact_source: conn_fact_source.as_deref(),
                    conn_work_id: conn_work_id.as_deref(),
                    conn_workstream_id: conn_workstream_id.as_deref(),
                    current_epoch,
                    selected: sel_tuple,
                },
            ) {
                continue;
            }
            let pinned_ok = match (
                serde_json::from_str::<Value>(&request_text).ok(),
                serde_json::from_str::<Value>(&eligibility_text).ok(),
                dispatch_receipt_text
                    .as_deref()
                    .and_then(|t| serde_json::from_str::<Value>(t).ok()),
            ) {
                (Some(rv), Some(ev), Some(dr)) => match (
                    serde_json::from_value::<crate::delivery_sync::PrepareDeliveryIntegration>(
                        rv["prepare"].clone(),
                    )
                    .ok(),
                    serde_json::from_value::<awr_team::delivery::IntegrationRequest>(
                        rv["request"].clone(),
                    )
                    .ok(),
                ) {
                    (Some(prep), Some(req)) => {
                        Box::pin(crate::delivery_sync::integration::recovery::validate_intent_db_invariants_in_tx(
                            tx,
                            tenant_id,
                            project_id,
                            &intent_id,
                            work_id,
                            &intent_connector_id,
                            "confirmed",
                            true,
                            Some(&dr),
                            Some(fact_id.as_str()),
                            &prep,
                            &req,
                            &ev,
                        ))
                        .await?
                    }
                    _ => false,
                },
                _ => false,
            };
            if !pinned_ok {
                continue;
            }
            if let Some(merged) = Box::pin(evaluate_integration_observation_row(
                tx,
                tenant_id,
                project_id,
                &envelope_text,
                inbox_id,
                contract_hash,
                selected,
                Some(intent_id.as_str()),
                allow_operator_integration,
            ))
            .await?
            {
                return Ok(merged);
            }
        }

        // 2. Otherwise inspect current integration_observation heads (e.g. pull-only / external merge).
        // Observations belonging to any recorded integration intent (even if moved to another work)
        // are governed exclusively by Step 1.
        let heads = tx
            .query(
                "SELECT f.envelope_json::text, f.inbox_id,
                        x.binding_digest, x.selection_version, x.source_snapshot_id,
                        x.ownership_version, x.connector_version,
                        dc.enabled, dc.version,
                        x.coordinator_epoch, dc.coordinator_epoch,
                        f.id, f.slot, h.slot, h.connector_id, h.generation,
                        i.connector_id, i.state, i.receipt_json::text,
                        x.id, x.connector_id, x.generation, dc.fact_source,
                        i.event_id, i.input_digest,
                        EXISTS(
                            SELECT 1 FROM awr_team.delivery_notifications n
                            WHERE n.tenant_id = i.tenant_id
                              AND n.project_id = i.project_id
                              AND n.inbox_id = i.id
                        ),
                        dc.workstream_id
                 FROM awr_team.delivery_fact_heads h
                 JOIN awr_team.delivery_facts f
                   ON f.tenant_id = h.tenant_id AND f.project_id = h.project_id AND f.id = h.fact_id
                 JOIN awr_team.delivery_inbox i
                   ON i.tenant_id = f.tenant_id AND i.project_id = f.project_id AND i.id = f.inbox_id
                 JOIN awr_team.delivery_inspections x
                   ON x.tenant_id = i.tenant_id AND x.project_id = i.project_id AND x.id = i.inspection_id
                 JOIN awr_team.delivery_connectors dc
                   ON dc.tenant_id = h.tenant_id AND dc.project_id = h.project_id AND dc.id = h.connector_id
                 WHERE h.tenant_id = $1 AND h.project_id = $2 AND h.work_id = $3
                   AND dc.work_id = h.work_id
                   AND f.slot = h.slot
                   AND h.generation = x.generation
                   AND i.connector_id = h.connector_id
                   AND x.connector_id = i.connector_id
                   AND i.state = 'applied'
                   AND f.envelope_json->'record'->>'kind' = 'integration_observation'
                   AND NOT EXISTS (
                       SELECT 1 FROM awr_team.delivery_integration_intents d
                       WHERE d.tenant_id = f.tenant_id AND d.project_id = f.project_id
                         AND (
                             d.confirmation_fact_id = f.id
                             OR (
                                 f.envelope_json#>>'{record,data,request_id}' IS NOT NULL
                                 AND d.id = f.envelope_json#>>'{record,data,request_id}'
                             )
                         )
                   )
                 ORDER BY h.generation DESC, h.slot ASC",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?;
        for row in heads {
            let envelope_text: String = row.get(0);
            let inbox_id: String = row.get(1);
            let insp_epoch: Option<String> = row.get(9);
            let conn_epoch: Option<String> = row.get(10);
            if !current_epoch.is_empty()
                && ((insp_epoch.is_some() && insp_epoch.as_deref() != Some(current_epoch))
                    || (conn_epoch.is_some() && conn_epoch.as_deref() != Some(current_epoch)))
            {
                continue;
            }
            if let Some(sel) = selected {
                let insp_binding: Option<String> = row.get(2);
                let insp_selection_version: Option<i64> = row.get(3);
                let insp_snapshot: Option<String> = row.get(4);
                let insp_ownership: Option<i64> = row.get(5);
                let insp_conn_ver: Option<i64> = row.get(6);
                let conn_enabled: Option<bool> = row.get(7);
                let conn_ver: Option<i64> = row.get(8);
                if conn_enabled != Some(true)
                    || insp_conn_ver != conn_ver
                    || insp_binding.as_deref() != Some(sel.binding_digest.as_str())
                    || insp_selection_version != Some(sel.selection_version)
                    || insp_snapshot.as_deref() != Some(sel.source_snapshot_id.as_str())
                    || insp_ownership != Some(sel.ownership_version)
                {
                    continue;
                }
            }
            let fact_id: String = row.get(11);
            let fact_slot: String = row.get(12);
            let head_slot: String = row.get(13);
            let head_conn: String = row.get(14);
            let head_gen: i64 = row.get(15);
            let inbox_conn: String = row.get(16);
            let inbox_state: String = row.get(17);
            let receipt_text: String = row.get(18);
            let insp_id: String = row.get(19);
            let insp_conn: String = row.get(20);
            let insp_gen: i64 = row.get(21);
            let conn_fact_source: String = row.get(22);
            let inbox_event_id: String = row.get(23);
            let inbox_input_digest: String = row.get(24);
            let has_ingest_notification: bool = row.get(25);
            let conn_workstream_id: String = row.get(26);
            if let Some(sel) = selected
                && conn_workstream_id != sel.candidate.binding.workstream_id.to_string()
            {
                continue;
            }
            let insp_binding_val: String = row.get(2);
            let insp_sel_ver_val: i64 = row.get(3);
            let insp_snap_val: String = row.get(4);
            let receipt_is_empty_legacy = serde_json::from_str::<Value>(&receipt_text)
                .ok()
                .and_then(|v| v.as_object().map(|o| o.is_empty()))
                .unwrap_or(false);
            let strict_receipt_and_slot = has_ingest_notification
                || !receipt_is_empty_legacy
                || crate::delivery_sync::inbox::is_hex_sha256(&fact_slot);
            if strict_receipt_and_slot {
                let Ok(parsed_env) = serde_json::from_str::<DeliveryEnvelope>(&envelope_text)
                else {
                    continue;
                };
                let env_source_matches = match &parsed_env.record {
                    DeliveryRecord::IntegrationObservation(o) => {
                        o.provenance.source.as_str() == conn_fact_source
                            && o.binding.workstream_id.to_string() == conn_workstream_id
                    }
                    _ => false,
                };
                if !env_source_matches
                    || !crate::delivery_sync::inbox::validate_inbox_fact(
                        &crate::delivery_sync::inbox::InboxFactValidation {
                            inbox_id: &inbox_id,
                            inbox_connector_id: &inbox_conn,
                            inbox_event_id: &inbox_event_id,
                            inbox_input_digest: &inbox_input_digest,
                            inbox_state: &inbox_state,
                            inspection_id: &insp_id,
                            inspection_connector_id: &insp_conn,
                            inspection_generation: insp_gen,
                            inspection_binding_digest: &insp_binding_val,
                            inspection_selection_version: insp_sel_ver_val,
                            inspection_source_snapshot_id: &insp_snap_val,
                            receipt_text: &receipt_text,
                            fact_id: &fact_id,
                            fact_slot: &fact_slot,
                            envelope: &parsed_env,
                            expected_fact_source: selected.map(|_| conn_fact_source.as_str()),
                            head_connector_id: Some(&head_conn),
                            head_slot: Some(&head_slot),
                            head_generation: Some(head_gen),
                            require_applied: true,
                            allow_string_recorded_at: false,
                        },
                    )
                    || !crate::delivery_sync::inbox::validate_inbox_receipt_batch_in_tx(
                        tx,
                        tenant_id,
                        project_id,
                        &inbox_id,
                        work_id,
                        &receipt_text,
                    )
                    .await?
                {
                    continue;
                }
            }
            if let Some(merged) = Box::pin(evaluate_integration_observation_row(
                tx,
                tenant_id,
                project_id,
                &envelope_text,
                inbox_id,
                contract_hash,
                selected,
                None,
                allow_operator_integration,
            ))
            .await?
            {
                return Ok(merged);
            }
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

#[allow(clippy::too_many_arguments)]
async fn evaluate_integration_observation_row(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    envelope_text: &str,
    inbox_id: String,
    contract_hash: &str,
    selected: Option<&ActiveCandidateSelection>,
    expected_request_id: Option<&str>,
    allow_operator_integration: bool,
) -> PgResult<Option<MergedFact>> {
    let Ok(envelope) = serde_json::from_str::<DeliveryEnvelope>(envelope_text) else {
        return Ok(None);
    };
    if envelope.validate().is_err() {
        return Ok(None);
    }
    let DeliveryRecord::IntegrationObservation(obs) = envelope.record else {
        return Ok(None);
    };
    if obs.outcome != IntegrationOutcome::Applied {
        return Ok(None);
    }
    if obs.binding.contract_hash != contract_hash {
        return Ok(None);
    }
    if let Some(req_id) = expected_request_id
        && obs.request_id.as_ref().map(|r| r.as_str()) != Some(req_id)
    {
        return Ok(None);
    }
    if let Some(sel) = selected {
        if obs.binding.digest().ok().as_deref() != Some(sel.binding_digest.as_str())
            || DeliveryRecord::IntegrationObservation(obs.clone())
                .validate_against(&sel.candidate.binding)
                .is_err()
        {
            return Ok(None);
        }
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
            "SELECT f.id, f.slot, f.envelope_json::text,
                    i.connector_id, i.state, i.receipt_json::text,
                    x.id, x.connector_id, x.generation, x.binding_digest,
                    x.selection_version, x.source_snapshot_id,
                    i.event_id, i.input_digest,
                    EXISTS(
                        SELECT 1 FROM awr_team.delivery_notifications n
                        WHERE n.tenant_id = i.tenant_id
                          AND n.project_id = i.project_id
                          AND n.inbox_id = i.id
                    )
             FROM awr_team.delivery_facts f
             JOIN awr_team.delivery_inbox i
               ON i.tenant_id = f.tenant_id AND i.project_id = f.project_id AND i.id = f.inbox_id
             JOIN awr_team.delivery_inspections x
               ON x.tenant_id = i.tenant_id AND x.project_id = i.project_id AND x.id = i.inspection_id
             WHERE f.tenant_id = $1 AND f.project_id = $2 AND f.inbox_id = $3
               AND f.envelope_json->'record'->>'kind' = 'integration_content_proof'
             ORDER BY f.id ASC LIMIT 33",
            &[&tenant_id, &project_id, &inbox_id],
        )
        .await?;
    // Validate the full content-proof batch and require exactly one matching proof
    // for this observation — matching `delivery_sync::integration::content::resolve`.
    if proof_rows.len() > 32 {
        return Ok(None);
    }
    let mut matched: Option<MergedFact> = None;
    for row in proof_rows {
        let proof_id: String = row.get(0);
        let proof_slot: String = row.get(1);
        let proof_text: String = row.get(2);
        let inbox_conn: String = row.get(3);
        let inbox_state: String = row.get(4);
        let receipt_text: String = row.get(5);
        let insp_id: String = row.get(6);
        let insp_conn: String = row.get(7);
        let insp_gen: i64 = row.get(8);
        let insp_digest: String = row.get(9);
        let insp_sel_ver: i64 = row.get(10);
        let insp_snap: String = row.get(11);
        let inbox_event_id: String = row.get(12);
        let inbox_input_digest: String = row.get(13);
        let has_ingest_notification: bool = row.get(14);
        let Ok(proof_env) = serde_json::from_str::<DeliveryEnvelope>(&proof_text) else {
            return Ok(None);
        };
        if proof_env.validate().is_err() {
            return Ok(None);
        }
        let receipt_is_empty_legacy = serde_json::from_str::<Value>(&receipt_text)
            .ok()
            .and_then(|v| v.as_object().map(|o| o.is_empty()))
            .unwrap_or(false);
        let strict_proof = has_ingest_notification
            || !receipt_is_empty_legacy
            || crate::delivery_sync::inbox::is_hex_sha256(&proof_slot);
        if strict_proof
            && crate::delivery_sync::inbox::canonical_slot(&proof_env.record)
                .ok()
                .as_deref()
                != Some(proof_slot.as_str())
        {
            return Ok(None);
        }
        let DeliveryRecord::IntegrationContentProof(proof) = &proof_env.record else {
            return Ok(None);
        };
        if proof.observation_reference != obs.external_reference {
            continue;
        }
        if strict_proof
            && !crate::delivery_sync::inbox::validate_inbox_fact(
                &crate::delivery_sync::inbox::InboxFactValidation {
                    inbox_id: &inbox_id,
                    inbox_connector_id: &inbox_conn,
                    inbox_event_id: &inbox_event_id,
                    inbox_input_digest: &inbox_input_digest,
                    inbox_state: &inbox_state,
                    inspection_id: &insp_id,
                    inspection_connector_id: &insp_conn,
                    inspection_generation: insp_gen,
                    inspection_binding_digest: &insp_digest,
                    inspection_selection_version: insp_sel_ver,
                    inspection_source_snapshot_id: &insp_snap,
                    receipt_text: &receipt_text,
                    fact_id: &proof_id,
                    fact_slot: &proof_slot,
                    envelope: &proof_env,
                    expected_fact_source: None,
                    head_connector_id: None,
                    head_slot: None,
                    head_generation: None,
                    require_applied: false,
                    allow_string_recorded_at: false,
                },
            )
        {
            return Ok(None);
        }
        if matched.is_some() || !proof.proves_observation(&obs).unwrap_or(false) {
            return Ok(None);
        }
        let target_checks_verified = match &proof.witness {
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                result_snapshot,
                expected_merged_tree,
                target_checks_verified,
                ..
            } => {
                if result_snapshot != expected_merged_tree
                    || (!obs.binding.required_checks.is_empty() && !*target_checks_verified)
                {
                    return Ok(None);
                }
                Some(*target_checks_verified)
            }
            _ => Some(true),
        };
        matched = Some(MergedFact {
            status: MergedFactStatus::Satisfied,
            target_commit: Some(result_rev.value.clone()),
            content_proof_kind: Some(proof.witness.kind().to_owned()),
            target_checks_verified,
            trust_level: Some("adapter_observation".into()),
            automatically_verified: true,
        });
    }
    Ok(matched)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn is_confirmed_integration_fact_valid_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    envelope_text: &str,
    inbox_id: String,
    expected_request_id: &str,
    binding_digest: &str,
    candidate_json: &Value,
) -> PgResult<bool> {
    let Ok(candidate) = serde_json::from_value::<DeliveryCandidate>(candidate_json.clone()) else {
        return Ok(false);
    };
    let Ok(Some((contract, contract_hash))) =
        load_live_active_contract(tx, tenant_id, project_id, work_id, true).await
    else {
        return Ok(false);
    };
    if candidate.binding.contract_hash != contract_hash
        || candidate.binding.digest().ok().as_deref() != Some(binding_digest)
    {
        return Ok(false);
    }
    let allow_operator_integration = contract
        .manual_attestation_policy
        .as_ref()
        .is_some_and(|policy| policy.allow_operator_recorded_integration);
    let sel = ActiveCandidateSelection {
        binding_digest: binding_digest.to_owned(),
        selection_version: 0,
        source_snapshot_id: String::new(),
        ownership_version: 0,
        is_current: true,
        candidate,
    };
    Ok(Box::pin(evaluate_integration_observation_row(
        tx,
        tenant_id,
        project_id,
        envelope_text,
        inbox_id,
        &contract_hash,
        Some(&sel),
        Some(expected_request_id),
        allow_operator_integration,
    ))
    .await?
    .is_some())
}

fn project_released(
    contract: &WorkContract,
    required_stages: &[CompletionStage],
    implemented: &ImplementedFact,
    approved: &ApprovedFact,
    merged: &MergedFact,
    history: Vec<DeliveryReleaseRecord>,
) -> ReleasedOrDeliveredFact {
    let required = required_stages.contains(&CompletionStage::ReleasedOrDelivered);
    let allow_operator_release = contract
        .manual_attestation_policy
        .as_ref()
        .is_some_and(|policy| policy.allow_operator_recorded_release);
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
        .cloned();
    if let Some(effective) = current {
        let trust_allowed = match effective.trust_level {
            ReleaseTrustLevel::OperatorRecorded => {
                allow_operator_release && !effective.automatically_verified
            }
            ReleaseTrustLevel::AdapterObservation => true,
        };
        let status = if effective.rollback_of_release_id.is_some() {
            ReleasedFactStatus::RolledBack
        } else if !trust_allowed {
            ReleasedFactStatus::Pending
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
        let status = if !required {
            ReleasedFactStatus::NotApplicable
        } else {
            ReleasedFactStatus::Missing
        };
        ReleasedOrDeliveredFact {
            status,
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
