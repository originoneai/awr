//! Dynamic Team project registry and atomic initial provisioning (M2-2).
//!
//! Allows authorized tenant administrators to create new Team projects in
//! PostgreSQL without editing `service.toml` or restarting `awr-server`.
//! Uses existing row-level security policies:
//! - Tenant-wide discovery and admin verification run under
//!   `awr.portfolio_read = 'on'` (schema v66 SELECT-only policies).
//! - Project creation runs in a fresh transaction pinned via
//!   `bind_workstream_scope(tenant_id, new_project_id)` so every domain table's
//!   isolation policy enforces strict tenant + project scoping.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use awr_core::{Id, WORKSTREAM_CATALOG_VERSION, Workstream, WorkstreamCatalog, WorkstreamState};
use awr_source::{
    SOURCE_BINDING_FILE, SoleSourceLocation, read_source_capped, render_initial_workstream_ledger,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{PgError, PgResult};
use crate::pool::PgPool;
use crate::workstream_auth::{credential_reference, decode_business_roles, role_ceiling_allows};

const MAX_PROJECT_KEY_LEN: usize = 64;
const MAX_TITLE_BYTES: usize = 120;
const MAX_DELETE_REASON_BYTES: usize = 240;
const MAX_TIME_ZONE_LEN: usize = 64;
const DEFAULT_WORKSTREAM_KEY: &str = "main";
const DEFAULT_WORKSTREAM_TITLE: &str = "Main";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredProject {
    pub key: String,
    pub tenant_id: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateProjectRequest {
    pub protocol_version: u32,
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub workstream_key: Option<String>,
    #[serde(default)]
    pub workstream_title: Option<String>,
    #[serde(default)]
    pub time_zone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateProjectReceipt {
    pub protocol_version: u32,
    pub project: RegisteredProject,
    pub workstream_id: String,
    pub workstream_key: String,
    pub workstream_title: String,
    pub snapshot_id: String,
    pub coordinator_epoch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedCreateProject {
    pub key: String,
    pub title: String,
    pub workstream_key: String,
    pub workstream_title: String,
    pub time_zone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteProjectRequest {
    pub protocol_version: u32,
    pub confirm_key: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedDeleteProject {
    pub confirm_key: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteProjectReceipt {
    pub protocol_version: u32,
    pub tenant_id: String,
    pub project_id: String,
    pub deleted_key: String,
    pub tombstone_key: String,
    pub deleted_at_unix_ms: i64,
    pub deleted_by_actor_id: String,
    pub revoked_claims_count: u64,
    pub ended_sessions_count: u64,
    pub project_revision: String,
}

impl DeleteProjectRequest {
    pub fn validate(&self) -> PgResult<NormalizedDeleteProject> {
        if self.protocol_version != 1 {
            return Err(PgError::invalid_command_fields());
        }
        let confirm_key = self.confirm_key.trim();
        if !is_valid_project_key(confirm_key) {
            return Err(PgError::invalid_command_fields());
        }
        let reason = match self
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(r) => {
                if r.len() > MAX_DELETE_REASON_BYTES || r.chars().any(char::is_control) {
                    return Err(PgError::invalid_command_fields());
                }
                Some(r.to_string())
            }
            None => None,
        };
        Ok(NormalizedDeleteProject {
            confirm_key: confirm_key.to_string(),
            reason,
        })
    }
}

impl CreateProjectRequest {
    pub fn validate(&self) -> PgResult<NormalizedCreateProject> {
        if self.protocol_version != 1 {
            return Err(PgError::invalid_command_fields());
        }
        let key = self.key.trim();
        if !is_valid_project_key(key) {
            return Err(PgError::invalid_command_fields());
        }
        let title = self.title.trim();
        if title.is_empty() || title.len() > MAX_TITLE_BYTES || title.chars().any(char::is_control)
        {
            return Err(PgError::invalid_command_fields());
        }
        let ws_key = self
            .workstream_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WORKSTREAM_KEY);
        if !is_valid_project_key(ws_key) {
            return Err(PgError::invalid_command_fields());
        }
        let ws_title = self
            .workstream_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WORKSTREAM_TITLE);
        if ws_title.len() > MAX_TITLE_BYTES || ws_title.chars().any(char::is_control) {
            return Err(PgError::invalid_command_fields());
        }
        let time_zone = match self
            .time_zone
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(tz) => {
                if !is_valid_time_zone(tz) {
                    return Err(PgError::invalid_command_fields());
                }
                Some(tz.to_string())
            }
            None => None,
        };
        Ok(NormalizedCreateProject {
            key: key.to_string(),
            title: title.to_string(),
            workstream_key: ws_key.to_string(),
            workstream_title: ws_title.to_string(),
            time_zone,
        })
    }
}

pub fn is_valid_project_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PROJECT_KEY_LEN {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_'))
}

fn is_valid_time_zone(tz: &str) -> bool {
    !tz.is_empty()
        && tz.len() <= MAX_TIME_ZONE_LEN
        && tz
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b':'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

#[derive(Clone)]
pub struct ProjectRegistryStore {
    pool: Arc<PgPool>,
}

impl ProjectRegistryStore {
    pub(crate) fn from_pool(pool: Arc<PgPool>) -> Self {
        Self { pool }
    }

    /// Discover all active Team projects registered in PostgreSQL for a tenant.
    pub async fn list_tenant_projects(&self, tenant_id: &str) -> PgResult<Vec<RegisteredProject>> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.tenant_id', $1, true),
                    set_config('awr.portfolio_read', 'on', true)",
            &[&tenant_id],
        )
        .await?;
        let rows = tx
            .query(
                "SELECT key, tenant_id, id, settings_json->>'title'
                 FROM awr_team.projects
                 WHERE tenant_id = $1 AND status = 'active'
                 ORDER BY key",
                &[&tenant_id],
            )
            .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .map(|row| RegisteredProject {
                key: row.get(0),
                tenant_id: row.get(1),
                project_id: row.get(2),
                title: row.get::<_, Option<String>>(3).filter(|t| !t.is_empty()),
            })
            .collect())
    }

    /// Look up one active Team project by `(tenant_id, key)`.
    pub async fn lookup_by_key(
        &self,
        tenant_id: &str,
        key: &str,
    ) -> PgResult<Option<RegisteredProject>> {
        if !is_valid_project_key(key) {
            return Ok(None);
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.tenant_id', $1, true),
                    set_config('awr.portfolio_read', 'on', true)",
            &[&tenant_id],
        )
        .await?;
        let row = tx
            .query_opt(
                "SELECT key, tenant_id, id, settings_json->>'title'
                 FROM awr_team.projects
                 WHERE tenant_id = $1 AND key = $2 AND status = 'active'",
                &[&tenant_id, &key],
            )
            .await?;
        tx.commit().await?;
        Ok(row.map(|r| RegisteredProject {
            key: r.get(0),
            tenant_id: r.get(1),
            project_id: r.get(2),
            title: r.get::<_, Option<String>>(3).filter(|t| !t.is_empty()),
        }))
    }

    /// Return whether `bearer` is a live, tenant-scoped administrator allowed
    /// to create new projects in `tenant_id`. Uses the exact same authorization
    /// rules as `create_project` so UI visibility matches enforcement.
    pub async fn can_create_project(&self, tenant_id: &str, bearer: &str) -> PgResult<bool> {
        let Ok(reference) = credential_reference(bearer) else {
            return Ok(false);
        };
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        tx.execute(
            "SELECT set_config('awr.tenant_id', $1, true),
                    set_config('awr.portfolio_read', 'on', true)",
            &[&tenant_id],
        )
        .await?;
        let Some(cred_row) = tx
            .query_opt(
                "SELECT c.actor_id, a.kind
                 FROM awr_team.credentials c
                 JOIN awr_team.actors a ON a.tenant_id = c.tenant_id AND a.id = c.actor_id
                 JOIN awr_team.tenants t ON t.id = c.tenant_id
                 WHERE c.tenant_id = $1 AND c.id = $2 AND c.secret_hash = $3
                   AND c.project_id IS NULL
                   AND c.revoked_at IS NULL
                   AND (c.expires_at IS NULL OR c.expires_at > clock_timestamp())
                   AND t.status = 'active' AND a.status = 'active'",
                &[&tenant_id, &reference.credential_id, &reference.secret_hash],
            )
            .await?
        else {
            tx.commit().await?;
            return Ok(false);
        };
        let actor_id: String = cred_row.get(0);
        let actor_kind: String = cred_row.get(1);
        if !matches!(actor_kind.as_str(), "human" | "system") {
            tx.commit().await?;
            return Ok(false);
        }
        let memberships = tx
            .query(
                "SELECT m.role, m.business_roles
                 FROM awr_team.project_memberships m
                 JOIN awr_team.projects p
                   ON p.tenant_id = m.tenant_id AND p.id = m.project_id
                 WHERE m.tenant_id = $1 AND m.actor_id = $2
                   AND p.status = 'active'
                   AND m.role IN ('admin', 'project_admin')",
                &[&tenant_id, &actor_id],
            )
            .await?;
        let mut allowed = false;
        for row in memberships {
            let role: String = row.get(0);
            let business_roles: Option<BTreeSet<awr_team::BusinessRole>> =
                decode_business_roles(row.get(1))?;
            if matches!(role.as_str(), "admin" | "project_admin")
                && role_ceiling_allows(
                    business_roles.as_ref(),
                    awr_team::Action::AccessManageProject,
                )
            {
                allowed = true;
                break;
            }
        }
        tx.commit().await?;
        Ok(allowed)
    }

    /// Verify that a tenant-scoped bearer holds admin management authority in
    /// at least one existing project of `tenant_id`, then atomically provision
    /// a new Team project, initial workstream catalog snapshot, and admin grant.
    pub async fn create_project(
        &self,
        tenant_id: &str,
        bearer: &str,
        request: &CreateProjectRequest,
    ) -> PgResult<CreateProjectReceipt> {
        self.create_project_with_source_dir(tenant_id, bearer, request, None)
            .await
    }

    /// Same as [`Self::create_project`], optionally materializing an authoritative
    /// `server_directory` YAML ledger under `managed_sources_dir/<tenant_id>/<project_id>/ledger.yaml`
    /// so MCP planning activation, `goals.list`, and delivery source sync work immediately.
    pub async fn create_project_with_source_dir(
        &self,
        tenant_id: &str,
        bearer: &str,
        request: &CreateProjectRequest,
        managed_sources_dir: Option<&Path>,
    ) -> PgResult<CreateProjectReceipt> {
        let normalized = request.validate()?;
        let reference = credential_reference(bearer)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;

        // Phase 1: fail-closed tenant admin authentication + duplicate key pre-check.
        let (actor_id, client_id, actor_kind) = {
            let tx = client.transaction().await?;
            tx.execute(
                "SELECT set_config('awr.tenant_id', $1, true),
                        set_config('awr.portfolio_read', 'on', true)",
                &[&tenant_id],
            )
            .await?;
            let cred_row = tx
                .query_opt(
                    "SELECT c.actor_id, c.client_id, a.kind
                     FROM awr_team.credentials c
                     JOIN awr_team.actors a ON a.tenant_id = c.tenant_id AND a.id = c.actor_id
                     JOIN awr_team.tenants t ON t.id = c.tenant_id
                     WHERE c.tenant_id = $1 AND c.id = $2 AND c.secret_hash = $3
                       AND c.project_id IS NULL
                       AND c.revoked_at IS NULL
                       AND (c.expires_at IS NULL OR c.expires_at > clock_timestamp())
                       AND t.status = 'active' AND a.status = 'active'",
                    &[&tenant_id, &reference.credential_id, &reference.secret_hash],
                )
                .await?
                .ok_or(PgError::Forbidden)?;

            let actor_id: String = cred_row.get(0);
            let client_id: String = cred_row.get(1);
            let actor_kind: String = cred_row.get(2);
            if !matches!(actor_kind.as_str(), "human" | "system") {
                return Err(PgError::Forbidden);
            }

            let memberships = tx
                .query(
                    "SELECT m.role, m.business_roles
                     FROM awr_team.project_memberships m
                     JOIN awr_team.projects p
                       ON p.tenant_id = m.tenant_id AND p.id = m.project_id
                     WHERE m.tenant_id = $1 AND m.actor_id = $2
                       AND p.status = 'active'
                       AND m.role IN ('admin', 'project_admin')",
                    &[&tenant_id, &actor_id],
                )
                .await?;
            let mut is_tenant_admin = false;
            for row in memberships {
                let role: String = row.get(0);
                let business_roles: Option<BTreeSet<awr_team::BusinessRole>> =
                    decode_business_roles(row.get(1))?;
                if matches!(role.as_str(), "admin" | "project_admin")
                    && role_ceiling_allows(
                        business_roles.as_ref(),
                        awr_team::Action::AccessManageProject,
                    )
                {
                    is_tenant_admin = true;
                    break;
                }
            }
            if !is_tenant_admin {
                return Err(PgError::Forbidden);
            }

            let existing = tx
                .query_opt(
                    "SELECT id FROM awr_team.projects WHERE tenant_id = $1 AND key = $2",
                    &[&tenant_id, &normalized.key],
                )
                .await?;
            if existing.is_some() {
                return Err(PgError::ProjectAlreadyExists);
            }
            tx.commit().await?;
            (actor_id, client_id, actor_kind)
        };

        // Phase 2: atomic creation under single-project RLS pin.
        let project_id = ulid::Ulid::new().to_string();
        let coordinator_epoch = format!("epoch-{}", ulid::Ulid::new());
        let snapshot_id = format!("snap-{}", ulid::Ulid::new());
        let workstream_id_ulid = Id::new();
        let workstream_id = workstream_id_ulid.to_string();
        let catalog = build_initial_catalog(
            &project_id,
            workstream_id_ulid,
            &normalized.workstream_key,
            &normalized.workstream_title,
        )?;
        let catalog_json =
            serde_json::to_value(&catalog).map_err(|e| PgError::Protocol(e.to_string()))?;
        let catalog_bytes =
            serde_json::to_vec(&catalog_json).map_err(|e| PgError::Protocol(e.to_string()))?;
        let digest = sha256_hex(&catalog_bytes);

        let mut settings = serde_json::Map::new();
        settings.insert("title".into(), Value::String(normalized.title.clone()));
        if let Some(tz) = &normalized.time_zone {
            settings.insert("time_zone".into(), Value::String(tz.clone()));
        }
        let settings_json = Value::Object(settings);

        let mut created_source_dir: Option<PathBuf> = None;
        let source_ref = if let Some(root) = managed_sources_dir {
            let (dir, source_ref) =
                provision_managed_source_dir(root, tenant_id, &project_id, &catalog, &normalized)?;
            created_source_dir = Some(dir);
            source_ref
        } else {
            json!({
                "kind": "dynamic_project_bootstrap",
                "workstream_id": workstream_id,
                "workstream_key": normalized.workstream_key,
                "title": normalized.title,
            })
        };

        let tx_result: PgResult<()> = async {
            let tx = client.transaction().await?;
            crate::tx::bind_workstream_scope(&tx, tenant_id, &project_id).await?;

            let insert_res = tx
                .execute(
                    "INSERT INTO awr_team.projects(
                         tenant_id, id, key, mode, coordinator_epoch, authority_epoch,
                         active_snapshot_id, project_revision, status, settings_json
                     )
                     VALUES($1, $2, $3, 'team', $4, 0, NULL, 1, 'active', $5)",
                    &[
                        &tenant_id,
                        &project_id,
                        &normalized.key,
                        &coordinator_epoch,
                        &settings_json,
                    ],
                )
                .await;
            if let Err(err) = insert_res {
                if err.code().map(|c| c.code()) == Some("23505") {
                    return Err(PgError::ProjectAlreadyExists);
                }
                return Err(PgError::from(err));
            }

            tx.execute(
                "INSERT INTO awr_team.work_scopes(tenant_id, project_id, id, name, status)
                 VALUES($1, $2, 'main', 'main', 'active')",
                &[&tenant_id, &project_id],
            )
            .await?;

            tx.execute(
                "INSERT INTO awr_team.source_snapshots(
                     tenant_id, project_id, id, manifest_digest, source_ref_json,
                     artifact_id, parser_version, created_by
                 )
                 VALUES($1, $2, $3, $4, $5, NULL, 'awr-dynamic-project-v1', $6)",
                &[
                    &tenant_id,
                    &project_id,
                    &snapshot_id,
                    &digest,
                    &source_ref,
                    &actor_id,
                ],
            )
            .await?;

            tx.execute(
                "INSERT INTO awr_team.workstream_catalogs(
                     tenant_id, project_id, snapshot_id, catalog_json, projection_hash
                 )
                 VALUES($1, $2, $3, $4, $5)",
                &[
                    &tenant_id,
                    &project_id,
                    &snapshot_id,
                    &catalog_json,
                    &digest,
                ],
            )
            .await?;

            tx.execute(
                "UPDATE awr_team.projects
                 SET active_snapshot_id = $3, authority_epoch = 1
                 WHERE tenant_id = $1 AND id = $2",
                &[&tenant_id, &project_id, &snapshot_id],
            )
            .await?;

            tx.execute(
                "UPDATE awr_team.workstream_modes
                 SET enabled = TRUE
                 WHERE tenant_id = $1 AND project_id = $2",
                &[&tenant_id, &project_id],
            )
            .await?;

            let creator_roles = json!([
                "administrator",
                "supervisor",
                "developer",
                "reviewer",
                "deliverer"
            ]);
            tx.execute(
                "INSERT INTO awr_team.project_memberships(
                     tenant_id, project_id, actor_id, role, membership_version,
                     independent_review, agent_review, business_roles, assignment_grant
                 )
                 VALUES($1, $2, $3, 'admin', 1, TRUE, FALSE, $4, TRUE)",
                &[&tenant_id, &project_id, &actor_id, &creator_roles],
            )
            .await?;

            let creator_can_reconcile = matches!(actor_kind.as_str(), "human" | "system");
            tx.execute(
                "INSERT INTO awr_team.workstream_grants(
                     tenant_id, project_id, actor_id, client_id, workstream_id,
                     authority_version, can_read, can_write, can_manage,
                     can_attest_execution, can_reconcile_execution
                 )
                 VALUES($1, $2, $3, $4, $5, 1, TRUE, TRUE, TRUE, FALSE, $6)",
                &[
                    &tenant_id,
                    &project_id,
                    &actor_id,
                    &client_id,
                    &workstream_id,
                    &creator_can_reconcile,
                ],
            )
            .await?;

            if actor_kind == "human" {
                tx.execute(
                    "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                     SELECT $1, $2, a.id, COALESCE(NULLIF(trim(a.display_name), ''), a.id), 'active'
                     FROM awr_team.actors a
                     WHERE a.tenant_id = $1 AND a.id = $3
                     ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
                    &[&tenant_id, &project_id, &actor_id],
                )
                .await?;
            }

            tx.commit().await?;
            Ok(())
        }
        .await;
        if let Err(err) = tx_result {
            if let Some(dir) = created_source_dir {
                let _ = std::fs::remove_dir_all(dir);
            }
            return Err(err);
        }

        Ok(CreateProjectReceipt {
            protocol_version: 1,
            project: RegisteredProject {
                key: normalized.key,
                tenant_id: tenant_id.to_string(),
                project_id,
                title: Some(normalized.title),
            },
            workstream_id,
            workstream_key: normalized.workstream_key,
            workstream_title: normalized.workstream_title,
            snapshot_id,
            coordinator_epoch,
        })
    }

    /// High-risk administrator project deletion with server-side `confirm_key`
    /// verification, last-active-project lockout protection, claim/session
    /// revocation, immutable audit event recording, tombstone key rename (freeing
    /// the original key for future reuse), and best-effort managed source cleanup.
    pub async fn delete_project_with_source_dir(
        &self,
        tenant_id: &str,
        project_id: &str,
        route_key: &str,
        bearer: &str,
        request: &DeleteProjectRequest,
        managed_sources_dir: Option<&Path>,
    ) -> PgResult<DeleteProjectReceipt> {
        let normalized = request.validate()?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;

        // Phase 1: verify administrator authority on the target project first.
        let actor_id = {
            let tx = client.transaction().await?;
            let mut auth =
                crate::workstream_auth::authenticate(&tx, tenant_id, project_id, bearer).await?;
            if !matches!(auth.actor_kind.as_str(), "human" | "system")
                || !matches!(auth.role.as_str(), "admin" | "project_admin")
            {
                return Err(PgError::Forbidden);
            }
            crate::delegation_auth::authorize_project_action(
                &tx,
                &mut auth,
                project_id,
                awr_team::Action::AccessManageProject,
            )
            .await?;
            let actor = auth.actor_id.clone();
            tx.commit().await?;
            actor
        };

        // Phase 2: prevent deleting the sole remaining active admin project of the tenant
        // so the administrator can never accidentally lock themselves out of the portal.
        {
            let tx = client.transaction().await?;
            tx.execute(
                "SELECT set_config('awr.tenant_id', $1, true),
                        set_config('awr.portfolio_read', 'on', true)",
                &[&tenant_id],
            )
            .await?;
            let other_active_admin_projects: i64 = tx
                .query_one(
                    "SELECT count(*)
                     FROM awr_team.project_memberships m
                     JOIN awr_team.projects p
                       ON p.tenant_id = m.tenant_id AND p.id = m.project_id
                     WHERE m.tenant_id = $1 AND m.actor_id = $2
                       AND p.id <> $3
                       AND p.status = 'active'
                       AND COALESCE(p.settings_json ? 'deleted_at_unix_ms', FALSE) = FALSE
                       AND m.role IN ('admin', 'project_admin')",
                    &[&tenant_id, &actor_id, &project_id],
                )
                .await?
                .get(0);
            tx.commit().await?;
            if other_active_admin_projects == 0 {
                return Err(PgError::WritebackRefused(
                    "cannot delete the last remaining active project in this tenant".into(),
                ));
            }
        }

        // Phase 3: atomic deletion under single-project RLS pin.
        let deleted_at_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);

        let receipt = {
            let tx = client.transaction().await?;
            let mut auth =
                crate::workstream_auth::authenticate(&tx, tenant_id, project_id, bearer).await?;
            if !matches!(auth.actor_kind.as_str(), "human" | "system")
                || !matches!(auth.role.as_str(), "admin" | "project_admin")
            {
                return Err(PgError::Forbidden);
            }
            crate::delegation_auth::authorize_project_action(
                &tx,
                &mut auth,
                project_id,
                awr_team::Action::AccessManageProject,
            )
            .await?;

            let row = tx
                .query_opt(
                    "SELECT key, status, project_revision, settings_json
                     FROM awr_team.projects
                     WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                    &[&tenant_id, &project_id],
                )
                .await?
                .ok_or(PgError::ProjectNotAvailable)?;
            let db_key: String = row.get(0);
            let status: String = row.get(1);
            let revision: i64 = row.get(2);
            let mut settings_json: Value = row.get::<_, Option<Value>>(3).unwrap_or(json!({}));

            if status != "active" || settings_json.get("deleted_at_unix_ms").is_some() {
                return Err(PgError::ProjectNotAvailable);
            }
            if normalized.confirm_key != route_key && normalized.confirm_key != db_key {
                return Err(PgError::invalid_command_fields());
            }

            let revoked_claims_count = tx
                .execute(
                    "UPDATE awr_team.claims
                     SET state = 'revoked'
                     WHERE tenant_id=$1 AND project_id=$2 AND state='active'",
                    &[&tenant_id, &project_id],
                )
                .await?;
            let ended_sessions_count = tx
                .execute(
                    "UPDATE awr_team.sessions
                     SET state = 'ended'
                     WHERE tenant_id=$1 AND project_id=$2 AND state='active'",
                    &[&tenant_id, &project_id],
                )
                .await?;
            tx.execute(
                "UPDATE awr_team.work_scopes
                 SET status = 'archived'
                 WHERE tenant_id=$1 AND project_id=$2",
                &[&tenant_id, &project_id],
            )
            .await?;

            let tombstone_key = format!("__deleted__{project_id}");
            let next_revision = revision + 1;
            if !settings_json.is_object() {
                settings_json = json!({});
            }
            if let Some(obj) = settings_json.as_object_mut() {
                obj.insert("deleted_at_unix_ms".into(), json!(deleted_at_unix_ms));
                obj.insert("deleted_by_actor_id".into(), json!(auth.actor_id));
                obj.insert("deleted_original_key".into(), json!(db_key));
                if let Some(reason) = &normalized.reason {
                    obj.insert("deleted_reason".into(), json!(reason));
                }
            }

            tx.execute(
                "UPDATE awr_team.projects
                 SET status='frozen', key=$3, project_revision=$4, settings_json=$5
                 WHERE tenant_id=$1 AND id=$2 AND project_revision=$6",
                &[
                    &tenant_id,
                    &project_id,
                    &tombstone_key,
                    &next_revision,
                    &settings_json,
                    &revision,
                ],
            )
            .await?;

            let event_id = crate::tx::new_id();
            let event_payload = json!({
                "deleted_key": db_key,
                "route_key": route_key,
                "tombstone_key": tombstone_key,
                "deleted_at_unix_ms": deleted_at_unix_ms,
                "deleted_by_actor_id": auth.actor_id,
                "reason": normalized.reason,
                "revoked_claims_count": revoked_claims_count,
                "ended_sessions_count": ended_sessions_count,
            });
            tx.execute(
                "INSERT INTO awr_team.events(
                    tenant_id, project_id, id, project_revision, event_index,
                    event_type, actor_id, work_id, payload_json)
                 VALUES ($1,$2,$3,$4,0,'project.deleted',$5,NULL,$6)",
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

            tx.commit().await?;

            DeleteProjectReceipt {
                protocol_version: 1,
                tenant_id: tenant_id.to_string(),
                project_id: project_id.to_string(),
                deleted_key: db_key,
                tombstone_key,
                deleted_at_unix_ms,
                deleted_by_actor_id: auth.actor_id,
                revoked_claims_count,
                ended_sessions_count,
                project_revision: next_revision.to_string(),
            }
        };

        // Phase 4: best-effort cleanup of managed source directory strictly inside managed_sources_dir.
        if let Some(root) = managed_sources_dir {
            if validate_managed_sources_root(root).is_ok()
                && validate_path_segment(tenant_id, "tenant_id").is_ok()
                && validate_path_segment(project_id, "project_id").is_ok()
            {
                if let Ok(canonical_root) = std::fs::canonicalize(root) {
                    let candidate = canonical_root.join(tenant_id).join(project_id);
                    if let Ok(canonical_dir) = std::fs::canonicalize(&candidate) {
                        if canonical_dir.starts_with(&canonical_root)
                            && canonical_dir != canonical_root
                        {
                            let _ = std::fs::remove_dir_all(&canonical_dir);
                        }
                    }
                }
            }
        }

        Ok(receipt)
    }
}

pub fn build_initial_catalog(
    project_id: &str,
    workstream_id: Id,
    workstream_key: &str,
    workstream_title: &str,
) -> PgResult<WorkstreamCatalog> {
    let catalog = WorkstreamCatalog {
        version: WORKSTREAM_CATALOG_VERSION,
        project_id: project_id.to_string(),
        legacy_default: Some(workstream_id),
        workstreams: vec![Workstream {
            id: workstream_id,
            project_id: project_id.to_string(),
            external_key: workstream_key.to_string(),
            title: workstream_title.to_string(),
            state: WorkstreamState::Active,
            authority_version: 1,
            goal_keys: Vec::new(),
            acceptance_contracts: Vec::new(),
        }],
    };
    catalog.validate()?;
    Ok(catalog)
}

pub(crate) fn validate_managed_sources_root(root: &Path) -> PgResult<()> {
    if !root.is_absolute()
        || root
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(PgError::Protocol(
            "managed_sources_dir must be a clean absolute path".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_path_segment(value: &str, label: &str) -> PgResult<()> {
    if value.is_empty()
        || value.len() > 128
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.contains('\0')
    {
        return Err(PgError::Protocol(format!(
            "invalid {label} for source path"
        )));
    }
    Ok(())
}

pub(crate) fn write_ledger_file_atomic(dir: &Path, relative: &str, bytes: &[u8]) -> PgResult<()> {
    let target = dir.join(relative);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| PgError::Protocol(format!("cannot create managed source dir: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let tmp_path = target.with_extension("yaml.tmp");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp_path)
            .map_err(|e| PgError::Protocol(format!("cannot write managed ledger: {e}")))?;
        f.write_all(bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| PgError::Protocol(format!("cannot flush managed ledger: {e}")))?;
    }
    std::fs::rename(&tmp_path, &target)
        .map_err(|e| PgError::Protocol(format!("cannot finalize managed ledger: {e}")))?;
    Ok(())
}

fn build_bootstrap_source_files(
    location: &SoleSourceLocation,
    ledger_relative_path: &str,
    ledger_bytes: &[u8],
) -> PgResult<(Value, Vec<Value>)> {
    let binding_bytes = serde_json::to_vec_pretty(location)
        .map_err(|e| PgError::Protocol(format!("cannot serialize source binding: {e}")))?;
    let sole_source = serde_json::to_value(location)
        .map_err(|e| PgError::Protocol(format!("cannot encode source binding: {e}")))?;
    let ledger_text = std::str::from_utf8(ledger_bytes)
        .map_err(|_| PgError::Protocol("ledger must be valid UTF-8".into()))?;
    let files = vec![
        json!({
            "path": SOURCE_BINDING_FILE,
            "sha256": crate::source::sha256_hex(&binding_bytes),
            "bytes": binding_bytes.len() as u64,
            "text": String::from_utf8_lossy(&binding_bytes),
        }),
        json!({
            "path": ledger_relative_path,
            "sha256": crate::source::sha256_hex(ledger_bytes),
            "bytes": ledger_bytes.len() as u64,
            "text": ledger_text,
        }),
    ];
    // Verify the exact same reader used by `goals.list` accepts these files.
    crate::source::registered_goal_ledger(&files)?;
    Ok((sole_source, files))
}

fn provision_managed_source_dir(
    root: &Path,
    tenant_id: &str,
    project_id: &str,
    catalog: &WorkstreamCatalog,
    normalized: &NormalizedCreateProject,
) -> PgResult<(PathBuf, Value)> {
    validate_managed_sources_root(root)?;
    validate_path_segment(tenant_id, "tenant_id")?;
    validate_path_segment(project_id, "project_id")?;
    std::fs::create_dir_all(root)
        .map_err(|e| PgError::Protocol(format!("cannot create managed_sources_dir: {e}")))?;
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|e| PgError::Protocol(format!("cannot canonicalize managed_sources_dir: {e}")))?;
    let dir = canonical_root.join(tenant_id).join(project_id);
    let ledger_relative = "ledger.yaml";
    let ledger_bytes =
        render_initial_workstream_ledger(catalog).map_err(|e| PgError::Protocol(e.to_string()))?;
    let location = SoleSourceLocation::server_directory(&dir, ledger_relative)
        .map_err(|e| PgError::Protocol(e.to_string()))?;
    write_ledger_file_atomic(&dir, ledger_relative, &ledger_bytes)?;
    let (sole_source, files) =
        build_bootstrap_source_files(&location, ledger_relative, &ledger_bytes)?;
    let ws_id = catalog
        .workstreams
        .first()
        .map(|w| w.id.to_string())
        .unwrap_or_default();
    let source_ref = json!({
        "kind": "dynamic_project_bootstrap",
        "workstream_id": ws_id,
        "workstream_key": normalized.workstream_key,
        "title": normalized.title,
        "sole_source": sole_source,
        "files": files,
    });
    Ok((dir, source_ref))
}

/// Operator-only bootstrap binding of a `server_directory` YAML ledger onto an
/// existing Team project that currently has zero active work contracts.
///
/// If `init_if_missing` is true and `<source_dir>/<ledger_relative_path>` does
/// not exist, initializes it from the project's active `WorkstreamCatalog`.
/// Never bypasses independent review for existing work contracts.
pub async fn bind_server_directory_source(
    client: &mut tokio_postgres::Client,
    tenant_id: &str,
    project_id: &str,
    actor_id: &str,
    source_dir: &Path,
    ledger_relative_path: &str,
    init_if_missing: bool,
) -> PgResult<Value> {
    crate::check_schema(client).await?;
    validate_managed_sources_root(source_dir)?;
    if init_if_missing {
        std::fs::create_dir_all(source_dir)
            .map_err(|e| PgError::Protocol(format!("cannot create source_dir: {e}")))?;
    }
    let canonical_dir = std::fs::canonicalize(source_dir)
        .map_err(|e| PgError::Protocol(format!("cannot canonicalize source_dir: {e}")))?;
    let source_dir = canonical_dir.as_path();
    if !ledger_relative_path.ends_with(".yaml") && !ledger_relative_path.ends_with(".yml") {
        return Err(PgError::Protocol(
            "ledger_relative_path must be a .yaml or .yml file".into(),
        ));
    }
    let location = SoleSourceLocation::server_directory(source_dir, ledger_relative_path)
        .map_err(|e| PgError::Protocol(e.to_string()))?;
    let tx = client.transaction().await?;
    crate::tx::bind_workstream_scope(&tx, tenant_id, project_id).await?;
    crate::tx::lock_active_project(&tx, tenant_id, project_id).await?;

    let proj = tx
        .query_opt(
            "SELECT active_snapshot_id, authority_epoch, project_revision
             FROM awr_team.projects
             WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
            &[&tenant_id, &project_id],
        )
        .await?
        .ok_or(PgError::ProjectNotAvailable)?;
    let active_snapshot_id: Option<String> = proj.get(0);
    let authority_epoch: i64 = proj.get(1);
    let project_revision: i64 = proj.get(2);

    if let Some(prev_snap) = &active_snapshot_id {
        let existing_contracts: i64 = tx
            .query_one(
                "SELECT count(*) FROM awr_team.work_contracts
                 WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
                &[&tenant_id, &project_id, prev_snap],
            )
            .await?
            .get(0);
        if existing_contracts > 0 {
            return Err(PgError::Unsupported(
                "project already has active work contracts; use reviewed planning publish or source activation instead".into(),
            ));
        }
    }

    let catalog_row = match &active_snapshot_id {
        Some(prev_snap) => {
            tx.query_opt(
                "SELECT catalog_json, projection_hash
                 FROM awr_team.workstream_catalogs
                 WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3",
                &[&tenant_id, &project_id, prev_snap],
            )
            .await?
        }
        None => None,
    }
    .ok_or_else(|| PgError::Protocol("project has no active workstream catalog to bind".into()))?;
    let catalog_json: Value = catalog_row.get(0);
    let projection_hash: String = catalog_row.get(1);
    let catalog: WorkstreamCatalog = serde_json::from_value(catalog_json.clone())
        .map_err(|e| PgError::Protocol(format!("invalid active workstream catalog: {e}")))?;

    let ledger_path = source_dir.join(ledger_relative_path);
    let initialized = if !ledger_path.exists() {
        if !init_if_missing {
            return Err(PgError::Protocol(
                "ledger file does not exist; pass --init-if-missing to initialize from active catalog".into(),
            ));
        }
        let bytes = render_initial_workstream_ledger(&catalog)
            .map_err(|e| PgError::Protocol(e.to_string()))?;
        write_ledger_file_atomic(source_dir, ledger_relative_path, &bytes)?;
        true
    } else {
        false
    };

    let ledger_bytes = read_source_capped(&ledger_path, awr_source::SERVER_LEDGER_READ_CAP)
        .map_err(|e| PgError::Protocol(format!("cannot read ledger: {e}")))?;
    let (sole_source, files) =
        build_bootstrap_source_files(&location, ledger_relative_path, &ledger_bytes)?;
    let goals = crate::source::registered_goal_ledger(&files)?;

    let snapshot_id = format!("snap-{}", ulid::Ulid::new());
    let manifest_digest = sha256_hex(&ledger_bytes);
    let source_ref = json!({
        "kind": "server_directory_bootstrap",
        "sole_source": sole_source,
        "files": files,
    });

    tx.execute(
        "INSERT INTO awr_team.source_snapshots(
             tenant_id, project_id, id, manifest_digest, source_ref_json,
             artifact_id, parser_version, created_by
         )
         VALUES($1, $2, $3, $4, $5, NULL, 'awr-dynamic-project-v1', $6)",
        &[
            &tenant_id,
            &project_id,
            &snapshot_id,
            &manifest_digest,
            &source_ref,
            &actor_id,
        ],
    )
    .await?;

    tx.execute(
        "INSERT INTO awr_team.workstream_catalogs(
             tenant_id, project_id, snapshot_id, catalog_json, projection_hash
         )
         VALUES($1, $2, $3, $4, $5)",
        &[
            &tenant_id,
            &project_id,
            &snapshot_id,
            &catalog_json,
            &projection_hash,
        ],
    )
    .await?;

    let next_epoch = authority_epoch + 1;
    let next_revision = project_revision + 1;
    tx.execute(
        "UPDATE awr_team.projects
         SET active_snapshot_id = $3, authority_epoch = $4, project_revision = $5
         WHERE tenant_id = $1 AND id = $2",
        &[
            &tenant_id,
            &project_id,
            &snapshot_id,
            &next_epoch,
            &next_revision,
        ],
    )
    .await?;

    tx.commit().await?;
    Ok(json!({
        "tenant_id": tenant_id,
        "project_id": project_id,
        "snapshot_id": snapshot_id,
        "authority_epoch": next_epoch.to_string(),
        "project_revision": next_revision.to_string(),
        "sole_source": location,
        "ledger_initialized": initialized,
        "registered_goals": goals.len(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_create_project_requests_and_builds_valid_catalog() {
        let req = CreateProjectRequest {
            protocol_version: 1,
            key: " payments-v2 ".into(),
            title: " Payments Platform ".into(),
            workstream_key: None,
            workstream_title: None,
            time_zone: Some("Asia/Shanghai".into()),
        };
        let norm = req.validate().unwrap();
        assert_eq!(norm.key, "payments-v2");
        assert_eq!(norm.title, "Payments Platform");
        assert_eq!(norm.workstream_key, "main");
        assert_eq!(norm.workstream_title, "Main");
        assert_eq!(norm.time_zone.as_deref(), Some("Asia/Shanghai"));

        let ws_id = Id::new();
        let catalog = build_initial_catalog(
            "01JTESTPROJECT",
            ws_id,
            &norm.workstream_key,
            &norm.workstream_title,
        )
        .unwrap();
        assert_eq!(catalog.workstreams.len(), 1);
        assert_eq!(catalog.workstreams[0].id, ws_id);
        assert_eq!(catalog.workstreams[0].external_key, "main");
        assert_eq!(catalog.project_id, "01JTESTPROJECT");
    }

    #[test]
    fn rejects_invalid_keys_control_chars_and_bad_protocol() {
        let bad_key = CreateProjectRequest {
            protocol_version: 1,
            key: "../escape".into(),
            title: "Valid".into(),
            workstream_key: None,
            workstream_title: None,
            time_zone: None,
        };
        assert!(bad_key.validate().is_err());

        let empty_title = CreateProjectRequest {
            protocol_version: 1,
            key: "valid-key".into(),
            title: "   ".into(),
            workstream_key: None,
            workstream_title: None,
            time_zone: None,
        };
        assert!(empty_title.validate().is_err());

        let bad_proto = CreateProjectRequest {
            protocol_version: 2,
            key: "valid-key".into(),
            title: "Valid".into(),
            workstream_key: None,
            workstream_title: None,
            time_zone: None,
        };
        assert!(bad_proto.validate().is_err());

        let bad_tz = CreateProjectRequest {
            protocol_version: 1,
            key: "valid-key".into(),
            title: "Valid".into(),
            workstream_key: None,
            workstream_title: None,
            time_zone: Some("Asia/Shanghai; DROP TABLE".into()),
        };
        assert!(bad_tz.validate().is_err());
    }

    #[test]
    fn provision_managed_source_dir_writes_valid_ledger_and_files() {
        let root = std::env::temp_dir().join(format!("awr-managed-src-{}", Id::new()));
        let req = CreateProjectRequest {
            protocol_version: 1,
            key: "acme-billing".into(),
            title: "Acme Billing".into(),
            workstream_key: None,
            workstream_title: None,
            time_zone: None,
        };
        let norm = req.validate().unwrap();
        let ws_id = Id::new();
        let catalog =
            build_initial_catalog("01ARZ3NDEKTSV4RRFFQ69G5FAX", ws_id, "main", "Main").unwrap();
        let (dir, source_ref) = provision_managed_source_dir(
            &root,
            "acme",
            "01ARZ3NDEKTSV4RRFFQ69G5FAX",
            &catalog,
            &norm,
        )
        .unwrap();
        assert!(dir.join("ledger.yaml").exists());
        assert_eq!(source_ref["sole_source"]["kind"], "server_directory");
        let files = source_ref["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        let goals = crate::source::registered_goal_ledger(files).unwrap();
        assert!(goals.is_empty());

        // Also test a ledger with a registered goal and empty work_items.
        let yaml_with_goal = b"workstreams:\n  version: 1\n  definitions:\n    - id: 01ARZ3NDEKTSV4RRFFQ69G5FAV\n      external_key: main\n      title: Main Delivery\n      state: active\n      authority_version: 1\n      goal_keys: [G-1]\n      acceptance_contracts: []\ngoals:\n  G-1:\n    title: Ship Acme Billing Core Engine v1\n    status: active\n    success_criteria:\n      - Tax calculator passes unit tests\nwork_items: []\n";
        let loc = SoleSourceLocation::server_directory(&dir, "ledger.yaml").unwrap();
        let (_, goal_files) =
            build_bootstrap_source_files(&loc, "ledger.yaml", yaml_with_goal).unwrap();
        let parsed = crate::source::registered_goal_ledger(&goal_files).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].meta.external_key, "G-1");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validates_delete_project_requests_strictly() {
        let valid = DeleteProjectRequest {
            protocol_version: 1,
            confirm_key: " originone-lumen-agent ".into(),
            reason: Some(" Cleanup unused test project ".into()),
        };
        let norm = valid.validate().unwrap();
        assert_eq!(norm.confirm_key, "originone-lumen-agent");
        assert_eq!(norm.reason.as_deref(), Some("Cleanup unused test project"));

        let bad_key = DeleteProjectRequest {
            protocol_version: 1,
            confirm_key: "__deleted__123".into(),
            reason: None,
        };
        assert!(bad_key.validate().is_err());

        let bad_proto = DeleteProjectRequest {
            protocol_version: 2,
            confirm_key: "valid-key".into(),
            reason: None,
        };
        assert!(bad_proto.validate().is_err());

        let bad_reason = DeleteProjectRequest {
            protocol_version: 1,
            confirm_key: "valid-key".into(),
            reason: Some("x".repeat(241)),
        };
        assert!(bad_reason.validate().is_err());
    }
}
