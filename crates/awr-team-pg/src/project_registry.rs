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
use std::sync::Arc;

use awr_core::{Id, WORKSTREAM_CATALOG_VERSION, Workstream, WorkstreamCatalog, WorkstreamState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{PgError, PgResult};
use crate::pool::PgPool;
use crate::workstream_auth::{credential_reference, decode_business_roles, role_ceiling_allows};

const MAX_PROJECT_KEY_LEN: usize = 64;
const MAX_TITLE_BYTES: usize = 120;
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
        let normalized = request.validate()?;
        let reference = credential_reference(bearer)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;

        // Phase 1: fail-closed tenant admin authentication + duplicate key pre-check.
        let (actor_id, client_id) = {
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
            (actor_id, client_id)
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

        let source_ref = json!({
            "kind": "dynamic_project_bootstrap",
            "workstream_id": workstream_id,
            "workstream_key": normalized.workstream_key,
            "title": normalized.title,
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

        let creator_roles = json!(["administrator", "supervisor", "developer", "reviewer"]);
        tx.execute(
            "INSERT INTO awr_team.project_memberships(
                 tenant_id, project_id, actor_id, role, membership_version,
                 independent_review, agent_review, business_roles, assignment_grant
             )
             VALUES($1, $2, $3, 'admin', 1, TRUE, FALSE, $4, TRUE)",
            &[&tenant_id, &project_id, &actor_id, &creator_roles],
        )
        .await?;

        tx.execute(
            "INSERT INTO awr_team.workstream_grants(
                 tenant_id, project_id, actor_id, client_id, workstream_id,
                 authority_version, can_read, can_write, can_manage,
                 can_attest_execution, can_reconcile_execution
             )
             VALUES($1, $2, $3, $4, $5, 1, TRUE, TRUE, TRUE, FALSE, FALSE)",
            &[
                &tenant_id,
                &project_id,
                &actor_id,
                &client_id,
                &workstream_id,
            ],
        )
        .await?;

        tx.commit().await?;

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
}
