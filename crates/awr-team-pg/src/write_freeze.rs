//! Scoped write freeze and re-verified unfreeze governance for Team V1.
//!
//! A write freeze blocks write mutations at `project`, `workstream`, `work`, or
//! `resource` scope while keeping read-only inspection and evidence preservation
//! available. Unfreezing always fails closed unless an explicit verification
//! receipt matches the freeze's recorded `release_condition`.

use crate::error::{PgError, PgResult};
use crate::tx::{bind_workstream_scope, emit_event, new_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::{Row, Transaction};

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

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "project" => Ok(Self::Project),
            "workstream" => Ok(Self::Workstream),
            "work" => Ok(Self::Work),
            "resource" => Ok(Self::Resource),
            other => Err(PgError::Protocol(format!(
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

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "unknown_external_effect" => Ok(Self::UnknownExternalEffect),
            "authority_change" => Ok(Self::AuthorityChange),
            "contract_violation" => Ok(Self::ContractViolation),
            "manual" => Ok(Self::Manual),
            other => Err(PgError::Protocol(format!(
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

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "unfrozen" => Ok(Self::Unfrozen),
            other => Err(PgError::Protocol(format!("unknown freeze status: {other}"))),
        }
    }
}

/// Explicit re-verification receipt required to lift a write freeze or project freeze.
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
    /// Validate that the receipt carries non-empty condition, evidence, and verifier
    /// identity. When `expected_release_condition` is provided, the receipt must
    /// match it exactly (after trimming surrounding whitespace).
    pub fn validate(&self, expected_release_condition: Option<&str>) -> PgResult<()> {
        let verified = self.verified_condition.trim();
        let evidence = self.evidence_ref.trim();
        let actor = self.verified_by_actor_id.trim();
        if verified.is_empty() || evidence.is_empty() || actor.is_empty() {
            return Err(PgError::EvidenceInvalid);
        }
        if let Some(expected) = expected_release_condition {
            if verified != expected.trim() {
                return Err(PgError::EvidenceInvalid);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WriteFreezeRequest {
    pub tenant_id: String,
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
    pub tenant_id: String,
    pub project_id: String,
    pub freeze_id: String,
    pub unfrozen_by_actor_id: String,
    pub verification_receipt: VerificationReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFreezeRecord {
    pub freeze_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub scope_kind: FreezeScopeKind,
    pub target_id: String,
    pub trigger_kind: FreezeTriggerKind,
    pub reason: String,
    pub release_condition: String,
    pub frozen_by_actor_id: String,
    pub frozen_at_unix_ms: i64,
    pub status: FreezeStatus,
    pub unfrozen_at_unix_ms: Option<i64>,
    pub unfrozen_by_actor_id: Option<String>,
    pub verification_receipt: Option<VerificationReceipt>,
    pub version: i64,
}

pub struct WriteFreezeStore {
    pool: crate::PgPool,
}

impl WriteFreezeStore {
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

    /// Create an active scoped write freeze. Requires non-empty `reason` and
    /// `release_condition`.
    pub async fn freeze(&self, req: &WriteFreezeRequest) -> PgResult<WriteFreezeRecord> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        let record = Self::freeze_in_tx(&tx, req).await?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn freeze_in_tx(
        tx: &Transaction<'_>,
        req: &WriteFreezeRequest,
    ) -> PgResult<WriteFreezeRecord> {
        validate_non_empty(&req.tenant_id, "tenant_id")?;
        validate_non_empty(&req.project_id, "project_id")?;
        validate_non_empty(&req.target_id, "target_id")?;
        validate_non_empty(&req.reason, "reason")?;
        validate_non_empty(&req.release_condition, "release_condition")?;
        validate_non_empty(&req.frozen_by_actor_id, "frozen_by_actor_id")?;
        if req.scope_kind == FreezeScopeKind::Project && req.target_id.trim() != req.project_id {
            return Err(PgError::Protocol(
                "project-scope freeze target_id must equal project_id".into(),
            ));
        }

        lock_project(tx, &req.tenant_id, &req.project_id).await?;
        let freeze_id = new_id();
        let row = tx
            .query_one(
                "INSERT INTO awr_team.write_freezes (
                    tenant_id, project_id, freeze_id, scope_kind, target_id, trigger_kind,
                    reason, release_condition, frozen_by_actor_id, status, version
                 ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'active',1)
                 RETURNING tenant_id, project_id, freeze_id, scope_kind, target_id, trigger_kind,
                           reason, release_condition, frozen_by_actor_id,
                           (extract(epoch FROM frozen_at) * 1000)::bigint,
                           status,
                           (extract(epoch FROM unfrozen_at) * 1000)::bigint,
                           unfrozen_by_actor_id, verification_receipt_json, version",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &freeze_id,
                    &req.scope_kind.as_str(),
                    &req.target_id.trim(),
                    &req.trigger_kind.as_str(),
                    &req.reason.trim(),
                    &req.release_condition.trim(),
                    &req.frozen_by_actor_id.trim(),
                ],
            )
            .await?;
        let record = record_from_row(&row)?;
        let work_id = if record.scope_kind == FreezeScopeKind::Work {
            record.target_id.as_str()
        } else {
            ""
        };
        emit_event(
            tx,
            &req.tenant_id,
            &req.project_id,
            req.frozen_by_actor_id.trim(),
            work_id,
            "write_freeze.created",
            json!({
                "freeze_id": record.freeze_id,
                "scope_kind": record.scope_kind.as_str(),
                "target_id": record.target_id,
                "trigger_kind": record.trigger_kind.as_str(),
                "reason": record.reason,
                "release_condition": record.release_condition,
            }),
        )
        .await?;
        Ok(record)
    }

    /// Return `Err(PgError::ProjectNotAvailable)` if any active freeze covers the
    /// project, workstream, work item, or any declared resource. Read-only queries
    /// and evidence preservation never call this gate and remain permitted.
    pub async fn check_write_allowed(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        workstream_id: Option<&str>,
        work_id: Option<&str>,
        resources: &[&str],
    ) -> PgResult<()> {
        let ws_targets: Vec<&str> = workstream_id.into_iter().collect();
        Self::check_write_allowed_for_targets(
            tx,
            tenant_id,
            project_id,
            &ws_targets,
            work_id,
            resources,
        )
        .await
    }

    /// Variant of [`Self::check_write_allowed`] accepting multiple workstream
    /// identifiers (for example both the canonical UUID and the human external key)
    /// so freezes targeting either form block progression writes consistently.
    pub async fn check_write_allowed_for_targets(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        workstream_targets: &[&str],
        work_id: Option<&str>,
        resources: &[&str],
    ) -> PgResult<()> {
        let blocking = Self::active_blocking_freezes_for_targets(
            tx,
            tenant_id,
            project_id,
            workstream_targets,
            work_id,
            resources,
        )
        .await?;
        if !blocking.is_empty() {
            return Err(PgError::ProjectNotAvailable);
        }
        Ok(())
    }

    /// Pool-backed convenience wrapper around [`Self::check_write_allowed`].
    pub async fn check_write_allowed_pool(
        &self,
        tenant_id: &str,
        project_id: &str,
        workstream_id: Option<&str>,
        work_id: Option<&str>,
        resources: &[&str],
    ) -> PgResult<()> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        Self::check_write_allowed(
            &tx,
            tenant_id,
            project_id,
            workstream_id,
            work_id,
            resources,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Inspect which active freezes block a write against the given scopes/resources.
    pub async fn active_blocking_freezes(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        workstream_id: Option<&str>,
        work_id: Option<&str>,
        resources: &[&str],
    ) -> PgResult<Vec<WriteFreezeRecord>> {
        let ws_targets: Vec<&str> = workstream_id.into_iter().collect();
        Self::active_blocking_freezes_for_targets(
            tx,
            tenant_id,
            project_id,
            &ws_targets,
            work_id,
            resources,
        )
        .await
    }

    /// Inspect which active freezes block a write against any of the supplied
    /// workstream targets, work item, or resource paths.
    pub async fn active_blocking_freezes_for_targets(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
        workstream_targets: &[&str],
        work_id: Option<&str>,
        resources: &[&str],
    ) -> PgResult<Vec<WriteFreezeRecord>> {
        let active = Self::list_active_freezes_in_tx(tx, tenant_id, project_id).await?;
        let mut blocking = Vec::new();
        for freeze in active {
            let matches = match freeze.scope_kind {
                FreezeScopeKind::Project => freeze.target_id == project_id,
                FreezeScopeKind::Workstream => {
                    workstream_targets.iter().any(|ws| *ws == freeze.target_id)
                }
                FreezeScopeKind::Work => work_id.is_some_and(|w| w == freeze.target_id),
                FreezeScopeKind::Resource => resources
                    .iter()
                    .any(|res| resource_target_matches(&freeze.target_id, res)),
            };
            if matches {
                blocking.push(freeze);
            }
        }
        Ok(blocking)
    }

    /// Unfreeze an active scoped freeze after verifying that the supplied receipt
    /// satisfies the freeze's recorded `release_condition`.
    pub async fn unfreeze(&self, req: &UnfreezeRequest) -> PgResult<WriteFreezeRecord> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, &req.tenant_id, &req.project_id).await?;
        let record = Self::unfreeze_in_tx(&tx, req).await?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn unfreeze_in_tx(
        tx: &Transaction<'_>,
        req: &UnfreezeRequest,
    ) -> PgResult<WriteFreezeRecord> {
        validate_non_empty(&req.tenant_id, "tenant_id")?;
        validate_non_empty(&req.project_id, "project_id")?;
        validate_non_empty(&req.freeze_id, "freeze_id")?;
        validate_non_empty(&req.unfrozen_by_actor_id, "unfrozen_by_actor_id")?;
        lock_project(tx, &req.tenant_id, &req.project_id).await?;

        let existing = tx
            .query_opt(
                "SELECT status, release_condition, scope_kind, target_id
                 FROM awr_team.write_freezes
                 WHERE tenant_id=$1 AND project_id=$2 AND freeze_id=$3
                 FOR UPDATE",
                &[&req.tenant_id, &req.project_id, &req.freeze_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("write freeze not found".into()))?;

        let status: String = existing.get(0);
        if status != "active" {
            return Err(PgError::PreconditionsChanged);
        }
        let release_condition: String = existing.get(1);
        req.verification_receipt
            .validate(Some(&release_condition))?;

        let receipt_json = serde_json::to_value(&req.verification_receipt)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        let row = tx
            .query_one(
                "UPDATE awr_team.write_freezes
                 SET status='unfrozen',
                     unfrozen_at=clock_timestamp(),
                     unfrozen_by_actor_id=$4,
                     verification_receipt_json=$5,
                     version=version+1
                 WHERE tenant_id=$1 AND project_id=$2 AND freeze_id=$3 AND status='active'
                 RETURNING tenant_id, project_id, freeze_id, scope_kind, target_id, trigger_kind,
                           reason, release_condition, frozen_by_actor_id,
                           (extract(epoch FROM frozen_at) * 1000)::bigint,
                           status,
                           (extract(epoch FROM unfrozen_at) * 1000)::bigint,
                           unfrozen_by_actor_id, verification_receipt_json, version",
                &[
                    &req.tenant_id,
                    &req.project_id,
                    &req.freeze_id,
                    &req.unfrozen_by_actor_id.trim(),
                    &receipt_json,
                ],
            )
            .await?;
        let record = record_from_row(&row)?;
        let work_id = if record.scope_kind == FreezeScopeKind::Work {
            record.target_id.as_str()
        } else {
            ""
        };
        emit_event(
            tx,
            &req.tenant_id,
            &req.project_id,
            req.unfrozen_by_actor_id.trim(),
            work_id,
            "write_freeze.unfrozen",
            json!({
                "freeze_id": record.freeze_id,
                "scope_kind": record.scope_kind.as_str(),
                "target_id": record.target_id,
                "verification_receipt": receipt_json,
            }),
        )
        .await?;
        Ok(record)
    }

    /// List active freezes for the project with their release conditions and triggers.
    pub async fn list_active_freezes(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> PgResult<Vec<WriteFreezeRecord>> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let rows = Self::list_active_freezes_in_tx(&tx, tenant_id, project_id).await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub async fn list_active_freezes_in_tx(
        tx: &Transaction<'_>,
        tenant_id: &str,
        project_id: &str,
    ) -> PgResult<Vec<WriteFreezeRecord>> {
        let rows = tx
            .query(
                "SELECT tenant_id, project_id, freeze_id, scope_kind, target_id, trigger_kind,
                        reason, release_condition, frozen_by_actor_id,
                        (extract(epoch FROM frozen_at) * 1000)::bigint,
                        status,
                        (extract(epoch FROM unfrozen_at) * 1000)::bigint,
                        unfrozen_by_actor_id, verification_receipt_json, version
                 FROM awr_team.write_freezes
                 WHERE tenant_id=$1 AND project_id=$2 AND status='active'
                 ORDER BY frozen_at ASC, freeze_id ASC",
                &[&tenant_id, &project_id],
            )
            .await?;
        rows.iter().map(record_from_row).collect()
    }

    pub async fn get_freeze(
        &self,
        tenant_id: &str,
        project_id: &str,
        freeze_id: &str,
    ) -> PgResult<Option<WriteFreezeRecord>> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT tenant_id, project_id, freeze_id, scope_kind, target_id, trigger_kind,
                        reason, release_condition, frozen_by_actor_id,
                        (extract(epoch FROM frozen_at) * 1000)::bigint,
                        status,
                        (extract(epoch FROM unfrozen_at) * 1000)::bigint,
                        unfrozen_by_actor_id, verification_receipt_json, version
                 FROM awr_team.write_freezes
                 WHERE tenant_id=$1 AND project_id=$2 AND freeze_id=$3",
                &[&tenant_id, &project_id, &freeze_id],
            )
            .await?;
        tx.commit().await?;
        row.as_ref().map(record_from_row).transpose()
    }
}

/// Resource freeze matching: exact match OR directory/path prefix containment
/// (e.g. freezing `src/auth` also blocks writes declaring `src/auth/login.rs`
/// and vice versa).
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

fn validate_non_empty(value: &str, field: &str) -> PgResult<()> {
    if value.trim().is_empty() {
        return Err(PgError::Protocol(format!("{field} must not be empty")));
    }
    Ok(())
}

async fn lock_project(tx: &Transaction<'_>, tenant_id: &str, project_id: &str) -> PgResult<()> {
    tx.query_opt(
        "SELECT id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
        &[&tenant_id, &project_id],
    )
    .await?
    .ok_or(PgError::ProjectNotAvailable)?;
    Ok(())
}

fn record_from_row(row: &Row) -> PgResult<WriteFreezeRecord> {
    let receipt_val: Option<Value> = row.get(13);
    let verification_receipt = receipt_val
        .map(serde_json::from_value::<VerificationReceipt>)
        .transpose()
        .map_err(|e| PgError::Protocol(format!("invalid verification receipt: {e}")))?;
    Ok(WriteFreezeRecord {
        tenant_id: row.get(0),
        project_id: row.get(1),
        freeze_id: row.get(2),
        scope_kind: FreezeScopeKind::parse(row.get::<_, &str>(3))?,
        target_id: row.get(4),
        trigger_kind: FreezeTriggerKind::parse(row.get::<_, &str>(5))?,
        reason: row.get(6),
        release_condition: row.get(7),
        frozen_by_actor_id: row.get(8),
        frozen_at_unix_ms: row.get(9),
        status: FreezeStatus::parse(row.get::<_, &str>(10))?,
        unfrozen_at_unix_ms: row.get(11),
        unfrozen_by_actor_id: row.get(12),
        verification_receipt,
        version: row.get(14),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_matching_handles_exact_and_path_containment_without_sibling_false_positives() {
        assert!(resource_target_matches("src/auth", "src/auth"));
        assert!(resource_target_matches("src/auth", "src/auth/login.rs"));
        assert!(resource_target_matches("src/auth/login.rs", "src/auth"));
        assert!(resource_target_matches("repo:main", "repo:main"));
        assert!(!resource_target_matches("src/auth", "src/authorization"));
        assert!(!resource_target_matches("src/auth", "src/billing/mod.rs"));
        assert!(!resource_target_matches("", "src/auth"));
    }

    #[test]
    fn verification_receipt_requires_matching_condition_and_evidence() {
        let receipt = VerificationReceipt {
            verified_condition: "Reconcile payment webhook #42".into(),
            evidence_ref: "evidence://reconcile-42".into(),
            verified_by_actor_id: "operator-1".into(),
            summary: Some("Confirmed idempotent settlement".into()),
            evidence_digest: None,
        };
        assert!(
            receipt
                .validate(Some("Reconcile payment webhook #42"))
                .is_ok()
        );
        assert!(matches!(
            receipt.validate(Some("Different condition")),
            Err(PgError::EvidenceInvalid)
        ));
        let empty_evidence = VerificationReceipt {
            evidence_ref: "   ".into(),
            ..receipt
        };
        assert!(matches!(
            empty_evidence.validate(Some("Reconcile payment webhook #42")),
            Err(PgError::EvidenceInvalid)
        ));
    }
}
