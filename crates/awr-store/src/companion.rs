use awr_core::{Error, Id, Result, now_millis};
use rusqlite::{Connection, OptionalExtension, params};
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
             CREATE TABLE IF NOT EXISTS companion_hook_events (
                 id TEXT PRIMARY KEY,
                 client TEXT NOT NULL,
                 external_session TEXT NOT NULL,
                 event_kind TEXT NOT NULL,
                 work_ref TEXT,
                 summary TEXT NOT NULL DEFAULT '',
                 created_at INTEGER NOT NULL
             );",
        )
        .map_err(|e| Error::Storage(format!("initializing local companion schema: {e}")))?;
        Ok(Self { conn })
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
                "SELECT COUNT(*) FROM companion_client_bindings WHERE status = 'active'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let open_notes: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_notes WHERE status = 'open'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let done_notes: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_notes WHERE status = 'done'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let promoted_notes: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM companion_notes WHERE status = 'promoted'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let hook_events: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM companion_hook_events", [], |r| {
                r.get(0)
            })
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

    pub fn upsert_binding(
        &self,
        client: &str,
        external_session: &str,
        work_ref: &str,
        remote_session_id: Option<&str>,
        model: &str,
    ) -> Result<CompanionClientBinding> {
        let now = now_millis()?;
        if let Some(existing) = self.get_binding(client, external_session)? {
            if existing.work_ref != work_ref {
                return Err(Error::SourceConflict(format!(
                    "local companion conversation ({client}, {external_session}) is already bound to work {}; start a new conversation to switch work",
                    existing.work_ref
                )));
            }
            let next_remote = remote_session_id
                .map(str::to_owned)
                .or(existing.remote_session_id);
            self.conn
                .execute(
                    "UPDATE companion_client_bindings SET remote_session_id = ?1, model = ?2, updated_at = ?3 WHERE client = ?4 AND external_session = ?5",
                    params![next_remote, model, now, client, external_session],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            return self
                .get_binding(client, external_session)?
                .ok_or_else(|| Error::NotFound("local companion binding".into()));
        }
        self.conn
            .execute(
                "INSERT INTO companion_client_bindings (client, external_session, work_ref, remote_session_id, model, status, open_loops_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'active', '[]', ?6, ?6)",
                params![client, external_session, work_ref, remote_session_id, model, now],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        self.get_binding(client, external_session)?
            .ok_or_else(|| Error::NotFound("local companion binding".into()))
    }

    pub fn get_binding(
        &self,
        client: &str,
        external_session: &str,
    ) -> Result<Option<CompanionClientBinding>> {
        self.conn
            .query_row(
                "SELECT client, external_session, work_ref, remote_session_id, model, status, next_action, digest, open_loops_json, last_published_at, last_published_ref, created_at, updated_at
                 FROM companion_client_bindings WHERE client = ?1 AND external_session = ?2",
                params![client, external_session],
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
        let existing = self
            .get_binding(client, external_session)?
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "local companion client binding for ({client}, {external_session}); run `awr client bind` first"
                ))
            })?;
        let now = now_millis()?;
        let new_loops: Vec<String> = if clear_open_loops {
            Vec::new()
        } else if !open_loops.is_empty() {
            open_loops.to_vec()
        } else {
            existing.open_loops
        };
        let new_digest = digest.map(str::to_owned).or(existing.digest);
        let loops_json =
            serde_json::to_string(&new_loops).map_err(|e| Error::Storage(e.to_string()))?;
        self.conn
            .execute(
                "UPDATE companion_client_bindings SET next_action = ?1, digest = ?2, open_loops_json = ?3, updated_at = ?4 WHERE client = ?5 AND external_session = ?6",
                params![next_action, new_digest, loops_json, now, client, external_session],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        self.get_binding(client, external_session)?
            .ok_or_else(|| Error::NotFound("local companion binding".into()))
    }

    pub fn mark_binding_published(
        &self,
        client: &str,
        external_session: &str,
        remote_session_id: &str,
        published_ref: &str,
    ) -> Result<CompanionClientBinding> {
        let now = now_millis()?;
        self.conn
            .execute(
                "UPDATE companion_client_bindings SET remote_session_id = ?1, last_published_at = ?2, last_published_ref = ?3, updated_at = ?2 WHERE client = ?4 AND external_session = ?5",
                params![remote_session_id, now, published_ref, client, external_session],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        self.get_binding(client, external_session)?
            .ok_or_else(|| Error::NotFound("local companion binding".into()))
    }

    pub fn mark_binding_finished(
        &self,
        client: &str,
        external_session: &str,
        remote_session_id: &str,
        published_ref: &str,
    ) -> Result<CompanionClientBinding> {
        let now = now_millis()?;
        self.conn
            .execute(
                "UPDATE companion_client_bindings SET remote_session_id = ?1, status = 'ended', last_published_at = ?2, last_published_ref = ?3, updated_at = ?2 WHERE client = ?4 AND external_session = ?5",
                params![remote_session_id, now, published_ref, client, external_session],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        self.get_binding(client, external_session)?
            .ok_or_else(|| Error::NotFound("local companion binding".into()))
    }

    pub fn list_active_bindings(&self) -> Result<Vec<CompanionClientBinding>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT client, external_session, work_ref, remote_session_id, model, status, next_action, digest, open_loops_json, last_published_at, last_published_ref, created_at, updated_at
                 FROM companion_client_bindings
                 WHERE status = 'active'
                 ORDER BY updated_at DESC",
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], Self::row_to_binding)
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
                "SELECT COUNT(*) FROM companion_hook_events
                 WHERE client = ?1 AND external_session = ?2 AND event_kind = ?3 AND INSTR(summary, ?4) > 0",
                params![client, external_session, event_kind, summary_contains],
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
                "INSERT INTO companion_hook_events (id, client, external_session, event_kind, work_ref, summary, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, client, external_session, event_kind, work_ref, summary, now],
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
        self.conn
            .execute(
                "INSERT INTO companion_notes (id, work_ref, kind, title, body, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?6)",
                params![id, work_ref, kind, title, body, now],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        self.get_note(&id)?
            .ok_or_else(|| Error::NotFound("personal item".into()))
    }

    pub fn get_note(&self, id: &str) -> Result<Option<CompanionNote>> {
        self.conn
            .query_row(
                "SELECT id, work_ref, kind, title, body, status, promoted_ref, created_at, updated_at
                 FROM companion_notes WHERE id = ?1",
                params![id],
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
                 FROM companion_notes
                 WHERE (?1 IS NULL OR work_ref = ?1)
                   AND (?2 IS NULL OR status = ?2)
                 ORDER BY updated_at DESC, id DESC",
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![work_ref, status], Self::row_to_note)
            .map_err(|e| Error::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| Error::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn mark_note_done(&self, id: &str) -> Result<CompanionNote> {
        let now = now_millis()?;
        let changed = self
            .conn
            .execute(
                "UPDATE companion_notes SET status = 'done', updated_at = ?1 WHERE id = ?2",
                params![now, id],
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        if changed == 0 {
            return Err(Error::NotFound(format!("personal item {id}")));
        }
        self.get_note(id)?
            .ok_or_else(|| Error::NotFound(format!("personal item {id}")))
    }

    pub fn mark_note_promoted(&self, id: &str, promoted_ref: &str) -> Result<CompanionNote> {
        let now = now_millis()?;
        let changed = self
            .conn
            .execute(
                "UPDATE companion_notes SET status = 'promoted', promoted_ref = ?1, updated_at = ?2 WHERE id = ?3",
                params![promoted_ref, now, id],
            )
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
