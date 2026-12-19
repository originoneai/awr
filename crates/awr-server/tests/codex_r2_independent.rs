#![cfg(all(feature = "pg-tests", unix))]
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod access;
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "fixtures/local_git.rs"]
mod git;
#[path = "../../awr-team-pg/tests/fixtures/delivery_integration.rs"]
mod integration_fixture;
use access::*;
use awr_server::delivery_adapter::{LocalGitIntegrationConfig, LocalGitIntegrator};
use awr_team::delivery::IntegrationOutcome;
use awr_team_pg::*;
use integration_fixture::{Fixture, INPUT, WORKER};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
use tokio::time::{sleep, timeout};

async fn facts(f: &Fixture) -> Value {
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    f.reads.query(TENANT, PROJECT, A, q).await.unwrap()["data"]["five_facts"].clone()
}
async fn submit(f: &Fixture, key: &str, mut payload: Value) -> Value {
    payload["passed"] = json!(true);
    payload["output_digest"] = facts(f).await["implemented"]["artifact_digest"].clone();
    payload["verified_checks"] = json!(["report"]);
    integration_fixture::run(
        &f.reads,
        A,
        key,
        "evidence.submit",
        json!({
            "session_id":"session-a","expected_session_version":"1","dirty_tree":false,
            "input_digest":INPUT,"payload":payload
        }),
    )
    .await
}
async fn replace(f: &Fixture, change_manifest: bool) -> String {
    let mut n = f.selection.clone();
    n.request_id = "replace-candidate".into();
    n.expected_selected_digest = Some(f.request.candidate_digest.clone());
    n.candidate.binding.candidate_version = "2".into();
    if change_manifest {
        let mut entry = n.candidate.manifest.entries[0].clone();
        entry.artifact_id = "supplement".into();
        entry.locator = "git-path:src/api/supplement.json".into();
        entry.sha256 = "c".repeat(64);
        n.candidate.manifest.entries.push(entry);
        n.candidate.binding.manifest_digest = n.candidate.manifest.digest().unwrap();
    } else {
        n.candidate.binding.source_revision.as_mut().unwrap().value = "f".repeat(64);
    }
    let resp = f
        .store
        .select_candidate(TENANT, PROJECT, A, n)
        .await
        .unwrap();
    assert_ne!(resp["data"]["candidate_digest"], f.request.candidate_digest);
    resp["data"]["candidate_digest"]
        .as_str()
        .unwrap()
        .to_owned()
}
#[tokio::test]
async fn r2_revision_resource_conflict() {
    let f = integration_fixture::setup_integration().await;
    replace(&f, false).await;
    assert_ne!(facts(&f).await["verified"]["status"], "satisfied");
    submit(
        &f,
        "wrong-resource",
        json!({"source_revision":{
            "resource":"fixture://different-repository","format":"git_sha256","value":"f".repeat(64)
        }}),
    )
    .await;
    let ff = facts(&f).await;
    assert_ne!(
        ff["verified"]["status"], "satisfied",
        "verified for another repository: {}",
        ff["verified"]
    );
}
#[tokio::test]
async fn r2_digest_with_wrong_candidate_id() {
    let f = integration_fixture::setup_integration().await;
    let digest = replace(&f, false).await;
    assert_ne!(facts(&f).await["verified"]["status"], "satisfied");
    submit(
        &f,
        "wrong-id",
        json!({"candidate_id":"candidate-b","delivery_candidate_digest":digest}),
    )
    .await;
    assert_ne!(
        facts(&f).await["verified"]["status"],
        "satisfied",
        "candidate-a credited for candidate-b"
    );
}
#[tokio::test]
async fn r2_same_revision_new_manifest() {
    let f = integration_fixture::setup_integration().await;
    submit(
        &f,
        "only-source",
        json!({"source_revision":f.selection.candidate.binding.source_revision}),
    )
    .await;
    let before = facts(&f).await;
    assert_eq!(before["verified"]["status"], "satisfied");
    replace(&f, true).await;
    let after = facts(&f).await;
    assert_ne!(
        after["verified"]["status"], "satisfied",
        "v1 check reused after adding an unverified v2 artifact: {}",
        after["verified"]
    );
}
#[tokio::test]
async fn r2_failed_and_passed_same_check() {
    let f = integration_fixture::setup_integration().await;
    let digest = replace(&f, false).await;
    assert_ne!(facts(&f).await["verified"]["status"], "satisfied");
    submit(
        &f,
        "overlap",
        json!({"delivery_candidate_digest":digest,"failed_checks":["report"]}),
    )
    .await;
    let ff = facts(&f).await;
    assert_ne!(
        ff["verified"]["status"], "satisfied",
        "explicit report failure dropped: {}",
        ff["verified"]
    );
}
#[tokio::test]
async fn r2_nonconflicting_control() {
    let f = integration_fixture::setup_integration().await;
    let digest = replace(&f, false).await;
    let revoked_or_stale = facts(&f).await;
    assert_ne!(revoked_or_stale["verified"]["status"], "satisfied");
    assert_eq!(revoked_or_stale["approved"]["status"], "invalidated");
    submit(
        &f,
        "mixed",
        json!({"delivery_candidate_digest":digest,"candidate_version":"1"}),
    )
    .await;
    assert_ne!(facts(&f).await["verified"]["status"], "satisfied");
    submit(
        &f,
        "correct",
        json!({"delivery_candidate_digest":digest,"candidate_version":"2"}),
    )
    .await;
    assert_eq!(facts(&f).await["verified"]["status"], "satisfied");
}
async fn dispatch_request(f: &Fixture) -> DispatchDeliveryIntegration {
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatch_request(
        "independent-dispatch",
        id,
        lease["lease_id"].as_str().unwrap(),
    )
}
#[tokio::test]
async fn r2_revoke_after_dispatch() {
    let f = integration_fixture::setup_integration().await;
    let permit = f
        .store
        .dispatch_integration(TENANT, PROJECT, WORKER, dispatch_request(&f).await)
        .await
        .unwrap()
        .permit
        .unwrap();
    f.store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await
        .unwrap();
    let receipt = f
        .reads
        .commands()
        .revoke_evidence(
            TENANT,
            PROJECT,
            A,
            &f.request.evidence_id,
            "Withdraw the approved report",
        )
        .await
        .unwrap();
    assert!(
        receipt
            .invalidated_round_ids
            .contains(&f.request.review_round_id)
    );
    let res = f
        .store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await;
    assert!(res.is_err(), "revocation did not block recheck");
    assert_eq!(facts(&f).await["approved"]["status"], "invalidated");
}

async fn listeners(admin: &tokio_postgres::Client) -> Vec<i32> {
    admin
        .query(
            "SELECT pid FROM pg_stat_activity WHERE datname=current_database()
        AND usename='awr_app' AND query='LISTEN awr_team_write_freeze' AND state='idle'",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect()
}
async fn pending(
    kind: FreezeScopeKind,
    target: &str,
    close_pipes: bool,
    disconnect: bool,
    should_apply: bool,
) {
    let mut repo = git::GitFixture::integration(false);
    let marker = repo.root.join("waiting");
    let resume = repo.root.join("resume");
    let wrapper = repo.root.join("delayed-git");
    let redirect = if close_pipes {
        "exec >/dev/null 2>&1"
    } else {
        ":"
    };
    fs::write(&wrapper,format!("#!/bin/sh\ncase \"$*\" in *'update-ref --no-deref'*)\n{}\n: > '{}'\nwhile [ ! -f '{}' ]; do /bin/sleep 0.01; done;; esac\nexec '{}' \"$@\"\n",
        redirect,marker.display(),resume.display(),repo.config.git_executable.display())).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    repo.config.git_executable = wrapper;
    let mut f =
        integration_fixture::setup_integration_with_candidate(Some(repo.integration_candidate()))
            .await;
    let git = LocalGitIntegrator::open(LocalGitIntegrationConfig {
        enabled: true,
        repository: repo.config.clone(),
    })
    .await
    .unwrap();
    let req = dispatch_request(&f).await;
    assert!(listeners(&f.admin).await.is_empty());
    let gate = async {
        timeout(Duration::from_secs(6), async {
            while !marker.exists() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        sleep(Duration::from_millis(100)).await;
        let watched = listeners(&f.admin).await;
        assert_eq!(watched.len(), 1);
        if disconnect {
            let row=f.admin.query_one("SELECT pg_terminate_backend(pid,1000) FROM pg_stat_activity WHERE pid=$1 AND datname=current_database() AND usename='awr_app' AND query='LISTEN awr_team_write_freeze'",&[&watched[0]]).await.unwrap();
            assert!(row.get::<_, bool>(0));
            assert!(listeners(&f.admin).await.is_empty());
        }
        let freeze = WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: kind,
            target_id: target.into(),
            trigger_kind: FreezeTriggerKind::Manual,
            frozen_by_actor_id: "supervisor".into(),
            reason: "Hold the repository write".into(),
            release_condition: "Independent clearance".into(),
        };
        let record = if disconnect {
            let tx = f.admin.transaction().await.unwrap();
            let record = WriteFreezeStore::freeze_in_tx(&tx, &freeze).await.unwrap();
            tx.commit().await.unwrap();
            record
        } else {
            WriteFreezeStore::from_config(f.config.clone())
                .freeze(&freeze)
                .await
                .unwrap()
        };
        assert_eq!(record.status, FreezeStatus::Active);
        sleep(Duration::from_millis(100)).await;
        assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), repo.base);
        fs::write(&resume, "resume").unwrap();
    };
    let (result, ()) = tokio::join!(git.execute(&f.store, WORKER, req), gate);
    let outcome = result.unwrap().report.outcome;
    let head = repo.bare(&["rev-parse", "refs/heads/main"]);
    timeout(Duration::from_secs(2), async {
        while !listeners(&f.admin).await.is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    eprintln!(
        "freeze={kind:?}/{target} closed={close_pipes} disconnected={disconnect} outcome={outcome:?} head_is_source={} listeners_after=0",
        head == repo.source
    );
    if should_apply {
        assert_eq!(head, repo.source);
        assert_eq!(outcome, IntegrationOutcome::Applied);
    } else {
        assert_eq!(head, repo.base, "ref advanced after freeze committed");
        assert_ne!(outcome, IntegrationOutcome::Applied);
    }
}
#[tokio::test]
async fn r2_project_freeze() {
    pending(FreezeScopeKind::Project, PROJECT, false, false, false).await
}
#[tokio::test]
async fn r2_stream_freeze() {
    pending(FreezeScopeKind::Workstream, "alpha", false, false, false).await
}
#[tokio::test]
async fn r2_path_freeze() {
    pending(
        FreezeScopeKind::Resource,
        "src/api/result.json",
        false,
        false,
        false,
    )
    .await
}
#[tokio::test]
async fn r2_sibling_freeze() {
    pending(FreezeScopeKind::Resource, "docs/api2", false, false, true).await
}
#[tokio::test]
async fn r2_closed_pipes() {
    pending(FreezeScopeKind::Work, "a", true, false, false).await
}
#[tokio::test]
async fn r2_lost_listener() {
    pending(FreezeScopeKind::Work, "a", false, true, false).await
}

#[tokio::test]
async fn r2_stale_lesson_consumption() {
    let f = integration_fixture::setup_integration().await;
    let proposal=integration_fixture::run(&f.reads,A,"new-lesson","lesson.propose",json!({
        "session_id":"session-a","expected_session_version":"1",
        "content":{"title":"Documented checks","original_words":"Confirm the handbook is current.",
        "when_to_use":"Verifying deliveries","not_applicable":"No handbook","observed_result":"Repeatable review",
        "scope":{"path_prefixes":["src"],"task_tags":[]},
        "dependencies":{"documents":[{"path":"docs/missing.md","sha256":"b".repeat(64)}],"decision_ids":[]}}
    })).await;
    let id = proposal["lesson_id"].as_str().unwrap();
    integration_fixture::run(&f.reads,A,"confirm-lesson","lesson.confirm",json!({
        "session_id":"session-a","expected_session_version":"1","lesson_id":id,"expected_lesson_version":"1"
    })).await;
    let mut q = query("lessons.list");
    q.work_id = Some("a".into());
    let list = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
    let live = &list["data"]["items"][0];
    assert_eq!(live["lesson_id"], id);
    assert_eq!(live["recheck_required"], true);
    let persisted: bool = f
        .admin
        .query_one(
            "SELECT recheck_required FROM awr_team.lessons WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!persisted);
    let mut accepted = Vec::new();
    for op in ["lesson.adopt", "lesson.adjust"] {
        let mut args = json!({"session_id":"session-a","expected_session_version":"1","lesson_id":id,"expected_lesson_version":"2"});
        if op == "lesson.adjust" {
            args["reason"] = json!("The procedure was revised");
        }
        let p = prepare(&f.reads, A, "a").await;
        let r = f
            .reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(&p, &format!("consume-{op}"), op, args),
            )
            .await;
        match r {
            Ok(receipt) => accepted.push(receipt["receipt"]["data"]["disposition"].clone()),
            Err(PgError::PreconditionsChanged) => {}
            Err(other) => panic!("unexpected rejection: {other:?}"),
        }
    }
    assert!(
        accepted.is_empty(),
        "live recheck_required=true reason={} stored_flag={persisted} accepted={accepted:?}",
        live["recheck_reason"]
    );
}

async fn release(f: &Fixture, key: &str, op: &str, mut args: Value) -> Result<Value, PgError> {
    let token = integration_fixture::SUPERVISOR;
    let p = prepare(&f.reads, token, "a").await;
    args["session_id"] = json!("session-supervisor");
    args["expected_session_version"] = json!("1");
    args["trust_level"] = json!("adapter_observation");
    args["automatically_verified"] = json!(true);
    args["post_release_check_status"] = json!("passed");
    args["delivery_receipt_ref"] = json!(format!("fixture://receipt/{key}"));
    f.reads
        .commands()
        .execute(TENANT, PROJECT, token, command(&p, key, op, args))
        .await
        .map(|r| r["receipt"]["data"].clone())
}
fn release_args(version: &str) -> Value {
    json!({"target_environment":"test","release_version":version,"artifact_digest":"a".repeat(64)})
}
#[tokio::test]
async fn r2_foreign_completion_receipt() {
    let f = integration_fixture::setup_simulated_member_integration().await;
    let inserted=f.admin.execute("INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,
        result_digest,dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json)
        SELECT tenant_id,project_id,'private-receipt',work_id,scope_id,contract_hash, repeat('b',64),repeat('c',64),repeat('d',64),'review','[]'::jsonb
        FROM awr_team.work_contracts WHERE work_id='b-private'",&[]).await.unwrap();
    assert_eq!(inserted, 1);
    let mut args = release_args("2");
    args["completion_receipt_id"] = json!("private-receipt");
    let r = release(&f, "record-foreign", "delivery.release.record", args).await;
    let count:i64=f.admin.query_one("SELECT count(*) FROM awr_team.delivery_releases d JOIN awr_team.completion_receipts c ON c.id=d.completion_receipt_id WHERE d.work_id<>c.work_id AND d.is_current_effective",&[]).await.unwrap().get(0);
    assert_eq!(
        count, 0,
        "cross-work receipt linked to effective release: {r:?}"
    );
    assert!(r.is_err());
}
#[tokio::test]
async fn r2_rollback_superseded_release() {
    let f = integration_fixture::setup_simulated_member_integration().await;
    let a = release(
        &f,
        "record-v1",
        "delivery.release.record",
        release_args("v1"),
    )
    .await
    .unwrap();
    let b = release(
        &f,
        "record-v2",
        "delivery.release.record",
        release_args("v2"),
    )
    .await
    .unwrap();
    let r=release(&f,"late-rollback","delivery.release.rollback",json!({
        "rollback_of_release_id":a["release_id"],"restored_release_version":"v0","restored_artifact_digest":"b".repeat(64),
        "reason":"Rollback of v1 was received late"
    })).await;
    let current:String=f.admin.query_one("SELECT release_version FROM awr_team.delivery_releases WHERE is_current_effective AND work_id='a'",&[]).await.unwrap().get(0);
    assert_eq!(
        current,
        b["release_version"].as_str().unwrap(),
        "stale rollback for v1 replaced v2; accepted={}",
        r.is_ok()
    );
}
#[tokio::test]
async fn r2_merged_after_reselection() {
    let f = integration_fixture::setup_integration().await;
    f.integrate().await;
    assert_eq!(facts(&f).await["merged"]["status"], "satisfied");
    replace(&f, false).await;
    let ff = facts(&f).await;
    assert_ne!(ff["merged"]["status"], "satisfied");
    assert_ne!(ff["approved"]["status"], "satisfied");
    assert_ne!(ff["verified"]["status"], "satisfied");
}

#[tokio::test]
async fn r2_revoked_manifest_evidence() {
    let f = integration_fixture::setup_simulated_report_integration(
        "Review report kept separately from the shipped package",
    )
    .await;
    let sha = &f.selection.candidate.manifest.entries[0].sha256;
    let secondary:String=f.admin.query_one("SELECT id FROM awr_team.evidence WHERE work_id='a' AND output_digest=$1 AND status='active'",&[&sha]).await.unwrap().get(0);
    assert_ne!(secondary, f.request.evidence_id);
    let receipt = f
        .reads
        .commands()
        .revoke_evidence(TENANT, PROJECT, A, &secondary, "Withdraw package bytes")
        .await
        .unwrap();
    assert_eq!(receipt.status, "revoked");
    let active:i64=f.admin.query_one("SELECT count(*) FROM awr_team.evidence WHERE work_id='a' AND output_digest=$1 AND status='active' AND revoked_at IS NULL",&[&sha]).await.unwrap().get(0);
    assert_eq!(active, 0);
    let inspected = f.store.inspect(TENANT, PROJECT, A, "a").await.unwrap();
    let mut q = query("review.inspect");
    q.work_id = Some("a".into());
    q.review_round_id = Some(f.request.review_round_id.clone());
    let view = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
    let prep = f
        .store
        .prepare_integration(
            TENANT,
            PROJECT,
            integration_fixture::SUPERVISOR,
            f.request.clone(),
        )
        .await;
    eprintln!(
        "active package rows={active} review={} neutral={} prepare_ok={}",
        view["data"]["submission"]["inspectable"],
        inspected["submission"]["inspectable"],
        prep.is_ok()
    );
    if let Ok(p) = prep {
        let id = p["data"]["integration_id"].as_str().unwrap();
        let lease = f.leased(id).await;
        let req = f.dispatch_request(
            "revoked-package-dispatch",
            id,
            lease["lease_id"].as_str().unwrap(),
        );
        let dispatch = f
            .store
            .dispatch_integration(TENANT, PROJECT, WORKER, req)
            .await
            .unwrap();
        let permit = dispatch.permit.unwrap();
        let result = f
            .store
            .recheck_integration(TENANT, PROJECT, WORKER, &permit)
            .await;
        panic!("permit issued using revoked manifest artifact; recheck={result:?}");
    }
    assert_ne!(view["data"]["submission"]["inspectable"], true);
    assert_ne!(inspected["submission"]["inspectable"], true);
}
#[tokio::test]
async fn r2_successor_fence_invalidates_selection() {
    let f = integration_fixture::setup_integration().await;
    let initial = f.store.inspect(TENANT, PROJECT, A, "a").await.unwrap();
    assert_eq!(initial["selected_current"], true);
    let s = &f.selection;
    integration_fixture::run(
        &f.reads,
        A,
        "drop-claim",
        "claim.release",
        json!({
            "session_id":s.session_id,"expected_session_version":"1","claim_id":s.claim_id,
            "expected_lease_version":s.lease_version,"expected_fence":s.fence
        }),
    )
    .await;
    let p = prepare(&f.reads, A, "a").await;
    let new_claim = integration_fixture::run(
        &f.reads,
        A,
        "retake",
        "claim.acquire",
        json!({
            "session_id":s.session_id,"expected_session_version":"1",
            "expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":360
        }),
    )
    .await;
    assert_ne!(new_claim["fence"], s.fence);
    let view = f.store.inspect(TENANT, PROJECT, A, "a").await.unwrap();
    assert_eq!(view["selected_current"], false);
    assert!(
        view["facts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|fact| fact["current"] == false)
    );
    let ff = facts(&f).await;
    eprintln!(
        "fence {} -> {} selected_current={} verified={} approved={}",
        s.fence,
        new_claim["fence"],
        view["selected_current"],
        ff["verified"]["status"],
        ff["approved"]["status"]
    );
    assert_ne!(ff["verified"]["status"], "satisfied");
    assert_ne!(ff["approved"]["status"], "satisfied");
}
#[tokio::test]
async fn r2_reselect_same_after_merge() {
    let f = integration_fixture::setup_integration().await;
    f.integrate().await;
    let mut s = f.selection.clone();
    s.request_id = "refresh-same".into();
    s.expected_selected_digest = Some(f.request.candidate_digest.clone());
    let response = f
        .store
        .select_candidate(TENANT, PROJECT, A, s)
        .await
        .unwrap();
    assert_eq!(response["data"]["selection_version"], "2");
    let view = f.store.inspect(TENANT, PROJECT, A, "a").await.unwrap();
    assert_eq!(view["selected_current"], true);
    let ff = facts(&f).await;
    eprintln!(
        "same digest selection={} current facts={} verified={} merged={}",
        view["selection_version"],
        view["facts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x["current"] == true)
            .count(),
        ff["verified"]["status"],
        ff["merged"]["status"]
    );
    assert_ne!(
        ff["merged"]["status"], "satisfied",
        "prior selection credited with current integration"
    );
}
