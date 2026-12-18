use crate::{
    Store,
    checkpoint::checkpoint_at,
    db_error,
    session::{
        current_work_fence, expires_at, require_active, require_branch,
        require_session_not_evicted, session_at,
    },
    transaction::{insert_event, sqlite_revision},
};
use awr_core::*;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalHandoffStatus {
    Proposed,
    Inspected,
    Accepted,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PersonalHandoff {
    pub handoff_id: Id,
    pub project_id: Id,
    pub work_item_id: Id,
    pub branch_id: Option<Id>,
    pub from_session_id: Id,
    pub from_agent_id: String,
    pub to_session_id: Id,
    pub to_agent_id: String,
    pub checkpoint_id: Id,
    pub proposer_fence: u64,
    pub status: PersonalHandoffStatus,
    pub version: u64,
    pub inspection_receipt_id: Option<Id>,
    pub consumption_digest: Option<String>,
    pub reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn personal_handoff_event_payload(handoff: &PersonalHandoff) -> Result<serde_json::Value> {
    let status = match handoff.status {
        PersonalHandoffStatus::Proposed => "proposed",
        PersonalHandoffStatus::Inspected => "inspected",
        PersonalHandoffStatus::Accepted => "accepted",
        PersonalHandoffStatus::Rejected => "rejected",
    };
    Ok(serde_json::json!({
        "status": status,
        "operation": "personal_handoff",
        "checkpoint_id": handoff.checkpoint_id,
        "count": handoff.version,
        "tags": [handoff.handoff_id.to_string()],
        "detail": serde_json::to_string(handoff)?,
    }))
}

fn load_personal_handoff(
    conn: &Connection,
    project: Id,
    handoff_id: Id,
) -> Result<Option<PersonalHandoff>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload_json,'$.detail') FROM events
             WHERE project_id=?1
               AND event_type IN ('handoff.proposed','handoff.inspected','handoff.accepted','handoff.rejected')
               AND json_extract(payload_json,'$.tags[0]')=?2
             ORDER BY project_revision DESC, id DESC LIMIT 1",
            params![project.to_string(), handoff_id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    raw.map(|s| {
        serde_json::from_str::<PersonalHandoff>(&s)
            .map_err(|_| Error::Storage("corrupt personal handoff event record".into()))
    })
    .transpose()
}

fn open_handoff_exists(conn: &Connection, project: Id, work: Id) -> Result<bool> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT json_extract(payload_json,'$.tags[0]') FROM events
             WHERE project_id=?1 AND work_item_id=?2 AND event_type='handoff.proposed'",
        )
        .map_err(db_error)?;
    let ids = stmt
        .query_map(params![project.to_string(), work.to_string()], |r| {
            r.get::<_, String>(0)
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    for raw_id in ids {
        if let Ok(hid) = raw_id.parse::<Id>() {
            if let Some(h) = load_personal_handoff(conn, project, hid)? {
                if matches!(
                    h.status,
                    PersonalHandoffStatus::Proposed | PersonalHandoffStatus::Inspected
                ) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn consumption_digest(handoff: &PersonalHandoff, checkpoint: &Checkpoint) -> Result<String> {
    let bytes = serde_json::to_vec(&serde_json::json!({
        "handoff_id": handoff.handoff_id,
        "work_item_id": handoff.work_item_id,
        "checkpoint_id": checkpoint.id,
        "context_hash": checkpoint.context_hash,
        "next_action": checkpoint.next_action,
        "open_loops": checkpoint.open_loops,
        "to_session_id": handoff.to_session_id,
        "proposer_fence": handoff.proposer_fence,
    }))?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

impl Store {
    pub fn get_personal_handoff(
        &self,
        project: Id,
        handoff_id: Id,
    ) -> Result<Option<PersonalHandoff>> {
        self.project(project)?;
        load_personal_handoff(&self.conn, project, handoff_id)
    }

    /// Phase 1 of Personal two-phase handoff: propose transfer while keeping
    /// the sender's session and active claim intact until inspection & acceptance.
    pub fn propose_handoff(
        &mut self,
        project: Id,
        expected: Revision,
        from: Id,
        to: Id,
    ) -> Result<(PersonalHandoff, Event)> {
        self.runtime_transaction_with_event(
            project,
            expected,
            EventDraft::new("handoff.proposed", "Proposed personal work handoff"),
            |tx, _next, event| {
                let sender = session_at(tx, project, from)?;
                require_active(&sender)?;
                let work = sender.work_item_id.ok_or_else(|| {
                    Error::InvalidInput("handoff requires a work-bound session".into())
                })?;
                require_session_not_evicted(tx, project, work, from)?;
                let checkpoint_id = sender.last_checkpoint_id.ok_or_else(|| {
                    Error::ContextIncomplete(
                        "save a checkpoint with next action and open loops before handoff".into(),
                    )
                })?;
                let checkpoint = checkpoint_at(tx, project, checkpoint_id)?;
                if checkpoint.session_id != from {
                    return Err(Error::Storage(
                        "handoff checkpoint belongs to another session".into(),
                    ));
                }
                let receiver = session_at(tx, project, to)?;
                require_active(&receiver)?;
                require_branch(tx, project, receiver.branch_id)?;
                if receiver.id == from
                    || receiver.work_item_id != Some(work)
                    || receiver.branch_id != sender.branch_id
                {
                    return Err(Error::InvalidInput(
                        "receiving session must be different and bound to the same work and branch"
                            .into(),
                    ));
                }
                crate::workstream_runtime::require_current(tx, &sender)?;
                crate::workstream_runtime::require_current(tx, &receiver)?;
                crate::workstream_runtime::require_same(tx, project, from, receiver.id)?;
                if open_handoff_exists(tx, project, work)? {
                    return Err(Error::ClaimConflict(
                        "an open handoff already exists for this work item".into(),
                    ));
                }
                let at = now_millis()?;
                let proposer_fence = current_work_fence(tx, project, work)?;
                let handoff = PersonalHandoff {
                    handoff_id: Id::new(),
                    project_id: project,
                    work_item_id: work,
                    branch_id: sender.branch_id,
                    from_session_id: from,
                    from_agent_id: sender.agent_id,
                    to_session_id: to,
                    to_agent_id: receiver.agent_id,
                    checkpoint_id: checkpoint.id,
                    proposer_fence,
                    status: PersonalHandoffStatus::Proposed,
                    version: 1,
                    inspection_receipt_id: None,
                    consumption_digest: None,
                    reason: None,
                    created_at: at,
                    updated_at: at,
                };
                event.work_item_id = Some(work);
                event.session_id = Some(from);
                event.branch_id = sender.branch_id;
                event.importance = "high".into();
                event.payload = personal_handoff_event_payload(&handoff)?;
                Ok(handoff)
            },
        )
    }

    /// Phase 2a of Personal two-phase handoff: receiver consumes the proposed
    /// handoff checkpoint and obtains an immutable inspection receipt required for acceptance.
    pub fn inspect_handoff(
        &mut self,
        project: Id,
        expected: Revision,
        handoff_id: Id,
        inspector_session: Id,
    ) -> Result<(PersonalHandoff, Checkpoint, Event)> {
        let ((handoff, checkpoint), event) = self.runtime_transaction_with_event(
            project,
            expected,
            EventDraft::new("handoff.inspected", "Inspected personal work handoff"),
            |tx, _next, event| {
                let before = load_personal_handoff(tx, project, handoff_id)?
                    .ok_or_else(|| Error::NotFound(format!("handoff {handoff_id}")))?;
                if !matches!(
                    before.status,
                    PersonalHandoffStatus::Proposed | PersonalHandoffStatus::Inspected
                ) {
                    return Err(Error::InvalidTransition(format!(
                        "handoff {handoff_id} is already {:?}",
                        before.status
                    )));
                }
                if before.to_session_id != inspector_session {
                    return Err(Error::RuleViolation(
                        "only the designated receiving session may inspect this handoff".into(),
                    ));
                }
                let receiver = session_at(tx, project, inspector_session)?;
                require_active(&receiver)?;
                require_branch(tx, project, receiver.branch_id)?;
                crate::workstream_runtime::require_current(tx, &receiver)?;
                let live_fence = current_work_fence(tx, project, before.work_item_id)?;
                if live_fence != before.proposer_fence {
                    return Err(Error::ClaimConflict(format!(
                        "stale fence: handoff proposed at fence {}, but work is at fence {live_fence}",
                        before.proposer_fence
                    ))
                    .with_details(serde_json::json!({
                        "reason": "stale_fence",
                        "proposer_fence": before.proposer_fence,
                        "current_fence": live_fence,
                    })));
                }
                let checkpoint = checkpoint_at(tx, project, before.checkpoint_id)?;
                let digest = consumption_digest(&before, &checkpoint)?;
                let receipt_id = Id::new();
                let at = now_millis()?;
                let mut updated = before;
                updated.status = PersonalHandoffStatus::Inspected;
                updated.version += 1;
                updated.inspection_receipt_id = Some(receipt_id);
                updated.consumption_digest = Some(digest.clone());
                updated.updated_at = at;
                event.work_item_id = Some(updated.work_item_id);
                event.session_id = Some(inspector_session);
                event.branch_id = updated.branch_id;
                event.payload = personal_handoff_event_payload(&updated)?;
                Ok((updated, checkpoint))
            },
        )?;
        Ok((handoff, checkpoint, event))
    }

    /// Phase 2b of Personal two-phase handoff: accept with the exact inspection
    /// receipt, atomically transferring the claim and bumping the work fence.
    pub fn accept_handoff(
        &mut self,
        project: Id,
        expected: Revision,
        handoff_id: Id,
        acceptor_session: Id,
        inspection_receipt_id: Id,
        ttl_ms: Option<u64>,
    ) -> Result<(PersonalHandoff, Handoff, Event)> {
        let ((handoff, transfer), event) = self.runtime_transaction_with_event(
            project,
            expected,
            EventDraft::new("handoff.accepted", "Accepted personal work handoff"),
            |tx, next, event| {
                let before = load_personal_handoff(tx, project, handoff_id)?
                    .ok_or_else(|| Error::NotFound(format!("handoff {handoff_id}")))?;
                if before.status != PersonalHandoffStatus::Inspected {
                    return Err(Error::InvalidTransition(
                        "handoff must be inspected before acceptance; consumption receipt required"
                            .into(),
                    ));
                }
                if before.to_session_id != acceptor_session {
                    return Err(Error::RuleViolation(
                        "only the designated receiving session may accept this handoff".into(),
                    ));
                }
                if before.inspection_receipt_id != Some(inspection_receipt_id) {
                    return Err(Error::InvalidInput(
                        "inspection receipt does not match this handoff".into(),
                    ));
                }
                let sender = session_at(tx, project, before.from_session_id)?;
                let receiver = session_at(tx, project, acceptor_session)?;
                require_active(&sender)?;
                require_active(&receiver)?;
                require_branch(tx, project, receiver.branch_id)?;
                crate::workstream_runtime::require_current(tx, &sender)?;
                crate::workstream_runtime::require_current(tx, &receiver)?;
                crate::workstream_runtime::require_same(tx, project, sender.id, receiver.id)?;
                let work = before.work_item_id;
                let live_fence = current_work_fence(tx, project, work)?;
                if live_fence != before.proposer_fence {
                    return Err(Error::ClaimConflict(format!(
                        "stale fence: handoff proposed at fence {}, but work is at fence {live_fence}",
                        before.proposer_fence
                    ))
                    .with_details(serde_json::json!({
                        "reason": "stale_fence",
                        "proposer_fence": before.proposer_fence,
                        "current_fence": live_fence,
                    })));
                }
                let checkpoint = checkpoint_at(tx, project, before.checkpoint_id)?;
                let at = now_millis()?;
                let override_expiration = expires_at(at, ttl_ms)?;
                // Verify receiver availability & admission BEFORE mutating sender claim/session.
                let binding = crate::mcp::session_binding(tx, project, receiver.id)?;
                crate::session::require_agent_available(
                    tx,
                    &receiver,
                    work,
                    binding.as_ref(),
                    at,
                )?;
                let live_expiration: Option<Option<i64>> = tx
                    .query_row(
                        "SELECT expires_at FROM claims
                         WHERE project_id=?1 AND session_id=?2 AND status='active'
                           AND released_at IS NULL AND (expires_at IS NULL OR expires_at>?3)",
                        params![project.to_string(), sender.id.to_string(), at],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(db_error)?;
                if live_expiration.is_some() {
                    crate::admission::require(tx, project, work, receiver.branch_id)?;
                }
                let closed_claim_ids = tx
                    .prepare(
                        "SELECT id FROM claims WHERE project_id=?1 AND session_id=?2 AND status='active' ORDER BY id",
                    )
                    .map_err(db_error)?
                    .query_map(params![project.to_string(), sender.id.to_string()], |r| {
                        crate::catalog::id_at(r, 0)
                    })
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(db_error)?;
                tx.execute(
                    "UPDATE claims SET status=CASE WHEN expires_at<=?1 THEN 'expired' ELSE 'released' END,
                        released_at=CASE WHEN expires_at<=?1 THEN NULL ELSE ?1 END,
                        revision=revision+1
                     WHERE project_id=?2 AND session_id=?3 AND status='active'",
                    params![at, project.to_string(), sender.id.to_string()],
                )
                .map_err(db_error)?;
                tx.execute(
                    "UPDATE sessions SET status='incomplete',ended_at=?1,end_project_revision=?2,revision=revision+1
                     WHERE project_id=?3 AND id=?4",
                    params![at, sqlite_revision(next)?, project.to_string(), sender.id.to_string()],
                )
                .map_err(db_error)?;
                let transferred_claim = if let Some(previous_expiration) = live_expiration {
                    let claim = Claim {
                        id: Id::new(),
                        project_id: project,
                        work_item_id: work,
                        session_id: receiver.id,
                        agent_id: receiver.agent_id.clone(),
                        branch_id: receiver.branch_id,
                        status: "active".into(),
                        acquired_at: at,
                        expires_at: override_expiration.or(previous_expiration),
                        released_at: None,
                        revision: 1,
                    };
                    tx.execute(
                        "INSERT INTO claims(id,project_id,work_item_id,session_id,agent_id,branch_id,status,acquired_at,expires_at,revision)
                         VALUES(?1,?2,?3,?4,?5,?6,'active',?7,?8,1)",
                        params![
                            claim.id.to_string(),
                            project.to_string(),
                            work.to_string(),
                            receiver.id.to_string(),
                            receiver.agent_id,
                            receiver.branch_id.map(|id| id.to_string()),
                            at,
                            claim.expires_at
                        ],
                    )
                    .map_err(db_error)?;
                    Some(claim)
                } else {
                    None
                };
                let mut updated = before;
                updated.status = PersonalHandoffStatus::Accepted;
                updated.version += 1;
                updated.updated_at = at;
                event.work_item_id = Some(work);
                event.session_id = Some(receiver.id);
                event.branch_id = sender.branch_id;
                event.importance = "high".into();
                event.payload = personal_handoff_event_payload(&updated)?;
                insert_event(
                    tx,
                    &Event {
                        id: Id::new(),
                        project_id: project,
                        work_item_id: Some(work),
                        session_id: Some(receiver.id),
                        branch_id: sender.branch_id,
                        event_type: "session.handoff_received".into(),
                        importance: "high".into(),
                        summary: "Received work handoff; refresh context before continuing".into(),
                        payload: serde_json::json!({
                            "from_session_id": sender.id,
                            "to_session_id": receiver.id,
                            "checkpoint_id": checkpoint.id,
                            "closed_claim_ids": closed_claim_ids,
                            "transferred_claim_id": transferred_claim.as_ref().map(|c| c.id),
                            "next_action": checkpoint.next_action,
                            "open_loops": checkpoint.open_loops,
                            "context_requires_refresh": true,
                        }),
                        project_revision: next,
                        created_at: at,
                    },
                )?;
                let transfer = Handoff {
                    from_session: session_at(tx, project, sender.id)?,
                    to_session: Some(receiver),
                    checkpoint,
                    closed_claim_ids,
                    transferred_claim,
                };
                Ok((updated, transfer))
            },
        )?;
        Ok((handoff, transfer, event))
    }

    /// Reject an open two-phase personal handoff without disturbing the sender's claim.
    pub fn reject_handoff(
        &mut self,
        project: Id,
        expected: Revision,
        handoff_id: Id,
        by_session: Id,
        reason: &str,
    ) -> Result<(PersonalHandoff, Event)> {
        if reason.trim().is_empty() || reason.len() > 2048 || reason.chars().any(char::is_control) {
            return Err(Error::InvalidInput(
                "handoff rejection requires a nonblank bounded reason".into(),
            ));
        }
        self.runtime_transaction_with_event(
            project,
            expected,
            EventDraft::new("handoff.rejected", "Rejected personal work handoff"),
            |tx, _next, event| {
                let before = load_personal_handoff(tx, project, handoff_id)?
                    .ok_or_else(|| Error::NotFound(format!("handoff {handoff_id}")))?;
                if !matches!(
                    before.status,
                    PersonalHandoffStatus::Proposed | PersonalHandoffStatus::Inspected
                ) {
                    return Err(Error::InvalidTransition(format!(
                        "handoff {handoff_id} is already {:?}",
                        before.status
                    )));
                }
                if by_session != before.to_session_id && by_session != before.from_session_id {
                    return Err(Error::RuleViolation(
                        "only the sender or designated receiver may reject this handoff".into(),
                    ));
                }
                let at = now_millis()?;
                let mut updated = before;
                updated.status = PersonalHandoffStatus::Rejected;
                updated.version += 1;
                updated.reason = Some(reason.to_owned());
                updated.updated_at = at;
                event.work_item_id = Some(updated.work_item_id);
                event.session_id = Some(by_session);
                event.branch_id = updated.branch_id;
                event.payload = personal_handoff_event_payload(&updated)?;
                Ok(updated)
            },
        )
    }

    /// Closing the sender, releasing/transferring its claim, and both history receipts are atomic.
    /// Handoffs preserve checkpoint ownership; an inherited checkpoint is not fresh recipient context.
    pub fn handoff(
        &mut self,
        project: Id,
        expected: Revision,
        from: Id,
        to: Option<Id>,
        ttl_ms: Option<u64>,
    ) -> Result<(Handoff, Event)> {
        if to.is_none() && ttl_ms.is_some() {
            return Err(Error::InvalidInput(
                "claim TTL requires a receiving session".into(),
            ));
        }
        self.runtime_transaction_with_event(project, expected, EventDraft::new("work.handoff", "Handed off unfinished work"), |tx, next, event| {
            let sender = session_at(tx, project, from)?;
            require_active(&sender)?;
            let work = sender.work_item_id.ok_or_else(|| Error::InvalidInput("handoff requires a work-bound session".into()))?;
            let checkpoint_id = sender.last_checkpoint_id.ok_or_else(|| Error::ContextIncomplete("save a checkpoint with next action and open loops before handoff".into()))?;
            let checkpoint = checkpoint_at(tx, project, checkpoint_id)?;
            if checkpoint.session_id != from {
                return Err(Error::Storage("handoff checkpoint belongs to another session".into()));
            }
            let receiver = to.map(|id| session_at(tx, project, id)).transpose()?;
            if let Some(receiver) = &receiver {
                require_active(receiver)?;
                require_branch(tx, project, receiver.branch_id)?;
                if receiver.id == from || receiver.work_item_id != Some(work) || receiver.branch_id != sender.branch_id {
                    return Err(Error::InvalidInput("receiving session must be different and bound to the same work and branch".into()));
                }
                crate::workstream_runtime::require_current(tx,&sender)?;
                crate::workstream_runtime::require_current(tx,receiver)?;
                crate::workstream_runtime::require_same(tx,project,from,receiver.id)?;
            }
            let at = now_millis()?;
            let override_expiration = expires_at(at, ttl_ms)?;
            // Capture the effective claim before closing the sender. An expired claim confers no ownership.
            let live_expiration: Option<Option<i64>> = tx.query_row("SELECT expires_at FROM claims WHERE project_id=?1 AND session_id=?2 AND status='active' AND released_at IS NULL AND (expires_at IS NULL OR expires_at>?3)",params![project.to_string(),from.to_string(),at],|r|r.get(0)).optional().map_err(db_error)?;
            if let (Some(receiver), Some(_)) = (&receiver, &live_expiration) {
                // Verify admission and receiver availability before mutating the sender's claim.
                crate::admission::require(tx, project, work, receiver.branch_id)?;
                let binding = crate::mcp::session_binding(tx, project, receiver.id)?;
                crate::session::require_agent_available(tx, receiver, work, binding.as_ref(), at)?;
            }
            let closed_claim_ids = tx.prepare("SELECT id FROM claims WHERE project_id=?1 AND session_id=?2 AND status='active' ORDER BY id").map_err(db_error)?.query_map(params![project.to_string(),from.to_string()],|r|crate::catalog::id_at(r,0)).map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)?;
            tx.execute("UPDATE claims SET status=CASE WHEN expires_at<=?1 THEN 'expired' ELSE 'released' END,released_at=CASE WHEN expires_at<=?1 THEN NULL ELSE ?1 END,revision=revision+1 WHERE project_id=?2 AND session_id=?3 AND status='active'",params![at,project.to_string(),from.to_string()]).map_err(db_error)?;
            tx.execute("UPDATE sessions SET status='incomplete',ended_at=?1,end_project_revision=?2,revision=revision+1 WHERE project_id=?3 AND id=?4",params![at,sqlite_revision(next)?,project.to_string(),from.to_string()]).map_err(db_error)?;
            let transferred_claim = if let (Some(receiver), Some(previous_expiration)) = (&receiver, live_expiration) {
                let claim = Claim { id:Id::new(), project_id:project, work_item_id:work, session_id:receiver.id, agent_id:receiver.agent_id.clone(), branch_id:receiver.branch_id, status:"active".into(), acquired_at:at, expires_at:override_expiration.or(previous_expiration), released_at:None, revision:1 };
                tx.execute("INSERT INTO claims(id,project_id,work_item_id,session_id,agent_id,branch_id,status,acquired_at,expires_at,revision) VALUES(?1,?2,?3,?4,?5,?6,'active',?7,?8,1)",params![claim.id.to_string(),project.to_string(),work.to_string(),receiver.id.to_string(),receiver.agent_id,receiver.branch_id.map(|id|id.to_string()),at,claim.expires_at]).map_err(db_error)?;
                Some(claim)
            } else { None };
            event.work_item_id=Some(work); event.session_id=Some(from); event.branch_id=sender.branch_id;
            event.importance="high".into();
            event.payload=serde_json::json!({"from_session_id":from,"to_session_id":to,"checkpoint_id":checkpoint.id,"closed_claim_ids":closed_claim_ids,"transferred_claim_id":transferred_claim.as_ref().map(|c|c.id),"next_action":checkpoint.next_action,"open_loops":checkpoint.open_loops,"context_requires_refresh":true});
            if let Some(receiver) = &receiver {
                // One receipt per session, sharing the same transaction revision.
                insert_event(tx,&Event {id:Id::new(),project_id:project,work_item_id:event.work_item_id,session_id:Some(from),branch_id:event.branch_id,event_type:event.event_type.clone(),importance:event.importance.clone(),summary:event.summary.clone(),payload:event.payload.clone(),project_revision:next,created_at:at})?;
                event.session_id=Some(receiver.id);
                event.event_type="session.handoff_received".into();
                event.summary="Received work handoff; refresh context before continuing".into();
            }
            Ok(Handoff {from_session:session_at(tx,project,from)?,to_session:receiver,checkpoint,closed_claim_ids,transferred_claim})
        })
    }

    pub fn incoming_handoff(&self, project: Id, session: Id) -> Result<Option<Checkpoint>> {
        let receiver = self.session(project, session)?;
        let payload:Option<String> = self.conn.query_row("SELECT payload_json FROM events WHERE project_id=?1 AND session_id=?2 AND event_type='session.handoff_received' ORDER BY project_revision DESC,created_at DESC,id DESC LIMIT 1",params![project.to_string(),session.to_string()],|r|r.get(0)).optional().map_err(db_error)?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let payload: serde_json::Value = serde_json::from_str(&payload)?;
        let id: Id = serde_json::from_value(payload["checkpoint_id"].clone())?;
        let checkpoint = self.checkpoint(project, id)?;
        let sender = self.session(project, checkpoint.session_id)?;
        crate::workstream_runtime::require_same(&self.conn, project, sender.id, receiver.id)?;
        if sender.id == receiver.id
            || sender.work_item_id != receiver.work_item_id
            || sender.branch_id != receiver.branch_id
        {
            return Err(Error::Storage(
                "handoff checkpoint does not match receiver work and branch".into(),
            ));
        }
        Ok(Some(checkpoint))
    }
}
