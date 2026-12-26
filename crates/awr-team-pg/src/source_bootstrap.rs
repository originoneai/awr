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

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use awr_core::{WORKSTREAM_CATALOG_VERSION, Workstream, WorkstreamCatalog, WorkstreamState};
pub use awr_source::{
    BootstrapGoalSpec, BootstrapWorkSpec, BootstrapWorkstreamSpec, PersonalImportFile,
    PersonalImportPreview, PersonalStatusBreakdown, PersonalTeamStatusMapping,
    map_personal_status_for_team, parse_personal_import_bundle,
};
use awr_source::{
    PublishPrepOptions, SoleSourceLocation, prepare_publish_from_ledger_bytes,
    render_bootstrap_workstream_ledger, render_personal_sync_workstream_ledger,
};
use awr_team::{GOVERNANCE_FILE, GovernanceCandidate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    GENERATED, SOURCE_BINDING_FILE, SoleSourceBinding, SoleSourceKind, SourceProjection,
    SourceStore, build_manifest, files_from_ref, registered_goal_ledger, sha256_hex,
    validate_package_with_limits,
};
use crate::error::{PgError, PgResult};
use crate::project_registry::{
    validate_managed_sources_root, validate_path_segment, write_ledger_file_atomic,
};
use crate::tx::{bind_workstream_scope, lock_active_project, new_id};
use crate::workstream_auth::{ReaderAuthority, authenticate_writer};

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
    pub workstreams: Vec<BootstrapWorkstreamSpec>,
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
    #[serde(default)]
    pub workstreams_count: usize,
    pub goals_count: usize,
    pub active_works_count: usize,
    pub historical_baseline_count: usize,
    pub cancelled_works_count: usize,
    pub default_owner_person_id: Option<String>,
    pub resolved_historical_dependencies: usize,
    pub manifest_digest: String,
    #[serde(default)]
    pub status_breakdown: PersonalStatusBreakdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncPersonalRequest {
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default)]
    pub workstream_key: Option<String>,
    #[serde(default)]
    pub source_project_key: Option<String>,
    #[serde(default)]
    pub provenance_sha256: Option<String>,
    #[serde(default)]
    pub workstreams: Vec<BootstrapWorkstreamSpec>,
    #[serde(default)]
    pub goals: Vec<BootstrapGoalSpec>,
    pub works: Vec<BootstrapWorkSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPersonalReceipt {
    pub protocol_version: u32,
    pub request_id: String,
    pub replayed: bool,
    pub snapshot_id: String,
    pub authority_epoch: String,
    pub project_revision: String,
    pub workstream_id: String,
    pub workstream_key: String,
    #[serde(default)]
    pub workstreams_count: usize,
    pub goals_count: usize,
    pub added_works_count: usize,
    pub updated_works_count: usize,
    pub preserved_team_works_count: usize,
    pub status_updated_count: usize,
    pub active_works_count: usize,
    pub historical_baseline_count: usize,
    pub cancelled_works_count: usize,
    pub resolved_historical_dependencies: usize,
    #[serde(default)]
    pub skipped_live_team_works: Vec<String>,
    #[serde(default)]
    pub status_breakdown: PersonalStatusBreakdown,
    pub default_owner_person_id: Option<String>,
    pub manifest_digest: String,
}

impl SyncPersonalRequest {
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
        if self.works.is_empty()
            || self.works.len() > 2_000
            || self.goals.len() > 500
            || self.workstreams.len() > 24
        {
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
        if self.works.is_empty()
            || self.works.len() > 2_000
            || self.goals.len() > 500
            || self.workstreams.len() > 24
        {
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
        let base_catalog = WorkstreamCatalog {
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
        let (catalog, _) = expand_workstream_catalog(&base_catalog, &self.workstreams)?;
        render_bootstrap_workstream_ledger(&catalog, Some(ws_key), &self.goals, &self.works)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        Ok(())
    }
}

fn expand_workstream_catalog(
    base: &WorkstreamCatalog,
    requested: &[BootstrapWorkstreamSpec],
) -> PgResult<(WorkstreamCatalog, Vec<String>)> {
    if requested.is_empty() {
        return Ok((base.clone(), Vec::new()));
    }
    let mut catalog = base.clone();
    let mut existing_keys: BTreeSet<String> = catalog
        .workstreams
        .iter()
        .map(|ws| ws.external_key.to_ascii_lowercase())
        .collect();
    let mut created_ids = Vec::new();
    for spec in requested {
        let key = spec.key.trim();
        let title = spec.title.trim();
        if key.is_empty()
            || key.len() > 64
            || !key.as_bytes()[0].is_ascii_alphanumeric()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(PgError::invalid_command_fields());
        }
        if title.is_empty() || title.len() > 160 || title.chars().any(char::is_control) {
            return Err(PgError::invalid_command_fields());
        }
        if !existing_keys.insert(key.to_ascii_lowercase()) {
            continue;
        }
        let ws_id = awr_core::Id::new();
        created_ids.push(ws_id.to_string());
        catalog.workstreams.push(Workstream {
            id: ws_id,
            project_id: catalog.project_id.clone(),
            external_key: key.to_owned(),
            title: title.to_owned(),
            state: WorkstreamState::Active,
            authority_version: 1,
            goal_keys: spec
                .goal_keys
                .iter()
                .map(|g| g.trim())
                .filter(|g| !g.is_empty() && !g.chars().any(char::is_control))
                .map(ToOwned::to_owned)
                .collect(),
            acceptance_contracts: Vec::new(),
        });
    }
    Ok((catalog, created_ids))
}

async fn inherit_workstream_grants(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    source_workstream_id: &str,
    new_workstream_ids: &[String],
) -> PgResult<()> {
    for ws_id in new_workstream_ids {
        tx.execute(
            "INSERT INTO awr_team.workstream_grants(
                tenant_id, project_id, actor_id, client_id, workstream_id,
                authority_version, can_read, can_write, can_manage,
                can_attest_execution, can_reconcile_execution
             )
             SELECT tenant_id, project_id, actor_id, client_id, $4,
                    1, can_read, can_write, can_manage,
                    can_attest_execution, can_reconcile_execution
             FROM awr_team.workstream_grants
             WHERE tenant_id=$1 AND project_id=$2 AND workstream_id=$3
             ON CONFLICT DO NOTHING",
            &[&tenant_id, &project_id, &source_workstream_id, ws_id],
        )
        .await?;
    }
    Ok(())
}

async fn personal_writer(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    bearer: &str,
) -> PgResult<ReaderAuthority> {
    bind_workstream_scope(tx, tenant_id, project_id).await?;
    // Projection installation updates the mode row. Lock it before the project
    // so concurrent writers cannot deadlock upgrading a shared admission lock.
    tx.query_opt(
        "SELECT enabled FROM awr_team.workstream_modes
         WHERE tenant_id=$1 AND project_id=$2 FOR UPDATE",
        &[&tenant_id, &project_id],
    )
    .await?
    .ok_or(PgError::Forbidden)?;
    let mut auth = authenticate_writer(tx, tenant_id, project_id, bearer).await?;
    if !matches!(auth.actor_kind.as_str(), "human" | "system") {
        return Err(PgError::Forbidden);
    }
    crate::delegation_auth::authorize_project_action(
        tx,
        &mut auth,
        project_id,
        awr_team::Action::AccessManageProject,
    )
    .await?;
    lock_active_project(tx, tenant_id, project_id).await?;
    Ok(auth)
}

// Called under the project writer lock. The activation event and snapshot are
// committed together. Use the first activation even if older servers accepted
// the same request again after another sync. Only fetch that snapshot's receipt.
async fn personal_replay<T: serde::de::DeserializeOwned>(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    operation: &str,
    request_id: &str,
    payload_digest: &str,
) -> PgResult<Option<T>> {
    let Some(row) = tx
        .query_opt(
            "SELECT s.source_ref_json->>($3::text || '_payload_digest'),
                    s.source_ref_json->($3::text || '_receipt'),
                    s.id, e.project_revision::text
             FROM (
                 SELECT project_revision, payload_json->>'snapshot_id' AS snapshot_id
                 FROM awr_team.events
                 WHERE tenant_id=$1 AND project_id=$2 AND event_type='source.activated'
                   AND payload_json->>($3::text || '_request_id')=$4
                 ORDER BY project_revision, event_index LIMIT 1
             ) e
             LEFT JOIN awr_team.source_snapshots s
               ON s.tenant_id=$1 AND s.project_id=$2 AND s.id=e.snapshot_id
              AND s.source_ref_json->>($3::text || '_request_id')=$4",
            &[&tenant_id, &project_id, &operation, &request_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let saved = row
        .get::<_, Option<Value>>(1)
        .ok_or_else(|| PgError::Protocol(format!("stored {operation} receipt missing")))?;
    if row.get::<_, Option<String>>(0).as_deref() != Some(payload_digest) {
        return Err(PgError::IdempotencyConflict);
    }
    if saved["request_id"] != request_id
        || saved["snapshot_id"] != row.get::<_, &str>(2)
        || saved["project_revision"] != row.get::<_, &str>(3)
    {
        return Err(PgError::SourceDivergence);
    }
    serde_json::from_value(saved)
        .map(Some)
        .map_err(|e| PgError::Protocol(e.to_string()))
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

        let auth = personal_writer(&tx, tenant_id, project_id, bearer).await?;

        if let Some(mut receipt) = personal_replay::<BootstrapProjectReceipt>(
            &tx,
            tenant_id,
            project_id,
            "bootstrap",
            &request_id,
            &payload_digest,
        )
        .await?
        {
            receipt.replayed = true;
            tx.commit().await?;
            return Ok(receipt);
        }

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
        let base_catalog: WorkstreamCatalog = serde_json::from_value(catalog_json)
            .map_err(|e| PgError::Protocol(format!("invalid active workstream catalog: {e}")))?;
        let base_default_ws_id = base_catalog
            .legacy_default
            .or_else(|| base_catalog.workstreams.first().map(|w| w.id))
            .map(|id| id.to_string())
            .ok_or_else(|| PgError::Protocol("active workstream catalog has no default".into()))?;
        let (catalog, created_ws_ids) =
            expand_workstream_catalog(&base_catalog, &request.workstreams)?;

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
            workstreams_count: catalog.workstreams.len(),
            goals_count: rendered.goals_count,
            active_works_count: rendered.active_works_count,
            historical_baseline_count: rendered.historical_baseline_count,
            cancelled_works_count: rendered.cancelled_works_count,
            default_owner_person_id: default_owner.clone(),
            resolved_historical_dependencies: rendered.resolved_historical_dependencies,
            manifest_digest: manifest_digest.clone(),
            status_breakdown: rendered.status_breakdown.clone(),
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
        inherit_workstream_grants(
            &tx,
            tenant_id,
            project_id,
            &base_default_ws_id,
            &created_ws_ids,
        )
        .await?;

        // Seed truthful initial Team runtime states (`planned`/`ready`/`in_progress`/`blocked`)
        // from Personal status without forging active claims, sessions, or completion receipts.
        for work in &request.works {
            let work_id = work.key.trim();
            if let Some(runtime_state) =
                map_personal_status_for_team(&work.personal_status).runtime_state
            {
                tx.execute(
                    "INSERT INTO awr_team.work_runtime(
                        tenant_id, project_id, scope_id, work_id, state, work_version, last_fence)
                     VALUES ($1, $2, 'main', $3, $4, 0, 0)
                     ON CONFLICT (tenant_id, project_id, scope_id, work_id) DO NOTHING",
                    &[&tenant_id, &project_id, &work_id, &runtime_state],
                )
                .await?;
            }
        }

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
            "status_breakdown": rendered.status_breakdown,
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

    /// Atomically synchronize a Personal AWR bundle onto an existing Team project,
    /// updating work definitions and non-live work statuses while strictly protecting
    /// Team-only tasks and any task with live Team claims, active sessions, unsettled
    /// executions, recovery guards, selected completion receipts, or open/approved
    /// Team review rounds.
    pub async fn sync_personal_ledger(
        &self,
        tenant_id: &str,
        project_id: &str,
        bearer: &str,
        request: &SyncPersonalRequest,
        managed_sources_dir: Option<&Path>,
    ) -> PgResult<SyncPersonalReceipt> {
        request.validate()?;
        let request_id = request.request_id.trim().to_string();
        let payload_digest = request.payload_digest()?;

        let mut client = self.connect().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;

        let auth = personal_writer(&tx, tenant_id, project_id, bearer).await?;

        if let Some(mut receipt) = personal_replay::<SyncPersonalReceipt>(
            &tx,
            tenant_id,
            project_id,
            "sync",
            &request_id,
            &payload_digest,
        )
        .await?
        {
            receipt.replayed = true;
            tx.commit().await?;
            return Ok(receipt);
        }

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
            .ok_or_else(|| PgError::Protocol("project has no active snapshot".into()))?;

        let snap_row = tx
            .query_opt(
                "SELECT source_ref_json FROM awr_team.source_snapshots
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant_id, &project_id, &active_snapshot],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("active snapshot record not found".into()))?;
        let prev_source_ref: Value = snap_row.get(0);

        let catalog_row = tx
            .query_opt(
                "SELECT catalog_json FROM awr_team.workstream_catalogs
                 WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
                &[&tenant_id, &project_id, &active_snapshot],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("active workstream catalog not found".into()))?;
        let catalog_json: Value = catalog_row.get(0);
        let base_catalog: WorkstreamCatalog = serde_json::from_value(catalog_json)
            .map_err(|e| PgError::Protocol(format!("invalid active workstream catalog: {e}")))?;
        let base_default_ws_id = base_catalog
            .legacy_default
            .or_else(|| base_catalog.workstreams.first().map(|w| w.id))
            .map(|id| id.to_string())
            .ok_or_else(|| PgError::Protocol("active workstream catalog has no default".into()))?;
        let (catalog, created_ws_ids) =
            expand_workstream_catalog(&base_catalog, &request.workstreams)?;

        let ws_key_by_id: BTreeMap<String, String> = catalog
            .workstreams
            .iter()
            .map(|ws| (ws.id.to_string(), ws.external_key.clone()))
            .collect();

        // Extract previous ledger.yaml and optional governance.json from active snapshot.
        let prev_files = files_from_ref(&prev_source_ref).unwrap_or_default();
        let prev_ledger_path = prev_files
            .iter()
            .find(|(path, _)| path == SOURCE_BINDING_FILE)
            .and_then(|(_, bytes)| serde_json::from_slice::<SoleSourceBinding>(bytes).ok())
            .and_then(|binding| binding.ledger_relative_path)
            .unwrap_or_else(|| "ledger.yaml".to_string());
        let prev_ledger_bytes = prev_files
            .iter()
            .find(|(path, _)| path == &prev_ledger_path)
            .map(|(_, bytes)| bytes.as_slice());
        let prev_governance: Option<GovernanceCandidate> = prev_files
            .iter()
            .find(|(path, _)| path == GOVERNANCE_FILE)
            .map(|(_, bytes)| {
                serde_json::from_slice::<GovernanceCandidate>(bytes)
                    .map_err(|e| PgError::Protocol(format!("invalid stored governance.json: {e}")))
            })
            .transpose()?;

        // Load persistent workstream ownership to preserve existing assignments.
        let ownership_rows = tx
            .query(
                "SELECT work_id, workstream_id FROM awr_team.workstream_ownership
                 WHERE tenant_id=$1 AND project_id=$2",
                &[&tenant_id, &project_id],
            )
            .await?;
        let mut existing_workstreams: BTreeMap<String, String> = BTreeMap::new();
        for row in ownership_rows {
            let work_id: String = row.get(0);
            let ws_id: String = row.get(1);
            if let Some(ws_key) = ws_key_by_id.get(&ws_id) {
                existing_workstreams.insert(work_id, ws_key.clone());
            }
        }

        // Load current contracts and runtime state for status-diff tracking and fallback reconstruction.
        let contract_rows = tx
            .query(
                "SELECT c.work_id, c.title, c.definition_state, c.contract_json, o.workstream_id,
                        r.state, r.work_version, r.last_fence
                 FROM awr_team.work_contracts c
                 JOIN awr_team.workstream_snapshot_ownership o
                   USING(tenant_id, project_id, snapshot_id, scope_id, work_id)
                 LEFT JOIN awr_team.work_runtime r
                   ON r.tenant_id=c.tenant_id AND r.project_id=c.project_id
                  AND r.scope_id=c.scope_id AND r.work_id=c.work_id
                 WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND c.scope_id='main'
                 ORDER BY c.work_id",
                &[&tenant_id, &project_id, &active_snapshot],
            )
            .await?;

        let mut prior_states: BTreeMap<String, (String, Option<String>, Option<(i64, i64)>)> =
            BTreeMap::new();
        let mut fallback_works: Vec<Value> = Vec::new();
        for row in contract_rows {
            let work_id: String = row.get(0);
            let title: String = row.get(1);
            let def_state: String = row.get(2);
            let contract_json: Value = row.get(3);
            let ws_id: String = row.get(4);
            let rt_state: Option<String> = row.get(5);
            let rt_version: Option<i64> = row.get(6);
            let rt_fence: Option<i64> = row.get(7);
            let ws_key = ws_key_by_id
                .get(&ws_id)
                .cloned()
                .unwrap_or_else(|| "main".to_string());
            existing_workstreams
                .entry(work_id.clone())
                .or_insert_with(|| ws_key.clone());
            let rt_meta = match (rt_version, rt_fence) {
                (Some(v), Some(f)) => Some((v, f)),
                _ => None,
            };
            prior_states.insert(work_id.clone(), (def_state.clone(), rt_state, rt_meta));

            let mut item = serde_json::Map::new();
            item.insert("id".into(), Value::String(work_id));
            item.insert("title".into(), Value::String(title));
            item.insert("workstream".into(), Value::String(ws_key));
            item.insert("definition_state".into(), Value::String(def_state));
            if let Some(acc) = contract_json.get("acceptance").and_then(Value::as_array) {
                item.insert("acceptance".into(), Value::Array(acc.clone()));
            }
            if let Some(rules) = contract_json.get("hard_rules").and_then(Value::as_array) {
                item.insert("hard_rules".into(), Value::Array(rules.clone()));
            }
            if let Some(deps) = contract_json
                .get("required_dependencies")
                .and_then(Value::as_array)
            {
                if !deps.is_empty() {
                    item.insert("depends_on".into(), Value::Array(deps.clone()));
                }
            }
            if let Some(goals) = contract_json.get("goals").and_then(Value::as_array) {
                if !goals.is_empty() {
                    item.insert("goals".into(), Value::Array(goals.clone()));
                }
            }
            if let Some(paths) = contract_json.get("scope_paths").and_then(Value::as_array) {
                if !paths.is_empty() {
                    item.insert("paths".into(), Value::Array(paths.clone()));
                }
            }
            fallback_works.push(Value::Object(item));
        }

        let mut fallback_goals: BTreeMap<String, Value> = BTreeMap::new();
        if let Some(prev_file_vals) = prev_source_ref.get("files").and_then(Value::as_array) {
            if let Ok(goals) = registered_goal_ledger(prev_file_vals) {
                for g in goals {
                    let key = g.meta.external_key.trim().to_string();
                    if !key.is_empty() {
                        fallback_goals.insert(
                            key,
                            json!({
                                "title": g.title,
                                "status": g.status,
                                "acceptance": g.success_criteria,
                            }),
                        );
                    }
                }
            }
        }

        // Identify all works with live Team execution, completion receipts, or review rounds.
        let protected_rows = tx
            .query(
                "SELECT work_id FROM awr_team.claims
                  WHERE tenant_id=$1 AND project_id=$2 AND state='active'
                 UNION
                 SELECT work_id FROM awr_team.sessions
                  WHERE tenant_id=$1 AND project_id=$2 AND state='active'
                 UNION
                 SELECT work_id FROM awr_team.work_runtime
                  WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main'
                    AND (selected_completion_id IS NOT NULL OR recovery_blocked = TRUE)
                 UNION
                 SELECT work_id FROM awr_team.review_rounds
                  WHERE tenant_id=$1 AND project_id=$2 AND state IN ('open', 'approved')
                 UNION
                 SELECT work_id FROM awr_team.executions
                  WHERE tenant_id=$1 AND project_id=$2
                    AND state NOT IN ('succeeded', 'failed', 'cancelled')",
                &[&tenant_id, &project_id],
            )
            .await?;
        let live_protected_work_ids: BTreeSet<String> = protected_rows
            .into_iter()
            .map(|row| row.get::<_, String>(0))
            .collect();

        let rendered = render_personal_sync_workstream_ledger(
            &catalog,
            request.workstream_key.as_deref(),
            prev_ledger_bytes,
            &existing_workstreams,
            &fallback_works,
            &fallback_goals,
            &live_protected_work_ids,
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

        let prep_options = PublishPrepOptions {
            governance: prev_governance,
            ..PublishPrepOptions::default()
        };
        let package = prepare_publish_from_ledger_bytes(
            &location,
            &content_root,
            &rendered.ledger_bytes,
            project_id,
            &prep_options,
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
        projection
            .validate_structure(&tx, tenant_id, project_id, Some(active_snapshot))
            .await?;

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

        // Compute status_updated_count ahead of storing the receipt in source_ref_json.
        let mut status_updated_count = 0usize;
        for target in &rendered.runtime_targets {
            let changed = match prior_states.get(&target.work_id) {
                None => true,
                Some((prev_def, prev_rt, _)) => {
                    prev_def != target.definition_state
                        || prev_rt.as_deref() != target.runtime_state
                }
            };
            if changed {
                status_updated_count += 1;
            }
        }

        let receipt = SyncPersonalReceipt {
            protocol_version: 1,
            request_id: request_id.clone(),
            replayed: false,
            snapshot_id: snapshot_id.clone(),
            authority_epoch: next_epoch.to_string(),
            project_revision: next_revision.to_string(),
            workstream_id: rendered.workstream_id.clone(),
            workstream_key: rendered.workstream_key.clone(),
            workstreams_count: catalog.workstreams.len(),
            goals_count: rendered.goals_count,
            added_works_count: rendered.added_works_count,
            updated_works_count: rendered.updated_works_count,
            preserved_team_works_count: rendered.preserved_team_works_count,
            status_updated_count,
            active_works_count: rendered.active_works_count,
            historical_baseline_count: rendered.historical_baseline_count,
            cancelled_works_count: rendered.cancelled_works_count,
            resolved_historical_dependencies: rendered.resolved_historical_dependencies,
            skipped_live_team_works: rendered.skipped_live_team_works.clone(),
            status_breakdown: rendered.status_breakdown.clone(),
            default_owner_person_id: default_owner.clone(),
            manifest_digest: manifest_digest.clone(),
        };

        let source_ref = json!({
            "kind": "personal_project_sync",
            "sync_request_id": request_id,
            "sync_payload_digest": payload_digest,
            "source_project_key": request.source_project_key,
            "provenance_sha256": request.provenance_sha256,
            "sync_receipt": receipt,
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
        inherit_workstream_grants(
            &tx,
            tenant_id,
            project_id,
            &base_default_ws_id,
            &created_ws_ids,
        )
        .await?;

        // Synchronize work_runtime states for all non-live Personal works.
        for target in &rendered.runtime_targets {
            let work_id = target.work_id.as_str();
            if let Some(next_runtime) = target.runtime_state {
                tx.execute(
                    "INSERT INTO awr_team.work_runtime(
                        tenant_id, project_id, scope_id, work_id, state, work_version, last_fence)
                     VALUES ($1, $2, 'main', $3, $4, 0, 0)
                     ON CONFLICT (tenant_id, project_id, scope_id, work_id)
                     DO UPDATE SET state = EXCLUDED.state
                     WHERE awr_team.work_runtime.selected_completion_id IS NULL
                       AND awr_team.work_runtime.recovery_blocked = FALSE",
                    &[&tenant_id, &project_id, &work_id, &next_runtime],
                )
                .await?;
            } else if let Some((_, Some(_), rt_meta)) = prior_states.get(work_id) {
                let untouched_seed = matches!(rt_meta, Some((0, 0)));
                if untouched_seed {
                    tx.execute(
                        "DELETE FROM awr_team.work_runtime
                         WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
                           AND work_version=0 AND last_fence=0
                           AND selected_completion_id IS NULL AND recovery_blocked=FALSE",
                        &[&tenant_id, &project_id, &work_id],
                    )
                    .await?;
                } else {
                    let inactive_state = match target.definition_state {
                        "archived" => "archived",
                        "cancelled" => "cancelled",
                        _ => "planned",
                    };
                    tx.execute(
                        "UPDATE awr_team.work_runtime
                         SET state=$4
                         WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
                           AND selected_completion_id IS NULL AND recovery_blocked=FALSE",
                        &[&tenant_id, &project_id, &work_id, &inactive_state],
                    )
                    .await?;
                }
            }
        }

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
            for target in &rendered.runtime_targets {
                let work_id = target.work_id.as_str();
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
            "kind": "personal_project_sync",
            "snapshot_id": snapshot_id,
            "previous_snapshot_id": active_snapshot,
            "parser_version": package.parser_version,
            "manifest_digest": manifest_digest,
            "sync_request_id": request_id,
            "added_works_count": rendered.added_works_count,
            "updated_works_count": rendered.updated_works_count,
            "preserved_team_works_count": rendered.preserved_team_works_count,
            "status_updated_count": status_updated_count,
            "skipped_live_team_works": rendered.skipped_live_team_works,
            "status_breakdown": rendered.status_breakdown,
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
            workstreams: vec![],
            goals: vec![],
            works: vec![BootstrapWorkSpec {
                key: "W-1".into(),
                title: "First".into(),
                personal_status: "ready".into(),
                workstream_key: None,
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

    #[test]
    fn sync_personal_request_validation_matches_bounds_and_digest() {
        let valid = SyncPersonalRequest {
            protocol_version: 1,
            request_id: "sync-abc.123_def".into(),
            workstream_key: Some("main".into()),
            source_project_key: Some("my-local".into()),
            provenance_sha256: Some("b".repeat(64)),
            workstreams: vec![],
            goals: vec![],
            works: vec![BootstrapWorkSpec {
                key: "W-1".into(),
                title: "First".into(),
                personal_status: "in_progress".into(),
                workstream_key: None,
                acceptance: vec!["ok".into()],
                dependencies: vec![],
                goal_keys: vec![],
                scope_paths: vec![],
                evidence_provenance_sha256s: vec![],
                checkpoint_provenance_sha256s: vec![],
            }],
        };
        assert!(valid.validate().is_ok());
        assert_eq!(valid.payload_digest().unwrap().len(), 64);

        let mut bad_proto = valid.clone();
        bad_proto.protocol_version = 9;
        assert!(bad_proto.validate().is_err());

        let mut bad_req_id = valid.clone();
        bad_req_id.request_id = "bad/req".into();
        assert!(bad_req_id.validate().is_err());

        let mut empty = valid;
        empty.works.clear();
        assert!(empty.validate().is_err());
    }
}
