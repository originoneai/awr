use awr_core::{Error, Id, Result, now_millis};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const COMPANION_DB_REL_PATH: &str = ".awr/local-companion.db";
pub const DEFAULT_OUTBOX_MAX_PENDING: usize = 64;
pub const DEFAULT_OUTBOX_MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_OUTBOX_TTL_MS: i64 = 24 * 60 * 60 * 1000;

const ALLOWED_OUTBOX_ENVELOPE_KEYS: &[&str] = &[
    "protocol_version",
    "request_id",
    "op",
    "workstream_id",
    "work_id",
    "coordinator_epoch",
    "expected_project_revision",
    "expected_authority_version",
    "expected_ownership_version",
    "expected_contract_hash",
    "args",
    "rationale",
    "affected_work_keys",
    "proposed_notes",
];

const FORBIDDEN_CREDENTIAL_KEY_FRAGMENTS: &[&str] = &[
    "authorization",
    "bearer",
    "credential",
    "password",
    "secret",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "id_token",
    "auth_token",
    "session_token",
    "private_key",
    "cookie",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    Pending,
    InFlight,
    Committed,
    Conflict,
    Revoked,
    Expired,
    ManualCheck,
}

impl OutboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InFlight => "in_flight",
            Self::Committed => "committed",
            Self::Conflict => "conflict",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
            Self::ManualCheck => "manual_check",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "in_flight" => Ok(Self::InFlight),
            "committed" => Ok(Self::Committed),
            "conflict" => Ok(Self::Conflict),
            "revoked" => Ok(Self::Revoked),
            "expired" => Ok(Self::Expired),
            "manual_check" => Ok(Self::ManualCheck),
            other => Err(Error::Storage(format!("unknown outbox state: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxLimits {
    pub max_pending: usize,
    pub max_payload_bytes: usize,
    pub default_ttl_ms: i64,
}

impl Default for OutboxLimits {
    fn default() -> Self {
        Self {
            max_pending: DEFAULT_OUTBOX_MAX_PENDING,
            max_payload_bytes: DEFAULT_OUTBOX_MAX_PAYLOAD_BYTES,
            default_ttl_ms: DEFAULT_OUTBOX_TTL_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxFullError {
    pub profile: String,
    pub pending_count: usize,
    pub max_pending: usize,
    pub pending_bytes: usize,
    pub max_payload_bytes: usize,
}

impl fmt::Display for OutboxFullError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "local Team outbox is full ({}/{} pending entries, {}/{} payload bytes); reconcile pending commands before issuing new side effects",
            self.pending_count, self.max_pending, self.pending_bytes, self.max_payload_bytes
        )
    }
}

#[derive(Debug)]
pub enum OutboxEnqueueError {
    OutboxFull(OutboxFullError),
    Store(Error),
}

impl fmt::Display for OutboxEnqueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutboxFull(full) => write!(f, "{full}"),
            Self::Store(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for OutboxEnqueueError {}

impl From<Error> for OutboxEnqueueError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl From<OutboxEnqueueError> for Error {
    fn from(error: OutboxEnqueueError) -> Self {
        match error {
            OutboxEnqueueError::OutboxFull(full) => {
                Error::RuleViolation(format!("OutboxFull: {full}"))
            }
            OutboxEnqueueError::Store(err) => err,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OutboxEntryDraft {
    pub request_id: String,
    pub project_key: String,
    pub actor_id: Option<String>,
    pub client_id: Option<String>,
    pub work_id: String,
    pub session_id: Option<String>,
    pub op: String,
    pub semantic_summary: String,
    pub payload: Value,
    pub expected_versions: Value,
    pub ttl_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEntry {
    pub profile: String,
    pub request_id: String,
    pub project_key: String,
    pub actor_id: Option<String>,
    pub client_id: Option<String>,
    pub work_id: String,
    pub session_id: Option<String>,
    pub op: String,
    pub semantic_summary: String,
    pub payload_json: String,
    pub payload_hash: String,
    pub expected_versions_json: String,
    pub state: OutboxState,
    pub attempts: u32,
    pub next_retry_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: i64,
    pub last_error: Option<String>,
    pub receipt_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedTeamReceipt {
    pub profile: String,
    pub request_id: String,
    pub op: String,
    pub work_id: String,
    pub committed_project_revision: Option<String>,
    pub receipt_json: String,
    pub recorded_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationPurgeReport {
    pub profile: String,
    pub revoked_outbox_count: usize,
    pub deleted_receipt_count: usize,
    pub preserved_notes_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamLeaveCompanionReport {
    pub profile: String,
    pub discarded_outbox_count: usize,
    pub ended_bindings_count: usize,
    pub deleted_bindings_count: usize,
    pub deleted_receipt_count: usize,
    pub deleted_hook_events_count: usize,
    pub deleted_meta_count: usize,
    pub migrated_notes_count: usize,
    pub deleted_team_notes_count: usize,
    pub preserved_notes_count: usize,
}

// The low bits track fields edited since publication. Advancing the upper bits
// distinguishes repeated edits with identical values and millisecond timestamps.
const EDIT_ACTION: i64 = 1;
const EDIT_DIGEST: i64 = 2;
const EDIT_LOOPS: i64 = 4;
const EDIT_STEP: i64 = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanionClientBinding {
    pub client: String,
    pub external_session: String,
    pub work_ref: String,
    pub remote_session_id: Option<String>,
    pub model: String,
    pub status: String,
    pub next_action: Option<String>,
    pub digest: Option<String>,
    pub open_loops: Vec<String>,
    #[serde(default)]
    pub open_loops_explicit: bool,
    pub last_published_at: Option<i64>,
    pub last_published_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstation_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip)]
    progress_edits: i64,
    #[serde(skip)]
    edited_after_request: Option<String>,
}

impl CompanionClientBinding {
    pub fn edited_after(&self, request: &str) -> bool {
        self.edited_after_request.as_deref() == Some(request)
    }

    pub fn action_edited(&self) -> bool {
        self.progress_edits & EDIT_ACTION != 0
    }

    pub fn digest_edited(&self) -> bool {
        self.progress_edits & EDIT_DIGEST != 0
    }

    pub fn loops_edited(&self) -> bool {
        self.progress_edits & EDIT_LOOPS != 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanionNote {
    pub id: String,
    pub work_ref: Option<String>,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub status: String,
    pub promoted_ref: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanionSummary {
    pub db_exists: bool,
    pub active_bindings: usize,
    pub open_notes: usize,
    pub done_notes: usize,
    pub promoted_notes: usize,
    pub hook_events: usize,
    #[serde(default)]
    pub pending_outbox: usize,
    #[serde(default)]
    pub cached_receipts: usize,
}

pub struct LocalCompanionStore {
    conn: Connection,
    team_scope: Option<String>,
}

fn binding_error(error: rusqlite::Error) -> Error {
    match error {
        rusqlite::Error::SqliteFailure(ref e, _)
            if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            Error::SourceConflict(
                "This Team session is already linked to another active conversation. Continue there or finish that conversation first.".into(),
            )
        }
        _ => Error::Storage(error.to_string()),
    }
}

impl LocalCompanionStore {
    pub fn db_path(project_root: &Path) -> PathBuf {
        project_root.join(COMPANION_DB_REL_PATH)
    }

    pub fn open(project_root: &Path) -> Result<Self> {
        let path = Self::db_path(project_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                Error::Storage(format!("creating .awr directory for local companion: {e}"))
            })?;
        }
        let conn = Connection::open(&path)
            .map_err(|e| Error::Storage(format!("opening local companion db: {e}")))?;
        conn.busy_timeout(Duration::from_millis(5000))
            .map_err(|e| Error::Storage(format!("configuring local companion timeout: {e}")))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS companion_client_bindings (
                 client TEXT NOT NULL,
                 external_session TEXT NOT NULL,
                 work_ref TEXT NOT NULL,
                 remote_session_id TEXT,
                 model TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'active',
                 next_action TEXT,
                 digest TEXT,
                 open_loops_json TEXT NOT NULL DEFAULT '[]',
                 last_published_at INTEGER,
                 last_published_ref TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (client, external_session)
             );
             -- Historical bindings contain no verified profile. Leave them intact;
             -- only an explicit bind in the current profile can establish ownership.
             CREATE TABLE IF NOT EXISTS companion_team_bindings (
                 profile TEXT NOT NULL,
                 client TEXT NOT NULL,
                 external_session TEXT NOT NULL,
                 work_ref TEXT NOT NULL,
                 remote_session_id TEXT,
                 model TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'active',
                 next_action TEXT,
                 digest TEXT,
                 open_loops_json TEXT NOT NULL DEFAULT '[]',
                 open_loops_explicit INTEGER NOT NULL DEFAULT 0,
                 progress_edits INTEGER NOT NULL DEFAULT 0,
                 edited_after_request TEXT,
                 last_published_at INTEGER,
                 last_published_ref TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (profile, client, external_session)
             );
             CREATE UNIQUE INDEX IF NOT EXISTS companion_active_team_session
                 ON companion_team_bindings(profile, remote_session_id)
                 WHERE status = 'active' AND remote_session_id IS NOT NULL;
             CREATE TABLE IF NOT EXISTS companion_notes (
                 id TEXT PRIMARY KEY,
                 work_ref TEXT,
                 kind TEXT NOT NULL,
                 title TEXT NOT NULL,
                 body TEXT NOT NULL DEFAULT '',
                 status TEXT NOT NULL DEFAULT 'open',
                 promoted_ref TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             -- Keep scoped notes out of the table read by older clients.
             CREATE TABLE IF NOT EXISTS companion_team_notes (
                 id TEXT PRIMARY KEY,
                 work_ref TEXT,
                 kind TEXT NOT NULL,
                 title TEXT NOT NULL,
                 body TEXT NOT NULL DEFAULT '',
                 status TEXT NOT NULL DEFAULT 'open',
                 promoted_ref TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 note_scope TEXT NOT NULL
             );
             CREATE TEMP VIEW all_companion_notes AS
                 SELECT id, work_ref, kind, title, body, status, promoted_ref, created_at, updated_at, NULL AS note_scope FROM companion_notes
                 UNION ALL
                 SELECT id, work_ref, kind, title, body, status, promoted_ref, created_at, updated_at, note_scope FROM companion_team_notes;
             CREATE TABLE IF NOT EXISTS companion_hook_events (
                 id TEXT PRIMARY KEY,
                 client TEXT NOT NULL,
                 external_session TEXT NOT NULL,
                 event_kind TEXT NOT NULL,
                 work_ref TEXT,
                 summary TEXT NOT NULL DEFAULT '',
                 created_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS companion_team_hook_events (
                 id TEXT PRIMARY KEY,
                 profile TEXT NOT NULL,
                 client TEXT NOT NULL,
                 external_session TEXT NOT NULL,
                 event_kind TEXT NOT NULL,
                 work_ref TEXT,
                 summary TEXT NOT NULL DEFAULT '',
                 created_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS companion_team_outbox (
                 profile TEXT NOT NULL,
                 request_id TEXT NOT NULL,
                 project_key TEXT NOT NULL,
                 actor_id TEXT,
                 client_id TEXT,
                 work_id TEXT NOT NULL,
                 session_id TEXT,
                 op TEXT NOT NULL,
                 semantic_summary TEXT NOT NULL DEFAULT '',
                 payload_json TEXT NOT NULL,
                 payload_hash TEXT NOT NULL,
                 expected_versions_json TEXT NOT NULL DEFAULT '{}',
                 state TEXT NOT NULL CHECK (state IN ('pending','in_flight','committed','conflict','revoked','expired','manual_check')),
                 attempts INTEGER NOT NULL DEFAULT 0,
                 rejected_status INTEGER,
                 next_retry_at INTEGER,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 last_error TEXT,
                 receipt_ref TEXT,
                 PRIMARY KEY (profile, request_id)
             );
             CREATE INDEX IF NOT EXISTS idx_companion_team_outbox_profile_state
                 ON companion_team_outbox(profile, state, next_retry_at, created_at);
             CREATE TABLE IF NOT EXISTS companion_team_receipts (
                 profile TEXT NOT NULL,
                 request_id TEXT NOT NULL,
                 op TEXT NOT NULL,
                 work_id TEXT NOT NULL,
                 committed_project_revision TEXT,
                 receipt_json TEXT NOT NULL,
                 recorded_at INTEGER NOT NULL,
                 PRIMARY KEY (profile, request_id)
             );
             CREATE TABLE IF NOT EXISTS companion_team_meta (
                 profile TEXT NOT NULL,
                 meta_key TEXT NOT NULL,
                 meta_value TEXT NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (profile, meta_key)
             );",
        )
        .map_err(|e| Error::Storage(format!("initializing local companion schema: {e}")))?;
        ensure_team_binding_columns(&conn)?;
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('companion_team_outbox') WHERE name='rejected_status')",
            [], |row| row.get::<_,bool>(0),
        ).map_err(binding_error)? {
            conn.execute("ALTER TABLE companion_team_outbox ADD COLUMN rejected_status INTEGER", [])
                .map_err(binding_error)?;
        }
        Ok(Self {
            conn,
            team_scope: None,
        })
    }

    pub fn with_team_scope(mut self, scope: String) -> Self {
        self.team_scope = Some(scope);
        self
    }

    pub fn profile_name(&self) -> &str {
        self.profile()
    }

    fn profile(&self) -> &str {
        self.team_scope.as_deref().unwrap_or_default()
    }

    pub fn summary_if_exists(project_root: &Path) -> Result<CompanionSummary> {
        let path = Self::db_path(project_root);
        if !path.is_file() {
            return Ok(CompanionSummary {
                db_exists: false,
                active_bindings: 0,
                open_notes: 0,
                done_notes: 0,
                promoted_notes: 0,
                hook_events: 0,
                pending_outbox: 0,
                cached_receipts: 0,
            });
        }
        let store = Self::open(project_root)?;
        store.summary()
    }

    pub fn summary(&self) -> Result<CompanionSummary> {
        let active_bindings: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_team_bindings
                 WHERE status = 'active' AND (?1 IS NULL OR profile = ?1)",
                [&self.team_scope],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        // Project-wide status only needs counts, never the contents of other profiles.
        let (open_notes, done_notes, promoted_notes): (i64, i64, i64) = self
            .conn
            .query_row(
                "SELECT COUNT(*) FILTER (WHERE status = 'open'),
                        COUNT(*) FILTER (WHERE status = 'done'),
                        COUNT(*) FILTER (WHERE status = 'promoted')
                 FROM all_companion_notes WHERE ?1 IS NULL OR note_scope = ?1",
                [&self.team_scope],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let hook_events: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_team_hook_events
                 WHERE ?1 IS NULL OR profile = ?1",
                [&self.team_scope],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let pending_outbox: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_team_outbox
                 WHERE state IN ('pending', 'in_flight') AND (?1 IS NULL OR profile = ?1)",
                [&self.team_scope],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let cached_receipts: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_team_receipts
                 WHERE ?1 IS NULL OR profile = ?1",
                [&self.team_scope],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(CompanionSummary {
            db_exists: true,
            active_bindings: active_bindings as usize,
            open_notes: open_notes as usize,
            done_notes: done_notes as usize,
            promoted_notes: promoted_notes as usize,
            hook_events: hook_events as usize,
            pending_outbox: pending_outbox as usize,
            cached_receipts: cached_receipts as usize,
        })
    }

    /// Explicit local binding may redirect the conversation to another session on
    /// the same work. Automatic pickup may only attach a previously unset session.
    pub fn upsert_binding(
        &self,
        client: &str,
        external_session: &str,
        work_ref: &str,
        remote_session_id: Option<&str>,
        model: &str,
    ) -> Result<CompanionClientBinding> {
        self.write_binding(
            client,
            external_session,
            work_ref,
            remote_session_id,
            model,
            true,
        )
    }

    pub fn attach_binding(
        &self,
        client: &str,
        external_session: &str,
        work_ref: &str,
        remote_session_id: Option<&str>,
        model: &str,
    ) -> Result<CompanionClientBinding> {
        self.write_binding(
            client,
            external_session,
            work_ref,
            remote_session_id,
            model,
            false,
        )
    }

    fn write_binding(
        &self,
        client: &str,
        external_session: &str,
        work_ref: &str,
        remote_session_id: Option<&str>,
        model: &str,
        allow_rebind: bool,
    ) -> Result<CompanionClientBinding> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(binding_error)?;
        let now = now_millis()?;
        if let Some(existing) = self.get_binding(client, external_session)? {
            if existing.work_ref != work_ref || existing.status != "active" {
                return Err(Error::SourceConflict(
                    "This conversation belongs to another or closed task. Start a new conversation to switch work.".into(),
                ));
            }
            let changed_session = existing
                .remote_session_id
                .as_deref()
                .zip(remote_session_id)
                .is_some_and(|(old, new)| old != new);
            if changed_session && !allow_rebind {
                return Err(Error::SourceConflict(
                    "This conversation already has a different Team session. Check its binding before continuing.".into(),
                ));
            }
            tx.execute(
                "UPDATE companion_team_bindings
                 SET remote_session_id = COALESCE(?1, remote_session_id), model = ?2, updated_at = ?3,
                     next_action = CASE WHEN ?4 THEN NULL ELSE next_action END,
                     digest = CASE WHEN ?4 THEN NULL ELSE digest END,
                     open_loops_json = CASE WHEN ?4 THEN '[]' ELSE open_loops_json END,
                     open_loops_explicit = CASE WHEN ?4 THEN 0 ELSE open_loops_explicit END,
                     progress_edits = CASE WHEN ?4 THEN 0 ELSE progress_edits END,
                     edited_after_request = CASE WHEN ?4 THEN NULL ELSE edited_after_request END,
                     last_published_at = CASE WHEN ?4 THEN NULL ELSE last_published_at END,
                     last_published_ref = CASE WHEN ?4 THEN NULL ELSE last_published_ref END
                 WHERE profile = ?5 AND client = ?6 AND external_session = ?7",
                params![remote_session_id, model, now, changed_session, self.profile(), client, external_session],
            ).map_err(binding_error)?;
        } else {
            tx.execute(
                "INSERT INTO companion_team_bindings
                 (profile, client, external_session, work_ref, remote_session_id, model, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![self.profile(), client, external_session, work_ref, remote_session_id, model, now],
            ).map_err(binding_error)?;
        }
        let result = self
            .get_binding(client, external_session)?
            .ok_or_else(|| Error::NotFound("local companion binding".into()))?;
        tx.commit().map_err(binding_error)?;
        Ok(result)
    }

    pub fn get_binding(
        &self,
        client: &str,
        external_session: &str,
    ) -> Result<Option<CompanionClientBinding>> {
        self.conn
            .query_row(
                "SELECT client, external_session, work_ref, remote_session_id, model, status, next_action, digest, open_loops_json, last_published_at, last_published_ref, created_at, updated_at, open_loops_explicit, claim_id, claim_expires_at, workstation_id, progress_edits, edited_after_request
                 FROM companion_team_bindings WHERE client = ?1 AND external_session = ?2 AND profile = ?3",
                params![client, external_session, self.profile()],
                Self::row_to_binding,
            )
            .optional()
            .map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn record_binding_claim(
        &self,
        client: &str,
        external_session: &str,
        claim_id: &str,
        claim_expires_at: Option<i64>,
        workstation_id: Option<&str>,
    ) -> Result<Option<CompanionClientBinding>> {
        let now = now_millis()?;
        self.conn
            .query_row(
                "UPDATE companion_team_bindings
                 SET claim_id = ?1, claim_expires_at = ?2,
                     workstation_id = COALESCE(?3, workstation_id),
                     updated_at = ?4
                 WHERE client = ?5 AND external_session = ?6 AND profile = ?7 AND status = 'active'
                 RETURNING client, external_session, work_ref, remote_session_id, model, status,
                           next_action, digest, open_loops_json, last_published_at, last_published_ref,
                           created_at, updated_at, open_loops_explicit, claim_id, claim_expires_at, workstation_id, progress_edits, edited_after_request",
                params![
                    claim_id,
                    claim_expires_at,
                    workstation_id,
                    now,
                    client,
                    external_session,
                    self.profile(),
                ],
                Self::row_to_binding,
            )
            .optional()
            .map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn set_binding_workstation(
        &self,
        client: &str,
        external_session: &str,
        workstation_id: &str,
    ) -> Result<()> {
        let now = now_millis()?;
        self.conn
            .execute(
                "UPDATE companion_team_bindings
                 SET workstation_id = ?1, updated_at = ?2
                 WHERE client = ?3 AND external_session = ?4 AND profile = ?5",
                params![
                    workstation_id,
                    now,
                    client,
                    external_session,
                    self.profile()
                ],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let now = now_millis()?;
        self.conn
            .execute(
                "INSERT INTO companion_team_meta (profile, meta_key, meta_value, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(profile, meta_key) DO UPDATE SET meta_value = excluded.meta_value, updated_at = excluded.updated_at",
                params![self.profile(), key, value, now],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT meta_value FROM companion_team_meta WHERE profile = ?1 AND meta_key = ?2",
                params![self.profile(), key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn update_progress(
        &self,
        client: &str,
        external_session: &str,
        next_action: &str,
        digest: Option<&str>,
        open_loops: &[String],
        clear_open_loops: bool,
    ) -> Result<CompanionClientBinding> {
        let loops = if clear_open_loops {
            Some("[]".to_owned())
        } else if open_loops.is_empty() {
            None
        } else {
            Some(serde_json::to_string(open_loops)?)
        };
        // The last successful binding CAS may lag a publication (concurrent
        // edits or a lost response). Anchor each edit to the local send order.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(binding_error)?;
        let binding = self.get_binding(client, external_session)?.ok_or_else(|| {
            Error::NotFound("active local conversation; run `awr client bind` first".into())
        })?;
        // A refused update never consumed the user's edits. A new edit may
        // also have been made while that refusal was on its way back.
        let mut same_draft = false;
        let mut prior = None;
        for (id, rejected) in self.checkpoint_sends(&binding)? {
            same_draft |= binding.edited_after(&id);
            if !rejected {
                prior = Some(id);
                break;
            }
        }
        let mut edits = binding.progress_edits + EDIT_STEP;
        if !same_draft && binding.edited_after_request != prior {
            edits &= !(EDIT_ACTION | EDIT_DIGEST | EDIT_LOOPS);
        }
        edits |= EDIT_ACTION;
        if digest.is_some() {
            edits |= EDIT_DIGEST;
        }
        if loops.is_some() {
            edits |= EDIT_LOOPS;
        }
        let updated = tx
            .query_row(
                "UPDATE companion_team_bindings
                 SET next_action = ?1, digest = COALESCE(?2, digest),
                     open_loops_json = COALESCE(?3, open_loops_json),
                     open_loops_explicit = open_loops_explicit OR ?3 IS NOT NULL, updated_at = ?4,
                     progress_edits = ?8, edited_after_request = ?9
                 WHERE client = ?5 AND external_session = ?6 AND profile = ?7 AND status = 'active'
                 RETURNING client, external_session, work_ref, remote_session_id, model, status,
                           next_action, digest, open_loops_json, last_published_at, last_published_ref,
                           created_at, updated_at, open_loops_explicit, claim_id, claim_expires_at, workstation_id, progress_edits, edited_after_request",
                params![
                    next_action,
                    digest,
                    loops,
                    now_millis()?,
                    client,
                    external_session,
                    self.profile(),
                    edits,
                    prior,
                ],
                Self::row_to_binding,
            )
            .optional()
            .map_err(binding_error)?
            .ok_or_else(|| {
                Error::NotFound("active local conversation; run `awr client bind` first".into())
            })?;
        tx.commit().map_err(binding_error)?;
        Ok(updated)
    }

    /// Only the direct response to a first send proves rejection. A later
    /// access purge can also stop other requests whose outcome is unknown.
    pub fn note_checkpoint_rejection(&self, request: &str, status: u16) -> Result<()> {
        if matches!(status, 400 | 401 | 403 | 404 | 409 | 412 | 422) {
            self.conn
                .execute(
                    "UPDATE companion_team_outbox SET rejected_status=?1
                 WHERE profile=?2 AND request_id=?3 AND op='session.checkpoint'
                   AND state='in_flight' AND attempts=1",
                    params![status, self.profile(), request],
                )
                .map_err(binding_error)?;
        }
        Ok(())
    }

    /// Return sends, newest first, back to the last publication recorded on
    /// this binding. Concurrent edits can prevent several receipts in a row
    /// from updating it. Reconciliation never changes insertion order.
    pub fn checkpoint_sends(
        &self,
        binding: &CompanionClientBinding,
    ) -> Result<Vec<(String, bool)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT request_id, state IN ('conflict','revoked')
                  AND rejected_status IS NOT NULL AND attempts=1
             FROM companion_team_outbox
             WHERE profile=?1 AND work_id=?2 AND session_id=?3 AND op='session.checkpoint'
             ORDER BY rowid DESC",
            )
            .map_err(binding_error)?;
        let rows = stmt
            .query_map(
                params![self.profile(), binding.work_ref, binding.remote_session_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .map_err(binding_error)?;
        let mut sends = Vec::new();
        for row in rows {
            let (id, rejected) = row.map_err(binding_error)?;
            let last = binding.last_published_ref.as_ref() == Some(&id);
            sends.push((id, rejected));
            if last {
                return Ok(sends);
            }
        }
        if let Some(id) = &binding.last_published_ref {
            // The local outbox may have been purged. Keep this reference so
            // the caller cannot silently inherit unverified fields.
            sends.push((id.clone(), false));
        }
        Ok(sends)
    }

    pub fn mark_binding_published(
        &self,
        binding: &CompanionClientBinding,
        published_ref: &str,
    ) -> Result<Option<CompanionClientBinding>> {
        self.record_binding_progress_receipt(binding, published_ref, false, binding)
    }

    pub fn mark_binding_finished(
        &self,
        binding: &CompanionClientBinding,
        published_ref: &str,
    ) -> Result<Option<CompanionClientBinding>> {
        self.record_binding_progress_receipt(binding, published_ref, true, binding)
    }

    /// Record the receipt and the published progress against the original binding snapshot.
    /// Only the action, digest and open items come from `progress`. Return None if another
    /// bind, progress update or finish replaced the snapshot during publication.
    pub fn record_binding_progress_receipt(
        &self,
        binding: &CompanionClientBinding,
        published_ref: &str,
        end_conversation: bool,
        progress: &CompanionClientBinding,
    ) -> Result<Option<CompanionClientBinding>> {
        let now = now_millis()?;
        // Check the progress itself as well: two updates can share a millisecond.
        self.conn
            .query_row(
                "UPDATE companion_team_bindings
                 SET status = CASE WHEN ?14 THEN 'ended' ELSE 'active' END,
                     last_published_at = ?1, last_published_ref = ?2, updated_at = ?1,
                     next_action = ?15, digest = ?16, open_loops_json = ?17, open_loops_explicit = ?18,
                     progress_edits = 0, edited_after_request = NULL
                 WHERE client = ?3 AND external_session = ?4 AND status = 'active'
                   AND work_ref = ?5 AND remote_session_id = ?6 AND updated_at = ?7
                   AND next_action IS ?8 AND digest IS ?9 AND open_loops_json = ?10
                   AND last_published_ref IS ?11 AND open_loops_explicit = ?12 AND profile = ?13
                   AND progress_edits = ?19 AND edited_after_request IS ?20
                 RETURNING client, external_session, work_ref, remote_session_id, model, status,
                           next_action, digest, open_loops_json, last_published_at, last_published_ref,
                           created_at, updated_at, open_loops_explicit, claim_id, claim_expires_at, workstation_id, progress_edits, edited_after_request",
                params![
                    now,
                    published_ref,
                    binding.client,
                    binding.external_session,
                    binding.work_ref,
                    binding.remote_session_id,
                    binding.updated_at,
                    binding.next_action,
                    binding.digest,
                    serde_json::to_string(&binding.open_loops)?,
                    binding.last_published_ref,
                    binding.open_loops_explicit,
                    self.profile(),
                    end_conversation,
                    progress.next_action,
                    progress.digest,
                    serde_json::to_string(&progress.open_loops)?,
                    progress.open_loops_explicit,
                    binding.progress_edits,
                    binding.edited_after_request,
                ],
                Self::row_to_binding,
            )
            .optional()
            .map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn list_active_bindings(&self) -> Result<Vec<CompanionClientBinding>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT client, external_session, work_ref, remote_session_id, model, status, next_action, digest, open_loops_json, last_published_at, last_published_ref, created_at, updated_at, open_loops_explicit, claim_id, claim_expires_at, workstation_id, progress_edits, edited_after_request
                 FROM companion_team_bindings
                 WHERE status = 'active' AND profile = ?1
                 ORDER BY updated_at DESC",
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([self.profile()], Self::row_to_binding)
            .map_err(|e| Error::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| Error::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn count_hook_events(
        &self,
        client: &str,
        external_session: &str,
        event_kind: &str,
        summary_contains: &str,
    ) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_team_hook_events
                 WHERE client = ?1 AND external_session = ?2 AND event_kind = ?3 AND INSTR(summary, ?4) > 0 AND profile = ?5",
                params![client, external_session, event_kind, summary_contains, self.profile()],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(count.max(0) as usize)
    }

    pub fn record_hook_event(
        &self,
        client: &str,
        external_session: &str,
        event_kind: &str,
        work_ref: Option<&str>,
        summary: &str,
    ) -> Result<Value> {
        let id = Id::new().to_string();
        let now = now_millis()?;
        self.conn
            .execute(
                "INSERT INTO companion_team_hook_events (id, client, external_session, event_kind, work_ref, summary, created_at, profile)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, client, external_session, event_kind, work_ref, summary, now, self.profile()],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(json!({
            "id": id,
            "client": client,
            "external_session": external_session,
            "event_kind": event_kind,
            "work_ref": work_ref,
            "summary": summary,
            "created_at": now,
        }))
    }

    pub fn add_note(
        &self,
        title: &str,
        body: &str,
        work_ref: Option<&str>,
        kind: &str,
    ) -> Result<CompanionNote> {
        let title = title.trim();
        if title.is_empty() || title.len() > 256 {
            return Err(Error::InvalidInput(
                "personal item title must be nonempty and at most 256 bytes".into(),
            ));
        }
        if !matches!(kind, "task" | "note" | "scratch") {
            return Err(Error::InvalidInput(
                "kind must be one of: task, note, scratch".into(),
            ));
        }
        let id = Id::new().to_string();
        let now = now_millis()?;
        if let Some(scope) = &self.team_scope {
            self.conn.execute(
                "INSERT INTO companion_team_notes (id, work_ref, kind, title, body, created_at, updated_at, note_scope)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
                params![id, work_ref, kind, title, body, now, scope],
            )
        } else {
            self.conn.execute(
                "INSERT INTO companion_notes (id, work_ref, kind, title, body, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?6)",
                params![id, work_ref, kind, title, body, now],
            )
        }
        .map_err(|e| Error::Storage(e.to_string()))?;
        self.get_note(&id)?
            .ok_or_else(|| Error::NotFound("personal item".into()))
    }

    pub fn get_note(&self, id: &str) -> Result<Option<CompanionNote>> {
        self.conn
            .query_row(
                "SELECT id, work_ref, kind, title, body, status, promoted_ref, created_at, updated_at
                 FROM all_companion_notes WHERE id = ?1 AND note_scope IS ?2",
                params![id, self.team_scope],
                Self::row_to_note,
            )
            .optional()
            .map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn list_notes(
        &self,
        work_ref: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<CompanionNote>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, work_ref, kind, title, body, status, promoted_ref, created_at, updated_at
                 FROM all_companion_notes
                 WHERE (?1 IS NULL OR work_ref = ?1)
                   AND (?2 IS NULL OR status = ?2)
                   AND note_scope IS ?3
                 ORDER BY updated_at DESC, id DESC",
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(
                params![work_ref, status, self.team_scope],
                Self::row_to_note,
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| Error::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn mark_note_done(&self, id: &str) -> Result<CompanionNote> {
        self.update_note_status(id, "done", None)
    }

    pub fn mark_note_promoted(&self, id: &str, promoted_ref: &str) -> Result<CompanionNote> {
        self.update_note_status(id, "promoted", Some(promoted_ref))
    }

    fn update_note_status(
        &self,
        id: &str,
        status: &str,
        promoted_ref: Option<&str>,
    ) -> Result<CompanionNote> {
        let now = now_millis()?;
        let changed = if let Some(scope) = &self.team_scope {
            self.conn.execute(
                "UPDATE companion_team_notes SET status = ?1, promoted_ref = COALESCE(?2, promoted_ref), updated_at = ?3
                 WHERE id = ?4 AND note_scope = ?5",
                params![status, promoted_ref, now, id, scope],
            )
        } else {
            self.conn.execute(
                "UPDATE companion_notes SET status = ?1, promoted_ref = COALESCE(?2, promoted_ref), updated_at = ?3 WHERE id = ?4",
                params![status, promoted_ref, now, id],
            )
        }
        .map_err(|e| Error::Storage(e.to_string()))?;
        if changed == 0 {
            return Err(Error::NotFound(format!("personal item {id}")));
        }
        self.get_note(id)?
            .ok_or_else(|| Error::NotFound(format!("personal item {id}")))
    }

    pub fn enqueue_outbox(
        &self,
        draft: &OutboxEntryDraft,
    ) -> std::result::Result<OutboxEntry, OutboxEnqueueError> {
        self.enqueue_outbox_with_limits(draft, &OutboxLimits::default())
    }

    pub fn enqueue_outbox_with_limits(
        &self,
        draft: &OutboxEntryDraft,
        limits: &OutboxLimits,
    ) -> std::result::Result<OutboxEntry, OutboxEnqueueError> {
        if draft.request_id.trim().is_empty()
            || draft.project_key.trim().is_empty()
            || draft.work_id.trim().is_empty()
            || draft.op.trim().is_empty()
        {
            return Err(Error::InvalidInput(
                "outbox entry requires nonempty request_id, project_key, work_id, and op".into(),
            )
            .into());
        }
        let (_, payload_json, payload_hash) = sanitize_outbox_payload(&draft.payload)?;
        let expected_versions_json =
            serde_json::to_string(&canonical_json(&draft.expected_versions))
                .map_err(|e| Error::InvalidInput(format!("invalid expected_versions JSON: {e}")))?;
        let ttl_ms = draft.ttl_ms.unwrap_or(limits.default_ttl_ms).max(1);
        let now = now_millis()?;
        let expires_at = now.saturating_add(ttl_ms);

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|e| Error::Storage(e.to_string()))?;

        if let Some(existing) = self.get_outbox_entry_in(&tx, self.profile(), &draft.request_id)? {
            if existing.payload_hash != payload_hash {
                return Err(Error::SourceConflict(format!(
                    "outbox request_id `{}` already exists with a different payload hash",
                    draft.request_id
                ))
                .into());
            }
            tx.commit().map_err(|e| Error::Storage(e.to_string()))?;
            return Ok(existing);
        }

        let (pending_count, pending_bytes): (i64, i64) = tx
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(payload_json AS BLOB))), 0)
                 FROM companion_team_outbox
                 WHERE profile = ?1 AND state IN ('pending', 'in_flight')",
                [self.profile()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let pending_count = pending_count.max(0) as usize;
        let pending_bytes = pending_bytes.max(0) as usize;
        let next_bytes = pending_bytes.saturating_add(payload_json.len());
        if pending_count >= limits.max_pending || next_bytes > limits.max_payload_bytes {
            return Err(OutboxEnqueueError::OutboxFull(OutboxFullError {
                profile: self.profile().to_owned(),
                pending_count,
                max_pending: limits.max_pending,
                pending_bytes,
                max_payload_bytes: limits.max_payload_bytes,
            }));
        }

        tx.execute(
            "INSERT INTO companion_team_outbox
             (profile, request_id, project_key, actor_id, client_id, work_id, session_id, op,
              semantic_summary, payload_json, payload_hash, expected_versions_json, state,
              attempts, next_retry_at, created_at, updated_at, expires_at, last_error, receipt_ref)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 0, NULL, ?13, ?13, ?14, NULL, NULL)",
            params![
                self.profile(),
                draft.request_id,
                draft.project_key,
                draft.actor_id,
                draft.client_id,
                draft.work_id,
                draft.session_id,
                draft.op,
                draft.semantic_summary,
                payload_json,
                payload_hash,
                expected_versions_json,
                now,
                expires_at,
            ],
        )
        .map_err(|e| Error::Storage(e.to_string()))?;

        let entry = self
            .get_outbox_entry_in(&tx, self.profile(), &draft.request_id)?
            .ok_or_else(|| Error::NotFound("outbox entry".into()))?;
        tx.commit().map_err(|e| Error::Storage(e.to_string()))?;
        Ok(entry)
    }

    pub fn get_outbox_entry(&self, request_id: &str) -> Result<Option<OutboxEntry>> {
        self.get_outbox_entry_in(&self.conn, self.profile(), request_id)
    }

    fn get_outbox_entry_in(
        &self,
        conn: &Connection,
        profile: &str,
        request_id: &str,
    ) -> Result<Option<OutboxEntry>> {
        conn.query_row(
            "SELECT profile, request_id, project_key, actor_id, client_id, work_id, session_id,
                    op, semantic_summary, payload_json, payload_hash, expected_versions_json,
                    state, attempts, next_retry_at, created_at, updated_at, expires_at,
                    last_error, receipt_ref
             FROM companion_team_outbox
             WHERE profile = ?1 AND request_id = ?2",
            params![profile, request_id],
            Self::row_to_outbox,
        )
        .optional()
        .map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn list_pending_outbox(&self) -> Result<Vec<OutboxEntry>> {
        self.list_outbox(Some(&[OutboxState::Pending, OutboxState::InFlight]))
    }

    pub fn list_outbox(&self, states: Option<&[OutboxState]>) -> Result<Vec<OutboxEntry>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT profile, request_id, project_key, actor_id, client_id, work_id, session_id,
                        op, semantic_summary, payload_json, payload_hash, expected_versions_json,
                        state, attempts, next_retry_at, created_at, updated_at, expires_at,
                        last_error, receipt_ref
                 FROM companion_team_outbox
                 WHERE profile = ?1
                 ORDER BY created_at ASC, request_id ASC",
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([self.profile()], Self::row_to_outbox)
            .map_err(|e| Error::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            let entry = row.map_err(|e| Error::Storage(e.to_string()))?;
            if states.is_none_or(|allowed| allowed.contains(&entry.state)) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    pub fn mark_outbox_in_flight(&self, request_id: &str) -> Result<OutboxEntry> {
        let now = now_millis()?;
        let changed = self
            .conn
            .execute(
                "UPDATE companion_team_outbox
                 SET state = 'in_flight', attempts = attempts + 1, updated_at = ?1, rejected_status = NULL
                 WHERE profile = ?2 AND request_id = ?3",
                params![now, self.profile(), request_id],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        if changed == 0 {
            return Err(Error::NotFound(format!("outbox entry {request_id}")));
        }
        self.get_outbox_entry(request_id)?
            .ok_or_else(|| Error::NotFound(format!("outbox entry {request_id}")))
    }

    pub fn mark_outbox_committed(
        &self,
        request_id: &str,
        receipt_ref: Option<&str>,
        committed_project_revision: Option<&str>,
        receipt_json: &Value,
    ) -> Result<OutboxEntry> {
        ensure_no_credentials(receipt_json)?;
        let now = now_millis()?;
        let receipt_str = serde_json::to_string(&canonical_json(receipt_json))?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|e| Error::Storage(e.to_string()))?;
        let existing = self
            .get_outbox_entry_in(&tx, self.profile(), request_id)?
            .ok_or_else(|| Error::NotFound(format!("outbox entry {request_id}")))?;
        tx.execute(
            "UPDATE companion_team_outbox
             SET state = 'committed', next_retry_at = NULL, last_error = NULL,
                 receipt_ref = COALESCE(?1, receipt_ref), updated_at = ?2
             WHERE profile = ?3 AND request_id = ?4",
            params![receipt_ref, now, self.profile(), request_id],
        )
        .map_err(|e| Error::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO companion_team_receipts
             (profile, request_id, op, work_id, committed_project_revision, receipt_json, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(profile, request_id) DO UPDATE SET
                 committed_project_revision = COALESCE(excluded.committed_project_revision, companion_team_receipts.committed_project_revision),
                 receipt_json = excluded.receipt_json,
                 recorded_at = excluded.recorded_at",
            params![
                self.profile(),
                request_id,
                existing.op,
                existing.work_id,
                committed_project_revision,
                receipt_str,
                now,
            ],
        )
        .map_err(|e| Error::Storage(e.to_string()))?;
        let updated = self
            .get_outbox_entry_in(&tx, self.profile(), request_id)?
            .ok_or_else(|| Error::NotFound(format!("outbox entry {request_id}")))?;
        tx.commit().map_err(|e| Error::Storage(e.to_string()))?;
        Ok(updated)
    }

    pub fn mark_outbox_retry_scheduled(
        &self,
        request_id: &str,
        next_retry_at: i64,
        last_error: &str,
    ) -> Result<OutboxEntry> {
        self.update_outbox_state(
            request_id,
            OutboxState::Pending,
            Some(next_retry_at),
            Some(last_error),
        )
    }

    pub fn mark_outbox_manual_check(
        &self,
        request_id: &str,
        last_error: &str,
    ) -> Result<OutboxEntry> {
        self.update_outbox_state(request_id, OutboxState::ManualCheck, None, Some(last_error))
    }

    pub fn mark_outbox_expired(&self, request_id: &str, last_error: &str) -> Result<OutboxEntry> {
        self.update_outbox_state(request_id, OutboxState::Expired, None, Some(last_error))
    }

    pub fn mark_outbox_conflict(&self, request_id: &str, last_error: &str) -> Result<OutboxEntry> {
        self.update_outbox_state(request_id, OutboxState::Conflict, None, Some(last_error))
    }

    fn update_outbox_state(
        &self,
        request_id: &str,
        state: OutboxState,
        next_retry_at: Option<i64>,
        last_error: Option<&str>,
    ) -> Result<OutboxEntry> {
        let now = now_millis()?;
        let sanitized_error = last_error.map(sanitize_error_summary);
        let changed = self
            .conn
            .execute(
                "UPDATE companion_team_outbox
                 SET state = ?1, next_retry_at = ?2, last_error = ?3, updated_at = ?4
                 WHERE profile = ?5 AND request_id = ?6",
                params![
                    state.as_str(),
                    next_retry_at,
                    sanitized_error,
                    now,
                    self.profile(),
                    request_id,
                ],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        if changed == 0 {
            return Err(Error::NotFound(format!("outbox entry {request_id}")));
        }
        self.get_outbox_entry(request_id)?
            .ok_or_else(|| Error::NotFound(format!("outbox entry {request_id}")))
    }

    pub fn get_cached_receipt(&self, request_id: &str) -> Result<Option<CachedTeamReceipt>> {
        self.conn
            .query_row(
                "SELECT profile, request_id, op, work_id, committed_project_revision, receipt_json, recorded_at
                 FROM companion_team_receipts
                 WHERE profile = ?1 AND request_id = ?2",
                params![self.profile(), request_id],
                Self::row_to_receipt,
            )
            .optional()
            .map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn list_cached_receipts(&self) -> Result<Vec<CachedTeamReceipt>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT profile, request_id, op, work_id, committed_project_revision, receipt_json, recorded_at
                 FROM companion_team_receipts
                 WHERE profile = ?1
                 ORDER BY recorded_at DESC, request_id DESC",
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([self.profile()], Self::row_to_receipt)
            .map_err(|e| Error::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| Error::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn purge_current_profile_on_revocation(&self) -> Result<RevocationPurgeReport> {
        self.purge_shared_cache_on_revocation(self.profile())
    }

    /// Stops all pending/in-flight outbox entries for `profile` by marking them `'revoked'`
    /// and deletes cached shared Team receipts for that profile, while preserving private
    /// local unsent `companion_team_notes` drafts completely untouched.
    pub fn purge_shared_cache_on_revocation(&self, profile: &str) -> Result<RevocationPurgeReport> {
        let now = now_millis()?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|e| Error::Storage(e.to_string()))?;
        let revoked_outbox_count = tx
            .execute(
                "UPDATE companion_team_outbox
                 SET state = 'revoked', next_retry_at = NULL, updated_at = ?1,
                     last_error = COALESCE(last_error, 'Team access revoked; automatic replay stopped')
                 WHERE profile = ?2 AND state IN ('pending', 'in_flight')",
                params![now, profile],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let deleted_receipt_count = tx
            .execute(
                "DELETE FROM companion_team_receipts WHERE profile = ?1",
                [profile],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let preserved_notes_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM companion_team_notes WHERE note_scope = ?1",
                [profile],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        tx.commit().map_err(|e| Error::Storage(e.to_string()))?;
        Ok(RevocationPurgeReport {
            profile: profile.to_owned(),
            revoked_outbox_count,
            deleted_receipt_count,
            preserved_notes_count: preserved_notes_count.max(0) as usize,
        })
    }

    pub fn count_unscoped_notes(&self) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM companion_notes", [], |r| r.get(0))
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(count.max(0) as usize)
    }

    /// Cleans up local companion records for the current Team profile during `awr team leave`.
    /// Refuses to discard unsynced/unconfirmed outbox entries unless `discard_unsynced` is true.
    /// When `keep_local_notes` is true, Team-scoped private notes are preserved by moving them
    /// into unscoped `companion_notes` so they remain accessible via `awr personal list`.
    pub fn leave_team_profile(
        &self,
        discard_unsynced: bool,
        keep_local_notes: bool,
        purge_cache: bool,
    ) -> Result<TeamLeaveCompanionReport> {
        let profile = self.profile().to_owned();
        let now = now_millis()?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|e| Error::Storage(e.to_string()))?;

        let unsynced_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM companion_team_outbox
                 WHERE profile = ?1
                   AND state IN ('pending', 'in_flight', 'manual_check', 'conflict', 'expired')",
                [&profile],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let unsynced_count = unsynced_count.max(0) as usize;
        if unsynced_count > 0 && !discard_unsynced {
            return Err(Error::RuleViolation(format!(
                "refusing to leave Team profile with {unsynced_count} unsynced local outbox command(s); sync first or pass --discard-unsynced"
            )));
        }

        let discarded_outbox_count = if purge_cache {
            tx.execute(
                "DELETE FROM companion_team_outbox WHERE profile = ?1",
                [&profile],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
            unsynced_count
        } else if discard_unsynced && unsynced_count > 0 {
            tx.execute(
                "DELETE FROM companion_team_outbox
                 WHERE profile = ?1
                   AND state IN ('pending', 'in_flight', 'manual_check', 'conflict', 'expired')",
                [&profile],
            )
            .map_err(|e| Error::Storage(e.to_string()))?
        } else {
            0
        };

        let (ended_bindings_count, deleted_bindings_count) = if purge_cache {
            let deleted = tx
                .execute(
                    "DELETE FROM companion_team_bindings WHERE profile = ?1",
                    [&profile],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            (0, deleted)
        } else {
            let ended = tx
                .execute(
                    "UPDATE companion_team_bindings
                     SET status = 'ended', updated_at = ?1
                     WHERE profile = ?2 AND status = 'active'",
                    params![now, &profile],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            (ended, 0)
        };

        let (deleted_receipt_count, deleted_hook_events_count, deleted_meta_count) = if purge_cache
        {
            let receipts = tx
                .execute(
                    "DELETE FROM companion_team_receipts WHERE profile = ?1",
                    [&profile],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            let hooks = tx
                .execute(
                    "DELETE FROM companion_team_hook_events WHERE profile = ?1",
                    [&profile],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            let meta = tx
                .execute(
                    "DELETE FROM companion_team_meta WHERE profile = ?1",
                    [&profile],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            (receipts, hooks, meta)
        } else {
            (0, 0, 0)
        };

        let (migrated_notes_count, deleted_team_notes_count) = if keep_local_notes {
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO companion_notes
                     (id, work_ref, kind, title, body, status, promoted_ref, created_at, updated_at)
                     SELECT id, work_ref, kind, title, body, status, promoted_ref, created_at, updated_at
                     FROM companion_team_notes
                     WHERE note_scope = ?1",
                    [&profile],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            tx.execute(
                "DELETE FROM companion_team_notes WHERE note_scope = ?1",
                [&profile],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
            (inserted, 0)
        } else {
            let deleted = tx
                .execute(
                    "DELETE FROM companion_team_notes WHERE note_scope = ?1",
                    [&profile],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            (0, deleted)
        };

        let preserved_notes_count: i64 = tx
            .query_row("SELECT COUNT(*) FROM companion_notes", [], |r| r.get(0))
            .map_err(|e| Error::Storage(e.to_string()))?;

        tx.commit().map_err(|e| Error::Storage(e.to_string()))?;
        Ok(TeamLeaveCompanionReport {
            profile,
            discarded_outbox_count,
            ended_bindings_count,
            deleted_bindings_count,
            deleted_receipt_count,
            deleted_hook_events_count,
            deleted_meta_count,
            migrated_notes_count,
            deleted_team_notes_count,
            preserved_notes_count: preserved_notes_count.max(0) as usize,
        })
    }

    fn row_to_binding(row: &rusqlite::Row<'_>) -> rusqlite::Result<CompanionClientBinding> {
        let loops_raw: String = row.get(8)?;
        let open_loops: Vec<String> = serde_json::from_str(&loops_raw).unwrap_or_default();
        Ok(CompanionClientBinding {
            client: row.get(0)?,
            external_session: row.get(1)?,
            work_ref: row.get(2)?,
            remote_session_id: row.get(3)?,
            model: row.get(4)?,
            status: row.get(5)?,
            next_action: row.get(6)?,
            digest: row.get(7)?,
            open_loops,
            open_loops_explicit: row.get(13)?,
            last_published_at: row.get(9)?,
            last_published_ref: row.get(10)?,
            claim_id: row.get(14)?,
            claim_expires_at: row.get(15)?,
            workstation_id: row.get(16)?,
            progress_edits: row.get(17)?,
            edited_after_request: row.get(18)?,
            created_at: row.get(11)?,
            updated_at: row.get(12)?,
        })
    }

    fn row_to_outbox(row: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxEntry> {
        let state_raw: String = row.get(12)?;
        let state = OutboxState::parse(&state_raw).map_err(|_| {
            rusqlite::Error::FromSqlConversionFailure(
                12,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid outbox state: {state_raw}"),
                )),
            )
        })?;
        let attempts: i64 = row.get(13)?;
        Ok(OutboxEntry {
            profile: row.get(0)?,
            request_id: row.get(1)?,
            project_key: row.get(2)?,
            actor_id: row.get(3)?,
            client_id: row.get(4)?,
            work_id: row.get(5)?,
            session_id: row.get(6)?,
            op: row.get(7)?,
            semantic_summary: row.get(8)?,
            payload_json: row.get(9)?,
            payload_hash: row.get(10)?,
            expected_versions_json: row.get(11)?,
            state,
            attempts: attempts.max(0) as u32,
            next_retry_at: row.get(14)?,
            created_at: row.get(15)?,
            updated_at: row.get(16)?,
            expires_at: row.get(17)?,
            last_error: row.get(18)?,
            receipt_ref: row.get(19)?,
        })
    }

    fn row_to_receipt(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedTeamReceipt> {
        Ok(CachedTeamReceipt {
            profile: row.get(0)?,
            request_id: row.get(1)?,
            op: row.get(2)?,
            work_id: row.get(3)?,
            committed_project_revision: row.get(4)?,
            receipt_json: row.get(5)?,
            recorded_at: row.get(6)?,
        })
    }

    fn row_to_note(row: &rusqlite::Row<'_>) -> rusqlite::Result<CompanionNote> {
        Ok(CompanionNote {
            id: row.get(0)?,
            work_ref: row.get(1)?,
            kind: row.get(2)?,
            title: row.get(3)?,
            body: row.get(4)?,
            status: row.get(5)?,
            promoted_ref: row.get(6)?,
            created_at: row.get(7)?,
            updated_at: row.get(8)?,
        })
    }
}

fn ensure_team_binding_columns(conn: &Connection) -> Result<()> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(companion_team_bindings)")
        .map_err(|e| Error::Storage(e.to_string()))?;
    let existing: Vec<String> = stmt
        .query_map([], |r| r.get(1))
        .map_err(|e| Error::Storage(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| Error::Storage(e.to_string()))?;
    for (col, ddl) in [
        (
            "claim_id",
            "ALTER TABLE companion_team_bindings ADD COLUMN claim_id TEXT",
        ),
        (
            "claim_expires_at",
            "ALTER TABLE companion_team_bindings ADD COLUMN claim_expires_at INTEGER",
        ),
        (
            "workstation_id",
            "ALTER TABLE companion_team_bindings ADD COLUMN workstation_id TEXT",
        ),
        (
            "progress_edits",
            "ALTER TABLE companion_team_bindings ADD COLUMN progress_edits INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "edited_after_request",
            "ALTER TABLE companion_team_bindings ADD COLUMN edited_after_request TEXT",
        ),
    ] {
        if !existing.iter().any(|c| c == col) {
            conn.execute(ddl, []).map_err(|e| {
                Error::Storage(format!("migrating companion_team_bindings.{col}: {e}"))
            })?;
        }
    }
    Ok(())
}

fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonical_json(v)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json).collect()),
        other => other.clone(),
    }
}

fn ensure_no_credentials(value: &Value) -> Result<()> {
    awr_core::ensure_public_value(value).map_err(|_| {
        Error::RuleViolation(
            "outbox payload or receipt must not contain credentials or secrets".into(),
        )
    })?;
    scan_for_credential_markers(value)
}

fn scan_for_credential_markers(value: &Value) -> Result<()> {
    match value {
        Value::String(s) => {
            let lower = s.to_ascii_lowercase();
            if lower.contains("bearer ") || lower.contains("authorization:") {
                return Err(Error::RuleViolation(
                    "outbox payload must not contain Bearer tokens or Authorization headers".into(),
                ));
            }
        }
        Value::Array(items) => {
            for item in items {
                scan_for_credential_markers(item)?;
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let key_lower = k.to_ascii_lowercase();
                if FORBIDDEN_CREDENTIAL_KEY_FRAGMENTS
                    .iter()
                    .any(|frag| key_lower.contains(frag))
                {
                    return Err(Error::RuleViolation(format!(
                        "outbox payload must not contain credential field `{k}`"
                    )));
                }
                scan_for_credential_markers(v)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Filters a command payload to the allowlisted shared command envelope fields,
/// rejects any credential or secret material, and returns canonical JSON + SHA-256 hash.
pub fn sanitize_outbox_payload(payload: &Value) -> Result<(Value, String, String)> {
    let Some(obj) = payload.as_object() else {
        return Err(Error::InvalidInput(
            "outbox command payload must be a JSON object".into(),
        ));
    };
    ensure_no_credentials(payload)?;
    let mut sanitized = serde_json::Map::new();
    for (k, v) in obj {
        if ALLOWED_OUTBOX_ENVELOPE_KEYS.contains(&k.as_str()) {
            sanitized.insert(k.clone(), canonical_json(v));
        }
    }
    if sanitized.is_empty() {
        return Err(Error::InvalidInput(
            "outbox payload contains no allowed Team command envelope fields".into(),
        ));
    }
    let canonical = Value::Object(sanitized);
    let json_text = serde_json::to_string(&canonical)?;
    let hash = format!("{:x}", Sha256::digest(json_text.as_bytes()));
    Ok((canonical, json_text, hash))
}

fn sanitize_error_summary(raw: &str) -> String {
    let trimmed = raw.trim();
    let max_bytes = 512;
    let mut end = trimmed.len().min(max_bytes);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end]
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_edits_survive_reconnect_and_identical_writes_invalidate_old_receipts() {
        let root = std::env::temp_dir().join(format!("awr-progress-{}", Id::new()));
        let store = LocalCompanionStore::open(&root).unwrap();
        store
            .attach_binding("host", "thread", "work", Some("session"), "model")
            .unwrap();
        let action = store
            .update_progress("host", "thread", "Verify", None, &[], false)
            .unwrap();
        assert!(action.action_edited() && !action.digest_edited() && !action.loops_edited());
        let digest = store
            .update_progress("host", "thread", "Verify", Some("Draft"), &[], false)
            .unwrap();
        assert!(digest.digest_edited() && !digest.loops_edited());
        let clear = || {
            store
                .update_progress("host", "thread", "Verify", None, &[], true)
                .unwrap()
        };
        clear();
        let mut previous = store
            .attach_binding("host", "thread", "work", Some("session"), "model")
            .unwrap();
        assert!(previous.action_edited() && previous.digest_edited() && previous.loops_edited());
        assert!(json!(previous).get("progress_edits").is_none());
        let repeated = clear();
        previous.updated_at = repeated.updated_at;
        assert!(
            store
                .mark_binding_finished(&previous, "stale")
                .unwrap()
                .is_none()
        );
        let saved = store
            .mark_binding_published(&repeated, "current")
            .unwrap()
            .unwrap();
        assert!(!saved.action_edited() && !saved.digest_edited() && !saved.loops_edited());
        assert!(saved.open_loops_explicit && saved.open_loops.is_empty());

        let again = clear();
        assert!(again.action_edited() && !again.digest_edited() && again.loops_edited());
        let switched = store
            .upsert_binding("host", "thread", "work", Some("new"), "model")
            .unwrap();
        assert!(!switched.action_edited() && !switched.digest_edited() && !switched.loops_edited());
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_bindings_keep_their_progress_without_new_edit_flags() {
        let root = std::env::temp_dir().join(format!("awr-progress-{}", Id::new()));
        let store = LocalCompanionStore::open(&root).unwrap();
        store
            .attach_binding("host", "thread", "work", Some("session"), "model")
            .unwrap();
        store
            .update_progress("host", "thread", "Verify", Some("Draft"), &[], true)
            .unwrap();
        store
            .conn
            .execute_batch(
                "ALTER TABLE companion_team_bindings DROP COLUMN progress_edits;
             ALTER TABLE companion_team_bindings DROP COLUMN edited_after_request;
             ALTER TABLE companion_team_outbox DROP COLUMN rejected_status;",
            )
            .unwrap();
        drop(store);

        let upgraded = LocalCompanionStore::open(&root).unwrap();
        let binding = upgraded.list_active_bindings().unwrap().pop().unwrap();
        assert_eq!(binding.next_action.as_deref(), Some("Verify"));
        assert_eq!(binding.digest.as_deref(), Some("Draft"));
        assert!(binding.open_loops_explicit && binding.open_loops.is_empty());
        assert!(!binding.action_edited() && !binding.digest_edited() && !binding.loops_edited());
        assert!(upgraded.checkpoint_sends(&binding).unwrap().is_empty());
        drop(upgraded);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn revocation_does_not_turn_uncertain_sends_into_rejections() {
        let root = std::env::temp_dir().join(format!("awr-progress-{}", Id::new()));
        let store = LocalCompanionStore::open(&root).unwrap();
        let binding = store
            .attach_binding("host", "thread", "work", Some("session"), "model")
            .unwrap();
        for id in ["unresolved", "retry", "denied"] {
            store.enqueue_outbox(&OutboxEntryDraft {
                request_id: id.into(),
                project_key: "demo".into(),
                actor_id: None, client_id: None,
                work_id: "work".into(),
                session_id: Some("session".into()),
                op: "session.checkpoint".into(),
                semantic_summary: "Check credit".into(),
                payload: json!({"op":"session.checkpoint","request_id":id,"work_id":"work","args":{"session_id":"session"}}),
                expected_versions: json!({}), ttl_ms: None,
            }).unwrap();
            store.mark_outbox_in_flight(id).unwrap();
        }
        store.mark_outbox_in_flight("retry").unwrap();
        store.note_checkpoint_rejection("retry", 403).unwrap();
        store.note_checkpoint_rejection("denied", 403).unwrap();
        store.purge_current_profile_on_revocation().unwrap();
        assert_eq!(
            store.checkpoint_sends(&binding).unwrap(),
            vec![
                ("denied".into(), true),
                ("retry".into(), false),
                ("unresolved".into(), false)
            ]
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn progress_receipt_preserves_concurrent_edits_and_binding_identity() {
        let root = std::env::temp_dir().join(format!("awr-progress-{}", Id::new()));
        let store = LocalCompanionStore::open(&root).unwrap();
        let mut original = store
            .attach_binding("host", "thread", "work", Some("session"), "model")
            .unwrap();
        let edited = LocalCompanionStore::open(&root)
            .unwrap()
            .update_progress(
                "host",
                "thread",
                "Verify",
                Some("Draft"),
                &["Review".into()],
                false,
            )
            .unwrap();
        // Exercise the field comparisons even if the two writes took different milliseconds.
        original.updated_at = edited.updated_at;
        assert!(
            store
                .record_binding_progress_receipt(&original, "late", true, &original)
                .unwrap()
                .is_none()
        );

        let mut progress = original.clone();
        progress.remote_session_id = Some("other".into());
        progress.model = "other".into();
        progress.next_action = Some("Reconcile".into());
        let saved = store
            .record_binding_progress_receipt(&edited, "published", false, &progress)
            .unwrap()
            .unwrap();
        assert_eq!(saved.remote_session_id, edited.remote_session_id);
        assert_eq!(saved.model, edited.model);
        assert_eq!(saved.status, "active");
        assert_eq!(saved.last_published_ref.as_deref(), Some("published"));
        assert_eq!(saved.next_action, progress.next_action);
        assert!(saved.digest.is_none());
        assert!(saved.open_loops.is_empty());
        assert!(!saved.open_loops_explicit);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}
