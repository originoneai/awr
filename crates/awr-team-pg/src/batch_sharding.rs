//! Homogeneous batch sharding, single-writer generation fencing, retry-missing-only
//! execution, and deterministic aggregation verification for Team V1.
//!
//! Guarantees enforced at the store boundary:
//! - Partition integrity at batch creation: 100% coverage with zero overlap and zero omission.
//! - Single active writer per shard fenced by monotonically increasing `writer_generation`.
//! - Concurrency cap and stop condition enforcement under serialized manifest locking.
//! - Retry-missing-only: already `'succeeded'` shards can never be re-claimed.
//! - Deterministic fail-closed aggregator verifying zero input drift, zero omission,
//!   zero duplication, and zero stale-generation mismatches before marking a batch verified.

use crate::error::{PgError, PgResult};
use crate::tx::{bind_workstream_scope, emit_event, lock_active_project, new_id};
use crate::write_freeze::WriteFreezeStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::{Row, Transaction};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchState {
    Open,
    Aggregating,
    Verified,
    Failed,
    Frozen,
}

impl BatchState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Aggregating => "aggregating",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Frozen => "frozen",
        }
    }

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "open" => Ok(Self::Open),
            "aggregating" => Ok(Self::Aggregating),
            "verified" => Ok(Self::Verified),
            "failed" => Ok(Self::Failed),
            "frozen" => Ok(Self::Frozen),
            other => Err(PgError::Protocol(format!("unknown batch state: {other}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShardState {
    Pending,
    Claimed,
    Succeeded,
    Failed,
    Unknown,
}

impl ShardState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "claimed" => Ok(Self::Claimed),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "unknown" => Ok(Self::Unknown),
            other => Err(PgError::Protocol(format!("unknown shard state: {other}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShardOutcome {
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShardBoundarySpec {
    pub shard_id: String,
    pub input_keys: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchStopCondition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_failed_shards: Option<usize>,
    #[serde(default)]
    pub fail_fast: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateBatchRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub parent_work_id: String,
    pub input_keys: Vec<String>,
    pub shard_boundaries: Vec<ShardBoundarySpec>,
    pub concurrency_cap: i32,
    #[serde(default)]
    pub stop_condition: BatchStopCondition,
    pub created_by_actor_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimShardRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub batch_id: String,
    pub shard_id: String,
    pub actor_id: String,
    pub client_id: String,
    pub session_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReportShardRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub batch_id: String,
    pub shard_id: String,
    pub expected_writer_generation: i64,
    pub outcome: ShardOutcome,
    pub output_keys: Option<Vec<String>>,
    pub output_digest: Option<String>,
    pub failure_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyAggregationRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub batch_id: String,
    pub observed_input_digest: String,
    pub verified_by_actor_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchManifestRecord {
    pub tenant_id: String,
    pub project_id: String,
    pub batch_id: String,
    pub parent_work_id: String,
    pub input_keys: Vec<String>,
    pub input_manifest_digest: String,
    pub shard_boundaries: Vec<ShardBoundarySpec>,
    pub concurrency_cap: i32,
    pub stop_condition: BatchStopCondition,
    pub state: BatchState,
    pub manifest_version: i64,
    pub created_by_actor_id: String,
    pub shards: Vec<BatchShardRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchShardRecord {
    pub batch_id: String,
    pub shard_id: String,
    pub shard_index: i32,
    pub input_keys: Vec<String>,
    pub shard_input_digest: String,
    pub writer_generation: i64,
    pub active_actor_id: Option<String>,
    pub active_client_id: Option<String>,
    pub active_session_id: Option<String>,
    pub state: ShardState,
    pub output_digest: Option<String>,
    pub output_keys: Option<Vec<String>>,
    pub result_generation: Option<i64>,
    pub failure_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShardClaimReceipt {
    pub batch_id: String,
    pub shard_id: String,
    pub shard_index: i32,
    pub writer_generation: i64,
    pub input_keys: Vec<String>,
    pub shard_input_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchAggregationReceipt {
    pub aggregation_id: String,
    pub batch_id: String,
    pub manifest_digest_verified: bool,
    pub observed_input_digest: String,
    pub omitted_keys: Vec<String>,
    pub duplicate_keys: Vec<String>,
    pub stale_generation_rejections: Vec<Value>,
    pub passed: bool,
    pub receipt_digest: String,
    pub verified_by_actor_id: String,
}

/// Compute the deterministic canonical SHA-256 hex digest of a key set.
pub fn compute_input_manifest_digest(input_keys: &[String]) -> String {
    let sorted: BTreeSet<&str> = input_keys.iter().map(String::as_str).collect();
    let canonical = serde_json::to_vec(&sorted).expect("string set serializes cleanly");
    sha256_hex(&canonical)
}

/// Validate that `input_keys` are non-empty and unique, and that `shard_boundaries`
/// form an exact partition of `input_keys` with zero overlap and zero omission.
pub fn validate_shard_partition(
    input_keys: &[String],
    shard_boundaries: &[ShardBoundarySpec],
) -> PgResult<String> {
    if input_keys.is_empty() {
        return Err(PgError::Protocol(
            "batch input_keys must not be empty".into(),
        ));
    }
    if shard_boundaries.is_empty() {
        return Err(PgError::Protocol(
            "batch shard_boundaries must not be empty".into(),
        ));
    }

    let mut expected = BTreeSet::new();
    for key in input_keys {
        if key.trim().is_empty() {
            return Err(PgError::Protocol(
                "batch input key must not be empty".into(),
            ));
        }
        if !expected.insert(key.clone()) {
            return Err(PgError::Protocol(format!(
                "duplicate key in batch input_keys: {key}"
            )));
        }
    }

    let mut shard_ids = BTreeSet::new();
    let mut covered = BTreeSet::new();
    for shard in shard_boundaries {
        if shard.shard_id.trim().is_empty() {
            return Err(PgError::Protocol("shard_id must not be empty".into()));
        }
        if !shard_ids.insert(shard.shard_id.clone()) {
            return Err(PgError::Protocol(format!(
                "duplicate shard_id in batch: {}",
                shard.shard_id
            )));
        }
        if shard.input_keys.is_empty() {
            return Err(PgError::Protocol(format!(
                "shard {} must contain at least one input key",
                shard.shard_id
            )));
        }
        for key in &shard.input_keys {
            if !expected.contains(key) {
                return Err(PgError::Protocol(format!(
                    "shard {} references key not in batch input_keys: {key}",
                    shard.shard_id
                )));
            }
            if !covered.insert(key.clone()) {
                return Err(PgError::Protocol(format!(
                    "overlapping shard partition for key: {key}"
                )));
            }
        }
    }

    let omitted: Vec<String> = expected.difference(&covered).cloned().collect();
    if !omitted.is_empty() {
        return Err(PgError::Protocol(format!(
            "shard partition omits {} input key(s): {}",
            omitted.len(),
            omitted.join(", ")
        )));
    }

    Ok(compute_input_manifest_digest(input_keys))
}

pub struct BatchShardingStore {
    pool: crate::PgPool,
}

impl BatchShardingStore {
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

    async fn connect(&self) -> PgResult<crate::PgClient> {
        self.pool.get().await
    }

    /// Create a validated batch manifest and its initial `'pending'` shard rows.
    pub async fn create_batch(&self, req: &CreateBatchRequest) -> PgResult<BatchManifestRecord> {
        if req.parent_work_id.trim().is_empty() || req.created_by_actor_id.trim().is_empty() {
            return Err(PgError::Protocol(
                "parent_work_id and created_by_actor_id must not be empty".into(),
            ));
        }
        if req.concurrency_cap < 1 {
            return Err(PgError::Protocol("concurrency_cap must be >= 1".into()));
        }
        let input_manifest_digest =
            validate_shard_partition(&req.input_keys, &req.shard_boundaries)?;

        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        lock_active_project(&tx, &req.tenant_id, &req.project_id).await?;
        WriteFreezeStore::check_write_allowed(
            &tx,
            &req.tenant_id,
            &req.project_id,
            None,
            Some(&req.parent_work_id),
            &[],
        )
        .await?;

        let batch_id = new_id();
        let input_keys_json =
            serde_json::to_value(&req.input_keys).map_err(|e| PgError::Protocol(e.to_string()))?;
        let shard_boundaries_json = serde_json::to_value(&req.shard_boundaries)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        let stop_condition_json = serde_json::to_value(&req.stop_condition)
            .map_err(|e| PgError::Protocol(e.to_string()))?;

        tx.execute(
            "INSERT INTO awr_team.batch_manifests (
                tenant_id, project_id, batch_id, parent_work_id, input_keys_json,
                input_manifest_digest, shard_boundaries_json, concurrency_cap,
                stop_condition_json, state, manifest_version, created_by_actor_id
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'open',1,$10)",
            &[
                &req.tenant_id,
                &req.project_id,
                &batch_id,
                &req.parent_work_id,
                &input_keys_json,
                &input_manifest_digest,
                &shard_boundaries_json,
                &req.concurrency_cap,
                &stop_condition_json,
                &req.created_by_actor_id,
            ],
        )
        .await?;

        let mut shards = Vec::with_capacity(req.shard_boundaries.len());
        for (idx, shard) in req.shard_boundaries.iter().enumerate() {
            let shard_input_digest = compute_input_manifest_digest(&shard.input_keys);
            let shard_keys_json = serde_json::to_value(&shard.input_keys)
                .map_err(|e| PgError::Protocol(e.to_string()))?;
            let row = tx
                .query_one(
                    "INSERT INTO awr_team.batch_shards (
                        tenant_id, project_id, batch_id, shard_id, shard_index,
                        input_keys_json, shard_input_digest, writer_generation, state
                     ) VALUES ($1,$2,$3,$4,$5,$6,$7,0,'pending')
                     RETURNING batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                               writer_generation, active_actor_id, active_client_id, active_session_id,
                               state, output_digest, output_keys_json, result_generation, failure_reason",
                    &[
                        &req.tenant_id,
                        &req.project_id,
                        &batch_id,
                        &shard.shard_id,
                        &(idx as i32),
                        &shard_keys_json,
                        &shard_input_digest,
                    ],
                )
                .await?;
            shards.push(shard_from_row(&row)?);
        }

        emit_event(
            &tx,
            &req.tenant_id,
            &req.project_id,
            &req.created_by_actor_id,
            &req.parent_work_id,
            "batch.created",
            json!({
                "batch_id": batch_id,
                "parent_work_id": req.parent_work_id,
                "input_manifest_digest": input_manifest_digest,
                "shard_count": shards.len(),
                "concurrency_cap": req.concurrency_cap,
            }),
        )
        .await?;

        tx.commit().await?;
        Ok(BatchManifestRecord {
            tenant_id: req.tenant_id.clone(),
            project_id: req.project_id.clone(),
            batch_id,
            parent_work_id: req.parent_work_id.clone(),
            input_keys: req.input_keys.clone(),
            input_manifest_digest,
            shard_boundaries: req.shard_boundaries.clone(),
            concurrency_cap: req.concurrency_cap,
            stop_condition: req.stop_condition.clone(),
            state: BatchState::Open,
            manifest_version: 1,
            created_by_actor_id: req.created_by_actor_id.clone(),
            shards,
        })
    }

    /// Claim a single `'pending'` or `'failed'` shard with atomic generation fencing.
    /// Enforces open batch state, scoped write freezes, `stop_condition`, `concurrency_cap`,
    /// single active writer, and retry-missing-only (`'succeeded'` shards are never re-claimed).
    pub async fn claim_shard(&self, req: &ClaimShardRequest) -> PgResult<ShardClaimReceipt> {
        if req.actor_id.trim().is_empty()
            || req.client_id.trim().is_empty()
            || req.session_id.trim().is_empty()
        {
            return Err(PgError::Protocol(
                "actor_id, client_id, and session_id must not be empty".into(),
            ));
        }
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        lock_active_project(&tx, &req.tenant_id, &req.project_id).await?;

        let manifest = tx
            .query_opt(
                "SELECT parent_work_id, state, concurrency_cap, stop_condition_json
                 FROM awr_team.batch_manifests
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                 FOR UPDATE",
                &[&req.tenant_id, &req.project_id, &req.batch_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("batch manifest not found".into()))?;

        let parent_work_id: String = manifest.get(0);
        let batch_state = BatchState::parse(manifest.get::<_, &str>(1))?;
        let concurrency_cap: i32 = manifest.get(2);
        let stop_condition: BatchStopCondition =
            serde_json::from_value(manifest.get::<_, Value>(3))
                .map_err(|e| PgError::Protocol(format!("invalid stop_condition_json: {e}")))?;

        WriteFreezeStore::check_write_allowed(
            &tx,
            &req.tenant_id,
            &req.project_id,
            None,
            Some(&parent_work_id),
            &[],
        )
        .await?;

        if batch_state == BatchState::Frozen {
            return Err(PgError::ProjectNotAvailable);
        }
        if batch_state != BatchState::Open {
            return Err(PgError::PreconditionsChanged);
        }

        let shard_row = tx
            .query_opt(
                "SELECT shard_index, input_keys_json, shard_input_digest, writer_generation, state
                 FROM awr_team.batch_shards
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND shard_id=$4
                 FOR UPDATE",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &req.batch_id,
                    &req.shard_id,
                ],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("batch shard not found".into()))?;

        let current_state = ShardState::parse(shard_row.get::<_, &str>(4))?;
        match current_state {
            ShardState::Claimed => return Err(PgError::ClaimHeld),
            ShardState::Succeeded => return Err(PgError::PreconditionsChanged),
            ShardState::Unknown => return Err(PgError::RecoveryBlocked),
            ShardState::Pending | ShardState::Failed => {}
        }

        let counts = tx
            .query_one(
                "SELECT
                    COUNT(*) FILTER (WHERE state = 'claimed'),
                    COUNT(*) FILTER (WHERE state = 'failed'),
                    COUNT(*) FILTER (WHERE state = 'unknown')
                 FROM awr_team.batch_shards
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3",
                &[&req.tenant_id, &req.project_id, &req.batch_id],
            )
            .await?;
        let claimed_count: i64 = counts.get(0);
        let failed_count: i64 = counts.get(1);
        let unknown_count: i64 = counts.get(2);

        if unknown_count > 0 {
            return Err(PgError::RecoveryBlocked);
        }
        if (stop_condition.fail_fast && failed_count > 0)
            || stop_condition
                .max_failed_shards
                .is_some_and(|limit| (failed_count as usize) >= limit)
        {
            return Err(PgError::PreconditionsChanged);
        }
        if claimed_count >= i64::from(concurrency_cap) {
            return Err(PgError::ResourceConflict);
        }

        let updated = tx
            .query_one(
                "UPDATE awr_team.batch_shards
                 SET writer_generation = writer_generation + 1,
                     state = 'claimed',
                     active_actor_id = $5,
                     active_client_id = $6,
                     active_session_id = $7,
                     failure_reason = NULL,
                     updated_at = clock_timestamp()
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND shard_id=$4
                   AND state IN ('pending', 'failed')
                 RETURNING shard_index, input_keys_json, shard_input_digest, writer_generation",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &req.batch_id,
                    &req.shard_id,
                    &req.actor_id,
                    &req.client_id,
                    &req.session_id,
                ],
            )
            .await?;

        let input_keys: Vec<String> = serde_json::from_value(updated.get::<_, Value>(1))
            .map_err(|e| PgError::Protocol(format!("invalid shard input_keys_json: {e}")))?;
        let receipt = ShardClaimReceipt {
            batch_id: req.batch_id.clone(),
            shard_id: req.shard_id.clone(),
            shard_index: updated.get(0),
            writer_generation: updated.get(3),
            input_keys,
            shard_input_digest: updated.get(2),
        };
        tx.commit().await?;
        Ok(receipt)
    }

    /// Report shard completion or failure. Strictly enforces fencing on
    /// `expected_writer_generation == shard.writer_generation` and `state == 'claimed'`.
    pub async fn report_shard(&self, req: &ReportShardRequest) -> PgResult<BatchShardRecord> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        lock_active_project(&tx, &req.tenant_id, &req.project_id).await?;

        let manifest = tx
            .query_opt(
                "SELECT parent_work_id, state
                 FROM awr_team.batch_manifests
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                 FOR UPDATE",
                &[&req.tenant_id, &req.project_id, &req.batch_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("batch manifest not found".into()))?;
        let parent_work_id: String = manifest.get(0);
        let batch_state = BatchState::parse(manifest.get::<_, &str>(1))?;
        WriteFreezeStore::check_write_allowed(
            &tx,
            &req.tenant_id,
            &req.project_id,
            None,
            Some(&parent_work_id),
            &[],
        )
        .await?;
        if batch_state != BatchState::Open {
            return Err(PgError::PreconditionsChanged);
        }

        let shard = tx
            .query_opt(
                "SELECT writer_generation, state
                 FROM awr_team.batch_shards
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND shard_id=$4
                 FOR UPDATE",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &req.batch_id,
                    &req.shard_id,
                ],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("batch shard not found".into()))?;

        let current_generation: i64 = shard.get(0);
        let current_state = ShardState::parse(shard.get::<_, &str>(1))?;
        if current_generation != req.expected_writer_generation {
            return Err(PgError::StaleFence);
        }
        if current_state != ShardState::Claimed {
            return Err(PgError::PreconditionsChanged);
        }

        let updated = match req.outcome {
            ShardOutcome::Succeeded => {
                let output_keys = req.output_keys.as_ref().ok_or_else(|| {
                    PgError::Protocol("succeeded shard requires output_keys".into())
                })?;
                let output_digest = req
                    .output_digest
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        PgError::Protocol("succeeded shard requires non-empty output_digest".into())
                    })?;
                let output_keys_json = serde_json::to_value(output_keys)
                    .map_err(|e| PgError::Protocol(e.to_string()))?;
                tx.query_one(
                    "UPDATE awr_team.batch_shards
                     SET state = 'succeeded',
                         output_digest = $5,
                         output_keys_json = $6,
                         result_generation = writer_generation,
                         failure_reason = NULL,
                         updated_at = clock_timestamp()
                     WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND shard_id=$4
                       AND writer_generation=$7 AND state='claimed'
                     RETURNING batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                               writer_generation, active_actor_id, active_client_id, active_session_id,
                               state, output_digest, output_keys_json, result_generation, failure_reason",
                    &[
                        &req.tenant_id,
                        &req.project_id,
                        &req.batch_id,
                        &req.shard_id,
                        &output_digest,
                        &output_keys_json,
                        &req.expected_writer_generation,
                    ],
                )
                .await?
            }
            ShardOutcome::Failed => {
                let reason = req
                    .failure_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        PgError::Protocol("failed shard requires non-empty failure_reason".into())
                    })?;
                tx.query_one(
                    "UPDATE awr_team.batch_shards
                     SET state = 'failed',
                         active_actor_id = NULL,
                         active_client_id = NULL,
                         active_session_id = NULL,
                         output_digest = NULL,
                         output_keys_json = NULL,
                         result_generation = NULL,
                         failure_reason = $5,
                         updated_at = clock_timestamp()
                     WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND shard_id=$4
                       AND writer_generation=$6 AND state='claimed'
                     RETURNING batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                               writer_generation, active_actor_id, active_client_id, active_session_id,
                               state, output_digest, output_keys_json, result_generation, failure_reason",
                    &[
                        &req.tenant_id,
                        &req.project_id,
                        &req.batch_id,
                        &req.shard_id,
                        &reason,
                        &req.expected_writer_generation,
                    ],
                )
                .await?
            }
            ShardOutcome::Unknown => {
                let reason = req
                    .failure_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        PgError::Protocol("unknown shard requires non-empty failure_reason".into())
                    })?;
                tx.query_one(
                    "UPDATE awr_team.batch_shards
                     SET state = 'unknown',
                         failure_reason = $5,
                         updated_at = clock_timestamp()
                     WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND shard_id=$4
                       AND writer_generation=$6 AND state='claimed'
                     RETURNING batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                               writer_generation, active_actor_id, active_client_id, active_session_id,
                               state, output_digest, output_keys_json, result_generation, failure_reason",
                    &[
                        &req.tenant_id,
                        &req.project_id,
                        &req.batch_id,
                        &req.shard_id,
                        &reason,
                        &req.expected_writer_generation,
                    ],
                )
                .await?
            }
        };

        let record = shard_from_row(&updated)?;
        tx.commit().await?;
        Ok(record)
    }

    /// Deterministically verify zero input drift, zero omission, zero duplication, and
    /// zero stale-generation discrepancies. Persists an immutable `batch_aggregations`
    /// row and marks the batch `'verified'` ONLY when all checks pass.
    pub async fn verify_aggregation(
        &self,
        req: &VerifyAggregationRequest,
    ) -> PgResult<BatchAggregationReceipt> {
        if req.observed_input_digest.trim().is_empty() || req.verified_by_actor_id.trim().is_empty()
        {
            return Err(PgError::Protocol(
                "observed_input_digest and verified_by_actor_id must not be empty".into(),
            ));
        }

        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        lock_active_project(&tx, &req.tenant_id, &req.project_id).await?;

        let manifest = tx
            .query_opt(
                "SELECT parent_work_id, input_keys_json, input_manifest_digest, state
                 FROM awr_team.batch_manifests
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                 FOR UPDATE",
                &[&req.tenant_id, &req.project_id, &req.batch_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("batch manifest not found".into()))?;

        let parent_work_id: String = manifest.get(0);
        let input_keys: Vec<String> = serde_json::from_value(manifest.get::<_, Value>(1))
            .map_err(|e| PgError::Protocol(format!("invalid input_keys_json: {e}")))?;
        let expected_input_digest: String = manifest.get(2);
        let batch_state = BatchState::parse(manifest.get::<_, &str>(3))?;
        if batch_state == BatchState::Frozen {
            return Err(PgError::ProjectNotAvailable);
        }

        let shard_rows = tx
            .query(
                "SELECT batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                        writer_generation, active_actor_id, active_client_id, active_session_id,
                        state, output_digest, output_keys_json, result_generation, failure_reason
                 FROM awr_team.batch_shards
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                 ORDER BY shard_index ASC
                 FOR UPDATE",
                &[&req.tenant_id, &req.project_id, &req.batch_id],
            )
            .await?;
        let shards: Vec<BatchShardRecord> = shard_rows
            .iter()
            .map(shard_from_row)
            .collect::<PgResult<Vec<_>>>()?;

        let eval = evaluate_aggregation(
            &req.batch_id,
            &input_keys,
            &expected_input_digest,
            req.observed_input_digest.trim(),
            &shards,
        );

        let aggregation_id = new_id();
        let omitted_json = serde_json::to_value(&eval.omitted_keys)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        let duplicate_json = serde_json::to_value(&eval.duplicate_keys)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        let stale_json = serde_json::to_value(&eval.stale_generation_rejections)
            .map_err(|e| PgError::Protocol(e.to_string()))?;

        tx.execute(
            "INSERT INTO awr_team.batch_aggregations (
                tenant_id, project_id, aggregation_id, batch_id, manifest_digest_verified,
                observed_input_digest, omitted_keys_json, duplicate_keys_json,
                stale_generation_rejections_json, passed, receipt_digest, verified_by_actor_id,
                created_at
             ) VALUES (
                $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,
                GREATEST(
                    clock_timestamp(),
                    COALESCE(
                        (SELECT MAX(created_at) + interval '1 microsecond'
                         FROM awr_team.batch_aggregations
                         WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$4),
                        '-infinity'::timestamptz
                    )
                )
             )",
            &[
                &req.tenant_id,
                &req.project_id,
                &aggregation_id,
                &req.batch_id,
                &eval.manifest_digest_verified,
                &req.observed_input_digest.trim(),
                &omitted_json,
                &duplicate_json,
                &stale_json,
                &eval.passed,
                &eval.receipt_digest,
                &req.verified_by_actor_id.trim(),
            ],
        )
        .await?;

        if eval.passed {
            tx.execute(
                "UPDATE awr_team.batch_manifests
                 SET state = 'verified',
                     manifest_version = manifest_version + 1,
                     updated_at = clock_timestamp()
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3",
                &[&req.tenant_id, &req.project_id, &req.batch_id],
            )
            .await?;
            emit_event(
                &tx,
                &req.tenant_id,
                &req.project_id,
                req.verified_by_actor_id.trim(),
                &parent_work_id,
                "batch.aggregation_verified",
                json!({
                    "batch_id": req.batch_id,
                    "aggregation_id": aggregation_id,
                    "receipt_digest": eval.receipt_digest,
                }),
            )
            .await?;
        } else {
            if batch_state == BatchState::Verified {
                tx.execute(
                    "UPDATE awr_team.batch_manifests
                     SET state = 'open',
                         manifest_version = manifest_version + 1,
                         updated_at = clock_timestamp()
                     WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3",
                    &[&req.tenant_id, &req.project_id, &req.batch_id],
                )
                .await?;
            }
            emit_event(
                &tx,
                &req.tenant_id,
                &req.project_id,
                req.verified_by_actor_id.trim(),
                &parent_work_id,
                "batch.aggregation_failed",
                json!({
                    "batch_id": req.batch_id,
                    "aggregation_id": aggregation_id,
                    "manifest_digest_verified": eval.manifest_digest_verified,
                    "omitted_count": eval.omitted_keys.len(),
                    "duplicate_count": eval.duplicate_keys.len(),
                    "stale_rejection_count": eval.stale_generation_rejections.len(),
                }),
            )
            .await?;
        }

        tx.commit().await?;
        Ok(BatchAggregationReceipt {
            aggregation_id,
            batch_id: req.batch_id.clone(),
            manifest_digest_verified: eval.manifest_digest_verified,
            observed_input_digest: req.observed_input_digest.trim().to_owned(),
            omitted_keys: eval.omitted_keys,
            duplicate_keys: eval.duplicate_keys,
            stale_generation_rejections: eval.stale_generation_rejections,
            passed: eval.passed,
            receipt_digest: eval.receipt_digest,
            verified_by_actor_id: req.verified_by_actor_id.trim().to_owned(),
        })
    }

    /// Completion gate: if `parent_work_id` owns one or more batches, every batch must
    /// be in `'verified'` state with an up-to-date, passing `batch_aggregations` receipt
    /// whose manifest digest, shard boundaries, and live shard states/digests still match
    /// with zero missing shards, zero failed/stale shards, and zero input drift.
    pub async fn require_batch_verified(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        parent_work_id: &str,
    ) -> PgResult<Vec<BatchAggregationReceipt>> {
        let batches = tx
            .query(
                "SELECT batch_id, state, input_keys_json, input_manifest_digest, shard_boundaries_json
                 FROM awr_team.batch_manifests
                 WHERE tenant_id=$1 AND project_id=$2 AND parent_work_id=$3
                 ORDER BY created_at ASC, batch_id ASC",
                &[&tenant_id, &project_id, &parent_work_id],
            )
            .await?;
        if batches.is_empty() {
            return Ok(Vec::new());
        }

        let mut receipts = Vec::with_capacity(batches.len());
        for row in batches {
            let batch_id: String = row.get(0);
            let state = BatchState::parse(row.get::<_, &str>(1))?;
            if state != BatchState::Verified {
                return Err(PgError::CompletionRejected);
            }
            let manifest_input_keys: Vec<String> = serde_json::from_value(row.get::<_, Value>(2))
                .map_err(|_| PgError::CompletionRejected)?;
            let manifest_input_digest: String = row.get(3);
            let shard_boundaries: Vec<ShardBoundarySpec> =
                serde_json::from_value(row.get::<_, Value>(4))
                    .map_err(|_| PgError::CompletionRejected)?;

            // Verify manifest digest still matches the canonical digest of its declared keys.
            if compute_input_manifest_digest(&manifest_input_keys) != manifest_input_digest {
                return Err(PgError::CompletionRejected);
            }

            let agg = tx
                .query_opt(
                    "SELECT aggregation_id, batch_id, manifest_digest_verified, observed_input_digest,
                            omitted_keys_json, duplicate_keys_json, stale_generation_rejections_json,
                            passed, receipt_digest, verified_by_actor_id
                     FROM awr_team.batch_aggregations
                     WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                     ORDER BY created_at DESC, aggregation_id DESC
                     LIMIT 1",
                    &[&tenant_id, &project_id, &batch_id],
                )
                .await?
                .ok_or(PgError::CompletionRejected)?;
            let receipt = aggregation_from_row(&agg)?;
            if !receipt.passed
                || !receipt.manifest_digest_verified
                || receipt.observed_input_digest != manifest_input_digest
                || !receipt.omitted_keys.is_empty()
                || !receipt.duplicate_keys.is_empty()
                || !receipt.stale_generation_rejections.is_empty()
            {
                return Err(PgError::CompletionRejected);
            }

            // Re-verify live shard rows against boundaries and the recorded aggregation receipt
            // so missing shards, post-verification retries, or shard input drift fail closed.
            let shard_rows = tx
                .query(
                    "SELECT batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                            writer_generation, active_actor_id, active_client_id, active_session_id,
                            state, output_digest, output_keys_json, result_generation, failure_reason
                     FROM awr_team.batch_shards
                     WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                     ORDER BY shard_index ASC",
                    &[&tenant_id, &project_id, &batch_id],
                )
                .await?;
            if shard_rows.len() != shard_boundaries.len() {
                return Err(PgError::CompletionRejected);
            }
            let shards = shard_rows
                .iter()
                .map(shard_from_row)
                .collect::<PgResult<Vec<_>>>()?;
            for (shard, boundary) in shards.iter().zip(shard_boundaries.iter()) {
                if shard.shard_id != boundary.shard_id || shard.input_keys != boundary.input_keys {
                    return Err(PgError::CompletionRejected);
                }
            }
            let live = evaluate_aggregation(
                &batch_id,
                &manifest_input_keys,
                &manifest_input_digest,
                &receipt.observed_input_digest,
                &shards,
            );
            if !live.passed || live.receipt_digest != receipt.receipt_digest {
                return Err(PgError::CompletionRejected);
            }
            receipts.push(receipt);
        }
        Ok(receipts)
    }

    /// Update a shard's input keys after input drift, recomputing the shard and
    /// manifest digests atomically, reopening ONLY the affected shard for re-claim
    /// (preserving monotonic `writer_generation`), and transitioning the manifest
    /// back to `'open'` until the affected shard is re-executed and re-verified.
    pub async fn update_shard_input(
        &self,
        tenant_id: &str,
        project_id: &str,
        batch_id: &str,
        shard_id: &str,
        new_input_keys: Vec<String>,
        actor_id: &str,
    ) -> PgResult<(BatchShardRecord, String)> {
        if actor_id.trim().is_empty() {
            return Err(PgError::Protocol("actor_id must not be empty".into()));
        }
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        lock_active_project(&tx, tenant_id, project_id).await?;

        let manifest = tx
            .query_opt(
                "SELECT parent_work_id, shard_boundaries_json, state
                 FROM awr_team.batch_manifests
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                 FOR UPDATE",
                &[&tenant_id, &project_id, &batch_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("batch manifest not found".into()))?;
        let parent_work_id: String = manifest.get(0);
        let mut boundaries: Vec<ShardBoundarySpec> =
            serde_json::from_value(manifest.get::<_, Value>(1))
                .map_err(|e| PgError::Protocol(format!("invalid shard_boundaries_json: {e}")))?;
        let batch_state = BatchState::parse(manifest.get::<_, &str>(2))?;
        if batch_state == BatchState::Frozen {
            return Err(PgError::ProjectNotAvailable);
        }
        WriteFreezeStore::check_write_allowed(
            &tx,
            tenant_id,
            project_id,
            None,
            Some(&parent_work_id),
            &[],
        )
        .await?;

        let mut found = false;
        for boundary in &mut boundaries {
            if boundary.shard_id == shard_id {
                boundary.input_keys = new_input_keys.clone();
                found = true;
                break;
            }
        }
        if !found {
            return Err(PgError::Protocol(format!(
                "batch shard not found: {shard_id}"
            )));
        }

        let updated_manifest_keys: Vec<String> = boundaries
            .iter()
            .flat_map(|b| b.input_keys.iter().cloned())
            .collect();
        let new_manifest_digest = validate_shard_partition(&updated_manifest_keys, &boundaries)?;
        let new_shard_digest = compute_input_manifest_digest(&new_input_keys);

        let manifest_keys_json = serde_json::to_value(&updated_manifest_keys)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        let boundaries_json =
            serde_json::to_value(&boundaries).map_err(|e| PgError::Protocol(e.to_string()))?;
        let shard_keys_json =
            serde_json::to_value(&new_input_keys).map_err(|e| PgError::Protocol(e.to_string()))?;

        tx.execute(
            "UPDATE awr_team.batch_manifests
             SET input_keys_json = $4,
                 input_manifest_digest = $5,
                 shard_boundaries_json = $6,
                 state = 'open',
                 manifest_version = manifest_version + 1,
                 updated_at = clock_timestamp()
             WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3",
            &[
                &tenant_id,
                &project_id,
                &batch_id,
                &manifest_keys_json,
                &new_manifest_digest,
                &boundaries_json,
            ],
        )
        .await?;

        let shard_row = tx
            .query_one(
                "UPDATE awr_team.batch_shards
                 SET input_keys_json = $5,
                     shard_input_digest = $6,
                     state = 'pending',
                     active_actor_id = NULL,
                     active_client_id = NULL,
                     active_session_id = NULL,
                     output_digest = NULL,
                     output_keys_json = NULL,
                     result_generation = NULL,
                     failure_reason = NULL,
                     updated_at = clock_timestamp()
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND shard_id=$4
                 RETURNING batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                           writer_generation, active_actor_id, active_client_id, active_session_id,
                           state, output_digest, output_keys_json, result_generation, failure_reason",
                &[
                    &tenant_id,
                    &project_id,
                    &batch_id,
                    &shard_id,
                    &shard_keys_json,
                    &new_shard_digest,
                ],
            )
            .await?;

        let record = shard_from_row(&shard_row)?;
        emit_event(
            &tx,
            tenant_id,
            project_id,
            actor_id.trim(),
            &parent_work_id,
            "batch.shard_input_updated",
            json!({
                "batch_id": batch_id,
                "shard_id": shard_id,
                "new_manifest_digest": new_manifest_digest,
                "new_shard_input_digest": new_shard_digest,
            }),
        )
        .await?;

        tx.commit().await?;
        Ok((record, new_manifest_digest))
    }

    /// Pool-backed convenience wrapper around [`Self::require_batch_verified`].
    pub async fn require_batch_verified_pool(
        &self,
        tenant_id: &str,
        project_id: &str,
        parent_work_id: &str,
    ) -> PgResult<Vec<BatchAggregationReceipt>> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let receipts =
            Self::require_batch_verified(&tx, tenant_id, project_id, parent_work_id).await?;
        tx.commit().await?;
        Ok(receipts)
    }

    /// Transition an open batch into `'frozen'` state, halting all shard claims/reports.
    pub async fn freeze_batch(
        &self,
        tenant_id: &str,
        project_id: &str,
        batch_id: &str,
        actor_id: &str,
    ) -> PgResult<()> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        lock_active_project(&tx, tenant_id, project_id).await?;
        let updated = tx
            .query_opt(
                "UPDATE awr_team.batch_manifests
                 SET state = 'frozen', manifest_version = manifest_version + 1, updated_at = clock_timestamp()
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3 AND state='open'
                 RETURNING parent_work_id",
                &[&tenant_id, &project_id, &batch_id],
            )
            .await?
            .ok_or(PgError::PreconditionsChanged)?;
        let parent_work_id: String = updated.get(0);
        emit_event(
            &tx,
            tenant_id,
            project_id,
            actor_id,
            &parent_work_id,
            "batch.frozen",
            json!({"batch_id": batch_id}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Inspect a batch manifest and all of its shards.
    pub async fn get_batch(
        &self,
        tenant_id: &str,
        project_id: &str,
        batch_id: &str,
    ) -> PgResult<Option<BatchManifestRecord>> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT tenant_id, project_id, batch_id, parent_work_id, input_keys_json,
                        input_manifest_digest, shard_boundaries_json, concurrency_cap,
                        stop_condition_json, state, manifest_version, created_by_actor_id
                 FROM awr_team.batch_manifests
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3",
                &[&tenant_id, &project_id, &batch_id],
            )
            .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let shard_rows = tx
            .query(
                "SELECT batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                        writer_generation, active_actor_id, active_client_id, active_session_id,
                        state, output_digest, output_keys_json, result_generation, failure_reason
                 FROM awr_team.batch_shards
                 WHERE tenant_id=$1 AND project_id=$2 AND batch_id=$3
                 ORDER BY shard_index ASC",
                &[&tenant_id, &project_id, &batch_id],
            )
            .await?;
        let shards = shard_rows
            .iter()
            .map(shard_from_row)
            .collect::<PgResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(Some(BatchManifestRecord {
            tenant_id: row.get(0),
            project_id: row.get(1),
            batch_id: row.get(2),
            parent_work_id: row.get(3),
            input_keys: serde_json::from_value(row.get::<_, Value>(4))
                .map_err(|e| PgError::Protocol(e.to_string()))?,
            input_manifest_digest: row.get(5),
            shard_boundaries: serde_json::from_value(row.get::<_, Value>(6))
                .map_err(|e| PgError::Protocol(e.to_string()))?,
            concurrency_cap: row.get(7),
            stop_condition: serde_json::from_value(row.get::<_, Value>(8))
                .map_err(|e| PgError::Protocol(e.to_string()))?,
            state: BatchState::parse(row.get::<_, &str>(9))?,
            manifest_version: row.get(10),
            created_by_actor_id: row.get(11),
            shards,
        }))
    }
}

/// Transaction-scoped completion gate invoked by `work.complete`.
///
/// Normal non-batch work items (with zero `batch_manifests` rows) pass
/// immediately. For batch parents, enforces that every batch has an up-to-date
/// passing `batch_aggregations` receipt matching live shards and input digests,
/// returning `Err(PgError::PreconditionsChanged)` if any shard is missing,
/// incomplete, failed, stale, or drifted.
pub async fn require_batch_verified_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    parent_work_id: &str,
) -> PgResult<()> {
    BatchShardingStore::require_batch_verified(tx, tenant_id, project_id, parent_work_id)
        .await
        .map(|_| ())
        .map_err(|err| match err {
            PgError::CompletionRejected => PgError::PreconditionsChanged,
            other => other,
        })
}

struct AggregationEvaluation {
    manifest_digest_verified: bool,
    omitted_keys: Vec<String>,
    duplicate_keys: Vec<String>,
    stale_generation_rejections: Vec<Value>,
    passed: bool,
    receipt_digest: String,
}

fn evaluate_aggregation(
    batch_id: &str,
    manifest_input_keys: &[String],
    expected_input_digest: &str,
    observed_input_digest: &str,
    shards: &[BatchShardRecord],
) -> AggregationEvaluation {
    let manifest_digest_verified = observed_input_digest == expected_input_digest;
    let expected_keys: BTreeSet<&str> = manifest_input_keys.iter().map(String::as_str).collect();
    let mut seen_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut stale_generation_rejections: Vec<Value> = Vec::new();
    let mut shard_outputs: Vec<Value> = Vec::new();

    for shard in shards {
        let expected_shard_digest = compute_input_manifest_digest(&shard.input_keys);
        if shard.shard_input_digest != expected_shard_digest {
            stale_generation_rejections.push(json!({
                "shard_id": shard.shard_id,
                "reason": "shard_input_digest_drift",
                "writer_generation": shard.writer_generation,
                "expected_shard_input_digest": expected_shard_digest,
                "actual_shard_input_digest": shard.shard_input_digest,
            }));
            continue;
        }
        if shard.state != ShardState::Succeeded {
            stale_generation_rejections.push(json!({
                "shard_id": shard.shard_id,
                "reason": "shard_not_succeeded",
                "state": shard.state.as_str(),
                "writer_generation": shard.writer_generation,
                "result_generation": shard.result_generation,
            }));
            continue;
        }
        if shard.writer_generation < 1 || shard.result_generation != Some(shard.writer_generation) {
            stale_generation_rejections.push(json!({
                "shard_id": shard.shard_id,
                "reason": "stale_generation_mismatch",
                "writer_generation": shard.writer_generation,
                "result_generation": shard.result_generation,
            }));
            continue;
        }
        let Some(keys) = shard.output_keys.as_ref() else {
            stale_generation_rejections.push(json!({
                "shard_id": shard.shard_id,
                "reason": "missing_output_keys",
                "writer_generation": shard.writer_generation,
            }));
            continue;
        };
        for key in keys {
            if !expected_keys.contains(key.as_str()) {
                stale_generation_rejections.push(json!({
                    "shard_id": shard.shard_id,
                    "reason": "unexpected_output_key",
                    "key": key,
                    "writer_generation": shard.writer_generation,
                }));
            }
            *seen_counts.entry(key.clone()).or_default() += 1;
        }
        shard_outputs.push(json!({
            "shard_id": shard.shard_id,
            "shard_input_digest": shard.shard_input_digest,
            "writer_generation": shard.writer_generation,
            "output_digest": shard.output_digest,
        }));
    }

    let omitted_keys: Vec<String> = expected_keys
        .iter()
        .filter(|k| seen_counts.get(**k).copied().unwrap_or(0) == 0)
        .map(|k| (*k).to_owned())
        .collect();
    let duplicate_keys: Vec<String> = seen_counts
        .iter()
        .filter(|(_, count)| **count > 1)
        .map(|(k, _)| k.clone())
        .collect();

    let passed = manifest_digest_verified
        && omitted_keys.is_empty()
        && duplicate_keys.is_empty()
        && stale_generation_rejections.is_empty();

    let canonical_payload = json!({
        "batch_id": batch_id,
        "expected_input_digest": expected_input_digest,
        "observed_input_digest": observed_input_digest,
        "manifest_digest_verified": manifest_digest_verified,
        "omitted_keys": omitted_keys,
        "duplicate_keys": duplicate_keys,
        "stale_generation_rejections": stale_generation_rejections,
        "passed": passed,
        "shard_outputs": shard_outputs,
    });
    let canonical_bytes = awr_team::canonical_json(&canonical_payload)
        .expect("aggregation payload is canonicalizable");
    let receipt_digest = sha256_hex(&canonical_bytes);

    AggregationEvaluation {
        manifest_digest_verified,
        omitted_keys,
        duplicate_keys,
        stale_generation_rejections,
        passed,
        receipt_digest,
    }
}

fn shard_from_row(row: &Row) -> PgResult<BatchShardRecord> {
    let input_keys: Vec<String> = serde_json::from_value(row.get::<_, Value>(3))
        .map_err(|e| PgError::Protocol(format!("invalid shard input_keys_json: {e}")))?;
    let output_keys: Option<Vec<String>> = row
        .get::<_, Option<Value>>(11)
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| PgError::Protocol(format!("invalid shard output_keys_json: {e}")))?;
    Ok(BatchShardRecord {
        batch_id: row.get(0),
        shard_id: row.get(1),
        shard_index: row.get(2),
        input_keys,
        shard_input_digest: row.get(4),
        writer_generation: row.get(5),
        active_actor_id: row.get(6),
        active_client_id: row.get(7),
        active_session_id: row.get(8),
        state: ShardState::parse(row.get::<_, &str>(9))?,
        output_digest: row.get(10),
        output_keys,
        result_generation: row.get(12),
        failure_reason: row.get(13),
    })
}

fn aggregation_from_row(row: &Row) -> PgResult<BatchAggregationReceipt> {
    Ok(BatchAggregationReceipt {
        aggregation_id: row.get(0),
        batch_id: row.get(1),
        manifest_digest_verified: row.get(2),
        observed_input_digest: row.get(3),
        omitted_keys: serde_json::from_value(row.get::<_, Value>(4))
            .map_err(|e| PgError::Protocol(e.to_string()))?,
        duplicate_keys: serde_json::from_value(row.get::<_, Value>(5))
            .map_err(|e| PgError::Protocol(e.to_string()))?,
        stale_generation_rejections: serde_json::from_value(row.get::<_, Value>(6))
            .map_err(|e| PgError::Protocol(e.to_string()))?,
        passed: row.get(7),
        receipt_digest: row.get(8),
        verified_by_actor_id: row.get(9),
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_validation_rejects_overlap_omission_and_unknown_keys() {
        let keys = vec!["k1".into(), "k2".into(), "k3".into(), "k4".into()];
        let valid = vec![
            ShardBoundarySpec {
                shard_id: "s1".into(),
                input_keys: vec!["k1".into(), "k2".into()],
            },
            ShardBoundarySpec {
                shard_id: "s2".into(),
                input_keys: vec!["k3".into(), "k4".into()],
            },
        ];
        assert!(validate_shard_partition(&keys, &valid).is_ok());

        let overlapping = vec![
            ShardBoundarySpec {
                shard_id: "s1".into(),
                input_keys: vec!["k1".into(), "k2".into()],
            },
            ShardBoundarySpec {
                shard_id: "s2".into(),
                input_keys: vec!["k2".into(), "k3".into(), "k4".into()],
            },
        ];
        assert!(validate_shard_partition(&keys, &overlapping).is_err());

        let incomplete = vec![
            ShardBoundarySpec {
                shard_id: "s1".into(),
                input_keys: vec!["k1".into(), "k2".into()],
            },
            ShardBoundarySpec {
                shard_id: "s2".into(),
                input_keys: vec!["k3".into()],
            },
        ];
        assert!(validate_shard_partition(&keys, &incomplete).is_err());

        let extra_key = vec![
            ShardBoundarySpec {
                shard_id: "s1".into(),
                input_keys: vec!["k1".into(), "k2".into()],
            },
            ShardBoundarySpec {
                shard_id: "s2".into(),
                input_keys: vec!["k3".into(), "k4".into(), "k5".into()],
            },
        ];
        assert!(validate_shard_partition(&keys, &extra_key).is_err());
    }
}
