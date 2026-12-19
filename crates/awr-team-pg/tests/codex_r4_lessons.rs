#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use LessonEngagementDisposition::{Adjusted, Adopted, Delivered, NotApplicable};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, run, setup_integration};
use serde_json::{Value, json};
use std::time::Duration;

async fn lesson(f: &Fixture, case: &str) -> String {
    let mut docs = json!([]);
    let mut decisions = json!([]);
    match case {
        "changed_doc" => docs = json!([{"path":"workstreams.json","sha256":"1".repeat(64)}]),
        "missing_doc" => docs = json!([{"path":"docs/missing.md","sha256":"2".repeat(64)}]),
        "cancelled" | "changed_decision" | "superseded" => {
            decisions = json!(["r4-decision"]);
            let state = if case == "cancelled" {
                "cancelled"
            } else {
                "replied"
            };
            f.admin.execute("INSERT INTO awr_team.wait_items(tenant_id,project_id,id,session_id,work_id,question,reply,state,decision_key,decision_baseline_digest,decision_json,decision_version)
             VALUES($1,$2,'r4-decision','session-a','a','Retry limit?', 'Three',$3,'limits',repeat('c',64),$4,2)",
             &[&TENANT,&PROJECT,&state,&json!({"allowed_responder_person_ids":["member-b"],"requester":{"person_id":"member-a"},"resolution":{"at_unix_ms":if case=="changed_decision"{4_000_000_000_000i64}else{1}}})]).await.unwrap();
            if case == "superseded" {
                f.admin.execute("INSERT INTO awr_team.wait_items(tenant_id,project_id,id,session_id,work_id,question,reply,state,decision_key,decision_baseline_digest,decision_json,decision_version,created_at)
                VALUES($1,$2,'successor','session-a','a','Retry limit?', 'Five','replied','limits',repeat('e',64),jsonb_build_object('allowed_responder_person_ids',jsonb_build_array('member-b')),2,clock_timestamp()+interval '1 second')",&[&TENANT,&PROJECT]).await.unwrap();
            }
        }
        _ => (),
    }
    let data=run(&f.reads,A,"propose","lesson.propose",json!({"session_id":"session-a","expected_session_version":"1",
        "content":{"title":"Retry guidance","original_words":"Check the queue before retrying.","when_to_use":"A queued request fails","not_applicable":"No queue","observed_result":"Fewer duplicate requests","scope":{"path_prefixes":["src"],"task_tags":[]},"dependencies":{"documents":docs,"decision_ids":decisions}}})).await;
    let id = data["lesson_id"].as_str().unwrap();
    run(&f.reads,A,"confirm","lesson.confirm",json!({"session_id":"session-a","expected_session_version":"1","lesson_id":id,"expected_lesson_version":"1"})).await;
    id.to_string()
}
async fn direct(
    f: &Fixture,
    work: &str,
    id: &str,
    d: LessonEngagementDisposition,
) -> Result<LessonEngagementRecord, PgError> {
    f.reads
        .commands()
        .record_lesson_engagement(
            TENANT,
            PROJECT,
            work,
            id,
            2,
            d,
            None,
            Some("Observed on this job"),
        )
        .await
}
async fn check(case: &str, reason: &str) {
    let f = setup_integration().await;
    let id = lesson(&f, case).await;
    if case == "persisted" {
        let a = f
            .reads
            .commands()
            .evaluate_lesson_staleness(TENANT, PROJECT, &id, Some("Procedure retired"))
            .await
            .unwrap();
        assert!(a.stale);
    } else if case == "threshold" {
        direct(&f, "c", &id, NotApplicable).await.unwrap();
        direct(&f, "a", &id, NotApplicable).await.unwrap();
    }
    let mut q = query("lessons.list");
    q.work_id = Some("a".into());
    let v = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
    let l = &v["data"]["items"][0];
    eprintln!(
        "{case}: stale={} reason={}",
        l["recheck_required"], l["recheck_reason"]
    );
    assert_eq!(l["recheck_required"], true);
    assert!(l["recheck_reason"].as_str().unwrap().contains(reason));
    assert!(direct(&f, "a", &id, Delivered).await.is_err());
    for d in [Adopted, Adjusted] {
        assert!(matches!(
            direct(&f, "a", &id, d).await,
            Err(PgError::PreconditionsChanged)
        ));
    }
    assert_eq!(
        direct(&f, "a", &id, NotApplicable)
            .await
            .unwrap()
            .disposition,
        NotApplicable
    );
}
#[tokio::test]
async fn r4_missing_doc() {
    check("missing_doc", "dependency_document_missing").await
}
#[tokio::test]
async fn r4_changed_doc() {
    check("changed_doc", "dependency_document_changed").await
}
#[tokio::test]
async fn r4_cancelled() {
    check("cancelled", "decision_cancelled").await
}
#[tokio::test]
async fn r4_changed_decision() {
    check("changed_decision", "decision_changed").await
}
#[tokio::test]
async fn r4_superseded() {
    check("superseded", "decision_superseded").await
}
#[tokio::test]
async fn r4_persisted() {
    check("persisted", "explicit_counterexample").await
}
#[tokio::test]
async fn r4_threshold() {
    check("threshold", "not_applicable_threshold_reached").await
}
#[tokio::test]
async fn r4_fresh_then_revoked() {
    let f = setup_integration().await;
    let id = lesson(&f, "fresh").await;
    assert!(direct(&f, "a", &id, Delivered).await.is_err());
    for d in [Adopted, Adjusted, NotApplicable] {
        assert_eq!(direct(&f, "a", &id, d).await.unwrap().disposition, d);
    }
    run(&f.reads,A,"withdraw","lesson.revoke",json!({"session_id":"session-a","expected_session_version":"1","lesson_id":id,"expected_lesson_version":"2"})).await;
    for d in [Adopted, Adjusted, NotApplicable] {
        assert!(matches!(
            direct(&f, "a", &id, d).await,
            Err(PgError::PreconditionsChanged)
        ));
    }
}
async fn concurrent(d: LessonEngagementDisposition) {
    let f = setup_integration().await;
    let id = lesson(&f, "fresh").await;
    direct(&f, "a", &id, Adopted).await.unwrap();
    direct(&f, "c", &id, NotApplicable).await.unwrap();
    let mut client = common::connect_config(&f.config).await;
    let tx = client.transaction().await.unwrap();
    let pid:i32=tx.query_one("SELECT pg_backend_pid(),set_config('awr.tenant_id',$1,true),set_config('awr.project_id',$2,true)",&[&TENANT,&PROJECT]).await.unwrap().get(0);
    let flag = record_lesson_engagement(
        &tx,
        TENANT,
        PROJECT,
        "a",
        &id,
        2,
        NotApplicable,
        None,
        Some("Second distinct exception"),
    )
    .await
    .unwrap();
    assert_eq!(flag.disposition, NotApplicable);
    let paused: bool = tx
        .query_one(
            "SELECT recheck_required FROM awr_team.lessons WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(paused);
    // Stop the first transaction at its commit boundary. Check the actual lock wait.
    let pending = direct(&f, "a", &id, d);
    tokio::pin!(pending);
    let wait_for_lock = async {
        loop {
            let blocked:bool=f.admin.query_one("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND usename='awr_app' AND $1=ANY(pg_blocking_pids(pid)))",&[&pid]).await.unwrap().get(0);
            if blocked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        early=&mut pending=>panic!("no lock wait {early:?}"),
        wait=tokio::time::timeout(Duration::from_secs(4),wait_for_lock)=>wait.unwrap()
    }
    tx.commit().await.unwrap();
    let result = pending.await;
    let row=f.admin.query_one("SELECT recheck_required,recheck_reason,disposition,revision_history_json->-1->>'disposition' FROM awr_team.lessons l JOIN awr_team.lesson_engagements e ON l.id=e.lesson_id WHERE l.id=$1 AND e.work_id='a'",&[&id]).await.unwrap();
    let paused: bool = row.get(0);
    let reason: String = row.get(1);
    let disposition: String = row.get(2);
    let prev: Option<String> = row.get(3);
    eprintln!(
        "concurrent {d:?}: paused={paused} reason={reason} previous={prev:?} current={disposition} accepted={}",
        result.is_ok()
    );
    assert!(paused && reason.contains("not_applicable_threshold_reached"));
    assert!(matches!(
        direct(&f, "a", &id, d).await,
        Err(PgError::PreconditionsChanged)
    ));
    assert!(
        matches!(result, Err(PgError::PreconditionsChanged)),
        "stale engagement accepted after the row lock wait"
    );
}
#[tokio::test]
async fn r4_concurrent_adopt() {
    concurrent(Adopted).await
}
#[tokio::test]
async fn r4_concurrent_adjust() {
    concurrent(Adjusted).await
}
