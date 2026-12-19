#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance_fixture;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use acceptance_fixture::SourceFixture;
use awr_team::delivery::{
    DeliveryRecord, FactProvenance, FactSource, VerificationOutcome as Outcome, VerificationRun,
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, INPUT, SUPERVISOR, run, setup_integration};
use serde_json::{Value, json};

async fn facts(f: &Fixture) -> Value {
    json!(
        DeliveryReleaseStore::from_config(f.config.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}
async fn report(f: &Fixture, k: &str, mut body: Value, with_execution: bool) -> String {
    body["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
    body["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    let mut req = json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"input_digest":INPUT,"payload":body});
    if with_execution {
        let id: String = f
            .admin
            .query_one(
                "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
                &[&f.request.evidence_id],
            )
            .await
            .unwrap()
            .get(0);
        req["execution_id"] = json!(id);
    }
    run(&f.reads, A, k, "evidence.submit", req).await["evidence_id"]
        .as_str()
        .unwrap()
        .into()
}
async fn counts(f: &Fixture) -> (i64, i64, i64) {
    let r=f.admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.delivery_sync_intents WHERE origin='domain_acceptance')",&[]).await.unwrap();
    (r.get(0), r.get(1), r.get(2))
}
async fn adapter(f: &Fixture, k: &str, check: &str, outcome: Outcome) {
    let item = VerificationRun {
        binding: f.selection.candidate.binding.clone(),
        check: check.into(),
        run_id: k.into(),
        result_artifact: (outcome == Outcome::Passed)
            .then(|| f.selection.candidate.manifest.entries[0].clone()),
        outcome,
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://{k}"),
            observed_at_unix_ms: None,
            recorded_at_unix_ms: 1,
        },
    };
    f.ingest_record(k, DeliveryRecord::Verification(item)).await;
}
async fn pending(outcome: Outcome, prior_failure: bool, name: &str) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    assert_eq!(facts(f).await["verified"]["status"], "satisfied");
    if prior_failure {
        adapter(f, "first-failure", name, Outcome::Failed).await;
        let before = facts(f).await;
        assert_eq!(before["verified"]["status"], "failed");
        assert_eq!(before["verified"]["failed_checks"], json!([name]));
        assert!(matches!(
            s.try_finalize("first-close").await,
            Err(PgError::EvidenceInvalid)
        ));
        assert_eq!(counts(f).await, (0, 0, 0));
    }
    adapter(f, "pending", name, outcome.clone()).await;
    let p = facts(f).await;
    let result = s.try_finalize("pending-close").await;
    let persisted = counts(f).await;
    let applied:i64=f.admin.query_one("SELECT count(*) FROM awr_team.delivery_inbox i JOIN awr_team.delivery_facts df ON df.inbox_id=i.id WHERE i.state='applied' AND df.envelope_json#>>'{record,kind}'='verification' AND df.envelope_json#>>'{record,check}'=$1",&[&name]).await.unwrap().get(0);
    eprintln!(
        "check={name} previous_failure={prior_failure} rerun={outcome:?} applied={applied} verified={} failed={} missing={} closable={} finalize={:?} (receipts,completed,sync)={persisted:?}",
        p["verified"]["status"],
        p["verified"]["failed_checks"],
        p["verified"]["missing_required_checks"],
        p["goal_closable"],
        result.as_ref().map(|_| "accepted")
    );
    assert!(
        matches!(result, Err(PgError::EvidenceInvalid)) && persisted == (0, 0, 0),
        "unfinished verification allowed finalization"
    );
    if prior_failure {
        assert_eq!(
            p["verified"]["status"], "failed",
            "the adapter failure was lost"
        );
        assert_eq!(p["verified"]["failed_checks"], json!([name]));
    } else {
        assert_eq!(p["verified"]["status"], "missing");
        assert_eq!(p["verified"]["missing_required_checks"], json!([name]));
    }
    adapter(f, "green", name, Outcome::Passed).await;
    assert_eq!(facts(f).await["verified"]["status"], "satisfied");
    s.try_finalize("green-close").await.unwrap();
    assert_eq!(counts(f).await.0, 1);
}
#[tokio::test]
async fn r6_pass_running_pass() {
    pending(Outcome::Running, false, "report").await;
}
#[tokio::test]
async fn r6_pass_unknown_pass() {
    pending(Outcome::Unknown, false, "report").await;
}
#[tokio::test]
async fn r6_adapter_failure_running_required() {
    pending(Outcome::Running, true, "report").await;
}
#[tokio::test]
async fn r6_adapter_failure_unknown_required() {
    pending(Outcome::Unknown, true, "report").await;
}
#[tokio::test]
async fn r6_adapter_failure_running_additional() {
    pending(Outcome::Running, true, "format").await;
}
#[tokio::test]
async fn r6_adapter_failure_unknown_additional() {
    pending(Outcome::Unknown, true, "format").await;
}
#[tokio::test]
async fn r6_adapter_explicit_recovery() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    adapter(f, "red", "format", Outcome::Failed).await;
    assert_eq!(facts(f).await["verified"]["status"], "failed");
    adapter(f, "green", "format", Outcome::Passed).await;
    assert_eq!(facts(f).await["verified"]["status"], "satisfied");
    s.try_finalize("close-verified").await.unwrap();
    assert_eq!(counts(f).await.0, 1);
}
#[tokio::test]
async fn r6_report_failure_then_adapter_unknown() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    report(f, "red", json!({"failed_checks":["format"]}), false).await;
    adapter(f, "not-done", "format", Outcome::Unknown).await;
    let v = facts(f).await;
    let fin = s.try_finalize("reject").await;
    eprintln!(
        "first=report then=adapter unknown verified={} final={:?} counts={:?}",
        v["verified"]["status"],
        fin.as_ref().map(|_| "accepted"),
        counts(f).await
    );
    assert_eq!(v["verified"]["status"], "failed");
    assert!(matches!(fin, Err(PgError::EvidenceInvalid)));
    s.assert_no_completion().await;
}
#[tokio::test]
async fn r6_structured_failure_is_not_a_passing_rerun() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    report(f, "failed", json!({"failed_checks":["report"]}), false).await;
    assert!(matches!(
        s.try_finalize("hold").await,
        Err(PgError::EvidenceInvalid)
    ));
    let id=report(f,"detail",json!({"passed":true,"check":"report","failed_checks":[{"check":"report","reason":"Mismatch"}]}),false).await;
    let p = facts(f).await;
    let run = p["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == id)
        .unwrap();
    let fin = s.try_finalize("close-after-detail").await;
    let persisted = counts(f).await;
    eprintln!(
        "previous=failed structured failed_checks run={} verified={} closable={} finalize={:?} (receipts,completed,sync)={persisted:?}",
        run["outcome"],
        p["verified"]["status"],
        p["goal_closable"],
        fin.as_ref().map(|_| "accepted")
    );
    assert!(
        fin.is_err() && persisted == (0, 0, 0) && p["verified"]["status"] == "failed",
        "a declared failure acted as a recovery"
    );
}
#[tokio::test]
async fn r6_structured_failure_admission() {
    let f = setup_integration().await;
    report(
        &f,
        "details",
        json!({"failed_checks":[{"check":"report","reason":"Mismatch"}]}),
        false,
    )
    .await;
    let p = facts(&f).await;
    let admit = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    eprintln!(
        "structured failed_checks only verified={} prepare={:?}",
        p["verified"]["status"],
        admit.as_ref().map(|_| "admitted")
    );
    assert!(matches!(admit, Err(PgError::EvidenceInvalid)) && p["verified"]["status"] == "failed");
}
#[tokio::test]
async fn r6_failure_strings_control() {
    let f = setup_integration().await;
    report(
        &f,
        "strings",
        json!({"passed":true,"check":"report","failed_checks":["report"]}),
        false,
    )
    .await;
    let p = facts(&f).await;
    let admit = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    assert!(matches!(admit, Err(PgError::EvidenceInvalid)) && p["verified"]["status"] == "failed");
}
#[tokio::test]
async fn r6_utf8_boundaries_and_full_names() {
    let f = setup_integration().await;
    let prefix = "a".repeat(252);
    let names = [
        format!("{prefix}😀"),
        format!("{prefix}😀α"),
        format!("{prefix}😀β"),
        format!("{}界界", "b".repeat(253)),
    ];
    for (i, n) in names.iter().enumerate() {
        let id = report(
            &f,
            &format!("utf-{i}"),
            json!({"check":n,"passed":false}),
            false,
        )
        .await;
        let v = facts(&f).await;
        let summary = v["verified"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["run_id"] == id)
            .unwrap();
        let s = summary["check"].as_str().unwrap();
        eprintln!(
            "input_bytes={} display_bytes={} suffix={}",
            n.len(),
            s.len(),
            s.ends_with("...")
        );
        if i == 0 {
            assert_eq!(s, n);
            assert_ne!(v["verified"]["runs_truncated"], true);
        } else {
            assert!(s.ends_with("..."));
            assert_eq!(s.len(), if i == 3 { 256 } else { 255 });
            assert_eq!(v["verified"]["runs_truncated"], true);
        }
        assert!(
            v["verified"]["failed_checks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|x| x.as_str().unwrap().len() <= 256)
        );
    }
    for (i, n) in names.iter().enumerate() {
        report(
            &f,
            &format!("pass-{i}"),
            json!({"check":n,"passed":true}),
            false,
        )
        .await;
        let p = facts(&f).await;
        assert_eq!(
            p["verified"]["status"],
            if i == 3 { "satisfied" } else { "failed" }
        );
        assert_eq!(
            p["verified"]["failed_checks"]
                .as_array()
                .map_or(0, Vec::len),
            3 - i
        );
    }
}
async fn missing(wide: bool) {
    let (_g, admin, db, reads) = setup().await;
    let mut c: awr_team::WorkContract =
        serde_json::from_value(prepare(&reads, A, "a").await["data"]["published_contract"].clone())
            .unwrap();
    c.verification_requirements = (0..96)
        .map(|i| {
            format!(
                "case-{i:02}-{}",
                if wide {
                    "界😀".repeat(41)
                } else {
                    "x".to_owned()
                }
            )
        })
        .collect();
    c.required_completion_stages = vec![awr_team::CompletionStage::Verified];
    c.validate().unwrap();
    let h = c.hash().unwrap();
    assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(c),&h]).await.unwrap(),1);
    let release =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));
    let p = release
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    let names = &p.verified.missing_required_checks;
    let bytes = serde_json::to_vec(names).unwrap().len();
    eprintln!(
        "missing required={} display={} bytes={bytes} longest={:?}",
        p.verified.required_checks.len(),
        names.len(),
        names.iter().map(String::len).max()
    );
    assert_eq!(p.verified.required_checks, c.verification_requirements);
    assert!(!p.goal_closable && json!(p.verified.status) == "missing");
    assert!(bytes <= 8192 && names.iter().all(|n| n.len() <= 256));
    if wide {
        assert!((28..=33).contains(&names.len()));
        assert!(names.iter().all(|n| n.ends_with("...")));
    } else {
        assert_eq!(names.len(), 64);
    }
}
#[tokio::test]
async fn r6_missing_count() {
    missing(false).await;
}
#[tokio::test]
async fn r6_missing_utf8_bytes() {
    missing(true).await;
}
#[tokio::test]
async fn r6_escaped_json_bytes_and_hidden_failures() {
    let f = setup_integration().await;
    let names: Vec<_> = (0..42)
        .map(|i| format!("fmt-{i:02}-{}", "\"".repeat(270)))
        .collect();
    for (i, name) in names.iter().enumerate() {
        report(
            &f,
            &format!("bad-{i}"),
            json!({"check":name,"passed":false}),
            false,
        )
        .await;
    }
    let p = facts(&f).await;
    let verified = &p["verified"];
    let bytes = |field: &str| serde_json::to_vec(&verified[field]).unwrap().len();
    let n = |field: &str| verified[field].as_array().unwrap().len();
    eprintln!(
        "runs={} bytes={} total={} failures={} bytes={}",
        n("runs"),
        bytes("runs"),
        verified["total_runs"],
        n("failed_checks"),
        bytes("failed_checks")
    );
    assert!(
        n("runs") < 32
            && bytes("runs") <= 16384
            && n("failed_checks") < 42
            && bytes("failed_checks") <= 8192
    );
    assert_eq!(verified["runs_truncated"], true);
    assert_eq!(verified["failed_checks_truncated"], true);
    assert_eq!(verified["total_runs"], 44);
    assert!(
        verified["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["outcome"] == "failed" && r["check"].as_str().unwrap().len() <= 256)
    );
    for (i, chunk) in names[..41].chunks(10).enumerate() {
        report(
            &f,
            &format!("ok-{i}"),
            json!({"verified_checks":chunk,"passed":true}),
            false,
        )
        .await;
    }
    let p = facts(&f).await;
    assert_eq!(p["verified"]["status"], "failed");
    assert!(
        p["verified"]["failed_checks"][0]
            .as_str()
            .unwrap()
            .starts_with("fmt-41-")
    );
    report(
        &f,
        "last-green",
        json!({"passed":true,"check":names[41]}),
        false,
    )
    .await;
    assert_eq!(facts(&f).await["verified"]["status"], "satisfied");
}
#[tokio::test]
async fn r6_many_required_failures_and_hidden_last() {
    let (_g, admin, db, reads) = setup().await;
    let mut c: awr_team::WorkContract =
        serde_json::from_value(prepare(&reads, A, "a").await["data"]["published_contract"].clone())
            .unwrap();
    c.verification_requirements = (0..90).map(|i| format!("group-{i:02}")).collect();
    c.required_completion_stages = vec![awr_team::CompletionStage::Verified];
    c.validate().unwrap();
    let h = c.hash().unwrap();
    assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(c),&h]).await.unwrap(),1);
    enable_writes(&admin).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));
    for i in 0..3 {
        let payload = match i {
            0 => json!({"failed_checks":c.verification_requirements}),
            1 => {
                json!({"passed":true,"verified_checks":c.verification_requirements[..89],"output_digest":INPUT})
            }
            _ => json!({"passed":true,"check":"group-89","output_digest":INPUT}),
        };
        run(&reads,A,&format!("large-{i}"),"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"payload":payload})).await;
        let p = store
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap();
        eprintln!(
            "iteration={i} failed_len={} truncated={} status={:?}",
            p.verified.failed_checks.len(),
            p.verified.failed_checks_truncated,
            p.verified.status
        );
        assert_eq!(p.verified.failed_checks.len(), [64, 1, 0][i]);
        assert_eq!(p.verified.failed_checks_truncated, i == 0);
        assert_eq!(p.goal_closable, i == 2);
    }
}
// Preserve the payload, digest, execution and artifact of actual reports. Only the
// synthetic identifiers and receipt timestamps vary for deterministic tie cases.
async fn tie(later_pass: bool) {
    let f = setup_integration().await;
    let green = report(
        &f,
        "tie-pass",
        json!({"check":"report","passed":true}),
        true,
    )
    .await;
    let red = report(&f, "tie-fail", json!({"failed_checks":["report"]}), true).await;
    assert_eq!(facts(&f).await["verified"]["status"], "failed");
    let ids = if later_pass {
        vec![green, red]
    } else {
        vec![red, green]
    };
    let inserted=f.admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,execution_id,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by,created_at)
       SELECT tenant_id,project_id,CASE WHEN id=$1 THEN 'tie-z' ELSE 'tie-a' END,work_id,execution_id,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by,statement_timestamp()
       FROM awr_team.evidence WHERE id=$1 OR id=$2 ORDER BY id ASC",&[&ids[0],&ids[1]]).await.unwrap();
    assert_eq!(inserted, 2);
    let timestamps:i64=f.admin.query_one("SELECT count(DISTINCT created_at) FROM awr_team.evidence WHERE id IN ('tie-a','tie-z')",&[]).await.unwrap().get(0);
    assert_eq!(timestamps, 1);
    let p = facts(&f).await;
    let out = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    eprintln!(
        "same time, larger record id passes={later_pass} status={} admitted={}",
        p["verified"]["status"],
        out.is_ok()
    );
    assert_eq!(
        p["verified"]["status"],
        if later_pass { "satisfied" } else { "failed" }
    );
    assert_eq!(out.is_ok(), later_pass);
}
#[tokio::test]
async fn r6_tie_larger_id_failed() {
    tie(false).await;
}
#[tokio::test]
async fn r6_tie_larger_id_passed() {
    tie(true).await;
}
#[tokio::test]
async fn r6_tie_generation_before_record_id() {
    let f = setup_integration().await;
    let red = report(&f, "red", json!({"failed_checks":["report"]}), true).await;
    let id = f.check("green-later", Outcome::Passed).await;
    let n=f.admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,execution_id,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by,created_at)
        SELECT e.tenant_id,e.project_id,'zz-tied-failure',e.work_id,e.execution_id,e.contract_hash,e.input_digest,e.execution_result_digest,e.evidence_kind,e.trust_basis,e.digest,e.payload_json,e.created_by,i.recorded_at
        FROM awr_team.evidence e CROSS JOIN awr_team.delivery_inbox i JOIN awr_team.delivery_facts f ON f.inbox_id=i.id WHERE e.id=$1 AND f.id=$2",&[&red,&id]).await.unwrap();
    assert_eq!(n, 1);
    let p = facts(&f).await;
    assert_eq!(p["verified"]["status"], "satisfied");
    assert!(
        p["verified"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == "zz-tied-failure")
    );
}
async fn clone_origin(f: &Fixture, id: &str, new_id: &str, keep: bool) {
    let n=f.admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,execution_id,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by)
    SELECT tenant_id,project_id,$2,work_id,CASE WHEN $3 THEN execution_id ELSE NULL END,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by FROM awr_team.evidence WHERE id=$1",&[&id,&new_id,&keep]).await.unwrap();
    assert_eq!(n, 1);
}
#[tokio::test]
async fn r6_origin_precedence_and_rotation() {
    let f = setup_integration().await;
    let event_only = report(
        &f,
        "current-event-only",
        json!({"check":"event","passed":true}),
        false,
    )
    .await;
    let both = report(
        &f,
        "current-exec",
        json!({"check":"execution","passed":true}),
        true,
    )
    .await;
    clone_origin(&f, &both, "exec-only", true).await;
    clone_origin(&f, &event_only, "no-origin", false).await;
    let p = facts(&f).await;
    let credited = |p: &Value, id: &str| {
        p["verified"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == id)
    };
    assert!(credited(&p, &event_only) && credited(&p, &both) && credited(&p, "exec-only"));
    assert!(!credited(&p, "no-origin"));
    assert_eq!(f.admin.execute("UPDATE awr_team.projects SET coordinator_epoch='r6-new' WHERE id=$1 AND tenant_id=$2",&[&PROJECT,&TENANT]).await.unwrap(),1);
    let after = facts(&f).await;
    eprintln!(
        "current event, execution, both credited; untagged excluded. After rotation status={} runs={}",
        after["verified"]["status"], after["verified"]["runs"]
    );
    assert_eq!(after["verified"]["status"], "stale");
    assert_eq!(after["verified"]["runs"], json!([]));
    assert_eq!(after["approved"]["status"], "invalidated");
}
#[tokio::test]
async fn r6_current_execution_precedes_an_old_event() {
    let f = setup_integration().await;
    let both = report(
        &f,
        "exec-and-event",
        json!({"passed":true,"check":"report"}),
        true,
    )
    .await;
    clone_origin(&f, &both, "exec-with-other-event", true).await;
    clone_origin(&f, &both, "other-event-alone", false).await;
    for (idx, eid) in ["exec-with-other-event", "other-event-alone"]
        .into_iter()
        .enumerate()
    {
        let event = format!("r6-old-event-{idx}");
        let n=f.admin.execute("WITH rev AS (UPDATE awr_team.projects SET project_revision=project_revision+1 WHERE id=$1 AND tenant_id=$2 RETURNING project_revision)
        INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json,workstream_id)
        SELECT tenant_id,project_id,$3,rev.project_revision,0,event_type,actor_id,work_id,payload_json||jsonb_build_object('evidence_id',$4::text,'coordinator_epoch','prior'),workstream_id FROM awr_team.events CROSS JOIN rev WHERE event_type='evidence.recorded' AND payload_json->>'evidence_id'=$5",&[&PROJECT,&TENANT,&event,&eid,&both]).await.unwrap();
        assert_eq!(n, 1);
    }
    let p = facts(&f).await;
    let ids: Vec<_> = p["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["run_id"].as_str())
        .collect();
    assert!(ids.contains(&"exec-with-other-event"));
    assert!(!ids.contains(&"other-event-alone"));
}

// A non-primary manifest attachment has no pinned artifact ID. The same
// bytes may be reported twice, once with an incorrect version and once correctly.
async fn repeated_attachment(correct_first: bool) {
    use awr_team::delivery::ArtifactEntry;
    use sha2::{Digest, Sha256};
    let f = setup_integration().await;
    let mut next = f.selection.clone();
    next.request_id = "r6-add-manifest-file".into();
    next.expected_selected_digest = Some(f.request.candidate_digest.clone());
    let note = "Release notes for this archive";
    let sha = format!("{:x}", Sha256::digest(note));
    next.candidate.manifest.entries.push(ArtifactEntry {
        artifact_id: "notes".into(),
        locator: "artifact:notes.txt".into(),
        byte_length: note.len().to_string(),
        sha256: sha.clone(),
    });
    next.candidate.binding.manifest_digest = next.candidate.manifest.digest().unwrap();
    next.candidate.binding.candidate_version = "2".into();
    let d = next.candidate.binding.digest().unwrap();
    let response = f
        .store
        .select_candidate(TENANT, PROJECT, A, next)
        .await
        .unwrap();
    assert_eq!(response["data"]["candidate_digest"], d);
    let exec: String = f
        .admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0);
    let mut primary = Value::Null;
    for (n, text) in [integration_fixture::CONTENT, note, note]
        .into_iter()
        .enumerate()
    {
        let version = if n == 0 || (n == 1) == correct_first {
            "2"
        } else {
            "1"
        };
        let payload = json!({"delivery_candidate_digest":d,"candidate_version":version,"passed":true,"check":"report","output_digest":format!("{:x}",Sha256::digest(text))});
        let e=run(&f.reads,A,&format!("files-{n}"),"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"input_digest":INPUT,"execution_id":exec,"artifact_text":text,"payload":payload})).await;
        if n == 0 {
            primary = e["evidence_id"].clone();
        }
    }
    let rows=f.admin.query("SELECT e.payload_json->>'candidate_version' FROM awr_team.artifacts a JOIN awr_team.evidence e ON e.artifact_id=a.id WHERE a.sha256=$1 AND e.status='active' AND e.revoked_at IS NULL ORDER BY a.id,e.id",&[&sha]).await.unwrap();
    let versions: Vec<_> = rows.iter().map(|r| r.get::<_, String>(0)).collect();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0], if correct_first { "2" } else { "1" });
    let p = prepare(&f.reads, A, "a").await;
    let opened=f.reads.commands().execute(TENANT,PROJECT,A,command(&p,"r6-review-two-files","review.open",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":primary}))).await;
    eprintln!(
        "selected version=2 identical non-primary files sorted by artifact id={versions:?}, verified={} review={:?}",
        facts(&f).await["verified"]["status"],
        opened.as_ref().map(|_| "opened")
    );
    assert!(
        opened.is_ok(),
        "a valid candidate-bound attachment was available"
    );
}
#[tokio::test]
async fn r6_attachment_corrected() {
    repeated_attachment(false).await;
}
#[tokio::test]
async fn r6_attachment_valid_first() {
    repeated_attachment(true).await;
}
#[tokio::test]
async fn r6_additional_adapter_rerun_at_admission() {
    let mut f = setup_integration().await;
    adapter(&f, "fmt-failed", "format", Outcome::Failed).await;
    f.request.request_id = "r6-first-attempt".into();
    let first = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    assert!(matches!(first, Err(PgError::EvidenceInvalid)));
    adapter(&f, "fmt-busy", "format", Outcome::Running).await;
    f.request.request_id = "r6-busy-attempt".into();
    let next = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    let n: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_integration_intents WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "format failed then running: first={:?} next={:?} persisted intents={n}",
        first.as_ref().map(|_| "admitted"),
        next.as_ref().map(|_| "admitted")
    );
    assert!(matches!(next, Err(PgError::EvidenceInvalid)) && n == 0);
}
#[tokio::test]
async fn r6_structured_failure_pinned_control() {
    let f = setup_integration().await;
    let exec: String = f
        .admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0);
    let e=run(&f.reads,A,"bad-pinned","evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"input_digest":INPUT,"execution_id":exec,"artifact_text":integration_fixture::CONTENT,"payload":{"delivery_candidate_digest":f.request.candidate_digest,"output_digest":f.selection.candidate.manifest.entries[0].sha256,"passed":true,"check":"report","failed_checks":[{"check":"report","reason":"Mismatch"}]}})).await;
    let p = prepare(&f.reads, A, "a").await;
    let opened=f.reads.commands().execute(TENANT,PROJECT,A,command(&p,"r6-open-rejected","review.open",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":e["evidence_id"]}))).await;
    eprintln!(
        "structured failed_checks primary evidence: review={:?}",
        opened.as_ref().map(|_| "opened")
    );
    assert!(opened.is_err());
}
