use crate::{
    Store,
    catalog::{id_at, revision_at},
    db_error,
    query::projection,
    transaction::{insert_event, optional_id, sqlite_revision},
    work::readiness,
};
use awr_core::*;
use rusqlite::{Connection, OptionalExtension, Row, params};

pub(crate) const SESSION_COLUMNS: &str = "id,project_id,work_item_id,branch_id,agent_id,provider,model,status,started_at,ended_at,start_project_revision,end_project_revision,last_checkpoint_id,revision";
pub(crate) const CLAIM_COLUMNS: &str = "id,project_id,work_item_id,session_id,agent_id,branch_id,status,acquired_at,expires_at,released_at,revision";

/// Explicit opt-in for concurrent multi-channel work by the same agent identity
/// when declared write scopes are disjoint and no prior work has unsettled executions.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParallelIntent {
    pub channel_id: String,
    #[serde(default)]
    pub declared_scope: Vec<String>,
    #[serde(default)]
    pub budget_note: Option<String>,
}

impl ParallelIntent {
    pub fn validate(&self) -> Result<()> {
        if self.channel_id.trim().is_empty()
            || self.channel_id.len() > 128
            || self.channel_id.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput(
                "parallel_intent.channel_id must be a nonblank bounded identifier".into(),
            ));
        }
        if self.declared_scope.len() > 128 {
            return Err(Error::InvalidInput(
                "parallel_intent.declared_scope exceeds 128 entries".into(),
            ));
        }
        for path in &self.declared_scope {
            if crate::containment::canonical_segments(path).is_none() {
                return Err(Error::InvalidInput(format!(
                    "invalid parallel_intent.declared_scope path: {path}"
                )));
            }
        }
        if let Some(note) = &self.budget_note {
            if note.trim().is_empty() || note.len() > 1024 || note.chars().any(char::is_control) {
                return Err(Error::InvalidInput(
                    "parallel_intent.budget_note must be nonblank and <= 1024 chars without control characters".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Request to admit pre-existing unclaimed local changes at the current store
/// timestamp and revision without discarding local files or backdating history.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirtyDraftAdmissionRequest {
    pub work_item_key: String,
    pub agent_id: String,
    pub provider: String,
    pub model: String,
    pub branch_id: Option<Id>,
    pub claim_ttl_ms: Option<u64>,
    pub dirty_paths: Vec<String>,
    /// Optional caller-supplied timestamp; strictly rejected if backdated
    /// earlier than the current clock or latest project event/claim timestamp.
    pub requested_acquired_at: Option<i64>,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct DirtyDraftAdmitted {
    pub started: SessionStarted,
    pub admitted_at: i64,
    pub admitted_revision: Revision,
    pub preserved_paths: Vec<String>,
}

/// Compute the current monotonic fence generation for a work item without
/// altering SQLite schema 14. Monotonically increases on every claim acquired
/// and every accepted/completed handoff for the work item.
pub(crate) fn current_work_fence(conn: &Connection, project: Id, work_id: Id) -> Result<u64> {
    let claim_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM claims WHERE project_id=?1 AND work_item_id=?2",
            params![project.to_string(), work_id.to_string()],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    let handoff_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM events
             WHERE project_id=?1 AND work_item_id=?2
               AND event_type IN ('work.handoff','handoff.accepted')",
            params![project.to_string(), work_id.to_string()],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    Ok(claim_count.saturating_add(handoff_count).max(0) as u64)
}

/// Reject progress/execution writes from a session whose claim on `work_id` was
/// superseded by a newer claim (expiry + reclaim or handoff transfer) or fence bump.
pub(crate) fn require_session_not_evicted(
    conn: &Connection,
    project: Id,
    work_id: Id,
    session_id: Id,
) -> Result<()> {
    let own_claim: Option<(i64, String)> = conn
        .query_row(
            "SELECT rowid, id FROM claims
             WHERE project_id=?1 AND work_item_id=?2 AND session_id=?3
             ORDER BY rowid DESC LIMIT 1",
            params![
                project.to_string(),
                work_id.to_string(),
                session_id.to_string()
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((own_rowid, own_claim_id)) = own_claim else {
        return Ok(());
    };
    let newer_claim: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM claims
             WHERE project_id=?1 AND work_item_id=?2 AND rowid > ?3)",
            params![project.to_string(), work_id.to_string(), own_rowid],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    let current_fence = current_work_fence(conn, project, work_id)?;
    if newer_claim {
        return Err(Error::ClaimConflict(format!(
            "stale fence: session {session_id} was evicted from work {work_id} by a newer claim"
        ))
        .with_details(serde_json::json!({
            "reason": "stale_fence",
            "work_item_id": work_id,
            "session_id": session_id,
            "current_fence": current_fence,
        })));
    }
    let claim_rev: Option<i64> = conn
        .query_row(
            "SELECT project_revision FROM events
             WHERE project_id=?1 AND work_item_id=?2
               AND (
                 (event_type IN ('session.started','work.claimed') AND json_extract(payload_json,'$.claim_id')=?3)
                 OR (event_type IN ('work.handoff','session.handoff_received') AND json_extract(payload_json,'$.transferred_claim_id')=?3)
               )
             ORDER BY project_revision DESC LIMIT 1",
            params![project.to_string(), work_id.to_string(), own_claim_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if let Some(rev) = claim_rev {
        let later_handoff: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events
                 WHERE project_id=?1 AND work_item_id=?2
                   AND event_type IN ('work.handoff','handoff.accepted')
                   AND project_revision > ?3)",
                params![project.to_string(), work_id.to_string(), rev],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if later_handoff {
            return Err(Error::ClaimConflict(format!(
                "stale fence: session {session_id} was superseded by a handoff on work {work_id} (fence {current_fence})"
            ))
            .with_details(serde_json::json!({
                "reason": "stale_fence",
                "work_item_id": work_id,
                "session_id": session_id,
                "current_fence": current_fence,
            })));
        }
    }
    Ok(())
}

fn load_session_parallel_intent(
    conn: &Connection,
    project: Id,
    session_id: Id,
) -> Result<Option<ParallelIntent>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload_json,'$.detail') FROM events
             WHERE project_id=?1 AND session_id=?2
               AND event_type='guard.parallel_intent'
             ORDER BY project_revision DESC, id DESC LIMIT 1",
            params![project.to_string(), session_id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    raw.map(|s| {
        serde_json::from_str::<ParallelIntent>(&s)
            .map_err(|_| Error::Storage("invalid stored parallel_intent record".into()))
    })
    .transpose()
}

fn work_declared_paths(conn: &Connection, project: Id, work_id: Id) -> Result<Vec<String>> {
    let key: Option<String> = conn
        .query_row(
            "SELECT external_key FROM work_items WHERE project_id=?1 AND id=?2 AND active=1",
            params![project.to_string(), work_id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let Some(key) = key else {
        return Ok(Vec::new());
    };
    let work: Projected<WorkItem> = projection(conn, project, EntityKind::WorkItem, &key)?;
    Ok(work.item.paths)
}

fn session_workstream_id(conn: &Connection, project: Id, session_id: Id) -> Result<Option<Id>> {
    conn.query_row(
        "SELECT workstream_id FROM session_workstreams WHERE project_id=?1 AND session_id=?2",
        params![project.to_string(), session_id.to_string()],
        |r| optional_id(r, 0),
    )
    .optional()
    .map_err(db_error)
    .map(|opt| opt.flatten())
}

fn resolve_effective_paths(
    declared: &[String],
    override_scope: Option<&[String]>,
) -> Result<Vec<String>> {
    if let Some(paths) = override_scope {
        if !paths.is_empty() {
            if !declared.is_empty()
                && paths.iter().any(|p| {
                    !declared
                        .iter()
                        .any(|s| crate::containment::path_within_scope(p, s))
                })
            {
                return Err(Error::RuleViolation(
                    "parallel_intent declared_scope exceeds work item's declared paths".into(),
                ));
            }
            return Ok(paths.to_vec());
        }
    }
    Ok(declared.to_vec())
}

fn path_lists_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|left| {
        b.iter()
            .any(|right| crate::containment::write_scopes_overlap(left, right))
    })
}

pub(crate) fn session_row(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: id_at(row, 0)?,
        project_id: id_at(row, 1)?,
        work_item_id: optional_id(row, 2)?,
        branch_id: optional_id(row, 3)?,
        agent_id: row.get(4)?,
        provider: row.get(5)?,
        model: row.get(6)?,
        status: row.get(7)?,
        started_at: row.get(8)?,
        ended_at: row.get(9)?,
        start_project_revision: revision_at(row, 10)?,
        end_project_revision: row
            .get::<_, Option<i64>>(11)?
            .map(|_| revision_at(row, 11))
            .transpose()?,
        last_checkpoint_id: optional_id(row, 12)?,
        revision: revision_at(row, 13)?,
    })
}
pub(crate) fn claim_row(row: &Row<'_>) -> rusqlite::Result<Claim> {
    Ok(Claim {
        id: id_at(row, 0)?,
        project_id: id_at(row, 1)?,
        work_item_id: id_at(row, 2)?,
        session_id: id_at(row, 3)?,
        agent_id: row.get(4)?,
        branch_id: optional_id(row, 5)?,
        status: row.get(6)?,
        acquired_at: row.get(7)?,
        expires_at: row.get(8)?,
        released_at: row.get(9)?,
        revision: revision_at(row, 10)?,
    })
}
pub(crate) fn session_at(conn: &Connection, project: Id, id: Id) -> Result<Session> {
    conn.query_row(
        &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE project_id=?1 AND id=?2"),
        params![project.to_string(), id.to_string()],
        session_row,
    )
    .optional()
    .map_err(db_error)?
    .ok_or_else(|| Error::NotFound(format!("session {id}")))
}
fn claim_at(conn: &Connection, project: Id, id: Id) -> Result<Claim> {
    conn.query_row(
        &format!("SELECT {CLAIM_COLUMNS} FROM claims WHERE project_id=?1 AND id=?2"),
        params![project.to_string(), id.to_string()],
        claim_row,
    )
    .optional()
    .map_err(db_error)?
    .ok_or_else(|| Error::NotFound(format!("claim {id}")))
}
pub(crate) fn require_active(session: &Session) -> Result<()> {
    if session.status != "active" {
        return Err(Error::InvalidTransition(format!(
            "session {} is {}",
            session.id, session.status
        )));
    }
    Ok(())
}
pub(crate) fn require_branch(conn: &Connection, project: Id, branch: Option<Id>) -> Result<()> {
    if let Some(id) = branch {
        let active:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM branches WHERE project_id=?1 AND id=?2 AND status='active')",params![project.to_string(),id.to_string()],|r|r.get(0)).map_err(db_error)?;
        if !active {
            return Err(Error::NotFound(format!("active branch {id}")));
        }
    }
    Ok(())
}
pub(crate) fn expires_at(at: i64, ttl: Option<u64>) -> Result<Option<i64>> {
    ttl.map(|ttl| {
        if ttl == 0 {
            return Err(Error::InvalidInput("claim TTL must be positive".into()));
        }
        let ttl =
            i64::try_from(ttl).map_err(|_| Error::InvalidInput("claim TTL overflow".into()))?;
        at.checked_add(ttl)
            .ok_or_else(|| Error::InvalidInput("claim expiration overflow".into()))
    })
    .transpose()
}

/// Check ownership for recording progress and closing out existing work.
/// Even overlapping legacy claims must be able to report their outcomes.
pub(crate) fn owned_claim(
    conn: &Connection,
    session: &Session,
    work: Id,
    at: i64,
) -> Result<Option<Claim>> {
    require_active(session)?;
    require_branch(conn, session.project_id, session.branch_id)?;
    crate::workstream_runtime::require_current(conn, session)?;
    let owned = crate::work::active_claims(conn, session.project_id, work, session.branch_id, at)?
        .into_iter()
        .find(|claim| {
            session.work_item_id == Some(work)
                && claim.session_id == session.id
                && claim.agent_id == session.agent_id
                && claim.branch_id == session.branch_id
        });
    Ok(owned)
}

/// Require unambiguous ownership before allowing any new execution.
pub(crate) fn dispatch_claim(
    conn: &Connection,
    session: &Session,
    work: Id,
    at: i64,
) -> Result<Option<Claim>> {
    let owned = owned_claim(conn, session, work, at)?;
    if owned.is_some() {
        // An existing store can predate the one-assignment rule. Leave its
        // claims intact until the holder explicitly resolves the overlap.
        let binding = crate::mcp::session_binding(conn, session.project_id, session.id)?;
        let parallel_intent = load_session_parallel_intent(conn, session.project_id, session.id)?;
        require_agent_available_with_options(
            conn,
            session,
            work,
            binding.as_ref(),
            at,
            parallel_intent.as_ref(),
            false,
        )?;
    }
    Ok(owned)
}

/// A fresh conversation, workstream, or client (CLI + MCP) does not release an
/// agent's earlier work or unsettled executions unless explicit `parallel_intent`
/// with disjoint write scopes is declared.
pub(crate) fn require_agent_available(
    conn: &Connection,
    session: &Session,
    work: Id,
    binding: Option<&McpSessionBinding>,
    at: i64,
) -> Result<()> {
    require_agent_available_with_options(conn, session, work, binding, at, None, false)
}

pub(crate) fn require_agent_available_with_options(
    conn: &Connection,
    session: &Session,
    work: Id,
    _binding: Option<&McpSessionBinding>,
    at: i64,
    parallel_intent: Option<&ParallelIntent>,
    enforce_scope_overlap: bool,
) -> Result<()> {
    if let Some(pi) = parallel_intent {
        pi.validate()?;
    }
    let current_ws = session_workstream_id(conn, session.project_id, session.id)?;

    // 1. Non-terminal execution switch guard: survives claim expiry and release.
    let mut exec_stmt = conn
        .prepare(
            "SELECT DISTINCT json_extract(e.payload_json,'$.execution.id'), e.work_item_id, e.session_id, w.external_key
             FROM events e
             JOIN sessions s ON s.project_id=e.project_id AND s.id=e.session_id
             LEFT JOIN work_items w ON w.project_id=e.project_id AND w.id=e.work_item_id
             WHERE e.project_id=?1 AND e.event_type='execution.registered'
               AND s.agent_id=?2 AND e.work_item_id IS NOT NULL AND e.work_item_id<>?3
             ORDER BY e.project_revision ASC, e.id ASC",
        )
        .map_err(db_error)?;
    let prior_execs = exec_stmt
        .query_map(
            params![
                session.project_id.to_string(),
                session.agent_id,
                work.to_string()
            ],
            |r| {
                Ok((
                    id_at(r, 0)?,
                    id_at(r, 1)?,
                    id_at(r, 2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    for (exec_id, other_work, other_session, other_key) in prior_execs {
        let exec = crate::execution::at(conn, session.project_id, exec_id)?;
        let settled = match exec.intent.executor {
            ExecutorKind::ManagedLocal => exec.state.terminal(),
            ExecutorKind::External => matches!(
                crate::execution::latest_external_report_phase(conn, session.project_id, exec_id)?,
                Some(
                    ExternalReportPhase::Succeeded
                        | ExternalReportPhase::Failed
                        | ExternalReportPhase::Interrupted
                )
            ),
        };
        if !settled {
            let other_ws = session_workstream_id(conn, session.project_id, other_session)?;
            if other_ws == current_ws {
                let label = other_key.unwrap_or_else(|| other_work.to_string());
                let next = format!(
                    "Finish or report unsettled execution {exec_id} on {label} (session {other_session}) before switching work."
                );
                return Err(Error::ClaimConflict(format!(
                    "This agent still has an unsettled execution on {label}. {next}"
                ))
                .with_details(serde_json::json!({
                    "reason": "agent_has_unsettled_execution",
                    "execution_id": exec_id,
                    "work_key": label,
                    "work_item_id": other_work,
                    "session_id": other_session,
                    "next_action": next
                })));
            } else {
                let next = "Finish or report your unsettled execution on another workstream before switching work.";
                return Err(Error::ClaimConflict(format!(
                    "This agent still has an unsettled execution in another workstream. {next}"
                ))
                .with_details(serde_json::json!({
                    "reason": "agent_has_unsettled_execution",
                    "cross_workstream": true,
                    "next_action": next
                })));
            }
        }
    }

    let target_declared = work_declared_paths(conn, session.project_id, work)?;
    let target_paths = resolve_effective_paths(
        &target_declared,
        parallel_intent.map(|pi| pi.declared_scope.as_slice()),
    )?;

    // 2. Inspect ALL active unexpired claims on OTHER work items across all
    //    workstreams and clients (CLI + MCP).
    let mut active_stmt = conn
        .prepare(
            "SELECT c.session_id, c.work_item_id, c.agent_id, w.external_key, sw.workstream_id
             FROM claims c
             LEFT JOIN work_items w ON w.project_id=c.project_id AND w.id=c.work_item_id
             LEFT JOIN session_workstreams sw ON sw.project_id=c.project_id AND sw.session_id=c.session_id
             WHERE c.project_id=?1 AND c.work_item_id<>?2
               AND c.status='active' AND c.released_at IS NULL
               AND (c.expires_at IS NULL OR c.expires_at>?3)
             ORDER BY c.acquired_at ASC, c.id ASC",
        )
        .map_err(db_error)?;
    let active_others = active_stmt
        .query_map(
            params![session.project_id.to_string(), work.to_string(), at],
            |r| {
                Ok((
                    id_at(r, 0)?,
                    id_at(r, 1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    optional_id(r, 4)?,
                ))
            },
        )
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;

    // Prefer reporting same-workstream active work for the same agent before cross-stream.
    let same_agent_same_ws = active_others
        .iter()
        .find(|(_, _, agent, _, ws)| agent == &session.agent_id && *ws == current_ws);
    if parallel_intent.is_none() {
        if let Some((prior_session, prior_work, _, key, _)) = same_agent_same_ws {
            let label = key.clone().unwrap_or_else(|| prior_work.to_string());
            let next = format!(
                "Inspect session {prior_session}. Finish its work, hand it off, or save a checkpoint and end the session as interrupted before switching."
            );
            return Err(
                Error::ClaimConflict(format!("This agent still holds {label}. {next}"))
                    .with_details(serde_json::json!({
                        "reason": "agent_has_active_work",
                        "work_key": label,
                        "work_item_id": prior_work,
                        "session_id": prior_session,
                        "next_action": next
                    })),
            );
        }
    }

    for (other_session, other_work, other_agent, other_key, other_ws) in active_others {
        let same_agent = other_agent == session.agent_id;
        if same_agent && parallel_intent.is_none() {
            // Cross-workstream or cross-client double-claim without explicit parallel_intent.
            let next = "Finish, hand off, or end your prior active session before claiming another work item, or declare an explicit parallel_intent with disjoint write scopes.";
            return Err(Error::ClaimConflict(format!(
                "This agent still holds active work in another workstream or client. {next}"
            ))
            .with_details(serde_json::json!({
                "reason": "agent_has_active_work",
                "cross_workstream": other_ws != current_ws,
                "next_action": next
            })));
        }
        let other_declared = work_declared_paths(conn, session.project_id, other_work)?;
        let other_intent = load_session_parallel_intent(conn, session.project_id, other_session)?;
        let other_paths = resolve_effective_paths(
            &other_declared,
            other_intent.as_ref().map(|pi| pi.declared_scope.as_slice()),
        )?;

        let conflict = if same_agent {
            // Explicit parallel_intent requires non-empty, strictly disjoint write scopes.
            target_paths.is_empty()
                || other_paths.is_empty()
                || path_lists_overlap(&target_paths, &other_paths)
        } else if !target_paths.is_empty() && !other_paths.is_empty() {
            path_lists_overlap(&target_paths, &other_paths)
        } else {
            // Conservative serial fallback for undeclared scopes when enforced.
            enforce_scope_overlap
        };
        if conflict {
            let same_ws = other_ws == current_ws;
            let mut details = serde_json::json!({
                "reason": "write_scope_overlap",
                "undeclared_fallback": target_paths.is_empty() || other_paths.is_empty(),
                "next_action": "Declare disjoint write scopes or wait until the conflicting active claim is released."
            });
            if same_ws {
                details["conflicting_work_key"] =
                    serde_json::json!(other_key.unwrap_or_else(|| other_work.to_string()));
                details["conflicting_work_item_id"] = serde_json::json!(other_work);
                details["conflicting_session_id"] = serde_json::json!(other_session);
            } else {
                details["cross_workstream"] = serde_json::json!(true);
            }
            return Err(Error::ClaimConflict(
                "Write scope overlaps with an active claim on another work item.".into(),
            )
            .with_details(details));
        }
    }
    Ok(())
}

pub(crate) fn acquire(
    conn: &Connection,
    session: &Session,
    binding: Option<&McpSessionBinding>,
    ttl: Option<u64>,
    max_active: Option<usize>,
    revision: Revision,
    event: &mut EventDraft,
) -> Result<Claim> {
    acquire_with_options(
        conn, session, binding, ttl, max_active, revision, revision, None, false, None, event,
    )
}

#[allow(clippy::too_many_arguments)]
fn acquire_with_options(
    conn: &Connection,
    session: &Session,
    binding: Option<&McpSessionBinding>,
    ttl: Option<u64>,
    max_active: Option<usize>,
    revision: Revision,
    event_revision: Revision,
    parallel_intent: Option<&ParallelIntent>,
    enforce_scope_overlap: bool,
    at_override: Option<i64>,
    event: &mut EventDraft,
) -> Result<Claim> {
    require_active(session)?;
    crate::workstream_runtime::require_current(conn, session)?;
    require_branch(conn, session.project_id, session.branch_id)?;
    let work_id = session
        .work_item_id
        .ok_or_else(|| Error::InvalidInput("claim requires a work-bound session".into()))?;
    let key: String = conn
        .query_row(
            "SELECT external_key FROM work_items WHERE project_id=?1 AND id=?2 AND active=1",
            params![session.project_id.to_string(), work_id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?
        .ok_or_else(|| Error::NotFound(format!("active work item {work_id}")))?;
    let at = at_override.unwrap_or(now_millis()?);
    let expires_at = expires_at(at, ttl)?;
    let ready = readiness(
        conn,
        session.project_id,
        &key,
        session.branch_id,
        at,
        revision,
    )?;
    let diagnostics = ready
        .diagnostics
        .iter()
        .filter(|d| {
            !(d.code == "status_not_selectable"
                && matches!(
                    ready.work.item.status,
                    WorkStatus::Claimed | WorkStatus::InProgress
                ))
        })
        .collect::<Vec<_>>();
    if diagnostics.iter().any(|d| d.code == "active_claim") {
        return Err(Error::ClaimConflict(serde_json::to_string(
            &ready.active_claims,
        )?));
    }
    if diagnostics.iter().any(|d| d.code == "source_not_fresh") {
        return Err(Error::SourceStale(format!(
            "work {key} or its dependencies are not fresh"
        )));
    }
    if !diagnostics.is_empty() && diagnostics.iter().all(|d| is_admission_code(&d.code)) {
        return Err(Error::Admission {
            code: crate::admission::static_code(&diagnostics[0].code),
            message: diagnostics[0].detail.clone(),
            diagnostics: serde_json::json!(
                diagnostics
                    .iter()
                    .map(|d| serde_json::json!({"code": d.code, "detail": d.detail}))
                    .collect::<Vec<_>>()
            ),
        });
    }
    if !diagnostics.is_empty() {
        let error = Error::DependencyBlocked(serde_json::to_string(&diagnostics)?);
        let action = error
            .report()
            .details
            .and_then(|d| d["next_action"].as_str().map(str::to_owned));
        if ready.work.item.status == WorkStatus::Draft
            && action.is_some_and(|a| a.len() > 300 || a.chars().any(char::is_control))
        {
            return Err(error.with_details(serde_json::json!({
                "next_action":cli_next_action(&["awr", "work", "activate", &work_id.to_string(),
                    "--request-key", &format!("activate-{}", Id::new())])
            })));
        }
        return Err(error);
    }
    require_agent_available_with_options(
        conn,
        session,
        work_id,
        binding,
        at,
        parallel_intent,
        enforce_scope_overlap,
    )?;
    if let Some(limit) = max_active {
        let mut stmt = conn
            .prepare(
                "SELECT c.id, c.work_item_id, w.external_key, c.session_id, c.agent_id, c.branch_id, c.acquired_at, c.expires_at \
                 FROM claims c \
                 LEFT JOIN work_items w ON w.project_id = c.project_id AND w.id = c.work_item_id \
                 WHERE c.project_id = ?1 AND c.status = 'active' AND c.released_at IS NULL \
                 AND (c.expires_at IS NULL OR c.expires_at > ?2) \
                 ORDER BY c.acquired_at ASC, c.id ASC",
            )
            .map_err(db_error)?;
        let holders = stmt
            .query_map(params![session.project_id.to_string(), at], |r| {
                Ok(serde_json::json!({
                    "claim_id": id_at(r, 0)?,
                    "work_item_id": id_at(r, 1)?,
                    "work_key": r.get::<_, Option<String>>(2)?,
                    "session_id": id_at(r, 3)?,
                    "agent_id": r.get::<_, String>(4)?,
                    "branch_id": optional_id(r, 5)?,
                    "acquired_at": r.get::<_, i64>(6)?,
                    "expires_at": r.get::<_, Option<i64>>(7)?,
                }))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        if holders.len() >= limit {
            let summary = holders
                .iter()
                .map(|h| {
                    let work_label = h["work_key"]
                        .as_str()
                        .or_else(|| h["work_item_id"].as_str())
                        .unwrap_or("?");
                    let agent = h["agent_id"].as_str().unwrap_or("?");
                    let sid = h["session_id"].as_str().unwrap_or("?");
                    format!("{work_label} ({agent}, session {sid})")
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Err(Error::ClaimConflict(format!(
                "project active claim limit reached ({}/{limit}): held by {summary}",
                holders.len()
            ))
            .with_details(serde_json::json!({
                "reason": "max_active_claims_reached",
                "max_active": limit,
                "active_count": holders.len(),
                "holders": holders,
                "next_action": "Release or complete an active claim, wait for a TTL to expire, or raise [claims].max_active in .awr/policy.toml."
            })));
        }
    }
    let expired=conn.prepare("SELECT id FROM claims WHERE project_id=?1 AND work_item_id=?2 AND status='active' AND expires_at<=?3").map_err(db_error)?
        .query_map(params![session.project_id.to_string(),work_id.to_string(),at],|r|id_at(r,0)).map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)?;
    conn.execute("UPDATE claims SET status='expired',revision=revision+1 WHERE project_id=?1 AND work_item_id=?2 AND status='active' AND expires_at<=?3",params![session.project_id.to_string(),work_id.to_string(),at]).map_err(db_error)?;
    let claim = Claim {
        id: Id::new(),
        project_id: session.project_id,
        work_item_id: work_id,
        session_id: session.id,
        agent_id: session.agent_id.clone(),
        branch_id: session.branch_id,
        status: "active".into(),
        acquired_at: at,
        expires_at,
        released_at: None,
        revision: 1,
    };
    conn.execute("INSERT INTO claims(id,project_id,work_item_id,session_id,agent_id,branch_id,status,acquired_at,expires_at,revision)
        VALUES(?1,?2,?3,?4,?5,?6,'active',?7,?8,1)",params![claim.id.to_string(),session.project_id.to_string(),work_id.to_string(),session.id.to_string(),session.agent_id,session.branch_id.map(|id|id.to_string()),at,expires_at]).map_err(db_error)?;
    event.work_item_id = Some(work_id);
    event.session_id = Some(session.id);
    event.branch_id = session.branch_id;
    event.payload["claim_id"] = serde_json::json!(claim.id);
    event.payload["expired_claim_ids"] = serde_json::json!(expired);
    event.payload["agent_id"] = serde_json::json!(session.agent_id);
    event.payload["expires_at"] = serde_json::json!(expires_at);
    if let Some(pi) = parallel_intent {
        insert_event(
            conn,
            &Event {
                id: Id::new(),
                project_id: session.project_id,
                work_item_id: Some(work_id),
                session_id: Some(session.id),
                branch_id: session.branch_id,
                event_type: "guard.parallel_intent".into(),
                importance: "normal".into(),
                summary: "Recorded explicit parallel channel intent".into(),
                payload: serde_json::json!({
                    "operation": "parallel_intent",
                    "changed_entities": pi.declared_scope,
                    "detail": serde_json::to_string(pi)?,
                }),
                project_revision: event_revision,
                created_at: at,
            },
        )?;
    }
    // Snapshot the work's goal section fingerprints at claim time. Completion
    // compares against this map; releasing and re-claiming refreshes it as the
    // re-confirmation path after a goal drift rejection.
    event.payload["goal_fingerprints"] = serde_json::json!(crate::work::goal_fingerprints(
        conn,
        session.project_id,
        &key
    )?);
    Ok(claim)
}

impl Store {
    /// Filter before limiting, so a large session history cannot hide ambiguity.
    pub fn select_active_session(
        &self,
        project: Id,
        explicit: Option<Id>,
        work: Option<Id>,
        agent: Option<&str>,
        branch: Option<Id>,
    ) -> Result<Session> {
        self.select_active_session_scoped(project, explicit, work, agent, branch, false)
    }
    pub(crate) fn select_active_session_scoped(
        &self,
        project: Id,
        explicit: Option<Id>,
        work: Option<Id>,
        agent: Option<&str>,
        branch: Option<Id>,
        scoped: bool,
    ) -> Result<Session> {
        self.project(project)?;
        let visibility = if scoped {
            format!(
                "{} AND (work_item_id IS NULL OR EXISTS(SELECT 1 FROM session_workstreams b JOIN workstream_ownership o ON o.project_id=b.project_id AND o.work_item_id=b.work_item_id AND o.workstream_id=b.workstream_id AND o.revision=b.ownership_revision WHERE b.session_id=sessions.id))",
                crate::scoped_read::visible("sessions", "sessions.id")
            )
        } else {
            "1".into()
        };
        let sessions = self.conn.prepare(&format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE ({visibility}) AND project_id=?1 AND status='active' AND (?2 IS NULL OR id=?2) AND (?3 IS NULL OR work_item_id=?3) AND (?4 IS NULL OR agent_id=?4) AND (?2 IS NOT NULL OR branch_id IS ?5) ORDER BY id LIMIT 2")).map_err(db_error)?
            .query_map(params![project.to_string(),explicit.map(|id|id.to_string()),work.map(|id|id.to_string()),agent,branch.map(|id|id.to_string())],session_row).map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)?;
        match sessions.len() {
            0 => Err(Error::NotFound(
                if explicit.is_none() && work.is_none() && agent.is_none() {
                    "active session".into()
                } else {
                    "active session matching the supplied identity".into()
                },
            )),
            1 => Ok(sessions.into_iter().next().unwrap()),
            _ => Err(Error::InvalidInput(format!(
                "multiple active sessions match; specify --session: {}",
                sessions
                    .iter()
                    .map(|s| s.id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// Resolve retained identity even when a work item was removed from its source.
    pub fn work_identity(&self, project: Id, key: &str) -> Result<Id> {
        self.conn
            .query_row(
                "SELECT id FROM work_items WHERE project_id=?1 AND external_key=?2",
                params![project.to_string(), key],
                |r| id_at(r, 0),
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(|| Error::NotFound(format!("work item {key}")))
    }
    pub fn work_item_by_id(&self, project: Id, id: Id) -> Result<Projected<WorkItem>> {
        let key: String = self
            .conn
            .query_row(
                "SELECT external_key FROM work_items WHERE project_id=?1 AND id=?2 AND active=1",
                params![project.to_string(), id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(|| Error::NotFound(format!("active work item {id}")))?;
        self.work_item(project, &key)
    }
    pub fn session(&self, project: Id, id: Id) -> Result<Session> {
        session_at(&self.conn, project, id)
    }
    pub fn claim(&self, project: Id, id: Id) -> Result<Claim> {
        claim_at(&self.conn, project, id)
    }
    pub fn work_fence(&self, project: Id, work: Id) -> Result<u64> {
        self.project(project)?;
        current_work_fence(&self.conn, project, work)
    }
    pub fn sessions(&self, project: Id, active_only: bool, limit: usize) -> Result<Vec<Session>> {
        if limit == 0 || limit > 1000 {
            return Err(Error::InvalidInput("session limit must be 1..1000".into()));
        }
        self.project(project)?;
        self.conn.prepare(&format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE project_id=?1 AND (?2=0 OR status='active') ORDER BY started_at DESC,id DESC LIMIT ?3")).map_err(db_error)?
            .query_map(params![project.to_string(),active_only,limit as i64],session_row).map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
    }
    /// Read the currently usable claim for a session. Dispatch revalidates
    /// ownership inside its own transaction, even after a successful lookup.
    pub fn session_execution_claim(&self, project: Id, id: Id) -> Result<Option<Claim>> {
        let session = self.session(project, id)?;
        let Some(work) = session.work_item_id else {
            return Ok(None);
        };
        dispatch_claim(&self.conn, &session, work, now_millis()?)
    }
    pub fn session_claims(&self, project: Id, session: Id) -> Result<Vec<Claim>> {
        self.session(project, session)?;
        self.conn.prepare(&format!("SELECT {CLAIM_COLUMNS} FROM claims WHERE project_id=?1 AND session_id=?2 ORDER BY acquired_at,id")).map_err(db_error)?
            .query_map(params![project.to_string(),session.to_string()],claim_row).map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
    }
    pub fn start_session(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
    ) -> Result<(SessionStarted, Event)> {
        self.start_session_inner(project, expected, draft, None, None, None)
    }
    pub fn start_session_with_limit(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        max_active_claims: Option<usize>,
    ) -> Result<(SessionStarted, Event)> {
        self.start_session_inner(project, expected, draft, None, None, max_active_claims)
    }
    pub fn start_bound_session(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        binding: McpSessionBinding,
    ) -> Result<(SessionStarted, Event)> {
        self.start_bound_session_with_limit(project, expected, draft, binding, None)
    }
    pub fn start_bound_session_with_limit(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        binding: McpSessionBinding,
        max_active_claims: Option<usize>,
    ) -> Result<(SessionStarted, Event)> {
        binding.validate()?;
        self.start_session_inner(
            project,
            expected,
            draft,
            Some(binding),
            None,
            max_active_claims,
        )
    }
    pub fn start_session_in_workstream(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        binding: Option<McpSessionBinding>,
        workstream: Id,
    ) -> Result<(SessionStarted, Event)> {
        self.start_session_in_workstream_with_limit(
            project, expected, draft, binding, workstream, None,
        )
    }
    pub fn start_session_in_workstream_with_limit(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        binding: Option<McpSessionBinding>,
        workstream: Id,
        max_active_claims: Option<usize>,
    ) -> Result<(SessionStarted, Event)> {
        if let Some(binding) = &binding {
            binding.validate()?;
        }
        self.start_session_inner(
            project,
            expected,
            draft,
            binding,
            Some(workstream),
            max_active_claims,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn start_session_with_parallel_intent(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        binding: Option<McpSessionBinding>,
        workstream: Option<Id>,
        max_active_claims: Option<usize>,
        parallel_intent: Option<ParallelIntent>,
        enforce_scope_overlap: bool,
    ) -> Result<(SessionStarted, Event)> {
        if let Some(binding) = &binding {
            binding.validate()?;
        }
        if let Some(pi) = &parallel_intent {
            pi.validate()?;
        }
        self.start_session_with_options(
            project,
            expected,
            draft,
            binding,
            workstream,
            max_active_claims,
            parallel_intent,
            enforce_scope_overlap,
        )
    }

    /// Preserve unclaimed local edits and admit them under a fresh session/claim
    /// at the current timestamp and project revision. Strictly rejects any
    /// backdated `requested_acquired_at` timestamp.
    pub fn admit_unclaimed_draft(
        &mut self,
        project: Id,
        expected: Revision,
        request: DirtyDraftAdmissionRequest,
    ) -> Result<(DirtyDraftAdmitted, Event)> {
        ensure_public_data(&request)?;
        if [
            &request.work_item_key,
            &request.agent_id,
            &request.provider,
            &request.model,
            &request.note,
        ]
        .iter()
        .any(|s| s.trim().is_empty())
        {
            return Err(Error::InvalidInput(
                "dirty draft admission requires work_item_key, agent_id, provider, model and note"
                    .into(),
            ));
        }
        if request.dirty_paths.is_empty() || request.dirty_paths.len() > 128 {
            return Err(Error::InvalidInput(
                "dirty draft admission requires 1..=128 dirty_paths".into(),
            ));
        }
        for path in &request.dirty_paths {
            if crate::containment::canonical_segments(path).is_none() {
                return Err(Error::InvalidInput(format!(
                    "invalid dirty draft path: {path}"
                )));
            }
        }
        let now = now_millis()?;
        let id = Id::new();
        let mut event = EventDraft::new("session.started", "Admitted unclaimed local draft");
        event.session_id = Some(id);
        event.branch_id = request.branch_id;
        self.runtime_transaction_with_event(project, expected, event, |tx, next, event| {
            let max_event_ts: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(created_at), 0) FROM events WHERE project_id=?1",
                    params![project.to_string()],
                    |r| r.get(0),
                )
                .map_err(db_error)?;
            let max_claim_ts: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(acquired_at), 0) FROM claims WHERE project_id=?1",
                    params![project.to_string()],
                    |r| r.get(0),
                )
                .map_err(db_error)?;
            let floor_ts = now.max(max_event_ts).max(max_claim_ts);
            if let Some(requested) = request.requested_acquired_at {
                if requested < floor_ts {
                    return Err(Error::InvalidInput(format!(
                        "backdated acquired_at timestamp ({requested} < {floor_ts}) is forbidden; unclaimed drafts must be admitted at current time/revision"
                    )));
                }
            }
            let admitted_at = floor_ts;
            require_branch(tx, project, request.branch_id)?;
            let work: Projected<WorkItem> =
                projection(tx, project, EntityKind::WorkItem, &request.work_item_key)?;
            if work.source.freshness != Freshness::Fresh {
                return Err(Error::SourceStale(
                    "dirty draft work source is not fresh".into(),
                ));
            }
            if !work.item.paths.is_empty()
                && request.dirty_paths.iter().any(|p| {
                    !work
                        .item
                        .paths
                        .iter()
                        .any(|s| crate::containment::path_within_scope(p, s))
                })
            {
                return Err(Error::RuleViolation(
                    "dirty draft path falls outside the work item's declared scope".into(),
                ));
            }
            let session = Session {
                id,
                project_id: project,
                work_item_id: Some(work.item.meta.id),
                branch_id: request.branch_id,
                agent_id: request.agent_id.clone(),
                provider: request.provider.clone(),
                model: request.model.clone(),
                status: "active".into(),
                started_at: admitted_at,
                ended_at: None,
                start_project_revision: expected,
                end_project_revision: None,
                last_checkpoint_id: None,
                revision: 1,
            };
            tx.execute(
                "INSERT INTO sessions(id,project_id,work_item_id,branch_id,agent_id,provider,model,status,started_at,start_project_revision,revision)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,'active',?8,?9,1)",
                params![
                    id.to_string(),
                    project.to_string(),
                    session.work_item_id.map(|id| id.to_string()),
                    session.branch_id.map(|id| id.to_string()),
                    session.agent_id,
                    session.provider,
                    session.model,
                    session.started_at,
                    sqlite_revision(expected)?
                ],
            )
            .map_err(db_error)?;
            let scope = crate::workstream_runtime::bind(tx, &session, None, None)?;
            event.work_item_id = session.work_item_id;
            event.payload = serde_json::json!({
                "agent_id": session.agent_id,
                "provider": session.provider,
                "model": session.model,
                "start_project_revision": expected,
                "workstream_binding": scope,
            });
            let claim = acquire_with_options(
                tx,
                &session,
                None,
                request.claim_ttl_ms,
                None,
                expected,
                next,
                None,
                true,
                Some(admitted_at),
                event,
            )?;
            insert_event(
                tx,
                &Event {
                    id: Id::new(),
                    project_id: project,
                    work_item_id: session.work_item_id,
                    session_id: Some(session.id),
                    branch_id: session.branch_id,
                    event_type: "guard.dirty_draft".into(),
                    importance: "normal".into(),
                    summary: "Recorded unclaimed dirty draft admission".into(),
                    payload: serde_json::json!({
                        "operation": "dirty_draft_admitted",
                        "changed_entities": request.dirty_paths,
                        "detail": serde_json::to_string(&serde_json::json!({
                            "preserved_paths": request.dirty_paths,
                            "admitted_at": admitted_at,
                            "admitted_revision": next,
                            "backdated": false,
                            "note": request.note,
                        }))?,
                    }),
                    project_revision: next,
                    created_at: admitted_at,
                },
            )?;
            Ok(DirtyDraftAdmitted {
                started: SessionStarted {
                    session,
                    claim: Some(claim),
                },
                admitted_at,
                admitted_revision: next,
                preserved_paths: request.dirty_paths,
            })
        })
    }

    fn start_session_inner(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        binding: Option<McpSessionBinding>,
        workstream: Option<Id>,
        max_active_claims: Option<usize>,
    ) -> Result<(SessionStarted, Event)> {
        self.start_session_with_options(
            project,
            expected,
            draft,
            binding,
            workstream,
            max_active_claims,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_session_with_options(
        &mut self,
        project: Id,
        expected: Revision,
        draft: SessionDraft,
        binding: Option<McpSessionBinding>,
        workstream: Option<Id>,
        max_active_claims: Option<usize>,
        parallel_intent: Option<ParallelIntent>,
        enforce_scope_overlap: bool,
    ) -> Result<(SessionStarted, Event)> {
        if [&draft.agent_id, &draft.provider, &draft.model]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(Error::InvalidInput(
                "session requires agent, provider and model".into(),
            ));
        }
        if !draft.claim && draft.claim_ttl_ms.is_some() {
            return Err(Error::InvalidInput(
                "claim TTL requires claim acquisition".into(),
            ));
        }
        if draft.claim && draft.work_item_key.is_none() {
            return Err(Error::InvalidInput("claim requires a work item".into()));
        }
        let id = Id::new();
        let mut event = EventDraft::new("session.started", "Started agent work session");
        event.session_id = Some(id);
        event.branch_id = draft.branch_id;
        self.runtime_transaction_with_event(project,expected,event,|tx,next,event| {
            if let Some(binding)=&binding {
                if crate::mcp::binding_session(tx,project,binding)?.is_some() {
                    return Err(Error::SourceConflict("MCP conversation already has a session; inspect or resume it".into()));
                }
            }
            require_branch(tx,project,draft.branch_id)?;
            let work=draft.work_item_key.as_deref().map(|key|projection::<WorkItem>(tx,project,EntityKind::WorkItem,key)).transpose()?;
            if work.as_ref().is_some_and(|w|w.source.freshness!=Freshness::Fresh) {return Err(Error::SourceStale("session work source is not fresh".into()));}
            let session=Session {id,project_id:project,work_item_id:work.as_ref().map(|w|w.item.meta.id),branch_id:draft.branch_id,agent_id:draft.agent_id,provider:draft.provider,model:draft.model,status:"active".into(),started_at:now_millis()?,ended_at:None,start_project_revision:expected,end_project_revision:None,last_checkpoint_id:None,revision:1};
            tx.execute("INSERT INTO sessions(id,project_id,work_item_id,branch_id,agent_id,provider,model,status,started_at,start_project_revision,revision)
                VALUES(?1,?2,?3,?4,?5,?6,?7,'active',?8,?9,1)",params![id.to_string(),project.to_string(),session.work_item_id.map(|id|id.to_string()),session.branch_id.map(|id|id.to_string()),session.agent_id,session.provider,session.model,session.started_at,sqlite_revision(expected)?]).map_err(db_error)?;
            let scope=crate::workstream_runtime::bind(tx,&session,workstream,binding.as_ref())?;
            event.work_item_id=session.work_item_id;event.payload=serde_json::json!({"agent_id":session.agent_id,"provider":session.provider,"model":session.model,"start_project_revision":expected,"workstream_binding":scope});
            if let Some(binding)=&binding { event.payload["mcp_binding"]=serde_json::to_value(binding)?; }
            let claim=if draft.claim {Some(acquire_with_options(tx,&session,binding.as_ref(),draft.claim_ttl_ms,max_active_claims,expected,next,parallel_intent.as_ref(),enforce_scope_overlap,None,event)?)} else {None};
            Ok(SessionStarted {session,claim})
        })
    }
    pub fn acquire_claim(
        &mut self,
        project: Id,
        expected: Revision,
        session: Id,
        ttl_ms: Option<u64>,
    ) -> Result<(Claim, Event)> {
        self.acquire_claim_with_limit(project, expected, session, ttl_ms, None)
    }
    pub fn acquire_claim_with_limit(
        &mut self,
        project: Id,
        expected: Revision,
        session: Id,
        ttl_ms: Option<u64>,
        max_active_claims: Option<usize>,
    ) -> Result<(Claim, Event)> {
        self.acquire_claim_with_parallel_intent(
            project,
            expected,
            session,
            ttl_ms,
            max_active_claims,
            None,
            false,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_claim_with_parallel_intent(
        &mut self,
        project: Id,
        expected: Revision,
        session: Id,
        ttl_ms: Option<u64>,
        max_active_claims: Option<usize>,
        parallel_intent: Option<ParallelIntent>,
        enforce_scope_overlap: bool,
    ) -> Result<(Claim, Event)> {
        if let Some(pi) = &parallel_intent {
            pi.validate()?;
        }
        self.runtime_transaction_with_event(
            project,
            expected,
            EventDraft::new("work.claimed", "Acquired runtime work claim"),
            |tx, next, event| {
                let session = session_at(tx, project, session)?;
                if let Some(work_id) = session.work_item_id {
                    crate::context_pages::verify_recorded_pages_tx(
                        tx, project, work_id, session.id,
                    )?;
                }
                let binding = crate::mcp::session_binding(tx, project, session.id)?;
                acquire_with_options(
                    tx,
                    &session,
                    binding.as_ref(),
                    ttl_ms,
                    max_active_claims,
                    expected,
                    next,
                    parallel_intent.as_ref(),
                    enforce_scope_overlap,
                    None,
                    event,
                )
            },
        )
    }
    pub fn release_claim(
        &mut self,
        project: Id,
        expected: Revision,
        session: Id,
        claim: Id,
    ) -> Result<(Claim, Event)> {
        self.runtime_transaction_with_event(project,expected,EventDraft::new("claim.released","Released runtime work claim"),|tx,_next,event| {
            let owner=session_at(tx,project,session)?;let current=claim_at(tx,project,claim)?;
            if current.session_id!=owner.id || current.agent_id!=owner.agent_id {return Err(Error::ClaimConflict("only the holding session can release a claim".into()));}
            if current.status!="active" {return Err(Error::InvalidTransition(format!("claim {claim} is {}",current.status)));}
            let at=now_millis()?;let status=if current.active_at(at) {"released"} else {"expired"};
            tx.execute("UPDATE claims SET status=?1,released_at=?2,revision=revision+1 WHERE project_id=?3 AND id=?4",params![status,if status=="released" {Some(at)} else {None},project.to_string(),claim.to_string()]).map_err(db_error)?;
            event.event_type=format!("claim.{status}");event.work_item_id=Some(current.work_item_id);event.session_id=Some(session);event.branch_id=current.branch_id;event.payload=serde_json::json!({"claim_id":claim,"agent_id":owner.agent_id});
            claim_at(tx,project,claim)
        })
    }
    pub fn end_session(
        &mut self,
        project: Id,
        expected: Revision,
        session: Id,
        outcome: SessionOutcome,
    ) -> Result<(Session, Event)> {
        self.end_session_with_options(project, expected, session, outcome, None, None)
    }

    /// Ends the session; `completion_event` names the `work.completed` event of the same request
    /// when the session ends because its work was completed with `--end-session`.
    pub fn end_session_after(
        &mut self,
        project: Id,
        expected: Revision,
        session: Id,
        outcome: SessionOutcome,
        completion_event: Option<Id>,
    ) -> Result<(Session, Event)> {
        self.end_session_with_options(project, expected, session, outcome, completion_event, None)
    }

    /// Ends the session, optionally recording interruption metadata when `outcome == Interrupted`.
    pub fn end_session_with_options(
        &mut self,
        project: Id,
        expected: Revision,
        session: Id,
        outcome: SessionOutcome,
        completion_event: Option<Id>,
        interruption: Option<SessionInterruption>,
    ) -> Result<(Session, Event)> {
        let interruption = interruption
            .map(SessionInterruption::normalized)
            .transpose()?
            .flatten();
        if interruption.is_some() && outcome != SessionOutcome::Interrupted {
            return Err(Error::InvalidInput(
                "--interrupt-reason and --resume-after require --outcome interrupted".into(),
            ));
        }
        self.runtime_transaction_with_event(project,expected,EventDraft::new("session.ended","Ended agent work session"),|tx,next,event| {
            let current=session_at(tx,project,session)?;require_active(&current)?;let at=now_millis()?;
            let claims=tx.prepare("SELECT id FROM claims WHERE project_id=?1 AND session_id=?2 AND status='active' ORDER BY id").map_err(db_error)?.query_map(params![project.to_string(),session.to_string()],|r|id_at(r,0)).map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)?;
            tx.execute("UPDATE claims SET status=CASE WHEN expires_at<=?1 THEN 'expired' ELSE 'released' END,released_at=CASE WHEN expires_at<=?1 THEN NULL ELSE ?1 END,revision=revision+1 WHERE project_id=?2 AND session_id=?3 AND status='active'",params![at,project.to_string(),session.to_string()]).map_err(db_error)?;
            tx.execute("UPDATE sessions SET status=?1,ended_at=?2,end_project_revision=?3,revision=revision+1 WHERE project_id=?4 AND id=?5",params![outcome.as_str(),at,sqlite_revision(next)?,project.to_string(),session.to_string()]).map_err(db_error)?;
            event.work_item_id=current.work_item_id;event.session_id=Some(session);event.branch_id=current.branch_id;event.payload=serde_json::json!({"status":outcome,"closed_claim_ids":claims,"last_checkpoint_id":current.last_checkpoint_id});
            if let Some(completion) = completion_event { event.payload["completion_event_id"]=serde_json::json!(completion); }
            if let Some(interruption) = &interruption {
                if let Some(reason) = &interruption.interrupt_reason {
                    event.payload["interrupt_reason"] = serde_json::json!(reason);
                }
                if let Some(resume_after) = interruption.resume_after {
                    event.payload["resume_after"] = serde_json::json!(resume_after);
                }
            }
            session_at(tx,project,session)
        })
    }
}
