//! Separate the caller's new instructions from defaults saved at a previous delivery.
use super::{CompanionClientBinding, Error, LocalCompanionStore, PreparedWork, TeamBinding, Value};
use awr_core::Result;
use awr_store::companion::{OutboxState, sanitize_outbox_payload};

fn unconfirmed() -> Error {
    Error::SourceConflict(
        "The task was reopened and the previous update could not be verified. Your draft is saved. Check the last update, then enter the action, summary and open items together.".into(),
    )
}

fn revision(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| *n > 0)
        .ok_or_else(unconfirmed)
}

/// A new Team checkpoint can already exist even while this conversation
/// still has values from before the reopen. Check the original publication.
pub(super) fn refresh_defaults(
    store: &LocalCompanionStore,
    binding: &TeamBinding,
    prepared: &PreparedWork,
    inspected: &Value,
    session_id: &str,
    local: &mut CompanionClientBinding,
) -> Result<()> {
    let session = super::active_session(prepared, inspected, session_id)?;
    let boundary = &inspected["data"]["latest_reopen_revision"];
    if boundary.is_null() && session["checkpoint_predates_reopen"] != true {
        return Ok(());
    }
    let reopened = revision(boundary)?;
    let current = prepared
        .project_revision
        .parse::<u64>()
        .map_err(|_| unconfirmed())?;
    if reopened > current {
        return Err(unconfirmed());
    }
    let mut edited = false;
    for (request, rejected) in store.checkpoint_sends(local)? {
        let id = request.as_str();
        edited |= local.edited_after(id);
        if rejected {
            continue;
        }
        let entry = store.get_outbox_entry(id)?.ok_or_else(unconfirmed)?;
        if entry.state != OutboxState::Committed {
            return Err(Error::SourceConflict(format!(
                "Your draft is saved. Check the result of update {id} with `awr team command inspect` before sending another update."
            )));
        }
        let no_defaults = local.next_action.is_none()
            && local.digest.is_none()
            && !local.open_loops_explicit
            && local.open_loops.is_empty();
        if no_defaults
            || (edited && local.action_edited() && local.digest_edited() && local.loops_edited())
        {
            // An access change can purge receipt details. A complete replacement
            // does not inherit any field from the previous delivery.
            continue;
        }
        let cached = store.get_cached_receipt(id)?.ok_or_else(unconfirmed)?;
        let (published, payload) =
            checked_publication(store, binding, prepared, session_id, id, &entry, &cached)?;
        if published > current || published == reopened {
            return Err(unconfirmed());
        }
        if published < reopened {
            discard_published_fields(local, &payload["args"], edited)?;
        }
    }
    Ok(())
}

fn checked_publication(
    store: &LocalCompanionStore,
    binding: &TeamBinding,
    prepared: &PreparedWork,
    session_id: &str,
    request: &str,
    entry: &awr_store::companion::OutboxEntry,
    cached: &awr_store::companion::CachedTeamReceipt,
) -> Result<(u64, Value)> {
    let payload: Value = serde_json::from_str(&entry.payload_json).map_err(|_| unconfirmed())?;
    let receipt: Value = serde_json::from_str(&cached.receipt_json).map_err(|_| unconfirmed())?;
    let args = &payload["args"];
    let op = "session.checkpoint";
    if entry.profile != store.profile_name()
        || cached.profile != entry.profile
        || entry.project_key != binding.project_key
        || entry.actor_id != binding.actor_id
        || entry.client_id != binding.client_id
        || entry.work_id != prepared.work_id
        || cached.work_id != entry.work_id
        || entry.session_id.as_deref() != Some(session_id)
        || entry.op != op
        || cached.op != op
        || entry.request_id != request
        || cached.request_id != request
        || entry.receipt_ref.as_deref() != Some(request)
        || sanitize_outbox_payload(&payload)?.2 != entry.payload_hash
        || [&receipt, &payload].iter().any(|v| {
            v["op"] != op || v["request_id"] != request || v["work_id"] != prepared.work_id
        })
        || args["session_id"] != session_id
        || receipt["data"]["session_id"] != session_id
        || receipt["ok"] == false
        || payload["coordinator_epoch"] != prepared.coordinator_epoch
    {
        return Err(unconfirmed());
    }
    // The envelope's project_revision may be the cursor at reconciliation time.
    Ok((revision(&receipt["committed_project_revision"])?, payload))
}

fn discard_published_fields(
    local: &mut CompanionClientBinding,
    args: &Value,
    edited: bool,
) -> Result<()> {
    let action = args["next_action"].as_str().ok_or_else(unconfirmed)?;
    let summary = args["progress"]["summary"]
        .as_str()
        .ok_or_else(unconfirmed)?;
    let loops: Vec<String> =
        serde_json::from_value(args["open_loops"].clone()).map_err(|_| unconfirmed())?;
    if !(edited && local.action_edited())
        && local.next_action.as_deref().map(str::trim) == Some(action)
    {
        local.next_action = None;
    }
    if !(edited && local.digest_edited()) && local.digest.as_deref().map(str::trim) == Some(summary)
    {
        local.digest = None;
    }
    if !(edited && local.loops_edited())
        && local
            .open_loops
            .iter()
            .filter(|s| !s.trim().is_empty())
            .eq(loops.iter())
    {
        local.open_loops.clear();
        local.open_loops_explicit = false;
    }
    Ok(())
}
