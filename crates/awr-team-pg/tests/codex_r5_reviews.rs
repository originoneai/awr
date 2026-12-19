#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance_fixture;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use acceptance_fixture::SourceFixture;
use awr_team::delivery::VerificationOutcome;
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, INPUT, run, setup_integration};
use serde_json::{Value, json};

async fn projection(f: &Fixture) -> Value {
    let v = DeliveryReleaseStore::from_config(f.config.clone())
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    json!(v)
}
fn states(v: &Value) -> Value {
    json!([
        v["verified"]["status"],
        v["approved"]["status"],
        v["merged"]["status"]
    ])
}
async fn submit(f: &Fixture, key: &str, mut payload: Value) -> Value {
    payload["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
    payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    run(&f.reads,A,key,"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"dirty_tree":false,"payload":payload})).await
}

async fn unfinished_rerun(outcome: VerificationOutcome) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    submit(f, "failed-after-merge", json!({"failed_checks":["report"]})).await;
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("before-rerun").await,
        Err(PgError::EvidenceInvalid)
    ));
    s.assert_no_completion().await;
    f.check("recheck", outcome.clone()).await;
    let p = projection(f).await;
    let result = s.try_finalize("after-rerun").await;
    let r=f.admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.delivery_sync_intents WHERE origin='domain_acceptance')",&[]).await.unwrap();
    let counts = (r.get::<_, i64>(0), r.get::<_, i64>(1), r.get::<_, i64>(2));
    eprintln!(
        "first finalize=EvidenceInvalid next_observation={outcome:?} facts={} missing={} goal_closable={} second_finalize={:?} (receipts,completed,sync)={counts:?}",
        states(&p),
        p["verified"]["missing_required_checks"],
        p["goal_closable"],
        result.as_ref().map(|_| "accepted")
    );
    if outcome == VerificationOutcome::Passed {
        assert_eq!(p["verified"]["status"], "satisfied");
        assert!(result.is_ok() && counts.0 == 1 && counts.1 == 1);
    } else {
        assert_ne!(p["verified"]["status"], "satisfied");
        assert!(
            result.is_err() && counts == (0, 0, 0),
            "a non-passing rerun released the failed delivery"
        );
    }
}
#[tokio::test]
async fn r5_failure_then_running() {
    unfinished_rerun(VerificationOutcome::Running).await;
}
#[tokio::test]
async fn r5_failure_then_unknown() {
    unfinished_rerun(VerificationOutcome::Unknown).await;
}
#[tokio::test]
async fn r5_failure_then_passed() {
    unfinished_rerun(VerificationOutcome::Passed).await;
}

async fn finalize_duplicate(historical: bool, revoke: bool) {
    let mut s = SourceFixture::new(false).await;
    let f = &mut s.f;
    f.integrate().await;
    let id = f.request.evidence_id.clone();
    let e = f
        .admin
        .query_one(
            "SELECT payload_json,execution_id FROM awr_team.evidence WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap();
    let payload: Value = e.get(0);
    let exec: String = e.get(1);
    let duplicate=run(&f.reads,A,"duplicate","evidence.submit",json!({"session_id":"session-a","expected_session_version":"1",
        "input_digest":INPUT,"execution_id":exec,"dirty_tree":false,"artifact_text":integration_fixture::CONTENT,"payload":payload})).await;
    assert_eq!(duplicate["digest"], f.evidence["digest"]);
    assert_ne!(duplicate["evidence_id"], id);
    if historical {
        assert_eq!(f.admin.execute("UPDATE awr_team.review_rounds SET evidence_id=NULL WHERE id=$1 AND evidence_id=$2",&[&f.request.review_round_id,&id]).await.unwrap(),1);
    }
    if revoke {
        f.admin
            .query_one(
                "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let v:String=f.admin.query_one("SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Superseded report')",&[&TENANT,&PROJECT,&id]).await.unwrap().get(0);
        assert_eq!(v, "revoked");
    }
    f.evidence = duplicate;
    let p = projection(f).await;
    if revoke {
        assert_eq!(p["approved"]["status"], "invalidated");
    }
    let result = s.try_finalize("use-copy").await;
    eprintln!(
        "historical={historical} original_revoked={revoke} approval={} finalize={:?}",
        p["approved"]["status"],
        result.as_ref().map(|_| "accepted")
    );
    assert!(matches!(
        result,
        Err(PgError::EvidenceInvalid | PgError::ReviewRequired)
    ));
    s.assert_no_completion().await;
}
#[tokio::test]
async fn r5_pinned_active_duplicate() {
    finalize_duplicate(false, false).await;
}
#[tokio::test]
async fn r5_pinned_revoked_duplicate() {
    finalize_duplicate(false, true).await;
}
#[tokio::test]
async fn r5_historical_revoked_duplicate() {
    finalize_duplicate(true, true).await;
}

#[tokio::test]
async fn r5_review_rejects_contradictory_fields() {
    let f = setup_integration().await;
    let row = f
        .admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap();
    let exec: String = row.get(0);
    for (n, mut payload) in [
        json!({"candidate_id":"another"}),
        json!({"candidate_version":"2"}),
        json!({"manifest_digest":"b".repeat(64)}),
        json!({"source_revision":{"value":"a".repeat(64),"format":"artifact"}}),
        json!({"target_reference":"other"}),
        json!({"target":{"resource":"fixture://unrelated"}}),
        json!({"target":{"precondition":{"kind":"exact"}}}),
        json!({"target":f.selection.candidate.binding.target}),
    ]
    .into_iter()
    .enumerate()
    {
        payload["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
        payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
        payload["passed"] = json!(true);
        let e=run(&f.reads,A,&format!("submit-{n}"),"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,
            "execution_id":exec,"artifact_text":integration_fixture::CONTENT,"dirty_tree":false,"payload":payload})).await;
        let p = prepare(&f.reads, A, "a").await;
        let opened=f.reads.commands().execute(TENANT,PROJECT,A,command(&p,&format!("open-{n}"),"review.open",json!({
            "session_id":"session-a","expected_session_version":"1","evidence_id":e["evidence_id"]
        }))).await;
        eprintln!(
            "declaration={n} review={:?}",
            opened.as_ref().map(|_| "opened")
        );
        assert_eq!(opened.is_ok(), n == 7);
    }
}

#[tokio::test]
async fn r5_more_than_64_required_failures() {
    // A report-only V1 work contract is not subject to the delivery-candidate limit of 64.
    let (_guard, admin, db, reads) = setup().await;
    let value = prepare(&reads, A, "a").await["data"]["published_contract"].clone();
    let mut c: awr_team::WorkContract = serde_json::from_value(value).unwrap();
    c.verification_requirements = (0..80).map(|n| format!("group-{n:02}")).collect();
    c.required_completion_stages = vec![awr_team::CompletionStage::Verified];
    c.validate().unwrap();
    let hash = c.hash().unwrap();
    assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(c),&hash]).await.unwrap(),1);
    let config = common::with_app_role(&common::test_config(), &db);
    enable_writes(&admin).await;
    let prep = prepare(&reads, A, "a").await;
    reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &prep,
                "r5-80-required-failures",
                "evidence.submit",
                json!({
                    "session_id": "session-a",
                    "expected_session_version": "1",
                    "dirty_tree": false,
                    "payload": {"failed_checks": c.verification_requirements}
                }),
            ),
        )
        .await
        .unwrap();
    let facts = DeliveryReleaseStore::from_config(config)
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    eprintln!(
        "validated V1 contract required={} failed_checks={} verified={:?}",
        facts.verified.required_checks.len(),
        facts.verified.failed_checks.len(),
        facts.verified.status
    );
    assert_eq!(facts.verified.required_checks.len(), 80);
    assert_eq!(json!(facts.verified.status), "failed");
    assert!(
        facts.verified.failed_checks.len() <= 64,
        "failed_checks cap skipped for required checks"
    );
}
