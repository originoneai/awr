#![cfg(feature = "pg-tests")]
mod common;

use awr_team_pg::{NewWebhookOutboxEvent, WebhookOutboxStore};
use common::{app_client, fresh_team_schema, test_config, with_app_role};

fn sample_event(
    event_id: &str,
    tenant_id: &str,
    project_id: &str,
    subscriber_id: &str,
    next_attempt_at_ms: i64,
) -> NewWebhookOutboxEvent {
    NewWebhookOutboxEvent {
        event_id: event_id.into(),
        tenant_id: tenant_id.into(),
        project_id: project_id.into(),
        project_key: project_id.into(),
        subscriber_id: subscriber_id.into(),
        event_kind: "review.opened".into(),
        payload_json: format!(
            "{{\"schema_version\":1,\"event_id\":\"{event_id}\",\"event_kind\":\"review.opened\"}}"
        ),
        created_at_ms: 10_000,
        next_attempt_at_ms,
    }
}

#[tokio::test]
async fn enqueue_skip_locked_lease_expiry_and_delivery_semantics() {
    let (_guard, _admin, db) = fresh_team_schema().await;
    let store = WebhookOutboxStore::from_config(with_app_role(&test_config(), &db));

    let e1 = sample_event("evt-1", "tenant-a", "proj-a", "sub-1", 10_000);
    let e2 = sample_event("evt-2", "tenant-a", "proj-a", "sub-1", 10_001);
    let e_future = sample_event("evt-future", "tenant-a", "proj-a", "sub-1", 50_000);
    let e_other_sub = sample_event("evt-sub2", "tenant-a", "proj-a", "sub-2", 10_000);

    // Enqueue is idempotent on event_id.
    assert_eq!(
        store
            .enqueue_webhook_events(&[e1.clone(), e2.clone(), e_future, e_other_sub])
            .await
            .unwrap(),
        4
    );
    assert_eq!(store.enqueue_webhook_events(&[e1]).await.unwrap(), 0);

    // Hold a row lock on evt-1 in a separate transaction to verify FOR UPDATE SKIP LOCKED.
    let mut locker = app_client(&db).await;
    let lock_tx = locker.transaction().await.unwrap();
    lock_tx
        .execute("SELECT set_config('awr.webhook_dispatch', 'on', true)", &[])
        .await
        .unwrap();
    lock_tx
        .query_one(
            "SELECT event_id FROM awr_team.webhook_outbox WHERE event_id = 'evt-1' FOR UPDATE",
            &[],
        )
        .await
        .unwrap();

    // Claiming for sub-1 skips the locked evt-1 and claims evt-2 immediately.
    let sub1 = vec!["sub-1".to_string()];
    let claimed = store
        .claim_due_webhook_events(Some(&sub1), 10_500, 5_000, 10)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].event_id, "evt-2");

    // Release the lock on evt-1 and claim it with a 5s lease.
    lock_tx.rollback().await.unwrap();
    let claimed_after_unlock = store
        .claim_due_webhook_events(Some(&sub1), 10_500, 5_000, 10)
        .await
        .unwrap();
    assert_eq!(claimed_after_unlock.len(), 1);
    assert_eq!(claimed_after_unlock[0].event_id, "evt-1");

    // While leases are active (until 15_500), neither row can be claimed again.
    let during_lease = store
        .claim_due_webhook_events(Some(&sub1), 14_000, 5_000, 10)
        .await
        .unwrap();
    assert!(during_lease.is_empty());

    // Mark evt-2 delivered; late failure cannot regress a delivered row.
    assert!(store.mark_webhook_delivered("evt-2", 12_000).await.unwrap());
    assert!(!store.mark_webhook_delivered("evt-2", 12_100).await.unwrap());
    assert_eq!(
        store
            .mark_webhook_retry_or_dead_letter("evt-2", "late error", 20_000, 5)
            .await
            .unwrap(),
        None
    );

    // After lease expiry (16_000 >= 15_500), crashed evt-1 is reclaimable while delivered evt-2 is not.
    let reclaimed = store
        .claim_due_webhook_events(Some(&sub1), 16_000, 5_000, 10)
        .await
        .unwrap();
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].event_id, "evt-1");

    let delivered = store
        .get_event("tenant-a", "proj-a", "evt-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivered.status, "delivered");
    assert_eq!(delivered.attempts, 1);
    assert_eq!(delivered.delivered_at_ms, Some(12_000));
    assert_eq!(delivered.lease_until_ms, None);
}

#[tokio::test]
async fn retry_dead_letter_and_project_rls_isolation() {
    let (_guard, _admin, db) = fresh_team_schema().await;
    let store = WebhookOutboxStore::from_config(with_app_role(&test_config(), &db));

    let e_a = sample_event("evt-a", "tenant-a", "proj-a", "sub-1", 10_000);
    let e_b = sample_event("evt-b", "tenant-b", "proj-b", "sub-1", 10_000);
    assert_eq!(store.enqueue_webhook_events(&[e_a, e_b]).await.unwrap(), 2);

    // Project RLS prevents cross-tenant / cross-project inspection.
    assert!(
        store
            .get_event("tenant-a", "proj-a", "evt-b")
            .await
            .unwrap()
            .is_none()
    );
    let listed_a = store
        .list_project_events("tenant-a", "proj-a", Some("pending"), 20)
        .await
        .unwrap();
    assert_eq!(listed_a.len(), 1);
    assert_eq!(listed_a[0].event_id, "evt-a");

    // Exhaust retries (max_attempts = 3) on evt-a.
    let status1 = store
        .mark_webhook_retry_or_dead_letter("evt-a", "http status 500", 20_000, 3)
        .await
        .unwrap();
    assert_eq!(status1.as_deref(), Some("pending"));

    // Not due at 15_000; due at 20_000.
    let sub1 = vec!["sub-1".to_string()];
    let before_due = store
        .claim_due_webhook_events(Some(&sub1), 15_000, 1_000, 10)
        .await
        .unwrap();
    assert!(before_due.iter().all(|row| row.event_id != "evt-a"));

    let at_due = store
        .claim_due_webhook_events(Some(&sub1), 20_000, 1_000, 10)
        .await
        .unwrap();
    assert!(
        at_due
            .iter()
            .any(|row| row.event_id == "evt-a" && row.attempts == 1)
    );

    let status2 = store
        .mark_webhook_retry_or_dead_letter("evt-a", "http status 502", 30_000, 3)
        .await
        .unwrap();
    assert_eq!(status2.as_deref(), Some("pending"));

    let status3 = store
        .mark_webhook_retry_or_dead_letter("evt-a", "http status 503", 40_000, 3)
        .await
        .unwrap();
    assert_eq!(status3.as_deref(), Some("dead_letter"));

    let dead = store
        .get_event("tenant-a", "proj-a", "evt-a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dead.status, "dead_letter");
    assert_eq!(dead.attempts, 3);
    assert_eq!(dead.last_error.as_deref(), Some("http status 503"));
    assert_eq!(dead.lease_until_ms, None);

    // Dead-letter rows are never claimed again.
    let after_dead = store
        .claim_due_webhook_events(Some(&sub1), 100_000, 1_000, 10)
        .await
        .unwrap();
    assert!(after_dead.iter().all(|row| row.event_id != "evt-a"));
}
