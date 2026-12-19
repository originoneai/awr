//! Version-pinned paginated context receipt persistence for Personal SQLite stores.
//!
//! Uses additive `CREATE TABLE IF NOT EXISTS` extension tables so existing
//! SQLite schema v14 databases (and `Store::doctor`) remain untouched and compatible.

use crate::{Store, db_error};
use awr_core::{Error, Id, Result, Revision, now_millis};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

const CONTEXT_PAGES_DDL: &str = "
CREATE TABLE IF NOT EXISTS context_page_manifests (
    project_id TEXT NOT NULL,
    work_item_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    pinned_version_digest TEXT NOT NULL,
    total_pages INTEGER NOT NULL CHECK (total_pages >= 1),
    token_budget INTEGER NOT NULL CHECK (token_budget >= 1),
    project_revision INTEGER NOT NULL,
    has_cross_page_constraints INTEGER NOT NULL CHECK (has_cross_page_constraints IN (0, 1)),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, work_item_id, session_id)
);

CREATE TABLE IF NOT EXISTS context_page_receipts (
    project_id TEXT NOT NULL,
    work_item_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    page_index INTEGER NOT NULL CHECK (page_index >= 0),
    pinned_version_digest TEXT NOT NULL,
    page_hash TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, work_item_id, session_id, page_index)
);
";

/// Recorded paginated hard-constraint manifest for a `(work_item_id, session_id)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPageManifest {
    pub project_id: Id,
    pub work_item_id: Id,
    pub session_id: Id,
    pub pinned_version_digest: String,
    pub total_pages: usize,
    pub token_budget: usize,
    pub project_revision: Revision,
    pub has_cross_page_constraints: bool,
    pub updated_at: i64,
}

/// Recorded page-consumption receipt for one hard-constraint page index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredContextPageReceipt {
    pub page_index: usize,
    pub pinned_version_digest: String,
    pub page_hash: String,
    pub recorded_at: i64,
}

/// Combined manifest and recorded page receipts for one `(work_item_id, session_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPageSessionState {
    pub manifest: ContextPageManifest,
    pub receipts: Vec<StoredContextPageReceipt>,
}

fn parse_id(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Id> {
    let raw: String = row.get(idx)?;
    raw.parse::<Id>().map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(err))
    })
}

fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(CONTEXT_PAGES_DDL).map_err(db_error)
}

fn tables_exist(conn: &Connection) -> Result<bool> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name IN ('context_page_manifests', 'context_page_receipts')",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    Ok(count == 2)
}

fn load_state(
    conn: &Connection,
    project_id: Id,
    work_item_id: Id,
    session_id: Id,
) -> Result<Option<ContextPageSessionState>> {
    if !tables_exist(conn)? {
        return Ok(None);
    }
    let manifest = conn
        .query_row(
            "SELECT project_id, work_item_id, session_id, pinned_version_digest,
                    total_pages, token_budget, project_revision,
                    has_cross_page_constraints, updated_at
             FROM context_page_manifests
             WHERE project_id = ?1 AND work_item_id = ?2 AND session_id = ?3",
            params![
                project_id.to_string(),
                work_item_id.to_string(),
                session_id.to_string()
            ],
            |row| {
                let total_pages: i64 = row.get(4)?;
                let token_budget: i64 = row.get(5)?;
                let project_revision: i64 = row.get(6)?;
                let cross_page: i64 = row.get(7)?;
                Ok(ContextPageManifest {
                    project_id: parse_id(row, 0)?,
                    work_item_id: parse_id(row, 1)?,
                    session_id: parse_id(row, 2)?,
                    pinned_version_digest: row.get(3)?,
                    total_pages: usize::try_from(total_pages).unwrap_or(1),
                    token_budget: usize::try_from(token_budget).unwrap_or(1),
                    project_revision: u64::try_from(project_revision).unwrap_or(0),
                    has_cross_page_constraints: cross_page != 0,
                    updated_at: row.get(8)?,
                })
            },
        )
        .optional()
        .map_err(db_error)?;

    let Some(manifest) = manifest else {
        return Ok(None);
    };

    let mut stmt = conn
        .prepare(
            "SELECT page_index, pinned_version_digest, page_hash, recorded_at
             FROM context_page_receipts
             WHERE project_id = ?1 AND work_item_id = ?2 AND session_id = ?3
             ORDER BY page_index ASC",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map(
            params![
                project_id.to_string(),
                work_item_id.to_string(),
                session_id.to_string()
            ],
            |row| {
                let idx: i64 = row.get(0)?;
                Ok(StoredContextPageReceipt {
                    page_index: usize::try_from(idx).unwrap_or(0),
                    pinned_version_digest: row.get(1)?,
                    page_hash: row.get(2)?,
                    recorded_at: row.get(3)?,
                })
            },
        )
        .map_err(db_error)?;
    let mut receipts = Vec::new();
    for item in rows {
        receipts.push(item.map_err(db_error)?);
    }
    Ok(Some(ContextPageSessionState { manifest, receipts }))
}

/// Storage-level enforcement executed inside Personal write transactions so even direct
/// `Store` writes cannot bypass an incomplete or version-drifted multi-page context session.
pub(crate) fn verify_recorded_pages_tx(
    conn: &Connection,
    project_id: Id,
    work_item_id: Id,
    session_id: Id,
) -> Result<()> {
    let Some(state) = load_state(conn, project_id, work_item_id, session_id)? else {
        return Ok(());
    };
    if !state.manifest.has_cross_page_constraints || state.manifest.total_pages <= 1 {
        return Ok(());
    }

    let total_pages = state.manifest.total_pages;
    let required_version = state.manifest.pinned_version_digest.as_str();
    let mut seen = BTreeSet::new();
    for receipt in &state.receipts {
        if receipt.pinned_version_digest != required_version {
            return Err(Error::SourceConflict(format!(
                "consumed context page {} pinned version `{}` does not match required `{required_version}`; restart hard-constraint pagination from page 0",
                receipt.page_index, receipt.pinned_version_digest
            ))
            .with_details(json!({
                "reason": "context_page_version_drift",
                "work_item_id": work_item_id,
                "session_id": session_id,
                "page_index": receipt.page_index,
                "consumed_version": receipt.pinned_version_digest,
                "required_version": required_version,
                "total_pages": total_pages,
            })));
        }
        if receipt.page_index < total_pages {
            seen.insert(receipt.page_index);
        }
    }

    let missing_pages: Vec<usize> = (0..total_pages).filter(|idx| !seen.contains(idx)).collect();
    if !missing_pages.is_empty() {
        return Err(Error::ContextIncomplete(format!(
            "writes are blocked until all {total_pages} hard-constraint pages are consumed at version `{required_version}`; missing pages: {missing_pages:?}"
        ))
        .with_details(json!({
            "reason": "context_pages_incomplete",
            "work_item_id": work_item_id,
            "session_id": session_id,
            "pinned_version_digest": required_version,
            "total_pages": total_pages,
            "consumed_pages": seen.into_iter().collect::<Vec<_>>(),
            "missing_pages": missing_pages,
        })));
    }
    Ok(())
}

impl Store {
    /// Persists the paginated hard-constraint manifest and one delivered page receipt for
    /// `(project_id, work_item_id, session_id)` without altering SQLite schema v14.
    #[allow(clippy::too_many_arguments)]
    pub fn record_context_page_receipt(
        &mut self,
        project_id: Id,
        work_item_id: Id,
        session_id: Id,
        pinned_version_digest: &str,
        total_pages: usize,
        token_budget: usize,
        project_revision: Revision,
        page_index: usize,
        page_hash: &str,
    ) -> Result<()> {
        if total_pages == 0 {
            return Err(Error::InvalidInput(
                "total_pages must be at least 1 when recording context page receipts".into(),
            ));
        }
        if page_index >= total_pages {
            return Err(Error::InvalidInput(format!(
                "page_index {page_index} out of bounds for total_pages {total_pages}"
            )));
        }
        if pinned_version_digest.trim().is_empty() || page_hash.trim().is_empty() {
            return Err(Error::InvalidInput(
                "pinned_version_digest and page_hash must be nonempty".into(),
            ));
        }
        let now = now_millis()?;
        let has_cross_page: i64 = if total_pages > 1 { 1 } else { 0 };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        ensure_tables(&tx)?;
        tx.execute(
            "INSERT INTO context_page_manifests (
                project_id, work_item_id, session_id, pinned_version_digest,
                total_pages, token_budget, project_revision,
                has_cross_page_constraints, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(project_id, work_item_id, session_id) DO UPDATE SET
                pinned_version_digest = excluded.pinned_version_digest,
                total_pages = excluded.total_pages,
                token_budget = excluded.token_budget,
                project_revision = excluded.project_revision,
                has_cross_page_constraints = excluded.has_cross_page_constraints,
                updated_at = excluded.updated_at",
            params![
                project_id.to_string(),
                work_item_id.to_string(),
                session_id.to_string(),
                pinned_version_digest,
                i64::try_from(total_pages)
                    .map_err(|_| Error::InvalidInput("total_pages overflow".into()))?,
                i64::try_from(token_budget)
                    .map_err(|_| Error::InvalidInput("token_budget overflow".into()))?,
                i64::try_from(project_revision)
                    .map_err(|_| Error::InvalidInput("project_revision overflow".into()))?,
                has_cross_page,
                now,
            ],
        )
        .map_err(db_error)?;
        // Prune out-of-range page receipts if total_pages shrank on a newer version.
        tx.execute(
            "DELETE FROM context_page_receipts
             WHERE project_id = ?1 AND work_item_id = ?2 AND session_id = ?3
               AND page_index >= ?4",
            params![
                project_id.to_string(),
                work_item_id.to_string(),
                session_id.to_string(),
                i64::try_from(total_pages).unwrap_or(i64::MAX),
            ],
        )
        .map_err(db_error)?;
        tx.execute(
            "INSERT INTO context_page_receipts (
                project_id, work_item_id, session_id, page_index,
                pinned_version_digest, page_hash, recorded_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(project_id, work_item_id, session_id, page_index) DO UPDATE SET
                pinned_version_digest = excluded.pinned_version_digest,
                page_hash = excluded.page_hash,
                recorded_at = excluded.recorded_at",
            params![
                project_id.to_string(),
                work_item_id.to_string(),
                session_id.to_string(),
                i64::try_from(page_index)
                    .map_err(|_| Error::InvalidInput("page_index overflow".into()))?,
                pinned_version_digest,
                page_hash,
                now,
            ],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(())
    }

    /// Reads the stored paginated hard-constraint manifest and page receipts for
    /// `(project_id, work_item_id, session_id)`, returning `Ok(None)` without mutating
    /// the database if no paginated context was recorded.
    pub fn context_page_state(
        &self,
        project_id: Id,
        work_item_id: Id,
        session_id: Id,
    ) -> Result<Option<ContextPageSessionState>> {
        load_state(&self.conn, project_id, work_item_id, session_id)
    }
}
