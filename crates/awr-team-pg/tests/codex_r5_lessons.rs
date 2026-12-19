#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use LessonEngagementDisposition::{Adjusted, Adopted, Delivered};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{run, setup_integration};
use serde_json::{Value, json};
use std::time::Duration;
async fn contend(change: &str, delivery: bool) {
    let f = setup_integration().await;
    let created=run(&f.reads,A,"recommend","lesson.propose",json!({"session_id":"session-a","expected_session_version":"1","content":{
      "title":"Confirm the export before retrying","original_words":"Check the last delivered package before starting again.",
      "when_to_use":"Export status is unclear","not_applicable":"A delivery is already acknowledged","observed_result":"No duplicate exports",
      "scope":{"path_prefixes":["src"],"task_tags":[]},"dependencies":{"documents":[],"decision_ids":[]}}})).await;
    let id = created["lesson_id"].as_str().unwrap();
    run(&f.reads,A,"publish","lesson.confirm",json!({"session_id":"session-a","expected_session_version":"1","lesson_id":id,"expected_lesson_version":"1"})).await;
    let prep = prepare(&f.reads, A, "a").await;
    let offer = prep["data"]["lessons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["lesson_id"] == id)
        .unwrap()["offer_token"]
        .as_str()
        .unwrap();
    let mut client = common::connect_config(&f.config).await;
    let tx = client.transaction().await.unwrap();
    let pid:i32=tx.query_one("SELECT pg_backend_pid(),set_config('awr.tenant_id',$1,true),set_config('awr.project_id',$2,true)",&[&TENANT,&PROJECT]).await.unwrap().get(0);
    match change {
        "revoked" => {
            let n=tx.execute("UPDATE awr_team.lessons SET status='revoked',version=version+1,updated_at=clock_timestamp() WHERE id=$1 AND status='active' AND version=2",&[&id]).await.unwrap();
            assert_eq!(n, 1);
        }
        "reconfirmed" => {
            let p =
                persist_lesson_staleness_check(&tx, TENANT, PROJECT, id, Some("Process updated"))
                    .await
                    .unwrap();
            assert!(p.stale);
            let v = reconfirm_lesson(&tx, TENANT, PROJECT, id, 2, "member-a", false, None)
                .await
                .unwrap();
            assert_eq!(v["lesson_version"], "3");
        }
        "paused" => {
            assert!(
                persist_lesson_staleness_check(
                    &tx,
                    TENANT,
                    PROJECT,
                    id,
                    Some("Pending verification")
                )
                .await
                .unwrap()
                .stale
            );
        }
        "adopted" => {
            let v = record_lesson_engagement(
                &tx,
                TENANT,
                PROJECT,
                "a",
                id,
                2,
                Adopted,
                None,
                Some("Applied"),
            )
            .await
            .unwrap();
            assert_eq!(v.disposition, Adopted);
        }
        "delivered" => {
            let v = record_lesson_delivery(
                &tx, TENANT, PROJECT, "member-a", "agent", offer, "a", id, 2,
            )
            .await
            .unwrap();
            assert_eq!(v.disposition, Delivered);
        }
        _ => unreachable!(),
    }
    let cmds = f.reads.commands();
    let operation = async {
        if delivery {
            cmds.record_lesson_delivery(TENANT, PROJECT, "member-a", "agent", offer, "a", id, 2)
                .await
        } else {
            cmds.record_lesson_engagement(
                TENANT,
                PROJECT,
                "a",
                id,
                2,
                Adjusted,
                None,
                Some("Adapted export routine"),
            )
            .await
        }
    };
    tokio::pin!(operation);
    let wait = async {
        loop {
            let blocked:bool=f.admin.query_one("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)) AND query LIKE '%FROM awr_team.lessons%')",&[&pid]).await.unwrap().get(0);
            if blocked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        early=&mut operation=>panic!("no lesson row wait: {:?}",early.as_ref().map(|x|&x.disposition)),
        seen=tokio::time::timeout(Duration::from_secs(5),wait)=>seen.expect("expected blocker on lessons")
    }
    tx.commit().await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), operation)
        .await
        .unwrap();
    let rows=f.admin.query("SELECT disposition,delivered_at IS NOT NULL,revision_history_json->-1->>'disposition' FROM awr_team.lesson_engagements WHERE work_id='a' AND lesson_id=$1 AND lesson_version=2",&[&id]).await.unwrap();
    eprintln!(
        "first={change} waiting_delivery={delivery} blocked_on_lesson=true result={:?} persisted={}",
        result.as_ref().map(|x| &x.disposition),
        rows.len()
    );
    if matches!(change, "adopted" | "delivered") {
        let expected = if delivery { Adopted } else { Adjusted };
        assert_eq!(result.unwrap().disposition, expected);
        assert_eq!(rows.len(), 1);
        assert_eq!(json!(expected), rows[0].get::<_, String>(0));
        assert!(rows[0].get::<_, bool>(1));
        if !delivery {
            assert_eq!(rows[0].get::<_, String>(2), "delivered");
        }
    } else {
        assert!(matches!(result, Err(PgError::PreconditionsChanged)));
        assert!(rows.is_empty());
    }
}
#[tokio::test]
async fn r5_revocation_before_adjust() {
    contend("revoked", false).await;
}
#[tokio::test]
async fn r5_reconfirmation_before_adjust() {
    contend("reconfirmed", false).await;
}
#[tokio::test]
async fn r5_pause_before_delivery() {
    contend("paused", true).await;
}
#[tokio::test]
async fn r5_revocation_before_delivery() {
    contend("revoked", true).await;
}
#[tokio::test]
async fn r5_adoption_before_delivery() {
    contend("adopted", true).await;
}
#[tokio::test]
async fn r5_delivery_before_adjust() {
    contend("delivered", false).await;
}
