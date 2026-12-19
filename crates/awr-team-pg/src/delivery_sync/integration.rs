//! Version-bound authority for one repository effect, separate from acceptance.
mod content;
mod eligibility;
mod lifecycle;
mod recovery;
pub(super) use content::current_target_contains;

use super::*;
use crate::workstream_auth::{CredentialReference, ReaderAuthority, credential_reference};
use awr_team::{Action, delivery::*};
use serde_json::json;
use tokio_postgres::Transaction;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareDeliveryIntegration {
    pub request_id: String,
    pub read_set: DeliveryReadSet,
    pub connector_id: String,
    pub connector_version: String,
    pub candidate_digest: String,
    pub selection_version: String,
    pub evidence_id: String,
    pub review_round_id: String,
    pub review_decision_id: String,
    pub operation: IntegrationOperation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseDeliveryIntegration {
    pub request_id: String,
    pub read_set: DeliveryReadSet,
    pub integration_id: String,
    pub lease_seconds: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchDeliveryIntegration {
    pub request_id: String,
    pub read_set: DeliveryReadSet,
    pub integration_id: String,
    pub lease_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmDeliveryIntegration {
    pub request_id: String,
    pub read_set: DeliveryReadSet,
    pub integration_id: String,
    pub fact_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectPreparedDeliveryIntegration {
    pub request_id: String,
    pub read_set: DeliveryReadSet,
    pub integration_id: String,
    pub reason: String,
}

/// Public receipts are descriptions. Only the first dispatch contains a permit.
pub struct DeliveryIntegrationDispatch {
    pub receipt: Value,
    pub permit: Option<DeliveryIntegrationPermit>,
}

/// Not cloneable or deserializable: a replay cannot construct another effect.
/// Inspection getters expose the binding, never the original credential reference.
pub struct DeliveryIntegrationPermit {
    candidate: DeliveryCandidate,
    request: IntegrationRequest,
    read_set: DeliveryReadSet,
    connector_id: String,
    connector_version: String,
    eligibility_digest: String,
    scope_paths: Vec<String>,
}

impl DeliveryIntegrationPermit {
    pub fn candidate(&self) -> &DeliveryCandidate {
        &self.candidate
    }
    pub fn request(&self) -> &IntegrationRequest {
        &self.request
    }
    pub fn read_set(&self) -> &DeliveryReadSet {
        &self.read_set
    }
    pub fn connector_id(&self) -> &str {
        &self.connector_id
    }
    pub fn connector_version(&self) -> &str {
        &self.connector_version
    }
    pub fn eligibility_digest(&self) -> &str {
        &self.eligibility_digest
    }
    pub fn scope_paths(&self) -> &[String] {
        &self.scope_paths
    }
}

struct Eligibility {
    candidate: DeliveryCandidate,
    checks: Vec<VerificationRef>,
    binding: Value,
    scope_paths: Vec<String>,
}

pub(super) fn candidate_manifest_paths(candidate: &DeliveryCandidate) -> Vec<String> {
    candidate
        .manifest
        .entries
        .iter()
        .filter_map(|entry| entry.locator.strip_prefix("git-blob:"))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) async fn load_candidate_manifest_paths_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    candidate_digest: &str,
) -> PgResult<Vec<String>> {
    let row = tx
        .query_opt(
            "SELECT body_json FROM awr_team.delivery_candidates
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND binding_digest=$4",
            &[&tenant, &project, &work_id, &candidate_digest],
        )
        .await?;
    let Some(row) = row else {
        return Ok(Vec::new());
    };
    let candidate: DeliveryCandidate =
        serde_json::from_value(row.get(0)).map_err(|_| PgError::SourceDivergence)?;
    Ok(candidate_manifest_paths(&candidate))
}

pub(super) async fn load_contract_resources_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    snapshot_id: &str,
    work_id: &str,
) -> PgResult<(Vec<String>, Vec<awr_team::DeclaredResource>)> {
    let row = tx
        .query_opt(
            "SELECT contract_json FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
               AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &snapshot_id, &work_id],
        )
        .await?;
    let Some(row) = row else {
        return Ok((Vec::new(), Vec::new()));
    };
    let contract: awr_team::WorkContract =
        serde_json::from_value(row.get(0)).map_err(|_| PgError::SourceDivergence)?;
    Ok((contract.scope_paths, contract.logical_resources))
}

pub(super) async fn integration_write_frozen_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    workstream_id: awr_core::Id,
    work_id: &str,
    scope_paths: &[String],
    logical_resources: &[awr_team::DeclaredResource],
    target_resource: Option<&str>,
) -> PgResult<bool> {
    let stream_id_str = workstream_id.to_string();
    let mut ws_owned = vec![stream_id_str];
    if let Ok(ws_meta) = auth.catalog.get(workstream_id) {
        if !ws_meta.external_key.is_empty() && !ws_owned.contains(&ws_meta.external_key) {
            ws_owned.push(ws_meta.external_key.clone());
        }
    } else if let Some(row) = tx
        .query_opt(
            "SELECT external_key FROM awr_team.workstreams
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &workstream_id.to_string()],
        )
        .await?
    {
        let external_key: String = row.get(0);
        if !external_key.is_empty() && !ws_owned.contains(&external_key) {
            ws_owned.push(external_key);
        }
    }
    let ws_targets: Vec<&str> = ws_owned.iter().map(String::as_str).collect();
    let mut resources: Vec<&str> = Vec::new();
    for path in scope_paths {
        if !path.is_empty() {
            resources.push(path.as_str());
        }
    }
    for resource in logical_resources {
        if !resource.key.is_empty() {
            resources.push(resource.key.as_str());
        }
    }
    if let Some(target) = target_resource {
        if !target.is_empty() {
            resources.push(target);
        }
    }
    let blocking = crate::write_freeze::WriteFreezeStore::active_blocking_freezes_for_targets(
        tx,
        tenant,
        project,
        &ws_targets,
        Some(work_id),
        &resources,
    )
    .await?;
    Ok(!blocking.is_empty())
}

pub(super) async fn check_integration_freeze_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    workstream_id: awr_core::Id,
    work_id: &str,
    scope_paths: &[String],
    logical_resources: &[awr_team::DeclaredResource],
    target_resource: Option<&str>,
) -> PgResult<()> {
    if integration_write_frozen_in_tx(
        tx,
        tenant,
        project,
        auth,
        workstream_id,
        work_id,
        scope_paths,
        logical_resources,
        target_resource,
    )
    .await?
    {
        return Err(PgError::ProjectNotAvailable);
    }
    Ok(())
}

fn command(
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
    request_id: &str,
) -> crate::WorkstreamCommand {
    crate::WorkstreamCommand {
        protocol_version: 1,
        request_id: request_id.into(),
        op: "delivery.finalize".into(),
        work_id: set.work_id.clone(),
        workstream_id: set.workstream_id,
        coordinator_epoch: set.coordinator_epoch.clone(),
        expected_project_revision: auth.revision.to_string(),
        expected_authority_version: set.authority_version.clone(),
        expected_ownership_version: set.ownership_version.clone(),
        expected_contract_hash: set.contract_hash.clone(),
        args: json!({}),
    }
}
