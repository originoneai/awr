#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance_fixture;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use acceptance_fixture::SourceFixture;
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, INPUT, SUPERVISOR, WORKER, run, setup_integration};
use serde_json::{Value, json};

async fn observe(f: &Fixture) -> Value {
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await.unwrap()["data"].clone()
}
fn status(view: &Value) -> Value {
    let v = &view["five_facts"];
    json!([
        v["verified"]["status"],
        v["approved"]["status"],
        v["merged"]["status"]
    ])
}
async fn report(f: &Fixture, key: &str, mut payload: Value) {
    payload["output_digest"] =
        observe(f).await["five_facts"]["implemented"]["artifact_digest"].clone();
    run(&f.reads,A,key,"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"input_digest":INPUT,"payload":payload})).await;
}
async fn new_selection(f: &Fixture) -> String {
    let mut s = f.selection.clone();
    s.expected_selected_digest = Some(f.request.candidate_digest.clone());
    s.request_id = "r3-replace".into();
    s.candidate.binding.candidate_version = "2".into();
    let digest = s.candidate.binding.digest().unwrap();
    let v = f
        .store
        .select_candidate(TENANT, PROJECT, A, s)
        .await
        .unwrap();
    assert_eq!(v["data"]["candidate_digest"], digest);
    assert_ne!(status(&observe(f).await)[0], "satisfied");
    digest
}
#[tokio::test]
async fn r3_completed_unrelated_activation() {
    let f = SourceFixture::new(false).await;
    f.finalize("r3-complete").await;
    let lease = f.take("r3-publish", "source").await;
    let done =
        f.f.store
            .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
            .await
            .unwrap();
    assert_eq!(done["data"]["phase"], "confirmed");
    let before = observe(&f.f).await;
    assert_eq!(
        status(&before),
        json!(["satisfied", "satisfied", "satisfied"])
    );
    f.publish_successor(Some("c")).await;
    let after = observe(&f.f).await;
    let neutral =
        f.f.store
            .inspect(TENANT, PROJECT, SUPERVISOR, "a")
            .await
            .unwrap();
    eprintln!(
        "unchanged work a: selected_current={} integration_current={} before={} after={}",
        neutral["selected_current"],
        after["collaboration"]["integration"]["current_binding"],
        status(&before),
        status(&after)
    );
    assert_eq!(neutral["selected_current"], true);
    assert_eq!(status(&after), status(&before));
}
#[tokio::test]
async fn r3_unfinished_unrelated_activation_control() {
    let f = SourceFixture::new(false).await;
    f.f.integrate().await;
    f.publish_successor(Some("c")).await;
    let after = observe(&f.f).await;
    assert_eq!(after["collaboration"]["candidate"]["current"], false);
    assert!(
        status(&after)
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s != "satisfied")
    );
}
#[tokio::test]
async fn r3_wrong_target_precondition() {
    let f = setup_integration().await;
    let d = new_selection(&f).await;
    let mut target = json!(f.selection.candidate.binding.target);
    assert_eq!(target["precondition"]["kind"], "missing");
    target["precondition"] =
        json!({"kind":"exact","revision":f.selection.candidate.binding.source_revision});
    report(&f,"wrong-base",json!({"passed":true,"verified_checks":["report"],"delivery_candidate_digest":d,"target":target})).await;
    let state = status(&observe(&f).await);
    eprintln!(
        "selected target=missing evidence target=exact verified={}",
        state[0]
    );
    assert_ne!(state[0], "satisfied");
}
#[tokio::test]
async fn r3_candidate_contradiction_controls() {
    let f = setup_integration().await;
    let d = new_selection(&f).await;
    let rev = json!(f.selection.candidate.binding.source_revision);
    for (idx, mut p) in [
        json!({"source_revision":{"value":rev["value"],"format":"git_sha1"}}),
        json!({"source_revision":{"value":rev["value"],"resource":"fixture://other"}}),
        json!({"source_revision":{"value":"c".repeat(64)}}),
        json!({"target":{"reference":"different"}}),
        json!({"target_reference":"different"}),
        json!({"target_resource":"fixture://wrong"}),
        json!({"manifest_digest":"c".repeat(64)}),
        json!({"candidate_version":"1"}),
        json!({"candidate_id":"other"}),
    ]
    .into_iter()
    .enumerate()
    {
        p["passed"] = json!(true);
        p["verified_checks"] = json!(["report"]);
        p["delivery_candidate_digest"] = json!(d);
        report(&f, &format!("contradiction-{idx}"), p).await;
        assert_ne!(status(&observe(&f).await)[0], "satisfied", "index {idx}");
    }
    report(&f,"consistent",json!({"passed":true,"delivery_candidate_digest":d,"verified_checks":["report"],"target":f.selection.candidate.binding.target,"source_revision":rev})).await;
    assert_eq!(status(&observe(&f).await)[0], "satisfied");
}
#[tokio::test]
async fn r3_latest_failure_without_overall_pass_flag() {
    let f = setup_integration().await;
    assert_eq!(status(&observe(&f).await)[0], "satisfied");
    report(
        &f,
        "failed-without-overall",
        json!({"failed_checks":["report"],"delivery_candidate_digest":f.request.candidate_digest}),
    )
    .await;
    let view = observe(&f).await;
    let v = &view["five_facts"]["verified"];
    eprintln!(
        "newer failed_checks=[report] passed omitted: verified={} failures={}",
        v["status"], v["failed_checks"]
    );
    assert_eq!(v["status"], "failed");
}
#[tokio::test]
async fn r3_failure_trim_and_rerun_control() {
    let f = setup_integration().await;
    let d = &f.request.candidate_digest;
    report(&f,"trim-conflict",json!({"passed":true,"check":"report","verified_checks":["report"],"failed_checks":[" report "],"delivery_candidate_digest":d})).await;
    assert_eq!(status(&observe(&f).await)[0], "failed");
    report(
        &f,
        "actual-rerun",
        json!({"passed":true,"check":"report","delivery_candidate_digest":d}),
    )
    .await;
    assert_eq!(status(&observe(&f).await)[0], "satisfied");
}
#[tokio::test]
async fn r3_failure_survives_report_pagination() {
    let f = setup_integration().await;
    let d = &f.request.candidate_digest;
    report(
        &f,
        "real-failure",
        json!({"passed":false,"failed_checks":["report"],"delivery_candidate_digest":d}),
    )
    .await;
    assert_eq!(status(&observe(&f).await)[0], "failed");
    for i in 0..64 {
        report(&f,&format!("different-{i}"),json!({"passed":true,"verified_checks":["other"],"delivery_candidate_digest":d,"sequence":i})).await;
    }
    let view = observe(&f).await;
    let v = &view["five_facts"]["verified"];
    eprintln!(
        "report failed, then 64 unrelated 'other' passes: verified={} failures={} runs={}",
        v["status"],
        v["failed_checks"],
        v["runs"].as_array().unwrap().len()
    );
    assert_eq!(v["status"], "failed");
}
#[tokio::test]
async fn r3_secondary_revoke_after_dispatch_control() {
    let f = integration_fixture::setup_simulated_report_integration("reviewed separately").await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let permit = f
        .dispatched(id, lease["lease_id"].as_str().unwrap())
        .await
        .permit
        .unwrap();
    f.store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await
        .unwrap();
    let sha = &f.selection.candidate.manifest.entries[0].sha256;
    let secondary:String=f.admin.query_one("SELECT id FROM awr_team.evidence WHERE work_id='a' AND output_digest=$1 AND status='active'",&[sha]).await.unwrap().get(0);
    assert_ne!(secondary, f.request.evidence_id);
    f.reads
        .commands()
        .revoke_evidence(
            TENANT,
            PROJECT,
            A,
            &secondary,
            "Package withdrawn after dispatch",
        )
        .await
        .unwrap();
    let r = f
        .store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await;
    eprintln!("secondary revoked after dispatch: {r:?}");
    assert!(r.is_err());
}

#[tokio::test]
async fn r3_direct_lesson_engagement() {
    let f = setup_integration().await;
    let s = json!({"session_id":"session-a","expected_session_version":"1"});
    let mut proposal = s.clone();
    proposal["content"] = json!({"title":"Dispatch handbook","original_words":"Use the current handbook.","when_to_use":"Preparing a new update","not_applicable":"No deployment","observed_result":"Fewer omissions","scope":{"path_prefixes":["src"],"task_tags":[]},"dependencies":{"documents":[{"path":"docs/no-longer-present.md","sha256":"3".repeat(64)}],"decision_ids":[]}});
    let res = run(&f.reads, A, "r3-propose", "lesson.propose", proposal).await;
    let id = res["lesson_id"].as_str().unwrap();
    let mut change = s;
    change["lesson_id"] = json!(id);
    change["expected_lesson_version"] = json!("1");
    run(&f.reads, A, "r3-confirm", "lesson.confirm", change.clone()).await;
    change["expected_lesson_version"] = json!("2");
    let mut q = query("lessons.list");
    q.work_id = Some("a".to_string());
    let list = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
    let lesson = &list["data"]["items"][0];
    assert_eq!(lesson["recheck_required"], true);
    let p = prepare(&f.reads, A, "a").await;
    let commands = f.reads.commands();
    let cmd = commands
        .execute(
            TENANT,
            PROJECT,
            A,
            command(&p, "r3-adopt", "lesson.adopt", change),
        )
        .await;
    assert!(matches!(cmd, Err(PgError::PreconditionsChanged)));
    let mut accepted = Vec::new();
    for disposition in [
        LessonEngagementDisposition::Adopted,
        LessonEngagementDisposition::Adjusted,
    ] {
        match commands
            .record_lesson_engagement(
                TENANT,
                PROJECT,
                "a",
                id,
                2,
                disposition,
                None,
                Some("Handbook used"),
            )
            .await
        {
            Ok(row) => accepted.push(row.disposition.as_str()),
            Err(PgError::PreconditionsChanged) => (),
            Err(error) => panic!("{error:?}"),
        }
    }
    eprintln!(
        "live recheck={} reason={} command=PreconditionsChanged direct store accepted={accepted:?}",
        lesson["recheck_required"], lesson["recheck_reason"]
    );
    assert!(accepted.is_empty());
}

#[tokio::test]
async fn r3_selection_without_ownership_proof() {
    let f = setup_integration().await;
    f.integrate().await;
    let projection = DeliveryReleaseStore::from_config(f.config.clone());
    let read = || async {
        let p = projection
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap();
        json!([p.verified.status, p.approved.status, p.merged.status])
    };
    let before = read().await;
    assert_eq!(before, json!(["satisfied", "satisfied", "satisfied"]));
    let n = f.admin.execute("UPDATE awr_team.workstream_snapshot_ownership SET ownership_version=ownership_version+1 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'", &[&TENANT,&PROJECT]).await.unwrap();
    assert_eq!(n, 1);
    let different = read().await;
    assert!(
        different
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v != "satisfied")
    );
    let n = f.admin.execute("DELETE FROM awr_team.workstream_snapshot_ownership WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'", &[&TENANT,&PROJECT]).await.unwrap();
    assert_eq!(n, 1);
    let neutral = f
        .store
        .inspect(TENANT, PROJECT, A, "a")
        .await
        .map(|v| v["selected_current"].clone());
    let absent = projection
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .map(|p| json!([p.verified.status, p.approved.status, p.merged.status]));
    eprintln!(
        "ownership version advanced={different} ownership row missing: neutral={neutral:?} projection={absent:?}"
    );
    if let Ok(after) = absent {
        assert!(after.as_array().unwrap().iter().all(|v| v != "satisfied"));
    }
}

#[tokio::test]
async fn r3_epoch_change() {
    let f = setup_integration().await;
    assert_eq!(status(&observe(&f).await)[0], "satisfied");
    f.admin.execute("UPDATE awr_team.projects SET coordinator_epoch='r3-successor' WHERE tenant_id=$1 AND id=$2",&[&TENANT,&PROJECT]).await.unwrap();
    let inspected = f.store.inspect(TENANT, PROJECT, A, "a").await.unwrap();
    let count = inspected["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["current"] == true)
        .count();
    let after = observe(&f).await;
    eprintln!(
        "epoch rotated: current neutral facts={count}, verified={}, runs={}",
        status(&after)[0],
        after["five_facts"]["verified"]["runs"]
    );
    assert_eq!(count, 0);
    assert_ne!(status(&after)[0], "satisfied");
}

async fn release_command(
    f: &Fixture,
    op: &str,
    key: &str,
    mut params: Value,
) -> Result<Value, PgError> {
    let pre = prepare(&f.reads, SUPERVISOR, "a").await;
    for (name,v) in json!({"session_id":"session-supervisor","expected_session_version":"1","post_release_check_status":"passed","trust_level":"adapter_observation","automatically_verified":true,"delivery_receipt_ref":format!("fixture://{key}")}).as_object().unwrap(){params[name]=v.clone();}
    f.reads
        .commands()
        .execute(TENANT, PROJECT, SUPERVISOR, command(&pre, key, op, params))
        .await
        .map(|v| v["receipt"]["data"].clone())
}
#[tokio::test]
async fn r3_release_history_control() {
    let f = integration_fixture::setup_simulated_member_integration().await;
    let mut p = json!({"completion_receipt_id":"absent","target_environment":"preview","release_version":"rev-1","artifact_digest":"b".repeat(64)});
    assert!(matches!(
        release_command(&f, "delivery.release.record", "missing", p.clone()).await,
        Err(PgError::EvidenceInvalid)
    ));
    p.as_object_mut().unwrap().remove("completion_receipt_id");
    let first = release_command(&f, "delivery.release.record", "valid", p.clone())
        .await
        .unwrap();
    p["target_environment"] = json!("qa");
    let other = release_command(&f, "delivery.release.record", "other", p)
        .await
        .unwrap();
    let rollback = json!({"rollback_of_release_id":first["release_id"],"restored_release_version":"base","restored_artifact_digest":"a".repeat(64),"reason":"Withdraw preview"});
    let b = release_command(
        &f,
        "delivery.release.rollback",
        "rollback-A",
        rollback.clone(),
    )
    .await
    .unwrap();
    assert!(matches!(
        release_command(&f, "delivery.release.rollback", "rollback-B", rollback).await,
        Err(PgError::PreconditionsChanged)
    ));
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    let releases = store
        .list_releases(TENANT, PROJECT, "a", None)
        .await
        .unwrap();
    let effective: Vec<_> = releases
        .iter()
        .filter(|r| r.is_current_effective)
        .map(|r| r.release_id.clone())
        .collect();
    assert_eq!(
        json!(effective),
        json!([other["release_id"], b["release_id"]])
    );
}
#[tokio::test]
async fn r3_preexisting_foreign_receipt_on_rollback() {
    let f = integration_fixture::setup_simulated_member_integration().await;
    // This is the valid database shape produced by 00fb675c in the R2 receipt probe.
    f.admin.batch_execute("INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json)
      SELECT tenant_id,project_id,'old-cross-work',work_id,scope_id,contract_hash,repeat('b',64),repeat('c',64),repeat('d',64),'review','[]'::jsonb
      FROM awr_team.work_contracts WHERE work_id='b-private';
      INSERT INTO awr_team.delivery_releases (tenant_id,project_id,release_id,work_id,completion_receipt_id,target_environment,release_version,artifact_digest,delivery_receipt_ref,post_release_check_status,trust_level,automatically_verified,is_current_effective,recorded_by_actor_id)
      SELECT tenant_id,project_id,'old-v1','a',id,'test','v1',repeat('a',64),'fixture://legacy-release','passed','adapter_observation',true,true,'supervisor' FROM awr_team.completion_receipts WHERE id='old-cross-work';").await.unwrap();
    let rollback = json!({"rollback_of_release_id":"old-v1","restored_release_version":"v0","restored_artifact_digest":"c".repeat(64),"reason":"Withdraw old release"});
    let r = release_command(&f, "delivery.release.rollback", "rollback-legacy", rollback).await;
    let count:i64=f.admin.query_one("SELECT count(*) FROM awr_team.delivery_releases d JOIN awr_team.completion_receipts c ON (c.tenant_id,c.project_id,c.id)=(d.tenant_id,d.project_id,d.completion_receipt_id) WHERE d.is_current_effective AND d.rollback_of_release_id='old-v1' AND d.work_id<>c.work_id",&[]).await.unwrap().get(0);
    eprintln!(
        "existing v1 has b-private receipt: rollback accepted={} new effective cross-work rows={count}",
        r.is_ok()
    );
    assert_eq!(count, 0);
}
