//! Atomic Strategy A initial Personal -> Team project bootstrap.
//!
//! Populates a freshly created (empty) Team project from Personal AWR goals and
//! work items in a single transaction:
//! - Unfinished Personal tasks (`draft`/`planned`/`ready`/`claimed`/`in_progress`/
//!   `blocked`/`unknown`) become clean Team definitions (`enabled` or `draft`) with
//!   dependencies on already-completed Personal tasks resolved out of live gates.
//! - Completed Personal tasks (`done`/`completed`) become read-only historical
//!   baseline records (`definition_state = 'archived'`) without Team completion
//!   receipts, leases, or claim authority.
//! - Cancelled Personal tasks become `definition_state = 'cancelled'`.
//! - When executed by a human actor, all bootstrapped tasks default their owner
//!   to that actor (`personal_mode_default = TRUE`, never overwriting existing owners).
//! - Fail-closed: refused if the project already has active `work_contracts`,
//!   unless replaying the exact same `(request_id, payload_digest)`.

use std::path::{Path, PathBuf};

use awr_core::{WORKSTREAM_CATALOG_VERSION, Workstream, WorkstreamCatalog, WorkstreamState};
pub use awr_source::{
    BootstrapGoalSpec, BootstrapWorkSpec, PersonalImportFile, PersonalImportPreview,
    parse_personal_import_bundle,
};
use awr_source::{
    PublishPrepOptions, SoleSourceLocation, prepare_publish_from_ledger_bytes,
    render_bootstrap_workstream_ledger,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    GENERATED, SOURCE_BINDING_FILE, SoleSourceBinding, SoleSourceKind, SourceProjection,
    SourceStore, build_manifest, registered_goal_ledger, sha256_hex, validate_package_with_limits,
};
use crate::error::{PgError, PgResult};
use crate::project_registry::{
    validate_managed_sources_root, validate_path_segment, write_ledger_file_atomic,
};
use crate::tx::{bind_workstream_scope, lock_active_project, new_id};
use crate::workstream_auth::authenticate;

const MAX_REQUEST_ID_LEN: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapProjectRequest {
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default)]
    pub workstream_key: Option<String>,
    #[serde(default)]
    pub source_project_key: Option<String>,
    #[serde(default)]
    pub provenance_sha256: Option<String>,
    #[serde(default)]
    pub goals: Vec<BootstrapGoalSpec>,
    pub works: Vec<BootstrapWorkSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapProjectReceipt {
    pub protocol_version: u32,
    pub request_id: String,
    pub replayed: bool,
    pub snapshot_id: String,
    pub authority_epoch: String,
    pub project_revision: String,
    pub workstream_id: String,
    pub workstream_key: String,
    pub goals_count: usize,
    pub active_works_count: usize,
    pub historical_baseline_count: usize,
    pub cancelled_works_count: usize,
    pub default_owner_person_id: Option<String>,
    pub resolved_historical_dependencies: usize,
    pub manifest_digest: String,
}

impl BootstrapProjectRequest {
    pub fn validate(&self) -> PgResult<()> {
        if self.protocol_version != 1 {
            return Err(PgError::invalid_command_fields());
        }
        let req_id = self.request_id.trim();
        if req_id.is_empty()
            || req_id.len() > MAX_REQUEST_ID_LEN
            || !req_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(PgError::invalid_command_fields());
        }
        if self.works.is_empty() || self.works.len() > 2_000 || self.goals.len() > 500 {
            return Err(PgError::invalid_command_fields());
        }
        if let Some(key) = self.source_project_key.as_deref() {
            if key.len() > 128 || key.chars().any(char::is_control) {
                return Err(PgError::invalid_command_fields());
            }
        }
        if let Some(hash) = self.provenance_sha256.as_deref() {
            if hash.len() > 128 || hash.chars().any(char::is_control) {
                return Err(PgError::invalid_command_fields());
            }
        }
        Ok(())
    }

    pub fn payload_digest(&self) -> PgResult<String> {
        let bytes = serde_json::to_vec(self).map_err(|e| PgError::Protocol(e.to_string()))?;
        Ok(sha256_hex(&bytes))
    }

    /// Pre-flight Strategy A compilation check against a synthetic single-workstream
    /// catalog so callers can fail fast before creating a new project shell.
    pub fn validate_strategy_a_dry_run(&self) -> PgResult<()> {
        self.validate()?;
        let ws_key = self
            .workstream_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("main");
        let ws_id = awr_core::Id::new();
        let catalog = WorkstreamCatalog {
            version: WORKSTREAM_CATALOG_VERSION,
            project_id: "preflight".into(),
            legacy_default: Some(ws_id),
            workstreams: vec![Workstream {
                id: ws_id,
                project_id: "preflight".into(),
                external_key: ws_key.into(),
                title: "Main".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: Vec::new(),
                acceptance_contracts: Vec::new(),
            }],
        };
        render_bootstrap_workstream_ledger(&catalog, Some(ws_key), &self.goals, &self.works)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        Ok(())
    }
}

impl SourceStore {
    /// Atomically populate and activate an initial Team snapshot from Personal AWR
    /// goals and works under Strategy A. Refuses non-empty projects unless replaying
    /// the exact same `(request_id, payload_digest)`.
    pub async fn bootstrap_initial_ledger(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        request: &BootstrapProjectRequest,
        managed_sources_dir: Option<&Path>,
    ) -> PgResult<BootstrapProjectReceipt> {
        request.validate()?;
        let request_id = request.request_id.trim().to_string();
        let payload_digest = request.payload_digest()?;

        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;

        let mut auth = authenticate(&tx, tenant_id, project_id, bearer).await?;
        if !matches!(auth.actor_kind.as_str(), "human" | "system") {
            return Err(PgError::Forbidden);
        }
        crate::delegation_auth::authorize_project_action(
            &tx,
            &mut auth,
            project_id,
            awr_team::Action::AccessManageProject,
        )
        .await?;

        bind_workstream_scope(&tx, tenant_id, project_id).await?;
        lock_active_project(&tx, tenant_id, project_id).await?;

        let project_row = tx
            .query_opt(
                "SELECT active_snapshot_id, authority_epoch, project_revision
                 FROM awr_team.projects
                 WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant_id, &project_id],
            )
            .await?
            .ok_or(PgError::ProjectNotAvailable)?;
        let active_snapshot_id: Option<String> = project_row.get(0);
        let authority_epoch: i64 = project_row.get(1);
        let project_revision: i64 = project_row.get(2);

        let active_snapshot = active_snapshot_id
            .as_deref()
            .ok_or_else(|| PgError::Protocol("project has no active bootstrap snapshot".into()))?;

        let snap_row = tx
            .query_opt(
                "SELECT source_ref_json FROM awr_team.source_snapshots
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant_id, &project_id, &active_snapshot],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("active snapshot record not found".into()))?;
        let prev_source_ref: Value = snap_row.get(0);

        // Idempotent replay check before the empty-project gate.
        if let Some(prev_req_id) = prev_source_ref
            .get("bootstrap_request_id")
            .and_then(Value::as_str)
        {
            if prev_req_id == request_id {
                let prev_digest = prev_source_ref
                    .get("bootstrap_payload_digest")
                    .and_then(Value::as_str);
                if prev_digest != Some(payload_digest.as_str()) {
                    return Err(PgError::IdempotencyConflict);
                }
                let saved = prev_source_ref
                    .get("bootstrap_receipt")
                    .cloned()
                    .ok_or_else(|| PgError::Protocol("stored bootstrap receipt missing".into()))?;
                let mut receipt: BootstrapProjectReceipt =
                    serde_json::from_value(saved).map_err(|e| PgError::Protocol(e.to_string()))?;
                receipt.replayed = true;
                tx.commit().await?;
                return Ok(receipt);
            }
        }

        // Fail-closed: bootstrap only applies to a fresh empty project (0 active contracts).
        let existing_contracts: i64 = tx
            .query_one(
                "SELECT count(*) FROM awr_team.work_contracts
                 WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
                &[&tenant_id, &project_id, &active_snapshot],
            )
            .await?
            .get(0);
        if existing_contracts > 0 {
            return Err(PgError::WritebackRefused(
                "project already has active work contracts; bootstrap is only allowed on an empty initial project"
                    .into(),
            ));
        }

        let catalog_row = tx
            .query_opt(
                "SELECT catalog_json FROM awr_team.workstream_catalogs
                 WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
                &[&tenant_id, &project_id, &active_snapshot],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("active workstream catalog not found".into()))?;
        let catalog_json: Value = catalog_row.get(0);
        let catalog: WorkstreamCatalog = serde_json::from_value(catalog_json)
            .map_err(|e| PgError::Protocol(format!("invalid active workstream catalog: {e}")))?;

        let rendered = render_bootstrap_workstream_ledger(
            &catalog,
            request.workstream_key.as_deref(),
            &request.goals,
            &request.works,
        )
        .map_err(|e| PgError::Protocol(e.to_string()))?;

        // Resolve the authoritative server_directory ledger path if configured.
        let existing_binding: Option<SoleSourceBinding> = prev_source_ref
            .get("sole_source")
            .and_then(|v| serde_json::from_value::<SoleSourceBinding>(v.clone()).ok())
            .filter(|b| b.kind == SoleSourceKind::ServerDirectory);

        let (disk_target, location, content_root): (
            Option<(PathBuf, String)>,
            SoleSourceLocation,
            PathBuf,
        ) = if let Some(binding) = existing_binding {
            let dir = PathBuf::from(&binding.locator);
            validate_managed_sources_root(&dir)?;
            let ledger_rel = binding
                .ledger_relative_path
                .unwrap_or_else(|| "ledger.yaml".into());
            let loc = SoleSourceLocation::server_directory(&dir, &ledger_rel)
                .map_err(|e| PgError::Protocol(e.to_string()))?;
            (Some((dir.clone(), ledger_rel)), loc, dir)
        } else if let Some(root) = managed_sources_dir {
            validate_managed_sources_root(root)?;
            validate_path_segment(tenant_id, "tenant_id")?;
            validate_path_segment(project_id, "project_id")?;
            std::fs::create_dir_all(root).map_err(|e| {
                PgError::Protocol(format!("cannot create managed_sources_dir: {e}"))
            })?;
            let canonical_root = std::fs::canonicalize(root).map_err(|e| {
                PgError::Protocol(format!("cannot canonicalize managed_sources_dir: {e}"))
            })?;
            let dir = canonical_root.join(tenant_id).join(project_id);
            let ledger_rel = "ledger.yaml".to_string();
            let loc = SoleSourceLocation::server_directory(&dir, &ledger_rel)
                .map_err(|e| PgError::Protocol(e.to_string()))?;
            (Some((dir.clone(), ledger_rel)), loc, dir)
        } else {
            let virtual_dir = PathBuf::from("/awr-bootstrap");
            let loc = SoleSourceLocation::server_directory(&virtual_dir, "ledger.yaml")
                .map_err(|e| PgError::Protocol(e.to_string()))?;
            (None, loc, virtual_dir)
        };

        let package = prepare_publish_from_ledger_bytes(
            &location,
            &content_root,
            &rendered.ledger_bytes,
            project_id,
            &PublishPrepOptions::default(),
        )
        .map_err(|e| PgError::Protocol(e.to_string()))?;

        let raw_files: Vec<(String, Vec<u8>)> = package
            .files
            .iter()
            .map(|f| (f.path.clone(), f.bytes.clone()))
            .collect();
        validate_package_with_limits(&raw_files, GENERATED)?;
        super::workstreams::reject_external_graph(&raw_files)?;
        let projection = SourceProjection::parse(&raw_files, project_id)?;

        let manifest = build_manifest(&package.parser_version, &raw_files)?;
        let manifest_bytes = manifest.to_string().into_bytes();
        let manifest_digest = sha256_hex(&manifest_bytes);

        let snapshot_files: Vec<Value> = raw_files
            .iter()
            .map(|(path, bytes)| {
                json!({
                    "path": path,
                    "sha256": sha256_hex(bytes),
                    "bytes": bytes.len() as u64,
                    "text": String::from_utf8_lossy(bytes),
                })
            })
            .collect();
        // Verify the exact same reader used by `goals.list` accepts this snapshot.
        let _ = registered_goal_ledger(&snapshot_files)?;

        let sole_source = raw_files
            .iter()
            .find(|(path, _)| path == SOURCE_BINDING_FILE)
            .and_then(|(_, bytes)| serde_json::from_slice::<SoleSourceBinding>(bytes).ok());

        let snapshot_id = new_id();
        let artifact_id = new_id();
        let next_epoch = authority_epoch + 1;
        let next_revision = project_revision + 1;

        let default_owner = if auth.actor_kind == "human" {
            Some(auth.actor_id.clone())
        } else {
            None
        };

        let receipt = BootstrapProjectReceipt {
            protocol_version: 1,
            request_id: request_id.clone(),
            replayed: false,
            snapshot_id: snapshot_id.clone(),
            authority_epoch: next_epoch.to_string(),
            project_revision: next_revision.to_string(),
            workstream_id: rendered.workstream_id.clone(),
            workstream_key: rendered.workstream_key.clone(),
            goals_count: rendered.goals_count,
            active_works_count: rendered.active_works_count,
            historical_baseline_count: rendered.historical_baseline_count,
            cancelled_works_count: rendered.cancelled_works_count,
            default_owner_person_id: default_owner.clone(),
            resolved_historical_dependencies: rendered.resolved_historical_dependencies,
            manifest_digest: manifest_digest.clone(),
        };

        let source_ref = json!({
            "kind": "personal_project_bootstrap",
            "bootstrap_request_id": request_id,
            "bootstrap_payload_digest": payload_digest,
            "source_project_key": request.source_project_key,
            "provenance_sha256": request.provenance_sha256,
            "bootstrap_receipt": receipt,
            "manifest": manifest,
            "sole_source": sole_source,
            "files": snapshot_files,
        });

        tx.execute(
            "INSERT INTO awr_team.artifacts(
                tenant_id, project_id, id, object_key, sha256, byte_length,
                media_type, state, created_by, content)
             VALUES ($1,$2,$3,$4,$5,$6,'application/json','finalized',$7,$8)",
            &[
                &tenant_id,
                &project_id,
                &artifact_id,
                &format!("snapshots/{snapshot_id}"),
                &manifest_digest,
                &(manifest_bytes.len() as i64),
                &auth.actor_id,
                &manifest_bytes,
            ],
        )
        .await?;

        tx.execute(
            "INSERT INTO awr_team.source_snapshots(
                tenant_id, project_id, id, manifest_digest, source_ref_json,
                artifact_id, parser_version, created_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            &[
                &tenant_id,
                &project_id,
                &snapshot_id,
                &manifest_digest,
                &source_ref,
                &artifact_id,
                &package.parser_version,
                &auth.actor_id,
            ],
        )
        .await?;

        projection
            .install(&tx, tenant_id, project_id, &snapshot_id)
            .await?;

        if let Some(owner_id) = &default_owner {
            tx.execute(
                "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                 SELECT $1, $2, a.id, COALESCE(NULLIF(trim(a.display_name), ''), a.id), 'active'
                 FROM awr_team.actors a
                 WHERE a.tenant_id = $1 AND a.id = $3
                 ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
                &[&tenant_id, &project_id, owner_id],
            )
            .await?;
            for contract in &projection.contracts {
                let work_id = contract.work_id.as_str();
                tx.execute(
                    "INSERT INTO awr_team.task_responsibilities(
                        tenant_id, project_id, work_id, owner_person_id, version, personal_mode_default)
                     VALUES ($1, $2, $3, $4, 1, TRUE)
                     ON CONFLICT (tenant_id, project_id, work_id) DO NOTHING",
                    &[&tenant_id, &project_id, &work_id, owner_id],
                )
                .await?;
            }
        }

        tx.execute(
            "UPDATE awr_team.projects
             SET active_snapshot_id=$1, authority_epoch=$2, project_revision=$3
             WHERE tenant_id=$4 AND id=$5 AND authority_epoch=$6",
            &[
                &snapshot_id,
                &next_epoch,
                &next_revision,
                &tenant_id,
                &project_id,
                &authority_epoch,
            ],
        )
        .await?;

        let event_id = new_id();
        let event_payload = json!({
            "snapshot_id": snapshot_id,
            "previous_snapshot_id": active_snapshot,
            "parser_version": package.parser_version,
            "manifest_digest": manifest_digest,
            "bootstrap_request_id": request_id,
            "active_works_count": rendered.active_works_count,
            "historical_baseline_count": rendered.historical_baseline_count,
            "cancelled_works_count": rendered.cancelled_works_count,
        });
        tx.execute(
            "INSERT INTO awr_team.events(
                tenant_id, project_id, id, project_revision, event_index,
                event_type, actor_id, work_id, payload_json)
             VALUES ($1,$2,$3,$4,0,'source.activated',$5,NULL,$6)",
            &[
                &tenant_id,
                &project_id,
                &event_id,
                &next_revision,
                &auth.actor_id,
                &event_payload,
            ],
        )
        .await?;

        if let Some((dir, ledger_rel)) = disk_target {
            write_ledger_file_atomic(&dir, &ledger_rel, &rendered.ledger_bytes)?;
        }

        tx.commit().await?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_request_validation_enforces_bounds_and_request_id() {
        let valid = BootstrapProjectRequest {
            protocol_version: 1,
            request_id: "bootstrap-abc.123_def".into(),
            workstream_key: Some("main".into()),
            source_project_key: Some("my-local".into()),
            provenance_sha256: Some("a".repeat(64)),
            goals: vec![],
            works: vec![BootstrapWorkSpec {
                key: "W-1".into(),
                title: "First".into(),
                personal_status: "ready".into(),
                acceptance: vec!["ok".into()],
                dependencies: vec![],
                goal_keys: vec![],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
            }],
        };
        assert!(valid.validate().is_ok());

        let mut bad_proto = valid.clone();
        bad_proto.protocol_version = 2;
        assert!(bad_proto.validate().is_err());

        let mut bad_req_id = valid.clone();
        bad_req_id.request_id = "bad id/with spaces".into();
        assert!(bad_req_id.validate().is_err());

        let mut empty_works = valid;
        empty_works.works.clear();
        assert!(empty_works.validate().is_err());
    }
}
