use awr_core::{Error, Id};
use awr_store::LocalCompanionStore;
use awr_store::companion::{
    DEFAULT_OUTBOX_MAX_PENDING, OutboxEnqueueError, OutboxEntryDraft, OutboxLimits, OutboxState,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

struct TempProject(PathBuf);
impl TempProject {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("awr-outbox-test-{}", Id::new()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_draft(request_id: &str, work_id: &str, op: &str) -> OutboxEntryDraft {
    OutboxEntryDraft {
        request_id: request_id.into(),
        project_key: "demo".into(),
        actor_id: Some("alice".into()),
        client_id: Some("codex-cli".into()),
        work_id: work_id.into(),
        session_id: Some("SES-1".into()),
        op: op.into(),
        semantic_summary: format!("{op} on {work_id}"),
        payload: json!({
            "protocol_version": 1,
            "request_id": request_id,
            "op": op,
            "work_id": work_id,
            "workstream_id": "01J00000000000000000000001",
            "expected_project_revision": "42",
            "args": {
                "session_id": "SES-1",
                "next_action": "Run integration checks"
            }
        }),
        expected_versions: json!({"project_revision": "42", "session_version": "3"}),
        ttl_ms: None,
    }
}

#[test]
fn outbox_lifecycle_persists_across_reopen_and_partitions_by_profile() {
    let dir = TempProject::new();
    let store_a = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-a".into());
    let store_b = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-b".into());

    let draft = sample_draft("req-1", "W-1", "session.checkpoint");
    let created = store_a.enqueue_outbox(&draft).unwrap();
    assert_eq!(created.state, OutboxState::Pending);
    assert_eq!(created.attempts, 0);
    assert_eq!(created.payload_hash.len(), 64);

    // Re-enqueuing the exact same request_id + payload is idempotent (crash-before-send safe).
    let idempotent = store_a.enqueue_outbox(&draft).unwrap();
    assert_eq!(idempotent.payload_hash, created.payload_hash);

    // Same request_id with a different payload must be rejected as a conflict.
    let mut mutated = draft.clone();
    mutated.payload["args"]["next_action"] = json!("Different action");
    assert!(matches!(
        store_a.enqueue_outbox(&mutated),
        Err(OutboxEnqueueError::Store(Error::SourceConflict(_)))
    ));

    // Profile isolation: profile-b sees zero pending entries and can reuse request_id cleanly.
    assert!(store_b.list_pending_outbox().unwrap().is_empty());
    store_b.enqueue_outbox(&draft).unwrap();
    assert_eq!(store_b.list_pending_outbox().unwrap().len(), 1);

    // State transitions and receipt caching.
    let in_flight = store_a.mark_outbox_in_flight("req-1").unwrap();
    assert_eq!(in_flight.state, OutboxState::InFlight);
    assert_eq!(in_flight.attempts, 1);

    let scheduled = store_a
        .mark_outbox_retry_scheduled("req-1", in_flight.updated_at + 1000, "timeout")
        .unwrap();
    assert_eq!(scheduled.state, OutboxState::Pending);
    assert_eq!(scheduled.last_error.as_deref(), Some("timeout"));

    let committed = store_a
        .mark_outbox_committed(
            "req-1",
            Some("rcpt-43"),
            Some("43"),
            &json!({"ok": true, "op": "session.checkpoint", "request_id": "req-1"}),
        )
        .unwrap();
    assert_eq!(committed.state, OutboxState::Committed);
    assert_eq!(committed.receipt_ref.as_deref(), Some("rcpt-43"));
    assert!(store_a.list_pending_outbox().unwrap().is_empty());

    // Reopen from disk to prove durability.
    drop(store_a);
    let reopened = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-a".into());
    let receipt = reopened.get_cached_receipt("req-1").unwrap().unwrap();
    assert_eq!(receipt.committed_project_revision.as_deref(), Some("43"));
    assert_eq!(receipt.work_id, "W-1");
}

#[test]
fn outbox_enforces_queue_count_and_payload_byte_caps_while_retaining_pending() {
    let dir = TempProject::new();
    let store = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-cap".into());
    let limits = OutboxLimits {
        max_pending: 2,
        max_payload_bytes: 1024,
        default_ttl_ms: 60_000,
    };

    store
        .enqueue_outbox_with_limits(&sample_draft("req-1", "W-1", "session.checkpoint"), &limits)
        .unwrap();
    store
        .enqueue_outbox_with_limits(&sample_draft("req-2", "W-1", "session.checkpoint"), &limits)
        .unwrap();

    // Third entry hits max_pending and returns typed OutboxFull while retaining existing entries.
    let full = store
        .enqueue_outbox_with_limits(&sample_draft("req-3", "W-1", "session.checkpoint"), &limits)
        .unwrap_err();
    match full {
        OutboxEnqueueError::OutboxFull(err) => {
            assert_eq!(err.pending_count, 2);
            assert_eq!(err.max_pending, 2);
        }
        other => panic!("expected OutboxFull, got {other:?}"),
    }
    assert_eq!(store.list_pending_outbox().unwrap().len(), 2);

    // Byte cap enforcement.
    let byte_limits = OutboxLimits {
        max_pending: DEFAULT_OUTBOX_MAX_PENDING,
        max_payload_bytes: 600,
        default_ttl_ms: 60_000,
    };
    let mut big = sample_draft("req-big", "W-1", "session.checkpoint");
    big.payload["args"]["next_action"] = json!("x".repeat(700));
    let byte_full = store
        .enqueue_outbox_with_limits(&big, &byte_limits)
        .unwrap_err();
    assert!(matches!(byte_full, OutboxEnqueueError::OutboxFull(_)));
    assert_eq!(store.list_pending_outbox().unwrap().len(), 2);
}

#[test]
fn outbox_rejects_bearer_tokens_and_credential_fields() {
    let dir = TempProject::new();
    let store = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-sec".into());

    let mut with_bearer = sample_draft("req-sec-1", "W-1", "session.checkpoint");
    with_bearer.payload["args"]["next_action"] = json!("Use Bearer super-secret-token");
    assert!(matches!(
        store.enqueue_outbox(&with_bearer),
        Err(OutboxEnqueueError::Store(Error::RuleViolation(_)))
    ));

    let mut with_auth_key = sample_draft("req-sec-2", "W-1", "session.checkpoint");
    with_auth_key.payload["authorization"] = json!("secret");
    assert!(matches!(
        store.enqueue_outbox(&with_auth_key),
        Err(OutboxEnqueueError::Store(Error::RuleViolation(_)))
    ));
    assert!(store.list_pending_outbox().unwrap().is_empty());
}

#[test]
fn revocation_purge_stops_outbox_deletes_receipts_and_preserves_private_notes() {
    let dir = TempProject::new();
    let store = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-revoked".into());
    let other = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-other".into());

    // Private local draft note that must survive revocation untouched.
    let note = store
        .add_note(
            "My private draft",
            "Keep this unsent locally",
            Some("W-1"),
            "note",
        )
        .unwrap();

    // Pending outbox item + committed cached receipt for profile-revoked.
    store
        .enqueue_outbox(&sample_draft("req-pending", "W-1", "session.checkpoint"))
        .unwrap();
    store
        .enqueue_outbox(&sample_draft("req-committed", "W-1", "session.checkpoint"))
        .unwrap();
    store
        .mark_outbox_committed(
            "req-committed",
            Some("rcpt-1"),
            Some("50"),
            &json!({"ok": true, "request_id": "req-committed"}),
        )
        .unwrap();

    // Another profile's outbox and receipt must not be affected.
    other
        .enqueue_outbox(&sample_draft("req-other", "W-2", "session.checkpoint"))
        .unwrap();
    other
        .enqueue_outbox(&sample_draft("req-other-done", "W-2", "session.checkpoint"))
        .unwrap();
    other
        .mark_outbox_committed(
            "req-other-done",
            Some("rcpt-other"),
            Some("10"),
            &json!({"ok": true, "request_id": "req-other-done"}),
        )
        .unwrap();

    let report = store
        .purge_shared_cache_on_revocation("profile-revoked")
        .unwrap();
    assert_eq!(report.revoked_outbox_count, 1);
    assert_eq!(report.deleted_receipt_count, 1);
    assert_eq!(report.preserved_notes_count, 1);

    // Pending outbox item is now marked revoked and no longer pending.
    assert!(store.list_pending_outbox().unwrap().is_empty());
    assert_eq!(
        store
            .get_outbox_entry("req-pending")
            .unwrap()
            .unwrap()
            .state,
        OutboxState::Revoked
    );
    // Cached shared receipts are purged.
    assert!(store.get_cached_receipt("req-committed").unwrap().is_none());
    // Private local draft note is completely preserved!
    let preserved = store.get_note(&note.id).unwrap().unwrap();
    assert_eq!(preserved.title, "My private draft");
    assert_eq!(preserved.body, "Keep this unsent locally");
    assert_eq!(preserved.status, "open");

    // Other profile remains untouched.
    assert_eq!(other.list_pending_outbox().unwrap().len(), 1);
    assert!(
        other
            .get_cached_receipt("req-other-done")
            .unwrap()
            .is_some()
    );
}

#[test]
fn conflict_and_manual_check_transitions_remove_entries_from_pending() {
    let dir = TempProject::new();
    let store = LocalCompanionStore::open(&dir.0)
        .unwrap()
        .with_team_scope("profile-states".into());

    store
        .enqueue_outbox(&sample_draft("req-conflict", "W-1", "session.checkpoint"))
        .unwrap();
    store
        .enqueue_outbox(&sample_draft("req-manual", "W-1", "session.checkpoint"))
        .unwrap();

    let c = store
        .mark_outbox_conflict("req-conflict", "RevisionConflict")
        .unwrap();
    assert_eq!(c.state, OutboxState::Conflict);
    let m = store
        .mark_outbox_manual_check("req-manual", "receipt expired")
        .unwrap();
    assert_eq!(m.state, OutboxState::ManualCheck);
    assert!(store.list_pending_outbox().unwrap().is_empty());
}
