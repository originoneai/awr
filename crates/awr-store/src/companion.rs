use awr_core::{Error, Id, Result, now_millis};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const COMPANION_DB_REL_PATH: &str = ".awr/local-companion.db";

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
    pub created_at: i64,
    pub updated_at: i64,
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
             );",
        )
        .map_err(|e| Error::Storage(format!("initializing local companion schema: {e}")))?;
        Ok(Self {
            conn,
            team_scope: None,
        })
    }

    pub fn with_team_scope(mut self, scope: String) -> Self {
        self.team_scope = Some(scope);
        self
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
        Ok(CompanionSummary {
            db_exists: true,
            active_bindings: active_bindings as usize,
            open_notes: open_notes as usize,
            done_notes: done_notes as usize,
            promoted_notes: promoted_notes as usize,
            hook_events: hook_events as usize,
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
                "SELECT client, external_session, work_ref, remote_session_id, model, status, next_action, digest, open_loops_json, last_published_at, last_published_ref, created_at, updated_at, open_loops_explicit
                 FROM companion_team_bindings WHERE client = ?1 AND external_session = ?2 AND profile = ?3",
                params![client, external_session, self.profile()],
                Self::row_to_binding,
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
        self.conn
            .query_row(
                "UPDATE companion_team_bindings
                 SET next_action = ?1, digest = COALESCE(?2, digest),
                     open_loops_json = COALESCE(?3, open_loops_json),
                     open_loops_explicit = open_loops_explicit OR ?3 IS NOT NULL, updated_at = ?4
                 WHERE client = ?5 AND external_session = ?6 AND profile = ?7 AND status = 'active'
                 RETURNING client, external_session, work_ref, remote_session_id, model, status,
                           next_action, digest, open_loops_json, last_published_at, last_published_ref,
                           created_at, updated_at, open_loops_explicit",
                params![
                    next_action,
                    digest,
                    loops,
                    now_millis()?,
                    client,
                    external_session,
                    self.profile()
                ],
                Self::row_to_binding,
            )
            .optional()
            .map_err(binding_error)?
            .ok_or_else(|| {
                Error::NotFound("active local conversation; run `awr client bind` first".into())
            })
    }

    pub fn mark_binding_published(
        &self,
        binding: &CompanionClientBinding,
        published_ref: &str,
    ) -> Result<Option<CompanionClientBinding>> {
        self.record_binding_receipt(binding, published_ref, false)
    }

    pub fn mark_binding_finished(
        &self,
        binding: &CompanionClientBinding,
        published_ref: &str,
    ) -> Result<Option<CompanionClientBinding>> {
        self.record_binding_receipt(binding, published_ref, true)
    }

    /// A checkpoint receipt applies only to the conversation snapshot that was published.
    /// Return None if a concurrent bind, progress update or finish replaced that snapshot.
    fn record_binding_receipt(
        &self,
        binding: &CompanionClientBinding,
        published_ref: &str,
        end_conversation: bool,
    ) -> Result<Option<CompanionClientBinding>> {
        let now = now_millis()?;
        // Check the progress itself as well: two updates can share a millisecond.
        self.conn
            .query_row(
                "UPDATE companion_team_bindings
                 SET status = CASE WHEN ?14 THEN 'ended' ELSE 'active' END, last_published_at = ?1, last_published_ref = ?2, updated_at = ?1
                 WHERE client = ?3 AND external_session = ?4 AND status = 'active'
                   AND work_ref = ?5 AND remote_session_id = ?6 AND updated_at = ?7
                   AND next_action IS ?8 AND digest IS ?9 AND open_loops_json = ?10
                   AND last_published_ref IS ?11 AND open_loops_explicit = ?12 AND profile = ?13
                 RETURNING client, external_session, work_ref, remote_session_id, model, status,
                           next_action, digest, open_loops_json, last_published_at, last_published_ref,
                           created_at, updated_at, open_loops_explicit",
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
                "SELECT client, external_session, work_ref, remote_session_id, model, status, next_action, digest, open_loops_json, last_published_at, last_published_ref, created_at, updated_at, open_loops_explicit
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
            created_at: row.get(11)?,
            updated_at: row.get(12)?,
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
