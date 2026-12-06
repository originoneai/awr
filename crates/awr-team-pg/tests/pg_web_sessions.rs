#![cfg(feature = "pg-tests")]
mod common;

use awr_team_pg::{StoredWebSession, WebSessionPgStore};
use common::{fresh_team_schema, test_config, with_app_role};

fn sample_session(
    session_id: &str,
    connection_id: &str,
    tenant_id: &str,
    fingerprint_char: char,
    expires_at_ms: i64,
) -> StoredWebSession {
    StoredWebSession {
        session_id: session_id.into(),
        connection_id: connection_id.into(),
        tenant_id: tenant_id.into(),
        actor_id: "alice".into(),
        client_id: "web-cli".into(),
        bearer_ciphertext: format!("v1:{}", "Q".repeat(64)),
        bearer_fingerprint: format!(
            "hmac256:{}",
            std::iter::repeat_n(fingerprint_char, 64).collect::<String>()
        ),
        created_at_ms: 10_000,
        expires_at_ms,
        last_seen_ms: 10_000,
        revoked: false,
    }
}

#[tokio::test]
async fn encrypted_sessions_survive_replicas_enforce_rls_and_revoke() {
    let (_guard, _admin, db) = fresh_team_schema().await;
    let replica_a = WebSessionPgStore::from_config(with_app_role(&test_config(), &db));
    let replica_b = WebSessionPgStore::from_config(with_app_role(&test_config(), &db));

    let s1 = sample_session("ws_1", "browser_1", "tenant-a", 'a', 50_000);
    let s2 = sample_session("ws_2", "browser_2", "tenant-a", 'a', 50_000);
    let s3 = sample_session("ws_3", "browser_3", "tenant-b", 'b', 50_000);
    let s_expired = sample_session("ws_exp", "browser_exp", "tenant-a", 'c', 15_000);

    for s in [&s1, &s2, &s3, &s_expired] {
        replica_a.insert(s, 100, 10_000).await.unwrap();
    }

    // Replica B reads session created on Replica A and advances last_seen_ms.
    let live = replica_b
        .get_live_and_touch("ws_1", 20_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live.tenant_id, "tenant-a");
    assert_eq!(live.last_seen_ms, 20_000);

    // Expired session is rejected.
    assert!(
        replica_b
            .get_live_and_touch("ws_exp", 20_000)
            .await
            .unwrap()
            .is_none()
    );

    // Tenant RLS isolates list_for_tenant.
    let tenant_a_list = replica_b
        .list_for_tenant("tenant-a", 20_000, 100)
        .await
        .unwrap();
    assert_eq!(tenant_a_list.len(), 2);
    assert!(tenant_a_list.iter().all(|s| s.tenant_id == "tenant-a"));
    let tenant_b_list = replica_b
        .list_for_tenant("tenant-b", 20_000, 100)
        .await
        .unwrap();
    assert_eq!(tenant_b_list.len(), 1);
    assert_eq!(tenant_b_list[0].session_id, "ws_3");

    // Revocation on Replica A takes effect immediately on Replica B.
    assert!(replica_a.revoke("ws_1").await.unwrap());
    assert!(
        replica_b
            .get_live_and_touch("ws_1", 21_000)
            .await
            .unwrap()
            .is_none()
    );

    // Revoke remaining active sessions by bearer fingerprint.
    let revoked_count = replica_a
        .revoke_by_fingerprint(&s2.bearer_fingerprint)
        .await
        .unwrap();
    assert_eq!(revoked_count, 1);
    assert!(
        replica_b
            .get_live_and_touch("ws_2", 21_000)
            .await
            .unwrap()
            .is_none()
    );
    // Unrelated tenant-b session stays live.
    assert!(
        replica_b
            .get_live_and_touch("ws_3", 21_000)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn capacity_limit_prunes_revoked_and_expired_before_rejecting() {
    let (_guard, _admin, db) = fresh_team_schema().await;
    let store = WebSessionPgStore::from_config(with_app_role(&test_config(), &db));

    let s1 = sample_session("ws_cap1", "browser_cap1", "tenant-a", 'a', 50_000);
    let s2 = sample_session("ws_cap2", "browser_cap2", "tenant-a", 'b', 50_000);
    let s3 = sample_session("ws_cap3", "browser_cap3", "tenant-a", 'c', 50_000);

    store.insert(&s1, 2, 10_000).await.unwrap();
    store.insert(&s2, 2, 10_000).await.unwrap();
    // Both live => capacity 2 full.
    assert!(store.insert(&s3, 2, 10_000).await.is_err());

    // Revoke one => pruning frees space for s3.
    assert!(store.revoke("ws_cap1").await.unwrap());
    store.insert(&s3, 2, 10_000).await.unwrap();
    assert!(
        store
            .get_live_and_touch("ws_cap3", 11_000)
            .await
            .unwrap()
            .is_some()
    );
}
