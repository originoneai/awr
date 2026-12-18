//! Personal SQLite scoped write freezes and homogeneous batch sharding/aggregation.
//!
//! Uses additive `CREATE TABLE IF NOT EXISTS` extension tables so existing
//! Personal SQLite schema v14 databases (and `Store::doctor`) remain untouched
//! and fully compatible.

use crate::{Store, db_error};
use awr_core::{Error, Id, Result, now_millis};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

const FREEZE_AND_BATCH_DDL: &str = "
CREATE TABLE IF NOT EXISTS write_freezes (
    project_id TEXT NOT NULL,
    freeze_id TEXT NOT NULL,
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('project', 'workstream', 'work', 'resource')),
    target_id TEXT NOT NULL,
    trigger_kind TEXT NOT NULL CHECK (
        trigger_kind IN ('unknown_external_effect', 'authority_change', 'contract_violation', 'manual')
    ),
    reason TEXT NOT NULL,
    release_condition TEXT NOT NULL,
    frozen_by_actor_id TEXT NOT NULL,
    frozen_at INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'unfrozen')),
    unfrozen_at INTEGER,
    unfrozen_by_actor_id TEXT,
    verification_receipt_json TEXT,
    version INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (project_id, freeze_id)
);
CREATE INDEX IF NOT EXISTS write_freezes_active_scope
    ON write_freezes (project_id, status, scope_kind, target_id);

CREATE TABLE IF NOT EXISTS batch_manifests (
    project_id TEXT NOT NULL,
    batch_id TEXT NOT NULL,
    parent_work_id TEXT NOT NULL,
    input_keys_json TEXT NOT NULL,
    input_manifest_digest TEXT NOT NULL,
    shard_boundaries_json TEXT NOT NULL,
    concurrency_cap INTEGER NOT NULL CHECK (concurrency_cap >= 1),
    stop_condition_json TEXT NOT NULL DEFAULT '{}',
    state TEXT NOT NULL DEFAULT 'open' CHECK (
        state IN ('open', 'aggregating', 'verified', 'failed', 'frozen')
    ),
    manifest_version INTEGER NOT NULL DEFAULT 1,
    created_by_actor_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, batch_id)
);
CREATE INDEX IF NOT EXISTS batch_manifests_parent_work
    ON batch_manifests (project_id, parent_work_id, state);

CREATE TABLE IF NOT EXISTS batch_shards (
    project_id TEXT NOT NULL,
    batch_id TEXT NOT NULL,
    shard_id TEXT NOT NULL,
    shard_index INTEGER NOT NULL CHECK (shard_index >= 0),
    input_keys_json TEXT NOT NULL,
    shard_input_digest TEXT NOT NULL,
    writer_generation INTEGER NOT NULL DEFAULT 0 CHECK (writer_generation >= 0),
    active_actor_id TEXT,
    active_client_id TEXT,
    active_session_id TEXT,
    state TEXT NOT NULL DEFAULT 'pending' CHECK (
        state IN ('pending', 'claimed', 'succeeded', 'failed', 'unknown')
    ),
    output_digest TEXT,
    output_keys_json TEXT,
    result_generation INTEGER,
    failure_reason TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, batch_id, shard_id),
    UNIQUE (project_id, batch_id, shard_index),
    FOREIGN KEY (project_id, batch_id) REFERENCES batch_manifests(project_id, batch_id)
);
CREATE INDEX IF NOT EXISTS batch_shards_batch_state
    ON batch_shards (project_id, batch_id, state, shard_index);

CREATE TABLE IF NOT EXISTS batch_aggregations (
    project_id TEXT NOT NULL,
    aggregation_id TEXT NOT NULL,
    batch_id TEXT NOT NULL,
    manifest_digest_verified INTEGER NOT NULL CHECK (manifest_digest_verified IN (0, 1)),
    observed_input_digest TEXT NOT NULL,
    omitted_keys_json TEXT NOT NULL,
    duplicate_keys_json TEXT NOT NULL,
    stale_generation_rejections_json TEXT NOT NULL,
    passed INTEGER NOT NULL CHECK (passed IN (0, 1)),
    receipt_digest TEXT NOT NULL,
    verified_by_actor_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, aggregation_id),
    FOREIGN KEY (project_id, batch_id) REFERENCES batch_manifests(project_id, batch_id)
);
CREATE INDEX IF NOT EXISTS batch_aggregations_batch
    ON batch_aggregations (project_id, batch_id, created_at DESC, aggregation_id DESC);
";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeScopeKind {
    Project,
    Workstream,
    Work,
    Resource,
}

impl FreezeScopeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Workstream => "workstream",
            Self::Work => "work",
            Self::Resource => "resource",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "project" => Ok(Self::Project),
            "workstream" => Ok(Self::Workstream),
            "work" => Ok(Self::Work),
            "resource" => Ok(Self::Resource),
            other => Err(Error::Storage(format!(
                "unknown freeze scope kind: {other}"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeTriggerKind {
    UnknownExternalEffect,
    AuthorityChange,
    ContractViolation,
    Manual,
}

impl FreezeTriggerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownExternalEffect => "unknown_external_effect",
            Self::AuthorityChange => "authority_change",
            Self::ContractViolation => "contract_violation",
            Self::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "unknown_external_effect" => Ok(Self::UnknownExternalEffect),
            "authority_change" => Ok(Self::AuthorityChange),
            "contract_violation" => Ok(Self::ContractViolation),
            "manual" => Ok(Self::Manual),
            other => Err(Error::Storage(format!(
                "unknown freeze trigger kind: {other}"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeStatus {
    Active,
    Unfrozen,
}

impl FreezeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Unfrozen => "unfrozen",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "unfrozen" => Ok(Self::Unfrozen),
            other => Err(Error::Storage(format!("unknown freeze status: {other}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReceipt {
    pub verified_condition: String,
    pub evidence_ref: String,
    pub verified_by_actor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_digest: Option<String>,
}

impl VerificationReceipt {
    pub fn validate(&self, expected_release_condition: Option<&str>) -> Result<()> {
        let verified = self.verified_condition.trim();
        let evidence = self.evidence_ref.trim();
        let actor = self.verified_by_actor_id.trim();
        if verified.is_empty() || evidence.is_empty() || actor.is_empty() {
            return Err(Error::RuleViolation(
                "unfreeze requires non-empty verified_condition, evidence_ref, and verified_by_actor_id".into(),
            ));
        }
        if let Some(expected) = expected_release_condition {
            if verified != expected.trim() {
                return Err(Error::RuleViolation(format!(
                    "verification receipt condition does not match freeze release_condition: expected '{}'",
                    expected.trim()
                )));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WriteFreezeRequest {
    pub project_id: String,
    pub scope_kind: FreezeScopeKind,
    pub target_id: String,
    pub trigger_kind: FreezeTriggerKind,
    pub reason: String,
    pub release_condition: String,
    pub frozen_by_actor_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnfreezeRequest {
    pub project_id: String,
    pub freeze_id: String,
    pub unfrozen_by_actor_id: String,
    pub verification_receipt: VerificationReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFreezeRecord {
    pub freeze_id: String,
    pub project_id: String,
    pub scope_kind: FreezeScopeKind,
    pub target_id: String,
    pub trigger_kind: FreezeTriggerKind,
    pub reason: String,
    pub release_condition: String,
    pub frozen_by_actor_id: String,
    pub frozen_at: i64,
    pub status: FreezeStatus,
    pub unfrozen_at: Option<i64>,
    pub unfrozen_by_actor_id: Option<String>,
    pub verification_receipt: Option<VerificationReceipt>,
    pub version: i64,
}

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

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "open" => Ok(Self::Open),
            "aggregating" => Ok(Self::Aggregating),
            "verified" => Ok(Self::Verified),
            "failed" => Ok(Self::Failed),
            "frozen" => Ok(Self::Frozen),
            other => Err(Error::Storage(format!("unknown batch state: {other}"))),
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

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "claimed" => Ok(Self::Claimed),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "unknown" => Ok(Self::Unknown),
            other => Err(Error::Storage(format!("unknown shard state: {other}"))),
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
    pub project_id: String,
    pub batch_id: String,
    pub shard_id: String,
    pub actor_id: String,
    pub client_id: String,
    pub session_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReportShardRequest {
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
    pub project_id: String,
    pub batch_id: String,
    pub observed_input_digest: String,
    pub verified_by_actor_id: String,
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
pub struct BatchManifestRecord {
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

/// Deterministic canonical SHA-256 hex digest of a key set.
pub fn compute_input_manifest_digest(input_keys: &[String]) -> String {
    let sorted: BTreeSet<&str> = input_keys.iter().map(String::as_str).collect();
    let canonical = serde_json::to_vec(&sorted).expect("string set serializes cleanly");
    sha256_hex(&canonical)
}

/// Validate that `shard_boundaries` partition 100% of `input_keys` with zero
/// overlap and zero omission.
pub fn validate_shard_partition(
    input_keys: &[String],
    shard_boundaries: &[ShardBoundarySpec],
) -> Result<String> {
    if input_keys.is_empty() {
        return Err(Error::InvalidInput(
            "batch input_keys must not be empty".into(),
        ));
    }
    if shard_boundaries.is_empty() {
        return Err(Error::InvalidInput(
            "batch shard_boundaries must not be empty".into(),
        ));
    }
    let mut expected = BTreeSet::new();
    for key in input_keys {
        if key.trim().is_empty() {
            return Err(Error::InvalidInput(
                "batch input key must not be empty".into(),
            ));
        }
        if !expected.insert(key.clone()) {
            return Err(Error::InvalidInput(format!(
                "duplicate key in batch input_keys: {key}"
            )));
        }
    }

    let mut shard_ids = BTreeSet::new();
    let mut covered = BTreeSet::new();
    for shard in shard_boundaries {
        if shard.shard_id.trim().is_empty() {
            return Err(Error::InvalidInput("shard_id must not be empty".into()));
        }
        if !shard_ids.insert(shard.shard_id.clone()) {
            return Err(Error::InvalidInput(format!(
                "duplicate shard_id in batch: {}",
                shard.shard_id
            )));
        }
        if shard.input_keys.is_empty() {
            return Err(Error::InvalidInput(format!(
                "shard {} must contain at least one input key",
                shard.shard_id
            )));
        }
        for key in &shard.input_keys {
            if !expected.contains(key) {
                return Err(Error::InvalidInput(format!(
                    "shard {} references key not in batch input_keys: {key}",
                    shard.shard_id
                )));
            }
            if !covered.insert(key.clone()) {
                return Err(Error::InvalidInput(format!(
                    "overlapping shard partition for key: {key}"
                )));
            }
        }
    }
    let omitted: Vec<String> = expected.difference(&covered).cloned().collect();
    if !omitted.is_empty() {
        return Err(Error::InvalidInput(format!(
            "shard partition omits {} input key(s): {}",
            omitted.len(),
            omitted.join(", ")
        )));
    }
    Ok(compute_input_manifest_digest(input_keys))
}

pub fn resource_target_matches(frozen_target: &str, candidate_resource: &str) -> bool {
    let a = frozen_target.trim().trim_end_matches('/');
    let b = candidate_resource.trim().trim_end_matches('/');
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let a_prefix = format!("{a}/");
    let b_prefix = format!("{b}/");
    b.starts_with(&a_prefix) || a.starts_with(&b_prefix)
}

fn configure_and_ensure_tables(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(db_error)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(db_error)?;
    ensure_tables(conn)
}

/// Create additive extension tables via `CREATE TABLE IF NOT EXISTS` without
/// touching SQLite `user_version` (schema 14 remains intact).
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(FREEZE_AND_BATCH_DDL).map_err(db_error)
}

/// Standalone Personal SQLite store for scoped write freezes (can point at a
/// companion database or share a `state.db` file without changing schema 14).
pub struct PersonalFreezeStore {
    conn: Connection,
}

impl PersonalFreezeStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::Storage(e.to_string()))?;
        }
        let conn = Connection::open(path).map_err(db_error)?;
        configure_and_ensure_tables(&conn)?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_error)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(db_error)?;
        ensure_tables(&conn)?;
        Ok(Self { conn })
    }

    pub fn freeze(&mut self, req: &WriteFreezeRequest) -> Result<WriteFreezeRecord> {
        freeze_conn(&mut self.conn, req)
    }

    pub fn check_write_allowed(
        &self,
        project_id: &str,
        workstream_id: Option<&str>,
        work_id: Option<&str>,
        resources: &[&str],
    ) -> Result<()> {
        check_write_allowed_conn(&self.conn, project_id, workstream_id, work_id, resources)
    }

    pub fn unfreeze(&mut self, req: &UnfreezeRequest) -> Result<WriteFreezeRecord> {
        unfreeze_conn(&mut self.conn, req)
    }

    pub fn list_active_freezes(&self, project_id: &str) -> Result<Vec<WriteFreezeRecord>> {
        list_active_freezes_conn(&self.conn, project_id)
    }

    pub fn get_freeze(
        &self,
        project_id: &str,
        freeze_id: &str,
    ) -> Result<Option<WriteFreezeRecord>> {
        get_freeze_conn(&self.conn, project_id, freeze_id)
    }
}

/// Standalone Personal SQLite store for homogeneous batch sharding and
/// deterministic aggregation verification.
pub struct PersonalBatchStore {
    conn: Connection,
}

impl PersonalBatchStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::Storage(e.to_string()))?;
        }
        let conn = Connection::open(path).map_err(db_error)?;
        configure_and_ensure_tables(&conn)?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_error)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(db_error)?;
        ensure_tables(&conn)?;
        Ok(Self { conn })
    }

    pub fn create_batch(&mut self, req: &CreateBatchRequest) -> Result<BatchManifestRecord> {
        create_batch_conn(&mut self.conn, req)
    }

    pub fn claim_shard(&mut self, req: &ClaimShardRequest) -> Result<ShardClaimReceipt> {
        claim_shard_conn(&mut self.conn, req)
    }

    pub fn report_shard(&mut self, req: &ReportShardRequest) -> Result<BatchShardRecord> {
        report_shard_conn(&mut self.conn, req)
    }

    pub fn verify_aggregation(
        &mut self,
        req: &VerifyAggregationRequest,
    ) -> Result<BatchAggregationReceipt> {
        verify_aggregation_conn(&mut self.conn, req)
    }

    pub fn require_batch_verified(
        &self,
        project_id: &str,
        parent_work_id: &str,
    ) -> Result<Vec<BatchAggregationReceipt>> {
        require_batch_verified_conn(&self.conn, project_id, parent_work_id)
    }

    pub fn freeze_batch(&mut self, project_id: &str, batch_id: &str) -> Result<()> {
        freeze_batch_conn(&mut self.conn, project_id, batch_id)
    }

    pub fn get_batch(
        &self,
        project_id: &str,
        batch_id: &str,
    ) -> Result<Option<BatchManifestRecord>> {
        get_batch_conn(&self.conn, project_id, batch_id)
    }
}

/// Convenience methods directly on [`Store`] (main `state.db`), preserving schema v14.
impl Store {
    pub fn ensure_freeze_and_batch_tables(&self) -> Result<()> {
        ensure_tables(&self.conn)
    }

    pub fn freeze_write(&mut self, req: &WriteFreezeRequest) -> Result<WriteFreezeRecord> {
        ensure_tables(&self.conn)?;
        freeze_conn(&mut self.conn, req)
    }

    pub fn check_write_allowed(
        &self,
        project_id: &str,
        workstream_id: Option<&str>,
        work_id: Option<&str>,
        resources: &[&str],
    ) -> Result<()> {
        ensure_tables(&self.conn)?;
        check_write_allowed_conn(&self.conn, project_id, workstream_id, work_id, resources)
    }

    pub fn unfreeze_write(&mut self, req: &UnfreezeRequest) -> Result<WriteFreezeRecord> {
        ensure_tables(&self.conn)?;
        unfreeze_conn(&mut self.conn, req)
    }

    pub fn list_active_freezes(&self, project_id: &str) -> Result<Vec<WriteFreezeRecord>> {
        ensure_tables(&self.conn)?;
        list_active_freezes_conn(&self.conn, project_id)
    }

    pub fn create_batch(&mut self, req: &CreateBatchRequest) -> Result<BatchManifestRecord> {
        ensure_tables(&self.conn)?;
        create_batch_conn(&mut self.conn, req)
    }

    pub fn claim_shard(&mut self, req: &ClaimShardRequest) -> Result<ShardClaimReceipt> {
        ensure_tables(&self.conn)?;
        claim_shard_conn(&mut self.conn, req)
    }

    pub fn report_shard(&mut self, req: &ReportShardRequest) -> Result<BatchShardRecord> {
        ensure_tables(&self.conn)?;
        report_shard_conn(&mut self.conn, req)
    }

    pub fn verify_batch_aggregation(
        &mut self,
        req: &VerifyAggregationRequest,
    ) -> Result<BatchAggregationReceipt> {
        ensure_tables(&self.conn)?;
        verify_aggregation_conn(&mut self.conn, req)
    }

    pub fn require_batch_verified(
        &self,
        project_id: &str,
        parent_work_id: &str,
    ) -> Result<Vec<BatchAggregationReceipt>> {
        ensure_tables(&self.conn)?;
        require_batch_verified_conn(&self.conn, project_id, parent_work_id)
    }
}

fn freeze_conn(conn: &mut Connection, req: &WriteFreezeRequest) -> Result<WriteFreezeRecord> {
    if req.project_id.trim().is_empty()
        || req.target_id.trim().is_empty()
        || req.reason.trim().is_empty()
        || req.release_condition.trim().is_empty()
        || req.frozen_by_actor_id.trim().is_empty()
    {
        return Err(Error::InvalidInput(
            "freeze requires non-empty project_id, target_id, reason, release_condition, and frozen_by_actor_id".into(),
        ));
    }
    if req.scope_kind == FreezeScopeKind::Project && req.target_id.trim() != req.project_id.trim() {
        return Err(Error::InvalidInput(
            "project-scope freeze target_id must equal project_id".into(),
        ));
    }
    let freeze_id = Id::new().to_string();
    let now = now_millis()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    tx.execute(
        "INSERT INTO write_freezes (
            project_id, freeze_id, scope_kind, target_id, trigger_kind,
            reason, release_condition, frozen_by_actor_id, frozen_at, status, version
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'active',1)",
        params![
            req.project_id.trim(),
            freeze_id,
            req.scope_kind.as_str(),
            req.target_id.trim(),
            req.trigger_kind.as_str(),
            req.reason.trim(),
            req.release_condition.trim(),
            req.frozen_by_actor_id.trim(),
            now,
        ],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(WriteFreezeRecord {
        freeze_id,
        project_id: req.project_id.trim().to_owned(),
        scope_kind: req.scope_kind,
        target_id: req.target_id.trim().to_owned(),
        trigger_kind: req.trigger_kind,
        reason: req.reason.trim().to_owned(),
        release_condition: req.release_condition.trim().to_owned(),
        frozen_by_actor_id: req.frozen_by_actor_id.trim().to_owned(),
        frozen_at: now,
        status: FreezeStatus::Active,
        unfrozen_at: None,
        unfrozen_by_actor_id: None,
        verification_receipt: None,
        version: 1,
    })
}

fn check_write_allowed_conn(
    conn: &Connection,
    project_id: &str,
    workstream_id: Option<&str>,
    work_id: Option<&str>,
    resources: &[&str],
) -> Result<()> {
    let active = list_active_freezes_conn(conn, project_id)?;
    for freeze in active {
        let blocked = match freeze.scope_kind {
            FreezeScopeKind::Project => freeze.target_id == project_id,
            FreezeScopeKind::Workstream => workstream_id.is_some_and(|ws| ws == freeze.target_id),
            FreezeScopeKind::Work => work_id.is_some_and(|w| w == freeze.target_id),
            FreezeScopeKind::Resource => resources
                .iter()
                .any(|res| resource_target_matches(&freeze.target_id, res)),
        };
        if blocked {
            return Err(Error::RuleViolation(format!(
                "write blocked by active {} freeze '{}' (target='{}', release_condition='{}')",
                freeze.scope_kind.as_str(),
                freeze.freeze_id,
                freeze.target_id,
                freeze.release_condition
            )));
        }
    }
    Ok(())
}

fn unfreeze_conn(conn: &mut Connection, req: &UnfreezeRequest) -> Result<WriteFreezeRecord> {
    if req.project_id.trim().is_empty()
        || req.freeze_id.trim().is_empty()
        || req.unfrozen_by_actor_id.trim().is_empty()
    {
        return Err(Error::InvalidInput(
            "unfreeze requires non-empty project_id, freeze_id, and unfrozen_by_actor_id".into(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT status, release_condition FROM write_freezes
             WHERE project_id=?1 AND freeze_id=?2",
            params![req.project_id.trim(), req.freeze_id.trim()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((status, release_condition)) = existing else {
        return Err(Error::NotFound(format!("write freeze {}", req.freeze_id)));
    };
    if status != "active" {
        return Err(Error::InvalidTransition(
            "write freeze is already unfrozen".into(),
        ));
    }
    req.verification_receipt
        .validate(Some(&release_condition))?;

    let now = now_millis()?;
    let receipt_json = serde_json::to_string(&req.verification_receipt)
        .map_err(|e| Error::Storage(e.to_string()))?;
    tx.execute(
        "UPDATE write_freezes
         SET status='unfrozen',
             unfrozen_at=?3,
             unfrozen_by_actor_id=?4,
             verification_receipt_json=?5,
             version=version+1
         WHERE project_id=?1 AND freeze_id=?2 AND status='active'",
        params![
            req.project_id.trim(),
            req.freeze_id.trim(),
            now,
            req.unfrozen_by_actor_id.trim(),
            receipt_json,
        ],
    )
    .map_err(db_error)?;
    let updated = get_freeze_tx(&tx, req.project_id.trim(), req.freeze_id.trim())?
        .ok_or_else(|| Error::Storage("unfrozen write_freeze disappeared".into()))?;
    tx.commit().map_err(db_error)?;
    Ok(updated)
}

fn list_active_freezes_conn(conn: &Connection, project_id: &str) -> Result<Vec<WriteFreezeRecord>> {
    let mut stmt = conn
        .prepare(
            "SELECT project_id, freeze_id, scope_kind, target_id, trigger_kind, reason,
                    release_condition, frozen_by_actor_id, frozen_at, status,
                    unfrozen_at, unfrozen_by_actor_id, verification_receipt_json, version
             FROM write_freezes
             WHERE project_id=?1 AND status='active'
             ORDER BY frozen_at ASC, freeze_id ASC",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map([project_id], freeze_from_row)
        .map_err(db_error)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(db_error)??);
    }
    Ok(out)
}

fn get_freeze_conn(
    conn: &Connection,
    project_id: &str,
    freeze_id: &str,
) -> Result<Option<WriteFreezeRecord>> {
    conn.query_row(
        "SELECT project_id, freeze_id, scope_kind, target_id, trigger_kind, reason,
                release_condition, frozen_by_actor_id, frozen_at, status,
                unfrozen_at, unfrozen_by_actor_id, verification_receipt_json, version
         FROM write_freezes
         WHERE project_id=?1 AND freeze_id=?2",
        params![project_id, freeze_id],
        freeze_from_row,
    )
    .optional()
    .map_err(db_error)?
    .transpose()
}

fn get_freeze_tx(
    tx: &rusqlite::Transaction<'_>,
    project_id: &str,
    freeze_id: &str,
) -> Result<Option<WriteFreezeRecord>> {
    tx.query_row(
        "SELECT project_id, freeze_id, scope_kind, target_id, trigger_kind, reason,
                release_condition, frozen_by_actor_id, frozen_at, status,
                unfrozen_at, unfrozen_by_actor_id, verification_receipt_json, version
         FROM write_freezes
         WHERE project_id=?1 AND freeze_id=?2",
        params![project_id, freeze_id],
        freeze_from_row,
    )
    .optional()
    .map_err(db_error)?
    .transpose()
}

fn freeze_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<WriteFreezeRecord>> {
    let project_id: String = row.get(0)?;
    let freeze_id: String = row.get(1)?;
    let scope_raw: String = row.get(2)?;
    let target_id: String = row.get(3)?;
    let trigger_raw: String = row.get(4)?;
    let reason: String = row.get(5)?;
    let release_condition: String = row.get(6)?;
    let frozen_by_actor_id: String = row.get(7)?;
    let frozen_at: i64 = row.get(8)?;
    let status_raw: String = row.get(9)?;
    let unfrozen_at: Option<i64> = row.get(10)?;
    let unfrozen_by_actor_id: Option<String> = row.get(11)?;
    let receipt_raw: Option<String> = row.get(12)?;
    let version: i64 = row.get(13)?;

    let parsed = (|| -> Result<WriteFreezeRecord> {
        let verification_receipt = receipt_raw
            .map(|raw| serde_json::from_str::<VerificationReceipt>(&raw))
            .transpose()
            .map_err(|e| Error::Storage(format!("invalid verification receipt JSON: {e}")))?;
        Ok(WriteFreezeRecord {
            freeze_id,
            project_id,
            scope_kind: FreezeScopeKind::parse(&scope_raw)?,
            target_id,
            trigger_kind: FreezeTriggerKind::parse(&trigger_raw)?,
            reason,
            release_condition,
            frozen_by_actor_id,
            frozen_at,
            status: FreezeStatus::parse(&status_raw)?,
            unfrozen_at,
            unfrozen_by_actor_id,
            verification_receipt,
            version,
        })
    })();
    Ok(parsed)
}

fn create_batch_conn(
    conn: &mut Connection,
    req: &CreateBatchRequest,
) -> Result<BatchManifestRecord> {
    if req.project_id.trim().is_empty()
        || req.parent_work_id.trim().is_empty()
        || req.created_by_actor_id.trim().is_empty()
    {
        return Err(Error::InvalidInput(
            "project_id, parent_work_id, and created_by_actor_id must not be empty".into(),
        ));
    }
    if req.concurrency_cap < 1 {
        return Err(Error::InvalidInput("concurrency_cap must be >= 1".into()));
    }
    let input_manifest_digest = validate_shard_partition(&req.input_keys, &req.shard_boundaries)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    check_write_allowed_conn(&tx, &req.project_id, None, Some(&req.parent_work_id), &[])?;

    let batch_id = Id::new().to_string();
    let now = now_millis()?;
    let input_keys_json =
        serde_json::to_string(&req.input_keys).map_err(|e| Error::Storage(e.to_string()))?;
    let shard_boundaries_json =
        serde_json::to_string(&req.shard_boundaries).map_err(|e| Error::Storage(e.to_string()))?;
    let stop_condition_json =
        serde_json::to_string(&req.stop_condition).map_err(|e| Error::Storage(e.to_string()))?;

    tx.execute(
        "INSERT INTO batch_manifests (
            project_id, batch_id, parent_work_id, input_keys_json, input_manifest_digest,
            shard_boundaries_json, concurrency_cap, stop_condition_json, state,
            manifest_version, created_by_actor_id, created_at, updated_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'open',1,?9,?10,?10)",
        params![
            req.project_id,
            batch_id,
            req.parent_work_id,
            input_keys_json,
            input_manifest_digest,
            shard_boundaries_json,
            req.concurrency_cap,
            stop_condition_json,
            req.created_by_actor_id,
            now,
        ],
    )
    .map_err(db_error)?;

    let mut shards = Vec::with_capacity(req.shard_boundaries.len());
    for (idx, shard) in req.shard_boundaries.iter().enumerate() {
        let shard_input_digest = compute_input_manifest_digest(&shard.input_keys);
        let shard_keys_json =
            serde_json::to_string(&shard.input_keys).map_err(|e| Error::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO batch_shards (
                project_id, batch_id, shard_id, shard_index, input_keys_json,
                shard_input_digest, writer_generation, state, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,0,'pending',?7)",
            params![
                req.project_id,
                batch_id,
                shard.shard_id,
                idx as i32,
                shard_keys_json,
                shard_input_digest,
                now,
            ],
        )
        .map_err(db_error)?;
        shards.push(BatchShardRecord {
            batch_id: batch_id.clone(),
            shard_id: shard.shard_id.clone(),
            shard_index: idx as i32,
            input_keys: shard.input_keys.clone(),
            shard_input_digest,
            writer_generation: 0,
            active_actor_id: None,
            active_client_id: None,
            active_session_id: None,
            state: ShardState::Pending,
            output_digest: None,
            output_keys: None,
            result_generation: None,
            failure_reason: None,
        });
    }
    tx.commit().map_err(db_error)?;
    Ok(BatchManifestRecord {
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

fn claim_shard_conn(conn: &mut Connection, req: &ClaimShardRequest) -> Result<ShardClaimReceipt> {
    if req.actor_id.trim().is_empty()
        || req.client_id.trim().is_empty()
        || req.session_id.trim().is_empty()
    {
        return Err(Error::InvalidInput(
            "actor_id, client_id, and session_id must not be empty".into(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let manifest: Option<(String, String, i32, String)> = tx
        .query_row(
            "SELECT parent_work_id, state, concurrency_cap, stop_condition_json
             FROM batch_manifests WHERE project_id=?1 AND batch_id=?2",
            params![req.project_id, req.batch_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((parent_work_id, state_raw, concurrency_cap, stop_raw)) = manifest else {
        return Err(Error::NotFound(format!("batch {}", req.batch_id)));
    };
    check_write_allowed_conn(&tx, &req.project_id, None, Some(&parent_work_id), &[])?;

    let batch_state = BatchState::parse(&state_raw)?;
    if batch_state != BatchState::Open {
        return Err(Error::InvalidTransition(format!(
            "cannot claim shard while batch is {}",
            batch_state.as_str()
        )));
    }
    let stop_condition: BatchStopCondition = serde_json::from_str(&stop_raw)
        .map_err(|e| Error::Storage(format!("invalid stop_condition_json: {e}")))?;

    let shard_info: Option<(i32, String, String, i64, String)> = tx
        .query_row(
            "SELECT shard_index, input_keys_json, shard_input_digest, writer_generation, state
             FROM batch_shards WHERE project_id=?1 AND batch_id=?2 AND shard_id=?3",
            params![req.project_id, req.batch_id, req.shard_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(db_error)?;
    let Some((shard_index, keys_raw, shard_input_digest, writer_generation, shard_state_raw)) =
        shard_info
    else {
        return Err(Error::NotFound(format!("shard {}", req.shard_id)));
    };

    let current_state = ShardState::parse(&shard_state_raw)?;
    match current_state {
        ShardState::Claimed => {
            return Err(Error::ClaimConflict(format!(
                "shard {} is already claimed by an active writer",
                req.shard_id
            )));
        }
        ShardState::Succeeded => {
            return Err(Error::InvalidTransition(format!(
                "shard {} already succeeded; retry-missing-only forbids re-claim",
                req.shard_id
            )));
        }
        ShardState::Unknown => {
            return Err(Error::RuleViolation(format!(
                "shard {} has unknown outcome; explicit reconciliation required",
                req.shard_id
            )));
        }
        ShardState::Pending | ShardState::Failed => {}
    }

    let (claimed_count, failed_count, unknown_count): (i64, i64, i64) = tx
        .query_row(
            "SELECT
                SUM(CASE WHEN state = 'claimed' THEN 1 ELSE 0 END),
                SUM(CASE WHEN state = 'failed' THEN 1 ELSE 0 END),
                SUM(CASE WHEN state = 'unknown' THEN 1 ELSE 0 END)
             FROM batch_shards WHERE project_id=?1 AND batch_id=?2",
            params![req.project_id, req.batch_id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?.unwrap_or(0),
                    row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                ))
            },
        )
        .map_err(db_error)?;

    if unknown_count > 0 {
        return Err(Error::RuleViolation(
            "batch contains shard(s) in unknown state; resolve before claiming".into(),
        ));
    }
    if (stop_condition.fail_fast && failed_count > 0)
        || stop_condition
            .max_failed_shards
            .is_some_and(|limit| (failed_count as usize) >= limit)
    {
        return Err(Error::RuleViolation(
            "batch stop_condition triggered; new shard claims are halted".into(),
        ));
    }
    if claimed_count >= i64::from(concurrency_cap) {
        return Err(Error::ClaimConflict(format!(
            "batch concurrency_cap ({concurrency_cap}) reached"
        )));
    }

    let next_generation = writer_generation + 1;
    let now = now_millis()?;
    let updated = tx
        .execute(
            "UPDATE batch_shards
             SET writer_generation=?4,
                 state='claimed',
                 active_actor_id=?5,
                 active_client_id=?6,
                 active_session_id=?7,
                 failure_reason=NULL,
                 updated_at=?8
             WHERE project_id=?1 AND batch_id=?2 AND shard_id=?3
               AND state IN ('pending', 'failed') AND writer_generation=?9",
            params![
                req.project_id,
                req.batch_id,
                req.shard_id,
                next_generation,
                req.actor_id,
                req.client_id,
                req.session_id,
                now,
                writer_generation,
            ],
        )
        .map_err(db_error)?;
    if updated != 1 {
        return Err(Error::ClaimConflict(
            "concurrent shard claim conflict".into(),
        ));
    }
    let input_keys: Vec<String> = serde_json::from_str(&keys_raw)
        .map_err(|e| Error::Storage(format!("invalid shard input_keys_json: {e}")))?;
    tx.commit().map_err(db_error)?;
    Ok(ShardClaimReceipt {
        batch_id: req.batch_id.clone(),
        shard_id: req.shard_id.clone(),
        shard_index,
        writer_generation: next_generation,
        input_keys,
        shard_input_digest,
    })
}

fn report_shard_conn(conn: &mut Connection, req: &ReportShardRequest) -> Result<BatchShardRecord> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let manifest: Option<(String, String)> = tx
        .query_row(
            "SELECT parent_work_id, state FROM batch_manifests WHERE project_id=?1 AND batch_id=?2",
            params![req.project_id, req.batch_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((parent_work_id, batch_state_raw)) = manifest else {
        return Err(Error::NotFound(format!("batch {}", req.batch_id)));
    };
    check_write_allowed_conn(&tx, &req.project_id, None, Some(&parent_work_id), &[])?;
    if BatchState::parse(&batch_state_raw)? != BatchState::Open {
        return Err(Error::InvalidTransition(
            "batch is not open for shard reporting".into(),
        ));
    }

    let shard_meta: Option<(i64, String)> = tx
        .query_row(
            "SELECT writer_generation, state FROM batch_shards
             WHERE project_id=?1 AND batch_id=?2 AND shard_id=?3",
            params![req.project_id, req.batch_id, req.shard_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((current_gen, state_raw)) = shard_meta else {
        return Err(Error::NotFound(format!("shard {}", req.shard_id)));
    };
    if current_gen != req.expected_writer_generation {
        return Err(Error::MutationConflict(format!(
            "stale writer_generation: expected {}, current {}",
            req.expected_writer_generation, current_gen
        )));
    }
    if ShardState::parse(&state_raw)? != ShardState::Claimed {
        return Err(Error::InvalidTransition(
            "shard is not currently claimed".into(),
        ));
    }

    let now = now_millis()?;
    match req.outcome {
        ShardOutcome::Succeeded => {
            let output_keys = req.output_keys.as_ref().ok_or_else(|| {
                Error::InvalidInput("succeeded shard requires output_keys".into())
            })?;
            let output_digest = req
                .output_digest
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::InvalidInput("succeeded shard requires non-empty output_digest".into())
                })?;
            let output_keys_json =
                serde_json::to_string(output_keys).map_err(|e| Error::Storage(e.to_string()))?;
            tx.execute(
                "UPDATE batch_shards
                 SET state='succeeded',
                     output_digest=?4,
                     output_keys_json=?5,
                     result_generation=writer_generation,
                     failure_reason=NULL,
                     updated_at=?6
                 WHERE project_id=?1 AND batch_id=?2 AND shard_id=?3
                   AND writer_generation=?7 AND state='claimed'",
                params![
                    req.project_id,
                    req.batch_id,
                    req.shard_id,
                    output_digest,
                    output_keys_json,
                    now,
                    req.expected_writer_generation,
                ],
            )
            .map_err(db_error)?;
        }
        ShardOutcome::Failed => {
            let reason = req
                .failure_reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::InvalidInput("failed shard requires non-empty failure_reason".into())
                })?;
            tx.execute(
                "UPDATE batch_shards
                 SET state='failed',
                     active_actor_id=NULL,
                     active_client_id=NULL,
                     active_session_id=NULL,
                     output_digest=NULL,
                     output_keys_json=NULL,
                     result_generation=NULL,
                     failure_reason=?4,
                     updated_at=?5
                 WHERE project_id=?1 AND batch_id=?2 AND shard_id=?3
                   AND writer_generation=?6 AND state='claimed'",
                params![
                    req.project_id,
                    req.batch_id,
                    req.shard_id,
                    reason,
                    now,
                    req.expected_writer_generation,
                ],
            )
            .map_err(db_error)?;
        }
        ShardOutcome::Unknown => {
            let reason = req
                .failure_reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::InvalidInput("unknown shard requires non-empty failure_reason".into())
                })?;
            tx.execute(
                "UPDATE batch_shards
                 SET state='unknown',
                     failure_reason=?4,
                     updated_at=?5
                 WHERE project_id=?1 AND batch_id=?2 AND shard_id=?3
                   AND writer_generation=?6 AND state='claimed'",
                params![
                    req.project_id,
                    req.batch_id,
                    req.shard_id,
                    reason,
                    now,
                    req.expected_writer_generation,
                ],
            )
            .map_err(db_error)?;
        }
    }

    let record = tx
        .query_row(
            "SELECT batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                    writer_generation, active_actor_id, active_client_id, active_session_id,
                    state, output_digest, output_keys_json, result_generation, failure_reason
             FROM batch_shards WHERE project_id=?1 AND batch_id=?2 AND shard_id=?3",
            params![req.project_id, req.batch_id, req.shard_id],
            shard_from_row,
        )
        .map_err(db_error)??;
    tx.commit().map_err(db_error)?;
    Ok(record)
}

fn verify_aggregation_conn(
    conn: &mut Connection,
    req: &VerifyAggregationRequest,
) -> Result<BatchAggregationReceipt> {
    if req.observed_input_digest.trim().is_empty() || req.verified_by_actor_id.trim().is_empty() {
        return Err(Error::InvalidInput(
            "observed_input_digest and verified_by_actor_id must not be empty".into(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let manifest: Option<(String, String, String)> = tx
        .query_row(
            "SELECT input_keys_json, input_manifest_digest, state
             FROM batch_manifests WHERE project_id=?1 AND batch_id=?2",
            params![req.project_id, req.batch_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((input_keys_raw, expected_input_digest, state_raw)) = manifest else {
        return Err(Error::NotFound(format!("batch {}", req.batch_id)));
    };
    if BatchState::parse(&state_raw)? == BatchState::Frozen {
        return Err(Error::RuleViolation(
            "cannot verify aggregation while batch is frozen".into(),
        ));
    }
    let input_keys: Vec<String> = serde_json::from_str(&input_keys_raw)
        .map_err(|e| Error::Storage(format!("invalid input_keys_json: {e}")))?;

    let mut shards = Vec::new();
    {
        let mut stmt = tx
            .prepare(
                "SELECT batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                        writer_generation, active_actor_id, active_client_id, active_session_id,
                        state, output_digest, output_keys_json, result_generation, failure_reason
                 FROM batch_shards
                 WHERE project_id=?1 AND batch_id=?2
                 ORDER BY shard_index ASC",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![req.project_id, req.batch_id], shard_from_row)
            .map_err(db_error)?;
        for row in rows {
            shards.push(row.map_err(db_error)??);
        }
    }

    let manifest_digest_verified = req.observed_input_digest.trim() == expected_input_digest;
    let expected_keys: BTreeSet<&str> = input_keys.iter().map(String::as_str).collect();
    let mut seen_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut stale_generation_rejections: Vec<Value> = Vec::new();
    let mut shard_outputs: Vec<Value> = Vec::new();

    for shard in &shards {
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
        "batch_id": req.batch_id,
        "expected_input_digest": expected_input_digest,
        "observed_input_digest": req.observed_input_digest.trim(),
        "manifest_digest_verified": manifest_digest_verified,
        "omitted_keys": omitted_keys,
        "duplicate_keys": duplicate_keys,
        "stale_generation_rejections": stale_generation_rejections,
        "passed": passed,
        "shard_outputs": shard_outputs,
    });
    let receipt_digest = sha256_hex(&canonical_json_bytes(&canonical_payload));
    let aggregation_id = Id::new().to_string();
    let now = now_millis()?;

    tx.execute(
        "INSERT INTO batch_aggregations (
            project_id, aggregation_id, batch_id, manifest_digest_verified,
            observed_input_digest, omitted_keys_json, duplicate_keys_json,
            stale_generation_rejections_json, passed, receipt_digest,
            verified_by_actor_id, created_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            req.project_id,
            aggregation_id,
            req.batch_id,
            i32::from(manifest_digest_verified),
            req.observed_input_digest.trim(),
            serde_json::to_string(&omitted_keys).map_err(|e| Error::Storage(e.to_string()))?,
            serde_json::to_string(&duplicate_keys).map_err(|e| Error::Storage(e.to_string()))?,
            serde_json::to_string(&stale_generation_rejections)
                .map_err(|e| Error::Storage(e.to_string()))?,
            i32::from(passed),
            receipt_digest,
            req.verified_by_actor_id.trim(),
            now,
        ],
    )
    .map_err(db_error)?;

    if passed {
        tx.execute(
            "UPDATE batch_manifests
             SET state='verified', manifest_version=manifest_version+1, updated_at=?3
             WHERE project_id=?1 AND batch_id=?2",
            params![req.project_id, req.batch_id, now],
        )
        .map_err(db_error)?;
    }

    tx.commit().map_err(db_error)?;
    Ok(BatchAggregationReceipt {
        aggregation_id,
        batch_id: req.batch_id.clone(),
        manifest_digest_verified,
        observed_input_digest: req.observed_input_digest.trim().to_owned(),
        omitted_keys,
        duplicate_keys,
        stale_generation_rejections,
        passed,
        receipt_digest,
        verified_by_actor_id: req.verified_by_actor_id.trim().to_owned(),
    })
}

fn require_batch_verified_conn(
    conn: &Connection,
    project_id: &str,
    parent_work_id: &str,
) -> Result<Vec<BatchAggregationReceipt>> {
    let mut stmt = conn
        .prepare(
            "SELECT batch_id, state FROM batch_manifests
             WHERE project_id=?1 AND parent_work_id=?2
             ORDER BY created_at ASC, batch_id ASC",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map(params![project_id, parent_work_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?;
    let mut batches = Vec::new();
    for row in rows {
        batches.push(row.map_err(db_error)?);
    }
    if batches.is_empty() {
        return Ok(Vec::new());
    }

    let mut receipts = Vec::with_capacity(batches.len());
    for (batch_id, state_raw) in batches {
        if BatchState::parse(&state_raw)? != BatchState::Verified {
            return Err(Error::RuleViolation(format!(
                "batch '{batch_id}' is not verified; parent work '{parent_work_id}' cannot complete"
            )));
        }
        let receipt = conn
            .query_row(
                "SELECT aggregation_id, batch_id, manifest_digest_verified, observed_input_digest,
                        omitted_keys_json, duplicate_keys_json, stale_generation_rejections_json,
                        passed, receipt_digest, verified_by_actor_id
                 FROM batch_aggregations
                 WHERE project_id=?1 AND batch_id=?2
                 ORDER BY rowid DESC
                 LIMIT 1",
                params![project_id, batch_id],
                aggregation_from_row,
            )
            .optional()
            .map_err(db_error)?
            .transpose()?
            .ok_or_else(|| {
                Error::RuleViolation(format!(
                    "batch '{batch_id}' has no passing aggregation receipt"
                ))
            })?;
        if !receipt.passed
            || !receipt.manifest_digest_verified
            || !receipt.omitted_keys.is_empty()
            || !receipt.duplicate_keys.is_empty()
            || !receipt.stale_generation_rejections.is_empty()
        {
            return Err(Error::RuleViolation(format!(
                "batch '{batch_id}' latest aggregation receipt failed verification"
            )));
        }
        receipts.push(receipt);
    }
    Ok(receipts)
}

fn freeze_batch_conn(conn: &mut Connection, project_id: &str, batch_id: &str) -> Result<()> {
    let now = now_millis()?;
    let updated = conn
        .execute(
            "UPDATE batch_manifests
             SET state='frozen', manifest_version=manifest_version+1, updated_at=?3
             WHERE project_id=?1 AND batch_id=?2 AND state='open'",
            params![project_id, batch_id, now],
        )
        .map_err(db_error)?;
    if updated != 1 {
        return Err(Error::InvalidTransition(
            "only an open batch can be frozen".into(),
        ));
    }
    Ok(())
}

fn get_batch_conn(
    conn: &Connection,
    project_id: &str,
    batch_id: &str,
) -> Result<Option<BatchManifestRecord>> {
    let row: Option<(
        String,
        String,
        String,
        String,
        String,
        String,
        i32,
        String,
        String,
        i64,
        String,
    )> = conn
        .query_row(
            "SELECT project_id, batch_id, parent_work_id, input_keys_json, input_manifest_digest,
                    shard_boundaries_json, concurrency_cap, stop_condition_json, state,
                    manifest_version, created_by_actor_id
             FROM batch_manifests WHERE project_id=?1 AND batch_id=?2",
            params![project_id, batch_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )
        .optional()
        .map_err(db_error)?;
    let Some((
        project_id,
        batch_id,
        parent_work_id,
        input_keys_raw,
        input_manifest_digest,
        boundaries_raw,
        concurrency_cap,
        stop_raw,
        state_raw,
        manifest_version,
        created_by_actor_id,
    )) = row
    else {
        return Ok(None);
    };

    let mut stmt = conn
        .prepare(
            "SELECT batch_id, shard_id, shard_index, input_keys_json, shard_input_digest,
                    writer_generation, active_actor_id, active_client_id, active_session_id,
                    state, output_digest, output_keys_json, result_generation, failure_reason
             FROM batch_shards WHERE project_id=?1 AND batch_id=?2 ORDER BY shard_index ASC",
        )
        .map_err(db_error)?;
    let shard_rows = stmt
        .query_map(params![project_id, batch_id], shard_from_row)
        .map_err(db_error)?;
    let mut shards = Vec::new();
    for s in shard_rows {
        shards.push(s.map_err(db_error)??);
    }

    Ok(Some(BatchManifestRecord {
        project_id,
        batch_id,
        parent_work_id,
        input_keys: serde_json::from_str(&input_keys_raw)
            .map_err(|e| Error::Storage(e.to_string()))?,
        input_manifest_digest,
        shard_boundaries: serde_json::from_str(&boundaries_raw)
            .map_err(|e| Error::Storage(e.to_string()))?,
        concurrency_cap,
        stop_condition: serde_json::from_str(&stop_raw)
            .map_err(|e| Error::Storage(e.to_string()))?,
        state: BatchState::parse(&state_raw)?,
        manifest_version,
        created_by_actor_id,
        shards,
    }))
}

fn shard_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<BatchShardRecord>> {
    let batch_id: String = row.get(0)?;
    let shard_id: String = row.get(1)?;
    let shard_index: i32 = row.get(2)?;
    let input_keys_raw: String = row.get(3)?;
    let shard_input_digest: String = row.get(4)?;
    let writer_generation: i64 = row.get(5)?;
    let active_actor_id: Option<String> = row.get(6)?;
    let active_client_id: Option<String> = row.get(7)?;
    let active_session_id: Option<String> = row.get(8)?;
    let state_raw: String = row.get(9)?;
    let output_digest: Option<String> = row.get(10)?;
    let output_keys_raw: Option<String> = row.get(11)?;
    let result_generation: Option<i64> = row.get(12)?;
    let failure_reason: Option<String> = row.get(13)?;

    let parsed = (|| -> Result<BatchShardRecord> {
        let input_keys: Vec<String> = serde_json::from_str(&input_keys_raw)
            .map_err(|e| Error::Storage(format!("invalid input_keys_json: {e}")))?;
        let output_keys: Option<Vec<String>> = output_keys_raw
            .map(|raw| serde_json::from_str(&raw))
            .transpose()
            .map_err(|e| Error::Storage(format!("invalid output_keys_json: {e}")))?;
        Ok(BatchShardRecord {
            batch_id,
            shard_id,
            shard_index,
            input_keys,
            shard_input_digest,
            writer_generation,
            active_actor_id,
            active_client_id,
            active_session_id,
            state: ShardState::parse(&state_raw)?,
            output_digest,
            output_keys,
            result_generation,
            failure_reason,
        })
    })();
    Ok(parsed)
}

fn aggregation_from_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<BatchAggregationReceipt>> {
    let aggregation_id: String = row.get(0)?;
    let batch_id: String = row.get(1)?;
    let manifest_digest_verified: i32 = row.get(2)?;
    let observed_input_digest: String = row.get(3)?;
    let omitted_raw: String = row.get(4)?;
    let duplicate_raw: String = row.get(5)?;
    let stale_raw: String = row.get(6)?;
    let passed: i32 = row.get(7)?;
    let receipt_digest: String = row.get(8)?;
    let verified_by_actor_id: String = row.get(9)?;

    let parsed = (|| -> Result<BatchAggregationReceipt> {
        Ok(BatchAggregationReceipt {
            aggregation_id,
            batch_id,
            manifest_digest_verified: manifest_digest_verified != 0,
            observed_input_digest,
            omitted_keys: serde_json::from_str(&omitted_raw)
                .map_err(|e| Error::Storage(e.to_string()))?,
            duplicate_keys: serde_json::from_str(&duplicate_raw)
                .map_err(|e| Error::Storage(e.to_string()))?,
            stale_generation_rejections: serde_json::from_str(&stale_raw)
                .map_err(|e| Error::Storage(e.to_string()))?,
            passed: passed != 0,
            receipt_digest,
            verified_by_actor_id,
        })
    })();
    Ok(parsed)
}

fn canonicalize_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = serde_json::Map::new();
            let ordered: BTreeMap<&str, &Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            for (k, v) in ordered {
                sorted.insert(k.to_owned(), canonicalize_value(v));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_value).collect()),
        other => other.clone(),
    }
}

fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(&canonicalize_value(value)).expect("canonical JSON serialization")
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
