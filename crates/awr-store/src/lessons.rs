//! Personal SQLite local lesson drafts with an explicit share-authorization gate.
//!
//! Uses additive `CREATE TABLE IF NOT EXISTS personal_lesson_drafts` so existing
//! Personal SQLite schema v14 databases (and `Store::doctor`) remain untouched
//! and fully compatible.
//!
//! Local drafts are strictly private by default (`share_authorized = false`).
//! Preparing an upload payload without an explicit `authorize_share(...)` call
//! is refused with [`PersonalLessonError::ShareAuthorizationRequired`].

use crate::{Store, db_error};
use awr_core::{Error, Id, now_millis};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::Duration;

const PERSONAL_LESSONS_DDL: &str = "
CREATE TABLE IF NOT EXISTS personal_lesson_drafts (
    project_id TEXT NOT NULL,
    lesson_id TEXT NOT NULL,
    work_id TEXT NOT NULL,
    title TEXT NOT NULL,
    original_words TEXT NOT NULL,
    when_to_use TEXT NOT NULL,
    not_applicable TEXT NOT NULL,
    observed_result TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    dependencies_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'confirmed', 'revoked')),
    share_authorized INTEGER NOT NULL DEFAULT 0 CHECK (share_authorized IN (0, 1)),
    share_authorized_by TEXT,
    share_authorized_at INTEGER,
    revocation_reason TEXT,
    version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, lesson_id)
);
CREATE INDEX IF NOT EXISTS personal_lesson_drafts_project_status
    ON personal_lesson_drafts (project_id, status, updated_at DESC, lesson_id ASC);
";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalLessonStatus {
    Draft,
    Confirmed,
    Revoked,
}

impl PersonalLessonStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Confirmed => "confirmed",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> std::result::Result<Self, PersonalLessonError> {
        match raw {
            "draft" => Ok(Self::Draft),
            "confirmed" => Ok(Self::Confirmed),
            "revoked" => Ok(Self::Revoked),
            other => Err(PersonalLessonError::Storage(format!(
                "unknown personal lesson status: {other}"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonalLessonError {
    ShareAuthorizationRequired { lesson_id: String },
    LessonNotConfirmed { lesson_id: String },
    LessonRevoked { lesson_id: String },
    NotFound(String),
    InvalidInput(String),
    Storage(String),
}

impl fmt::Display for PersonalLessonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShareAuthorizationRequired { lesson_id } => write!(
                f,
                "share authorization required before uploading personal lesson {lesson_id}"
            ),
            Self::LessonNotConfirmed { lesson_id } => write!(
                f,
                "personal lesson {lesson_id} must be confirmed locally before sharing"
            ),
            Self::LessonRevoked { lesson_id } => {
                write!(f, "personal lesson {lesson_id} has been revoked")
            }
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::Storage(msg) => write!(f, "storage error: {msg}"),
        }
    }
}

impl std::error::Error for PersonalLessonError {}

impl From<PersonalLessonError> for Error {
    fn from(err: PersonalLessonError) -> Self {
        match err {
            PersonalLessonError::ShareAuthorizationRequired { .. }
            | PersonalLessonError::LessonNotConfirmed { .. }
            | PersonalLessonError::LessonRevoked { .. } => Error::RuleViolation(err.to_string()),
            PersonalLessonError::NotFound(msg) => Error::NotFound(msg),
            PersonalLessonError::InvalidInput(msg) => Error::InvalidInput(msg),
            PersonalLessonError::Storage(msg) => Error::Storage(msg),
        }
    }
}

impl From<Error> for PersonalLessonError {
    fn from(err: Error) -> Self {
        match err {
            Error::NotFound(msg) => Self::NotFound(msg),
            Error::InvalidInput(msg) => Self::InvalidInput(msg),
            other => Self::Storage(other.to_string()),
        }
    }
}

pub type PersonalLessonResult<T> = std::result::Result<T, PersonalLessonError>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalLessonScope {
    pub path_prefixes: Vec<String>,
    pub task_tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalLessonDocumentDep {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalLessonDependencies {
    pub documents: Vec<PersonalLessonDocumentDep>,
    pub decision_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePersonalLessonRequest {
    pub project_id: String,
    pub work_id: String,
    pub title: String,
    pub original_words: String,
    pub when_to_use: String,
    pub not_applicable: String,
    pub observed_result: String,
    pub scope: PersonalLessonScope,
    #[serde(default)]
    pub dependencies: PersonalLessonDependencies,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalLessonDraft {
    pub lesson_id: String,
    pub project_id: String,
    pub work_id: String,
    pub title: String,
    pub original_words: String,
    pub when_to_use: String,
    pub not_applicable: String,
    pub observed_result: String,
    pub scope: PersonalLessonScope,
    pub dependencies: PersonalLessonDependencies,
    pub status: PersonalLessonStatus,
    pub share_authorized: bool,
    pub share_authorized_by: Option<String>,
    pub share_authorized_at: Option<i64>,
    pub revocation_reason: Option<String>,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalLessonUploadPayload {
    pub lesson_id: String,
    pub version: i64,
    pub share_authorized_by: String,
    pub share_authorized_at: i64,
    pub content: Value,
}

fn bounded_text(s: &str, max_bytes: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max_bytes && !s.contains('\0')
}

fn valid_rel_path(s: &str) -> bool {
    bounded_text(s, 1024)
        && !s.starts_with('/')
        && !s.contains(['\\', ':'])
        && !s.chars().any(char::is_control)
        && s.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn valid_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_request(req: &CreatePersonalLessonRequest) -> PersonalLessonResult<()> {
    if !bounded_text(&req.project_id, 128) || !bounded_text(&req.work_id, 128) {
        return Err(PersonalLessonError::InvalidInput(
            "project_id and work_id must be non-empty and <= 128 bytes".into(),
        ));
    }
    if !bounded_text(&req.title, 200)
        || !bounded_text(&req.original_words, 8192)
        || !bounded_text(&req.when_to_use, 2048)
        || !bounded_text(&req.not_applicable, 2048)
        || !bounded_text(&req.observed_result, 2048)
    {
        return Err(PersonalLessonError::InvalidInput(
            "lesson text fields must be non-empty, NUL-free, and within byte bounds".into(),
        ));
    }
    if req.scope.path_prefixes.is_empty() && req.scope.task_tags.is_empty() {
        return Err(PersonalLessonError::InvalidInput(
            "lesson scope requires at least one path_prefix or task_tag".into(),
        ));
    }
    if req.scope.path_prefixes.len() > 20
        || req.scope.task_tags.len() > 20
        || req.scope.path_prefixes.iter().any(|p| !valid_rel_path(p))
        || req
            .scope
            .task_tags
            .iter()
            .any(|t| !bounded_text(t, 128) || t.chars().any(char::is_control))
    {
        return Err(PersonalLessonError::InvalidInput(
            "invalid lesson scope prefixes or tags".into(),
        ));
    }
    if req.dependencies.documents.len() > 20
        || req.dependencies.decision_ids.len() > 20
        || req
            .dependencies
            .documents
            .iter()
            .any(|d| !valid_rel_path(&d.path) || !valid_sha256(&d.sha256))
        || req
            .dependencies
            .decision_ids
            .iter()
            .any(|id| !bounded_text(id, 128) || id.chars().any(char::is_control))
    {
        return Err(PersonalLessonError::InvalidInput(
            "invalid lesson dependency references".into(),
        ));
    }
    Ok(())
}

/// Create additive extension table via `CREATE TABLE IF NOT EXISTS` without
/// touching SQLite `user_version` (schema 14 remains intact).
pub fn ensure_tables(conn: &Connection) -> PersonalLessonResult<()> {
    conn.execute_batch(PERSONAL_LESSONS_DDL)
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))
}

fn table_exists(conn: &Connection) -> PersonalLessonResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='personal_lesson_drafts')",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|v| v != 0)
    .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))
}

fn configure_and_ensure_tables(conn: &Connection) -> PersonalLessonResult<()> {
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    ensure_tables(conn)
}

fn row_to_draft(row: &rusqlite::Row<'_>) -> PersonalLessonResult<PersonalLessonDraft> {
    let scope_raw: String = row
        .get("scope_json")
        .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
    let deps_raw: String = row
        .get("dependencies_json")
        .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
    let status_raw: String = row
        .get("status")
        .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
    let share_auth_int: i64 = row
        .get("share_authorized")
        .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
    let scope: PersonalLessonScope = serde_json::from_str(&scope_raw)
        .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
    let dependencies: PersonalLessonDependencies =
        serde_json::from_str(&deps_raw).map_err(|e| PersonalLessonError::Storage(e.to_string()))?;

    Ok(PersonalLessonDraft {
        lesson_id: row
            .get("lesson_id")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        project_id: row
            .get("project_id")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        work_id: row
            .get("work_id")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        title: row
            .get("title")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        original_words: row
            .get("original_words")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        when_to_use: row
            .get("when_to_use")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        not_applicable: row
            .get("not_applicable")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        observed_result: row
            .get("observed_result")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        scope,
        dependencies,
        status: PersonalLessonStatus::parse(&status_raw)?,
        share_authorized: share_auth_int != 0,
        share_authorized_by: row
            .get("share_authorized_by")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        share_authorized_at: row
            .get("share_authorized_at")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        revocation_reason: row
            .get("revocation_reason")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        version: row
            .get("version")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        created_at: row
            .get("created_at")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
        updated_at: row
            .get("updated_at")
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?,
    })
}

fn create_draft_conn(
    conn: &mut Connection,
    req: &CreatePersonalLessonRequest,
) -> PersonalLessonResult<PersonalLessonDraft> {
    validate_request(req)?;
    let lesson_id = Id::new().to_string();
    let now = now_millis().map_err(PersonalLessonError::from)?;
    let scope_json = serde_json::to_string(&req.scope)
        .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
    let deps_json = serde_json::to_string(&req.dependencies)
        .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.execute(
        "INSERT INTO personal_lesson_drafts (
            project_id, lesson_id, work_id, title, original_words,
            when_to_use, not_applicable, observed_result, scope_json, dependencies_json,
            status, share_authorized, version, created_at, updated_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'draft',0,1,?11,?11)",
        params![
            req.project_id.trim(),
            lesson_id,
            req.work_id.trim(),
            req.title,
            req.original_words,
            req.when_to_use,
            req.not_applicable,
            req.observed_result,
            scope_json,
            deps_json,
            now,
        ],
    )
    .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.commit()
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;

    Ok(PersonalLessonDraft {
        lesson_id,
        project_id: req.project_id.trim().to_owned(),
        work_id: req.work_id.trim().to_owned(),
        title: req.title.clone(),
        original_words: req.original_words.clone(),
        when_to_use: req.when_to_use.clone(),
        not_applicable: req.not_applicable.clone(),
        observed_result: req.observed_result.clone(),
        scope: req.scope.clone(),
        dependencies: req.dependencies.clone(),
        status: PersonalLessonStatus::Draft,
        share_authorized: false,
        share_authorized_by: None,
        share_authorized_at: None,
        revocation_reason: None,
        version: 1,
        created_at: now,
        updated_at: now,
    })
}

fn get_conn(
    conn: &Connection,
    project_id: &str,
    lesson_id: &str,
) -> PersonalLessonResult<Option<PersonalLessonDraft>> {
    if !table_exists(conn)? {
        return Ok(None);
    }
    let mut stmt = conn
        .prepare(
            "SELECT project_id, lesson_id, work_id, title, original_words,
                    when_to_use, not_applicable, observed_result, scope_json, dependencies_json,
                    status, share_authorized, share_authorized_by, share_authorized_at,
                    revocation_reason, version, created_at, updated_at
             FROM personal_lesson_drafts
             WHERE project_id = ?1 AND lesson_id = ?2",
        )
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    let row = stmt
        .query_row(params![project_id.trim(), lesson_id.trim()], |row| {
            Ok(row_to_draft(row))
        })
        .optional()
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    row.transpose()
}

fn list_conn(
    conn: &Connection,
    project_id: &str,
    include_revoked: bool,
) -> PersonalLessonResult<Vec<PersonalLessonDraft>> {
    if !table_exists(conn)? {
        return Ok(Vec::new());
    }
    let sql = if include_revoked {
        "SELECT project_id, lesson_id, work_id, title, original_words,
                when_to_use, not_applicable, observed_result, scope_json, dependencies_json,
                status, share_authorized, share_authorized_by, share_authorized_at,
                revocation_reason, version, created_at, updated_at
         FROM personal_lesson_drafts
         WHERE project_id = ?1
         ORDER BY updated_at DESC, lesson_id ASC"
    } else {
        "SELECT project_id, lesson_id, work_id, title, original_words,
                when_to_use, not_applicable, observed_result, scope_json, dependencies_json,
                status, share_authorized, share_authorized_by, share_authorized_at,
                revocation_reason, version, created_at, updated_at
         FROM personal_lesson_drafts
         WHERE project_id = ?1 AND status <> 'revoked'
         ORDER BY updated_at DESC, lesson_id ASC"
    };
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    let rows = stmt
        .query_map(params![project_id.trim()], |row| Ok(row_to_draft(row)))
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    let mut out = Vec::new();
    for item in rows {
        let draft = item.map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))??;
        out.push(draft);
    }
    Ok(out)
}

fn confirm_conn(
    conn: &mut Connection,
    project_id: &str,
    lesson_id: &str,
    updated: Option<&CreatePersonalLessonRequest>,
) -> PersonalLessonResult<PersonalLessonDraft> {
    if let Some(req) = updated {
        validate_request(req)?;
    }
    let existing = get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))?;
    if existing.status == PersonalLessonStatus::Revoked {
        return Err(PersonalLessonError::LessonRevoked {
            lesson_id: existing.lesson_id,
        });
    }
    let now = now_millis().map_err(PersonalLessonError::from)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    if let Some(req) = updated {
        let scope_json = serde_json::to_string(&req.scope)
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
        let deps_json = serde_json::to_string(&req.dependencies)
            .map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
        // Editing content resets share_authorized so the user explicitly reviews the updated wording.
        tx.execute(
            "UPDATE personal_lesson_drafts
                SET title = ?3, original_words = ?4, when_to_use = ?5,
                    not_applicable = ?6, observed_result = ?7,
                    scope_json = ?8, dependencies_json = ?9,
                    status = 'confirmed', share_authorized = 0,
                    share_authorized_by = NULL, share_authorized_at = NULL,
                    version = version + 1, updated_at = ?10
              WHERE project_id = ?1 AND lesson_id = ?2",
            params![
                project_id.trim(),
                lesson_id.trim(),
                req.title,
                req.original_words,
                req.when_to_use,
                req.not_applicable,
                req.observed_result,
                scope_json,
                deps_json,
                now,
            ],
        )
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    } else {
        tx.execute(
            "UPDATE personal_lesson_drafts
                SET status = 'confirmed', version = version + 1, updated_at = ?3
              WHERE project_id = ?1 AND lesson_id = ?2",
            params![project_id.trim(), lesson_id.trim(), now],
        )
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    }
    tx.commit()
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))
}

fn authorize_share_conn(
    conn: &mut Connection,
    project_id: &str,
    lesson_id: &str,
    authorized_by: &str,
) -> PersonalLessonResult<PersonalLessonDraft> {
    if !bounded_text(authorized_by, 128) || authorized_by.chars().any(char::is_control) {
        return Err(PersonalLessonError::InvalidInput(
            "authorized_by must be a non-empty identifier <= 128 bytes".into(),
        ));
    }
    let existing = get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))?;
    match existing.status {
        PersonalLessonStatus::Revoked => {
            return Err(PersonalLessonError::LessonRevoked {
                lesson_id: existing.lesson_id,
            });
        }
        PersonalLessonStatus::Draft => {
            return Err(PersonalLessonError::LessonNotConfirmed {
                lesson_id: existing.lesson_id,
            });
        }
        PersonalLessonStatus::Confirmed => {}
    }
    let now = now_millis().map_err(PersonalLessonError::from)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.execute(
        "UPDATE personal_lesson_drafts
            SET share_authorized = 1,
                share_authorized_by = ?3,
                share_authorized_at = ?4,
                updated_at = ?4
          WHERE project_id = ?1 AND lesson_id = ?2",
        params![
            project_id.trim(),
            lesson_id.trim(),
            authorized_by.trim(),
            now
        ],
    )
    .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.commit()
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))
}

fn revoke_share_authorization_conn(
    conn: &mut Connection,
    project_id: &str,
    lesson_id: &str,
) -> PersonalLessonResult<PersonalLessonDraft> {
    let existing = get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))?;
    if existing.status == PersonalLessonStatus::Revoked {
        return Err(PersonalLessonError::LessonRevoked {
            lesson_id: existing.lesson_id,
        });
    }
    let now = now_millis().map_err(PersonalLessonError::from)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.execute(
        "UPDATE personal_lesson_drafts
            SET share_authorized = 0,
                share_authorized_by = NULL,
                share_authorized_at = NULL,
                updated_at = ?3
          WHERE project_id = ?1 AND lesson_id = ?2",
        params![project_id.trim(), lesson_id.trim(), now],
    )
    .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.commit()
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))
}

fn revoke_conn(
    conn: &mut Connection,
    project_id: &str,
    lesson_id: &str,
    reason: Option<&str>,
) -> PersonalLessonResult<PersonalLessonDraft> {
    if let Some(r) = reason {
        if !bounded_text(r, 2048) {
            return Err(PersonalLessonError::InvalidInput(
                "revocation reason must be non-empty and <= 2048 bytes".into(),
            ));
        }
    }
    let _existing = get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))?;
    let now = now_millis().map_err(PersonalLessonError::from)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.execute(
        "UPDATE personal_lesson_drafts
            SET status = 'revoked',
                share_authorized = 0,
                share_authorized_by = NULL,
                share_authorized_at = NULL,
                revocation_reason = COALESCE(?3, revocation_reason),
                version = version + 1,
                updated_at = ?4
          WHERE project_id = ?1 AND lesson_id = ?2",
        params![
            project_id.trim(),
            lesson_id.trim(),
            reason.map(str::trim),
            now
        ],
    )
    .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    tx.commit()
        .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
    get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))
}

fn prepare_upload_conn(
    conn: &Connection,
    project_id: &str,
    lesson_id: &str,
) -> PersonalLessonResult<PersonalLessonUploadPayload> {
    let draft = get_conn(conn, project_id, lesson_id)?
        .ok_or_else(|| PersonalLessonError::NotFound(format!("personal lesson {lesson_id}")))?;
    if draft.status == PersonalLessonStatus::Revoked {
        return Err(PersonalLessonError::LessonRevoked {
            lesson_id: draft.lesson_id,
        });
    }
    if !draft.share_authorized {
        return Err(PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: draft.lesson_id,
        });
    }
    if draft.status != PersonalLessonStatus::Confirmed {
        return Err(PersonalLessonError::LessonNotConfirmed {
            lesson_id: draft.lesson_id,
        });
    }
    let authorized_by = draft.share_authorized_by.ok_or_else(|| {
        PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: draft.lesson_id.clone(),
        }
    })?;
    let authorized_at = draft.share_authorized_at.ok_or_else(|| {
        PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: draft.lesson_id.clone(),
        }
    })?;
    Ok(PersonalLessonUploadPayload {
        lesson_id: draft.lesson_id,
        version: draft.version,
        share_authorized_by: authorized_by,
        share_authorized_at: authorized_at,
        content: json!({
            "title": draft.title,
            "original_words": draft.original_words,
            "when_to_use": draft.when_to_use,
            "not_applicable": draft.not_applicable,
            "observed_result": draft.observed_result,
            "scope": draft.scope,
            "dependencies": draft.dependencies,
        }),
    })
}

/// Standalone Personal SQLite store for private local lesson drafts with an
/// explicit share-authorization gate.
pub struct PersonalLessonStore {
    conn: Connection,
}

impl PersonalLessonStore {
    pub fn open(path: &Path) -> PersonalLessonResult<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| PersonalLessonError::Storage(e.to_string()))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
        configure_and_ensure_tables(&conn)?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> PersonalLessonResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|e| PersonalLessonError::Storage(db_error(e).to_string()))?;
        ensure_tables(&conn)?;
        Ok(Self { conn })
    }

    pub fn create_draft(
        &mut self,
        req: &CreatePersonalLessonRequest,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        create_draft_conn(&mut self.conn, req)
    }

    pub fn confirm(
        &mut self,
        project_id: &str,
        lesson_id: &str,
        updated: Option<&CreatePersonalLessonRequest>,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        confirm_conn(&mut self.conn, project_id, lesson_id, updated)
    }

    pub fn authorize_share(
        &mut self,
        project_id: &str,
        lesson_id: &str,
        authorized_by: &str,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        authorize_share_conn(&mut self.conn, project_id, lesson_id, authorized_by)
    }

    pub fn revoke_share_authorization(
        &mut self,
        project_id: &str,
        lesson_id: &str,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        revoke_share_authorization_conn(&mut self.conn, project_id, lesson_id)
    }

    pub fn revoke(
        &mut self,
        project_id: &str,
        lesson_id: &str,
        reason: Option<&str>,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        revoke_conn(&mut self.conn, project_id, lesson_id, reason)
    }

    pub fn prepare_upload(
        &self,
        project_id: &str,
        lesson_id: &str,
    ) -> PersonalLessonResult<PersonalLessonUploadPayload> {
        prepare_upload_conn(&self.conn, project_id, lesson_id)
    }

    pub fn get(
        &self,
        project_id: &str,
        lesson_id: &str,
    ) -> PersonalLessonResult<Option<PersonalLessonDraft>> {
        get_conn(&self.conn, project_id, lesson_id)
    }

    pub fn list(
        &self,
        project_id: &str,
        include_revoked: bool,
    ) -> PersonalLessonResult<Vec<PersonalLessonDraft>> {
        list_conn(&self.conn, project_id, include_revoked)
    }
}

/// Convenience methods directly on [`Store`] (main `state.db`), preserving schema v14.
impl Store {
    pub fn ensure_personal_lesson_tables(&self) -> PersonalLessonResult<()> {
        ensure_tables(&self.conn)
    }

    pub fn create_personal_lesson_draft(
        &mut self,
        req: &CreatePersonalLessonRequest,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        ensure_tables(&self.conn)?;
        create_draft_conn(&mut self.conn, req)
    }

    pub fn confirm_personal_lesson(
        &mut self,
        project_id: &str,
        lesson_id: &str,
        updated: Option<&CreatePersonalLessonRequest>,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        ensure_tables(&self.conn)?;
        confirm_conn(&mut self.conn, project_id, lesson_id, updated)
    }

    pub fn authorize_personal_lesson_share(
        &mut self,
        project_id: &str,
        lesson_id: &str,
        authorized_by: &str,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        ensure_tables(&self.conn)?;
        authorize_share_conn(&mut self.conn, project_id, lesson_id, authorized_by)
    }

    pub fn revoke_personal_lesson(
        &mut self,
        project_id: &str,
        lesson_id: &str,
        reason: Option<&str>,
    ) -> PersonalLessonResult<PersonalLessonDraft> {
        ensure_tables(&self.conn)?;
        revoke_conn(&mut self.conn, project_id, lesson_id, reason)
    }

    pub fn prepare_personal_lesson_upload(
        &self,
        project_id: &str,
        lesson_id: &str,
    ) -> PersonalLessonResult<PersonalLessonUploadPayload> {
        prepare_upload_conn(&self.conn, project_id, lesson_id)
    }

    pub fn list_personal_lessons(
        &self,
        project_id: &str,
        include_revoked: bool,
    ) -> PersonalLessonResult<Vec<PersonalLessonDraft>> {
        list_conn(&self.conn, project_id, include_revoked)
    }

    /// Strictly read-only helper for context compilation: returns confirmed local lessons
    /// only if `personal_lesson_drafts` exists, executing zero DDL or writes.
    pub fn list_confirmed_personal_lessons_if_present(
        &self,
        project_id: &str,
    ) -> PersonalLessonResult<Vec<PersonalLessonDraft>> {
        if !table_exists(&self.conn)? {
            return Ok(Vec::new());
        }
        let all = list_conn(&self.conn, project_id, false)?;
        Ok(all
            .into_iter()
            .filter(|d| d.status == PersonalLessonStatus::Confirmed)
            .collect())
    }
}
