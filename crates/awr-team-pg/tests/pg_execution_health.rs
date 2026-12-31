#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;

use awr_team_pg::WorkstreamReadStore;
use fixture::*;
use serde_json::{Value, json};
use tokio_postgres::Client;

async fn observe(store: &WorkstreamReadStore, session: Option<&str>) -> Value {
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    q.session_id = session.map(str::to_owned);
    store.query(TENANT, PROJECT, A, q).await.unwrap()["data"].take()
}

async fn list_item(store: &WorkstreamReadStore) -> Value {
    let mut page = store
        .query(TENANT, PROJECT, A, query("work.list"))
        .await
        .unwrap();
    assert!(!page.to_string().contains("b-private"));
    let item = &mut page["data"]["items"][0];
    assert_eq!(item["work_id"], "a");
    item.take()
}

async fn list_health(store: &WorkstreamReadStore) -> Value {
    list_item(store).await["execution_health"].take()
}

async fn claim(store: &WorkstreamReadStore, version: u32) -> Value {
    let p = prepare(store, A, "a").await;
    let take = command(
        &p,
        &format!("take-{version}"),
        "claim.acquire",
        json!({
            "session_id":"session-a","expected_session_version":version.to_string(),"ttl_seconds":3600,
            "expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0")
        }),
    );
    store
        .commands()
        .execute(TENANT, PROJECT, A, take)
        .await
        .unwrap()["receipt"]["data"]
        .take()
}

async fn report(store: &WorkstreamReadStore, version: u32, progress: Value) {
    let p = prepare(store, A, "a").await;
    let save = command(
        &p,
        &format!("progress-{version}"),
        "session.checkpoint",
        json!({
            "session_id":"session-a","expected_session_version":version.to_string(),
            "context_hash":p["data"]["context_hash"],"next_action":"Check the updated figures",
            "open_loops":[],"progress":progress
        }),
    );
    store
        .commands()
        .execute(TENANT, PROJECT, A, save)
        .await
        .unwrap();
}

async fn age_attempt(admin: &Client) {
    admin.batch_execute("UPDATE awr_team.claims SET acquired_at=clock_timestamp()-interval '50 min' WHERE work_id='a';
        UPDATE awr_team.checkpoints SET created_at=clock_timestamp()-interval '45 min' WHERE session_id='session-a';
        UPDATE awr_team.events SET created_at=clock_timestamp()-interval '45 min' WHERE work_id='a'").await.unwrap();
}

#[tokio::test]
async fn a_live_lease_renewal_and_a_repeated_report_are_activity_only() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let lease = claim(&store, 1).await;
    let first = json!({"phase":"testing","summary":"Checking the quarterly totals."});
    report(&store, 1, first.clone()).await;
    age_attempt(&admin).await;
    let before = prepare(&store, A, "a").await;
    let (a, b) = tokio::join!(observe(&store, None), list_health(&store));
    let h = &a["execution_health"];
    assert_eq!(h["state"], "silent");
    assert_eq!(b["state"], h["state"]);
    assert_eq!(h["lease_live"], true);
    assert_eq!(h["connectivity"], "unknown");
    assert_eq!(h["needs_attention"], true);
    assert_eq!(h["next_query"]["op"], "work.recovery");
    for flag in [
        "automatic_resume",
        "execution_authorized",
        "automatic_release",
    ] {
        assert_eq!(h[flag], false);
    }
    let check = serde_json::from_value(h["next_query"].clone()).unwrap();
    let recovery = store.query(TENANT, PROJECT, A, check).await.unwrap();
    assert_eq!(recovery["project_revision"], before["project_revision"]);
    let mut q = query("work.snapshot");
    q.work_id = Some("a".into());
    let snap = store.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(snap["data"]["context_hash"], before["data"]["context_hash"]);
    assert_eq!(snap["data"]["observation"]["execution_health"], *h);
    let renew = command(
        &before,
        "renew",
        "claim.renew",
        json!({
            "session_id":"session-a","expected_session_version":"2","claim_id":lease["claim_id"],
            "expected_fence":lease["fence"],"expected_lease_version":lease["lease_version"],"ttl_seconds":3600
        }),
    );
    store
        .commands()
        .execute(TENANT, PROJECT, A, renew)
        .await
        .unwrap();
    let active = observe(&store, Some("session-a")).await;
    let renewed = &active["execution_health"];
    assert_eq!(renewed["state"], "activity_without_progress");
    assert_eq!(renewed["next_query"]["session_id"], "session-a");
    assert_eq!(
        renewed["last_progress_at_unix_ms"],
        h["last_progress_at_unix_ms"]
    );
    assert!(renewed["last_activity_at_unix_ms"].as_i64() > h["last_activity_at_unix_ms"].as_i64());
    report(&store, 2, first).await;
    let repeated = observe(&store, None).await;
    assert_eq!(repeated["current_progress"], repeated["progress"]);
    assert_ne!(
        repeated["current_progress"]["checkpoint_id"],
        a["current_progress"]["checkpoint_id"]
    );
    let same = &repeated["execution_health"];
    assert_eq!(same["state"], "activity_without_progress");
    assert_eq!(
        same["last_progress_at_unix_ms"],
        h["last_progress_at_unix_ms"]
    );
    assert_eq!(same["report_stale"], false);
    report(
        &store,
        3,
        json!({"phase":"testing","summary":"The quarterly totals match the approved budget."}),
    )
    .await;
    let fresh = observe(&store, None).await;
    assert_eq!(fresh["execution_health"]["state"], "progressing");
    assert_eq!(fresh["execution_health"]["needs_attention"], false);
    assert_eq!(
        fresh["execution_health"]["progress_basis"],
        "changed_caller_report"
    );
    assert!(fresh["execution"].is_null());
    assert_eq!(fresh["claim"]["id"], lease["claim_id"]);
}

#[tokio::test]
async fn prolonged_waits_require_review_and_clear_only_when_the_underlying_fact_changes() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let since = observe(&store, None).await["observed_at_unix_ms"]
        .as_i64()
        .unwrap()
        - 90_000_000;
    report(&store,1,json!({"phase":"testing","summary":"Checking the invoice export.",
        "waits":[{"waiting_on":{"kind":"external_party","name":"Customer"},
            "what":"A corrected billing date","since_unix_ms":since,"release_condition":"Date confirmed"}]})).await;
    let waiting = list_health(&store).await;
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(waiting["reason"], "structured_wait");
    assert_eq!(waiting["wait_since_unix_ms"], since);
    assert_eq!(waiting["wait_review_due"], true);
    assert_eq!(waiting["needs_attention"], true);
    assert!(!waiting.to_string().contains("Customer"));
    report(
        &store,
        2,
        json!({"phase":"testing","summary":"Checking the invoice export.","waits":[]}),
    )
    .await;
    assert_eq!(list_health(&store).await["wait_review_due"], false);
    report(
        &store,
        3,
        json!({"phase":"blocked","summary":"Missing a signed invoice."}),
    )
    .await;
    admin
        .batch_execute(
            "UPDATE awr_team.checkpoints SET created_at=clock_timestamp()-interval '2 days'
        WHERE progress_json->>'phase'='blocked'",
        )
        .await
        .unwrap();
    report(
        &store,
        4,
        json!({"phase":"blocked","summary":"Still missing a signed invoice."}),
    )
    .await;
    let h = observe(&store, None).await;
    assert_eq!(h["execution_health"]["reason"], "reported_blocker");
    assert_eq!(h["execution_health"]["wait_review_due"], true);
    report(
        &store,
        5,
        json!({"phase":"testing","summary":"Checking the signature."}),
    )
    .await;
    assert_eq!(list_health(&store).await["state"], "progressing");
    admin.batch_execute("INSERT INTO awr_team.wait_items(tenant_id,project_id,id,session_id,work_id,question,state,created_at)
        SELECT tenant_id,project_id,'check-date',id,work_id,'Which reporting period?','open',clock_timestamp()-interval '2 days'
        FROM awr_team.sessions WHERE id='session-a'").await.unwrap();
    let h = observe(&store, None).await;
    assert_eq!(h["execution_health"]["reason"], "open_wait");
    assert_eq!(h["execution_health"]["wait_review_due"], true);
    admin.batch_execute("UPDATE awr_team.wait_items SET state='replied',reply='Second quarter' WHERE id='check-date'").await.unwrap();
    assert!(list_health(&store).await["wait_since_unix_ms"].is_null());
    report(
        &store,
        6,
        json!({"phase":"delivered","summary":"Sent the checked invoice for sign-off."}),
    )
    .await;
    let declared = list_health(&store).await;
    assert_eq!(declared["state"], "waiting");
    assert_eq!(declared["reason"], "reported_ready");
}

#[tokio::test]
async fn reclaiming_in_the_same_session_keeps_history_but_starts_without_a_report() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let first = claim(&store, 1).await;
    report(&store, 1, json!({"phase":"waiting_user","summary":"Checking the billing date.",
        "blockers":["Date unconfirmed"], "waits":[{"waiting_on":{"kind":"external_party","name":"Customer"},
        "what":"Billing date","since_unix_ms":1_731_542_400_000_i64,"release_condition":"Date confirmed"}]})).await;
    let release = command(
        &prepare(&store, A, "a").await,
        "release",
        "claim.release",
        json!({
            "session_id":"session-a","expected_session_version":"2","claim_id":first["claim_id"],
            "expected_fence":first["fence"],"expected_lease_version":first["lease_version"]
        }),
    );
    store
        .commands()
        .execute(TENANT, PROJECT, A, release)
        .await
        .unwrap();
    let released = observe(&store, None).await;
    assert!(released.get("current_progress").is_none());
    assert_eq!(
        list_item(&store).await["summary"]["phase"]["value"],
        "waiting_user"
    );

    let second = claim(&store, 2).await;
    let now = observe(&store, Some("session-a")).await;
    assert_eq!(now["claim"]["id"], second["claim_id"]);
    assert_eq!(now.get("current_progress"), Some(&Value::Null));
    assert_eq!(now["progress"], released["progress"]);
    assert_eq!(now["structured_waits"], released["structured_waits"]);
    assert_eq!(
        now["execution_health"]["reason"],
        "awaiting_progress_report"
    );
    assert!(!matches!(
        now["guidance"]["code"].as_str(),
        Some("blocked" | "wait_for_change")
    ));
    let summary = &list_item(&store).await["summary"];
    for key in ["phase", "outcome", "blocker", "next_action", "report"] {
        assert!(summary[key]["value"].is_null(), "{key}");
    }
    assert_eq!(summary["external_wait"]["value"]["party"], "Customer");
    assert_eq!(summary["external_wait"]["value"]["stale"], false);
    assert_eq!(
        summary["external_wait"]["as_of_unix_ms"],
        released["progress"]["reported_at_unix_ms"]
    );
    // The original report can age independently of the new claimant's session.
    admin
        .batch_execute(
            "UPDATE awr_team.checkpoints SET created_at=now()-interval '20 minutes'
        WHERE session_id='session-a' AND progress_json IS NOT NULL",
        )
        .await
        .unwrap();
    let history = list_item(&store).await;
    assert_eq!(history["summary"]["external_wait"]["value"]["stale"], true);
    assert!(history["summary"]["report"]["value"].is_null());
    let mut q = query("work.snapshot");
    q.work_id = Some("a".into());
    let snap = store.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(
        snap["data"]["observation"].get("current_progress"),
        Some(&Value::Null)
    );

    report(
        &store,
        2,
        json!({"phase":"testing","summary":"Checking the revised figures."}),
    )
    .await;
    let revised = observe(&store, None).await;
    assert_eq!(revised["current_progress"], revised["progress"]);
    assert_eq!(revised["current_progress"]["phase"], "testing");
    admin.batch_execute("UPDATE awr_team.checkpoints SET contract_hash='obsolete' WHERE progress_json->>'phase'='testing'").await.unwrap();
    let outdated = observe(&store, None).await;
    assert_eq!(outdated["progress"]["contract_matches_current"], false);
    assert_eq!(outdated.get("current_progress"), Some(&Value::Null));
    assert!(list_item(&store).await["summary"]["phase"]["value"].is_null());
}

#[tokio::test]
async fn an_unrelated_participant_and_obsolete_contract_do_not_revive_a_silent_session() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    claim(&store, 1).await;
    age_attempt(&admin).await;
    admin.batch_execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,
        state,workstream_id,ownership_version,latest_checkpoint_id)
        SELECT tenant_id,project_id,'other',scope_id,work_id,'reviewer','cli-b','other','active',workstream_id,ownership_version,'other-report'
        FROM awr_team.sessions WHERE id='session-a';
        INSERT INTO awr_team.checkpoints(tenant_id,project_id,id,session_id,context_hash,contract_hash,observed_revision,
            next_action,open_loops_json,progress_json)
        SELECT tenant_id,project_id,'other-report','other','context',contract_hash,99,'Check invoice','[]',
            jsonb_build_object('phase','reviewing','summary','Checking totals')
        FROM awr_team.work_contracts WHERE work_id='a';
        UPDATE awr_team.checkpoints SET progress_json=jsonb_build_object('phase','blocked','summary','Historical blocker'),
            contract_hash='obsolete' WHERE session_id='session-a'").await.unwrap();
    let all = observe(&store, None).await;
    assert_eq!(all["progress"]["origin"]["session_id"], "other");
    assert_eq!(all["session"]["id"], "session-a");
    assert_eq!(all.get("current_progress"), Some(&Value::Null));
    assert!(list_item(&store).await["summary"]["phase"]["value"].is_null());
    assert_eq!(all["execution_health"]["state"], "silent");
    assert!(all["execution_health"]["last_progress_at_unix_ms"].is_null());
    assert_eq!(list_health(&store).await["state"], "silent");
    let other = observe(&store, Some("other")).await;
    assert!(other.get("current_progress").is_none());
    assert_eq!(other["execution_health"]["state"], "progressing");
    assert!(other["execution_health"]["lease_live"].is_null());
    admin.batch_execute("UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 minute' WHERE work_id='a'").await.unwrap();
    let expired = observe(&store, None).await;
    assert_ne!(expired["execution_health"]["state"], "silent");
    let scoped = observe(&store, Some("session-a")).await;
    assert_eq!(scoped["execution_health"]["reason"], "claim_not_live");
    assert_eq!(
        scoped["execution_health"]["next_query"]["op"],
        "work.recovery"
    );
    assert!(scoped.get("current_progress").is_none());
    assert_eq!(scoped["claim"]["state"], "active");
}
