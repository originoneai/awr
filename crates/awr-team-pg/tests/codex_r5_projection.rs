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
use integration_fixture::{Fixture, INPUT, SUPERVISOR, run, setup_integration};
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

// A passing approval exists in every setup. The later report is a distinct command and row.
#[tokio::test]
async fn r5_prepare_after_distinct_failure_and_recovery() {
    let mut f = setup_integration().await;
    let failed = submit(
        &f,
        "post-review",
        json!({"passed":true,"failed_checks":["report","format"]}),
    )
    .await;
    assert_ne!(failed["evidence_id"], f.evidence["evidence_id"]);
    for (i, checks) in [vec!["report", "format"], vec!["format"], vec![]]
        .iter()
        .enumerate()
    {
        let p = projection(&f).await;
        f.request.request_id = format!("try-prepare-{i}");
        let result = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await;
        eprintln!(
            "cycle={i} facts={} active={:?} prepare={:?}",
            states(&p),
            p["verified"]["failed_checks"],
            result.as_ref().map(|_| "admitted")
        );
        if i < 2 {
            assert_eq!(p["verified"]["failed_checks"], json!(checks));
            assert!(matches!(result, Err(PgError::EvidenceInvalid)));
            let name = if i == 0 { "report" } else { "format" };
            submit(
                &f,
                &format!("retry-{i}"),
                json!({"check":name,"passed":true}),
            )
            .await;
        } else {
            assert_eq!(p["verified"]["status"], "satisfied");
            result.unwrap();
        }
    }
}

#[tokio::test]
async fn r5_dispatch_after_distinct_failure() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let l = f.leased(id).await;
    submit(&f, "after-lease", json!({"failed_checks":["report"]})).await;
    let req = f.dispatch_request("late-failure", id, l["lease_id"].as_str().unwrap());
    let dispatched = f
        .store
        .dispatch_integration(TENANT, PROJECT, integration_fixture::WORKER, req)
        .await;
    eprintln!(
        "after lease verified={} dispatch={:?}",
        projection(&f).await["verified"]["status"],
        dispatched.as_ref().map(|_| "returned")
    );
    assert!(
        matches!(
            dispatched,
            Err(PgError::EvidenceInvalid | PgError::PreconditionsChanged)
        ) || matches!(
            dispatched,
            Ok(DeliveryIntegrationDispatch { permit: None, .. })
        )
    );
}

#[tokio::test]
async fn r5_finalization_after_distinct_failure_and_recovery() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    let failed = submit(f, "after-merge", json!({"failed_checks":["report"]})).await;
    assert_ne!(failed["evidence_id"], f.evidence["evidence_id"]);
    let v = projection(f).await;
    assert_eq!(v["verified"]["status"], "failed");
    let result = s.try_finalize("blocked").await;
    let count: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "facts={} finalize={:?} receipts={count}",
        states(&v),
        result.as_ref().map(|_| "admitted")
    );
    assert!(matches!(result, Err(PgError::EvidenceInvalid)));
    assert_eq!(count, 0);
    submit(f, "retest", json!({"passed":true,"check":"report"})).await;
    assert_eq!(
        s.try_finalize("now-ok").await.unwrap()["receipt"]["data"]["task_complete"],
        true
    );
}

// A pre-upgrade event has the same report and digest with no epoch field. Preserve the
// normal event alongside it as an independently attributable control, never edit history.
async fn rotate_and_reselect(legacy: bool) {
    let f = setup_integration().await;
    let report = submit(
        &f,
        "before-restart",
        json!({"passed":true,"check":"report"}),
    )
    .await;
    let eid = report["evidence_id"].as_str().unwrap();
    let event=f.admin.query_one("SELECT payload_json->>'coordinator_epoch' FROM awr_team.events WHERE event_type='evidence.recorded' AND payload_json->>'evidence_id'=$1",&[&eid]).await.unwrap();
    assert_eq!(event.get::<_, String>(0), f.set.coordinator_epoch);
    if legacy {
        let count=f.admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by)
          SELECT tenant_id,project_id,'prior-report',work_id,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by FROM awr_team.evidence WHERE id=$1 AND execution_id IS NULL",&[&eid]).await.unwrap();
        assert_eq!(count, 1);
        let n=f.admin.execute("WITH rev AS (UPDATE awr_team.projects SET project_revision=project_revision+1 WHERE id=$1 AND tenant_id=$2 RETURNING project_revision)
          INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json,workstream_id)
          SELECT tenant_id,project_id,'prior-recorded',rev.project_revision,0,event_type,actor_id,work_id,(payload_json-'coordinator_epoch')||jsonb_build_object('evidence_id','prior-report'),workstream_id
          FROM awr_team.events CROSS JOIN rev WHERE event_type='evidence.recorded' AND payload_json->>'evidence_id'=$3",&[&PROJECT,&TENANT,&eid]).await.unwrap();
        assert_eq!(n, 1);
    }
    f.check("more-recent-failure", VerificationOutcome::Failed)
        .await;
    assert_eq!(projection(&f).await["verified"]["status"], "failed");
    run(&f.reads,A,"release-r5","claim.release",json!({"session_id":"session-a","expected_session_version":"1","claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version})).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.projects SET coordinator_epoch='current-r5' WHERE tenant_id=$1 AND id=$2",&[&TENANT,&PROJECT]).await.unwrap(),1);
    assert_ne!(projection(&f).await["verified"]["status"], "satisfied");
    let prep = prepare(&f.reads, A, "a").await;
    let version: i64 = f
        .admin
        .query_one(
            "SELECT session_version FROM awr_team.sessions WHERE id='session-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let claim=run(&f.reads,A,"acquire-r5","claim.acquire",json!({"session_id":"session-a","expected_session_version":version.to_string(),"expected_work_version":prep["data"]["runtime"]["work_version"],"ttl_seconds":3600})).await;
    let mut select = f.selection.clone();
    select.request_id = "refresh-r5".into();
    select.read_set = integration_fixture::set(&prepare(&f.reads, A, "a").await);
    select.claim_id = claim["claim_id"].as_str().unwrap().into();
    assert_ne!(select.claim_id, f.selection.claim_id);
    select.fence = claim["fence"].as_str().unwrap().into();
    select.lease_version = claim["lease_version"].as_str().unwrap().into();
    select.expected_selected_digest = Some(f.request.candidate_digest.clone());
    let refreshed = f
        .store
        .select_candidate(TENANT, PROJECT, A, select)
        .await
        .unwrap();
    assert_eq!(
        refreshed["data"]["candidate_digest"],
        f.request.candidate_digest
    );
    assert_eq!(refreshed["data"]["selection_version"], "2");
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    let v = f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await.unwrap();
    let verified = &v["data"]["five_facts"]["verified"];
    let ids: Vec<_> = verified["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| &x["run_id"])
        .collect();
    eprintln!(
        "legacy={legacy} before=failed rotated=not_satisfied selection_version=2 after={} credited={ids:?}",
        verified["status"]
    );
    assert!(ids.iter().all(|id| **id != eid));
    assert_ne!(
        verified["status"], "satisfied",
        "same candidate received old verification credit without a fresh result"
    );
}
#[tokio::test]
async fn r5_reselect_tagged_report() {
    rotate_and_reselect(false).await;
}
#[tokio::test]
async fn r5_reselect_pre_upgrade_report() {
    rotate_and_reselect(true).await;
}

async fn read_budgets(f: &Fixture) -> Vec<bool> {
    let mut results = vec![];
    for (op, budget) in [
        ("work.observe", None),
        ("work.snapshot", None),
        ("work.observe", Some(262144)),
        ("work.snapshot", Some(262144)),
    ] {
        let mut q = query(op);
        q.work_id = Some("a".into());
        q.max_context_bytes = budget;
        let answer = f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await;
        eprintln!(
            "{op} budget={budget:?} bytes={:?}",
            answer
                .as_ref()
                .map(|v| serde_json::to_vec(v).unwrap().len())
        );
        results.push(answer.is_ok());
    }
    results
}
async fn diagnostic_history(count: usize, width: usize) {
    let f = setup_integration().await;
    assert!(read_budgets(&f).await.iter().all(|ok| *ok));
    let mut names: Vec<String> = (0..count)
        .map(|i| format!("case-{i:03}-{}", "z".repeat(width)))
        .collect();
    names.push("report".into());
    for (idx, set) in names.chunks(if width > 1000 { 3 } else { 20 }).enumerate() {
        let r = submit(&f, &format!("group-{idx}"), json!({"failed_checks":set})).await;
        assert!(r["evidence_id"].is_string());
    }
    let v = projection(&f).await;
    let facts = &v["verified"];
    let failed = facts["failed_checks"].as_array().unwrap();
    let runs = facts["runs"].as_array().unwrap();
    let rb = serde_json::to_vec(runs).unwrap().len();
    eprintln!(
        "failure names={} width={width} status={} projected={} failed_bytes={} runs={} runs_bytes={rb} truncated={} total_runs={}",
        names.len(),
        facts["status"],
        failed.len(),
        serde_json::to_vec(failed).unwrap().len(),
        runs.len(),
        facts["runs_truncated"],
        facts["total_runs"]
    );
    let results = read_budgets(&f).await;
    assert_eq!(facts["status"], "failed");
    assert_eq!(failed[0], "report");
    assert!(failed.len() <= 64 && runs.len() <= 32 && rb <= 16384);
    if count >= 680 {
        assert_eq!(facts["runs_truncated"], true);
        assert_eq!(facts["total_runs"], 37);
    }
    assert!(
        results.iter().all(|ok| *ok),
        "history disabled observation or snapshot"
    );
}
#[tokio::test]
async fn r5_many_distinct_failures() {
    diagnostic_history(680, 90).await;
}
#[tokio::test]
async fn r5_long_distinct_failures() {
    diagnostic_history(66, 4250).await;
}
#[tokio::test]
async fn r5_single_large_summary() {
    let f = setup_integration().await;
    let key = format!("case-{}", "abc".repeat(6000));
    let r = submit(&f, "wide-check", json!({"passed":false,"check":key})).await;
    assert!(r["evidence_id"].is_string());
    let v = projection(&f).await;
    let facts = &v["verified"];
    let rb = serde_json::to_vec(&facts["runs"]).unwrap().len();
    eprintln!(
        "accepted single check bytes={} status={} runs_bytes={rb} truncated={} total_runs={}",
        key.len(),
        facts["status"],
        facts["runs_truncated"],
        facts["total_runs"]
    );
    read_budgets(&f).await;
    assert_eq!(facts["status"], "failed");
    assert!(rb <= 16384, "diagnostic run byte cap exceeded");
}
