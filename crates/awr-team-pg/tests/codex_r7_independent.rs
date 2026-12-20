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
    ArtifactEntry, DELIVERY_PROTOCOL, DELIVERY_PROTOCOL_VERSION, DeliveryEnvelope, DeliveryRecord,
    FactProvenance, FactSource, VerificationOutcome as O, VerificationRun,
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{
    CONTENT, Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER, run, set, setup_integration,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

async fn projection(f: &Fixture) -> Value {
    json!(
        DeliveryReleaseStore::from_config(f.config.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}
async fn persisted(f: &Fixture) -> (i64, i64, i64) {
    let r=f.admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.delivery_sync_intents WHERE origin='domain_acceptance')",&[]).await.unwrap();
    (r.get(0), r.get(1), r.get(2))
}
async fn submit(f: &Fixture, key: &str, mut payload: Value) -> Value {
    payload["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
    payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    run(&f.reads,A,key,"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"dirty_tree":false,"payload":payload})).await
}
fn verification(f: &Fixture, key: &str, check: &str, outcome: O) -> DeliveryRecord {
    DeliveryRecord::Verification(VerificationRun {
        binding: f.selection.candidate.binding.clone(),
        check: check.to_owned(),
        run_id: key.to_owned(),
        result_artifact: (outcome == O::Passed)
            .then(|| f.selection.candidate.manifest.entries[0].clone()),
        outcome,
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://r7/{key}"),
            observed_at_unix_ms: Some(1),
            recorded_at_unix_ms: 1,
        },
    })
}
async fn reserve(f: &Fixture, k: &str) -> String {
    f.store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                request_id: format!("reserve-{k}"),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                connector_version: f.request.connector_version.clone(),
                candidate_digest: f.request.candidate_digest.clone(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap()["data"]["inspection_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn batch(
    f: &Fixture,
    inspection_id: String,
    key: &str,
    objs: Vec<DeliveryRecord>,
) -> IngestDeliveryFacts {
    IngestDeliveryFacts {
        request_id: format!("ingest-{key}"),
        event_id: key.into(),
        connector_id: "git".into(),
        read_set: f.set.clone(),
        inspection_id,
        records: objs
            .into_iter()
            .map(|record| DeliveryEnvelope {
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                record,
            })
            .collect(),
    }
}
async fn ingest(f: &Fixture, req: IngestDeliveryFacts) -> PgResult<Value> {
    f.store.ingest_facts(TENANT, PROJECT, WORKER, req).await
}
async fn admit(f: &Fixture, k: &str) -> PgResult<Value> {
    let mut req = f.request.clone();
    req.request_id = k.into();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
        .await
}
#[tokio::test]
async fn inbox_late_green_cannot_supersede_applied_red_and_pending() {
    let f = setup_integration().await;
    let delayed = batch(
        &f,
        reserve(&f, "delayed").await,
        "delayed",
        vec![verification(&f, "old-green", "extra", O::Passed)],
    );
    f.ingest_record("red", verification(&f, "red", "extra", O::Failed))
        .await;
    f.ingest_record("waiting", verification(&f, "waiting", "extra", O::Running))
        .await;
    let late = ingest(&f, delayed).await.unwrap();
    assert_eq!(late["data"]["observation_receipt"]["state"], "superseded");
    let v = projection(&f).await;
    assert_eq!(v["verified"]["failed_checks"], json!(["extra"]));
    assert!(
        !v["verified"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == "old-green")
    );
    assert!(matches!(
        admit(&f, "no").await,
        Err(PgError::EvidenceInvalid)
    ));
    f.ingest_record("resolved", verification(&f, "resolved", "extra", O::Passed))
        .await;
    admit(&f, "yes").await.unwrap();
}
#[tokio::test]
async fn inbox_late_red_cannot_poison_current_green() {
    let f = setup_integration().await;
    let held = batch(
        &f,
        reserve(&f, "earlier").await,
        "earlier",
        vec![verification(&f, "late-red", "report", O::Failed)],
    );
    f.check("latest-green", O::Passed).await;
    assert_eq!(
        ingest(&f, held).await.unwrap()["data"]["observation_receipt"]["state"],
        "superseded"
    );
    let v = projection(&f).await;
    assert_eq!(v["verified"]["status"], "satisfied");
    assert_eq!(v["verified"]["runs"].as_array().unwrap().len(), 3);
    admit(&f, "admission").await.unwrap();
}
#[tokio::test]
async fn inbox_exact_and_event_replay_then_conflict_are_atomic() {
    let f = setup_integration().await;
    let mut req = batch(
        &f,
        reserve(&f, "once").await,
        "once",
        vec![verification(&f, "red", "report", O::Failed)],
    );
    let original = ingest(&f, req.clone()).await.unwrap();
    assert_eq!(
        ingest(&f, req.clone()).await.unwrap()["data"],
        original["data"]
    );
    req.request_id = "replay-event".into();
    assert_eq!(
        ingest(&f, req.clone()).await.unwrap()["data"]["event_replayed"],
        true
    );
    req.request_id = "conflicting-event".into();
    req.records[0].record = verification(&f, "attempt", "report", O::Passed);
    assert!(matches!(
        ingest(&f, req).await,
        Err(PgError::IdempotencyConflict)
    ));
    let n:i64=f.admin.query_one("SELECT count(*) FROM awr_team.delivery_inbox i JOIN awr_team.delivery_facts f ON f.inbox_id=i.id WHERE i.event_id='once'",&[]).await.unwrap().get(0);
    assert_eq!(n, 1);
    assert_eq!(projection(&f).await["verified"]["status"], "failed");
}
#[tokio::test]
async fn inbox_rejected_duplicate_slot_and_wrong_binding_leave_no_rows() {
    let f = setup_integration().await;
    let id = reserve(&f, "rejected").await;
    let req = batch(
        &f,
        id.clone(),
        "dup",
        vec![
            verification(&f, "a", "report", O::Passed),
            verification(&f, "b", "report", O::Failed),
        ],
    );
    assert!(ingest(&f, req).await.is_err());
    let mut wrong = verification(&f, "wrong", "extra", O::Failed);
    let DeliveryRecord::Verification(r) = &mut wrong else {
        unreachable!()
    };
    r.binding.candidate_version = "77".into();
    assert!(matches!(
        ingest(
            &f,
            batch(
                &f,
                id,
                "wrong",
                vec![verification(&f, "valid", "report", O::Failed), wrong]
            )
        )
        .await,
        Err(PgError::BindingInvalid)
    ));
    let count: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_inbox WHERE event_id IN ('dup','wrong')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
    admit(&f, "unchanged").await.unwrap();
}
#[tokio::test]
async fn history_multiple_slots_diverge_then_converge() {
    let f = setup_integration().await;
    for (i, (a, b, want)) in [
        (O::Failed, O::Failed, json!(["report", "extra"])),
        (O::Running, O::Unknown, json!(["report", "extra"])),
        (O::Passed, O::Running, json!(["extra"])),
        (O::Unknown, O::Passed, Value::Null),
    ]
    .into_iter()
    .enumerate()
    {
        f.ingest_records(
            &format!("combo-{i}"),
            vec![
                verification(&f, &format!("r-{i}"), "report", a),
                verification(&f, &format!("e-{i}"), "extra", b),
            ],
        )
        .await;
        let p = projection(&f).await;
        assert_eq!(p["verified"]["failed_checks"], want);
        assert_eq!(
            p["verified"]["status"],
            if i == 3 { "missing" } else { "failed" }
        );
        assert!(matches!(
            admit(&f, &format!("refuse-{i}")).await,
            Err(PgError::EvidenceInvalid)
        ));
    }
    f.check("final-pass", O::Passed).await;
    admit(&f, "valid").await.unwrap();
}
#[tokio::test]
async fn failure_outlives_diagnostic_window_then_recovers() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    f.ingest_record("first", verification(f, "first", "extra", O::Failed))
        .await;
    for i in 0..36 {
        let k = format!("pending-{i}");
        f.ingest_record(
            &k,
            verification(
                f,
                &k,
                "extra",
                if i % 2 == 0 { O::Running } else { O::Unknown },
            ),
        )
        .await;
    }
    let v = projection(f).await;
    assert_eq!(v["verified"]["status"], "failed");
    assert_eq!(v["verified"]["runs_truncated"], true);
    assert_eq!(v["verified"]["runs"].as_array().unwrap().len(), 32);
    assert!(matches!(
        s.try_finalize("pending-close").await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(persisted(f).await, (0, 0, 0));
    f.ingest_record("last", verification(f, "last", "extra", O::Passed))
        .await;
    s.try_finalize("good-close").await.unwrap();
    assert_eq!(persisted(f).await.0, 1);
}
#[tokio::test]
async fn reselected_candidate_drops_prior_inspection_generation() {
    let mut f = setup_integration().await;
    f.check("stale-red", O::Failed).await;
    let mut next = f.selection.clone();
    next.request_id = "again".into();
    next.expected_selected_digest = Some(f.request.candidate_digest.clone());
    let v = f
        .store
        .select_candidate(TENANT, PROJECT, A, next)
        .await
        .unwrap();
    assert_eq!(v["data"]["selection_version"], "2");
    f.request.selection_version = "2".into();
    let p = projection(&f).await;
    assert!(
        !p["verified"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["source"] == "adapter_observation")
    );
    assert!(admit(&f, "stale-head").await.is_err());
    f.check("new-pass", O::Passed).await;
    admit(&f, "new-head").await.unwrap();
}

async fn shape_gate(key: &str, body: Value, want_failed: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    submit(f, "initial-red", json!({"failed_checks":["report"]})).await;
    assert!(matches!(
        s.try_finalize("before").await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(persisted(f).await, (0, 0, 0));
    let id = submit(f, key, body.clone()).await["evidence_id"].clone();
    let p = projection(f).await;
    let run = p["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["run_id"] == id)
        .unwrap();
    let result = s.try_finalize("after").await;
    let counts = persisted(f).await;
    eprintln!(
        "{key} {body} outcome={} verified={} failed={} finalize={:?} (receipts,completed,sync)={counts:?}",
        run["outcome"],
        p["verified"]["status"],
        p["verified"]["failed_checks"],
        result.as_ref().map(|_| "accepted")
    );
    if want_failed {
        assert!(
            p["verified"]["status"] == "failed"
                && run["outcome"] == "failed"
                && matches!(result, Err(PgError::EvidenceInvalid))
                && counts == (0, 0, 0),
            "failure treated as a recovery"
        );
        submit(
            f,
            "recovery",
            json!({"passed":true,"verified_checks":["report","lint","audit"]}),
        )
        .await;
        s.try_finalize("recovered").await.unwrap();
    } else {
        assert!(result.is_ok() && counts.0 == 1 && p["verified"]["status"] == "satisfied");
    }
}
#[tokio::test]
async fn mixed_name_id_duplicate_blank_and_explicit_pass() {
    shape_gate("mixed",json!({"passed":true,"check":"report","verified_checks":["report","audit"],"failed_checks":[""," report ",{"name":" lint "},{"check":"report"},{"id":"audit"}]}),true).await;
}
#[tokio::test]
async fn null_item_inside_failure_list() {
    shape_gate(
        "null-item",
        json!({"passed":true,"check":"report","failed_checks":[null]}),
        true,
    )
    .await;
}
#[tokio::test]
async fn nested_item_inside_failure_list() {
    shape_gate(
        "nested",
        json!({"passed":true,"check":"report","failed_checks":[[{"check":"report"}]]}),
        true,
    )
    .await;
}
#[tokio::test]
async fn blank_object_fields_and_no_overall_flag() {
    shape_gate(
        "blank-object",
        json!({"check":"report","failed_checks":[{"check":"  ","reason":"mismatch"}]}),
        true,
    )
    .await;
}
#[tokio::test]
async fn null_overall_flag_and_alias() {
    shape_gate(
        "alias",
        json!({"passed":null,"verified_checks":["report"],"failed_checks":[{"id":"report"}]}),
        true,
    )
    .await;
}
#[tokio::test]
async fn blank_strings_and_empty_list_are_not_failure() {
    shape_gate(
        "blank",
        json!({"passed":true,"check":"report","failed_checks":["  ","","\t"]}),
        false,
    )
    .await;
    shape_gate(
        "empty",
        json!({"passed":true,"check":"report","failed_checks":[]}),
        false,
    )
    .await;
}
#[tokio::test]
async fn singleton_object_cannot_turn_failure_into_green() {
    shape_gate("singleton-object",json!({"passed":true,"check":"report","failed_checks":{"check":"report","reason":"wrong total"}}),true).await;
}
#[tokio::test]
async fn singleton_string_cannot_turn_failure_into_green() {
    shape_gate(
        "singleton-string",
        json!({"passed":true,"check":"report","failed_checks":"report"}),
        true,
    )
    .await;
}
#[tokio::test]
async fn unknown_array_item_without_check_blocks_until_fresh_report() {
    let f = setup_integration().await;
    for (i, m) in [
        json!([false]),
        json!([{"reason":"mismatch"}]),
        json!([42]),
        json!([{"check": {"id":"report"}}]),
        json!(["lint", null]),
    ]
    .into_iter()
    .enumerate()
    {
        submit(
            &f,
            &format!("unknown-{i}"),
            json!({"passed":true,"verified_checks":["report"],"failed_checks":m}),
        )
        .await;
        let p = projection(&f).await;
        assert_eq!(p["verified"]["status"], "failed");
        assert!(matches!(
            admit(&f, &format!("denied-{i}")).await,
            Err(PgError::EvidenceInvalid)
        ));
        submit(
            &f,
            &format!("valid-{i}"),
            json!({"passed":true,"verified_checks":["report","lint"]}),
        )
        .await;
        assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
    }
    admit(&f, "recovered").await.unwrap();
}
#[tokio::test]
async fn marked_failure_across_admission_and_pinned_review() {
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
    for (i, m) in [
        json!(["report",{"name":"lint"}]),
        json!([null]),
        json!([["nested"]]),
        json!([{"check":"  "}]),
        json!([{"id":"report"}]),
    ]
    .into_iter()
    .enumerate()
    {
        let e=run(&f.reads,A,&format!("pin-{i}"),"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"execution_id":exec,"dirty_tree":false,"artifact_text":CONTENT,
            "payload":{"passed":true,"check":"report","failed_checks":m,"delivery_candidate_digest":f.request.candidate_digest,"output_digest":f.selection.candidate.manifest.entries[0].sha256}})).await;
        let p = prepare(&f.reads, A, "a").await;
        let open=f.reads.commands().execute(TENANT,PROJECT,A,command(&p,&format!("open-{i}"),"review.open",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":e["evidence_id"]}))).await;
        assert!(open.is_err());
        assert_eq!(projection(&f).await["verified"]["status"], "failed");
        assert!(matches!(
            admit(&f, &format!("hold-{i}")).await,
            Err(PgError::EvidenceInvalid)
        ));
    }
    submit(
        &f,
        "recover-all",
        json!({"passed":true,"verified_checks":["report","lint"]}),
    )
    .await;
    admit(&f, "after-recovery").await.unwrap();
}
async fn padded_slot(finalize: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    if finalize {
        f.integrate().await;
    }
    f.check("required-red", O::Failed).await;
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    f.ingest_record("padded", verification(f, "padded", " report ", O::Passed))
        .await;
    let rows=f.admin.query("SELECT f.envelope_json#>>'{record,data,check}',f.envelope_json#>>'{record,data,outcome}' FROM awr_team.delivery_fact_heads h JOIN awr_team.delivery_facts f ON f.id=h.fact_id WHERE f.envelope_json#>>'{record,kind}'='verification' ORDER BY 1",&[]).await.unwrap();
    let heads: Vec<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert!(heads.contains(&("report".into(), "failed".into())));
    assert!(heads.contains(&(" report ".into(), "passed".into())));
    let p = projection(f).await;
    let result = if finalize {
        s.try_finalize("padded-close").await
    } else {
        admit(f, "padded-prepare").await
    };
    eprintln!(
        "padded slot finalize={finalize} heads={heads:?} verified={} failed={} write={:?} counts={:?}",
        p["verified"]["status"],
        p["verified"]["failed_checks"],
        result.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert!(
        result.is_err() && persisted(f).await == (0, 0, 0),
        "different slot cleared an exact required failure"
    );
}
#[tokio::test]
async fn padded_slot_admission_control() {
    padded_slot(false).await
}
#[tokio::test]
async fn padded_slot_cannot_clear_exact_red_at_finalization() {
    padded_slot(true).await
}

const NOTES: &str = "Deployment notes for the verified build";
async fn attached(f: &Fixture, tag: &str, text: &str, extra: Value, exec: Option<&str>) -> Value {
    let mut body = json!({"output_digest":format!("{:x}",Sha256::digest(text)),"delivery_candidate_digest":f.request.candidate_digest,"passed":true});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"artifact_text":text,"input_digest":INPUT,"payload":body});
    if let Some(x) = exec {
        args["execution_id"] = json!(x);
    }
    run(&f.reads, A, tag, "evidence.submit", args).await
}
async fn revoke(f: &Fixture, id: &str) {
    f.admin
        .query_one(
            "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let out:String=f.admin.query_one("SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Superseded attachment')",&[&TENANT,&PROJECT,&id]).await.unwrap().get(0);
    assert_eq!(out, "revoked");
}
async fn original_attachment(f: &Fixture) -> (String, String, String) {
    let r = f
        .admin
        .query_one(
            "SELECT id,artifact_id,execution_id FROM awr_team.evidence WHERE output_digest=$1",
            &[&f.selection.candidate.manifest.entries[1].sha256],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2))
}
async fn chosen_notes(f: &Fixture) -> Option<String> {
    f.admin.query_opt("SELECT row->>'stored_artifact_id' FROM awr_team.delivery_integration_intents d CROSS JOIN LATERAL jsonb_array_elements(d.eligibility_json->'artifacts') row WHERE row->>'manifest_artifact_id'='notes'",&[]).await.unwrap().map(|r|r.get(0))
}
#[tokio::test]
async fn manifest_scan_skips_revoked_wrong_target_failed_and_bad_digest() {
    let s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &s.f;
    let (old, _, exec) = original_attachment(f).await;
    revoke(f, &old).await;
    f.check("fresh-check", O::Passed).await;
    attached(
        f,
        "wrong",
        NOTES,
        json!({"target":{"reference":"wrong"}}),
        Some(&exec),
    )
    .await;
    attached(
        f,
        "bad",
        NOTES,
        json!({"failed_checks":[{"check":"notes"}]}),
        Some(&exec),
    )
    .await;
    let bad = attached(f, "bad-hash", NOTES, json!({}), Some(&exec)).await;
    let n = f
        .admin
        .execute(
            "UPDATE awr_team.evidence SET digest=repeat('9',64) WHERE id=$1",
            &[&bad["evidence_id"].as_str().unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(n, 1);
    let before = admit(f, "only-invalid").await;
    assert!(matches!(before, Err(PgError::EvidenceInvalid)));
    assert!(chosen_notes(f).await.is_none());
    let good = attached(
        f,
        "fixed",
        NOTES,
        json!({"target_reference":"main"}),
        Some(&exec),
    )
    .await;
    attached(
        f,
        "wrong-later",
        NOTES,
        json!({"target_reference":"reject"}),
        Some(&exec),
    )
    .await;
    admit(f, "after-repair").await.unwrap();
    assert_eq!(chosen_notes(f).await.unwrap(), good["artifact_id"]);
}
#[tokio::test]
async fn manifest_scan_keeps_first_valid_and_pinned_primary() {
    let s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &s.f;
    let (_, original, exec) = original_attachment(f).await;
    let duplicate = attached(f, "also-valid", NOTES, json!({}), Some(&exec)).await;
    assert_ne!(duplicate["artifact_id"], original);
    let primary = attached(f, "duplicate-primary", CONTENT, json!({}), Some(&exec)).await;
    f.check("valid", O::Passed).await;
    admit(f, "use-original").await.unwrap();
    assert_eq!(chosen_notes(f).await, Some(original));
    let pinned: String = f
        .admin
        .query_one(
            "SELECT eligibility_json->>'artifact_id' FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(pinned, f.evidence["artifact_id"]);
    assert_ne!(pinned, primary["artifact_id"]);
}
#[tokio::test]
async fn manifest_no_valid_attachment_stops_finalization_after_integration() {
    let s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &s.f;
    let (id, _, exec) = original_attachment(f).await;
    f.integrate().await;
    revoke(f, &id).await;
    attached(
        f,
        "wrong-version",
        NOTES,
        json!({"candidate_version":"7"}),
        Some(&exec),
    )
    .await;
    attached(
        f,
        "no-pass",
        NOTES,
        json!({"failed_checks":[null]}),
        Some(&exec),
    )
    .await;
    assert!(matches!(
        s.try_finalize("no-valid").await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(persisted(f).await, (0, 0, 0));
    attached(f, "correct", NOTES, json!({}), Some(&exec)).await;
    s.try_finalize("now-valid").await.unwrap();
    assert_eq!(persisted(f).await.0, 1);
}
async fn renew_selection(f: &mut Fixture) {
    let old = &f.selection;
    run(&f.reads,A,"end-old","claim.release",json!({"session_id":"session-a","expected_session_version":"1","claim_id":old.claim_id,"expected_fence":old.fence,"expected_lease_version":old.lease_version})).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.projects SET coordinator_epoch='epoch-r7' WHERE tenant_id=$1 AND id=$2",&[&TENANT,&PROJECT]).await.unwrap(),1);
    let p = prepare(&f.reads, A, "a").await;
    let new=run(&f.reads,A,"take-new","claim.acquire",json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":3600})).await;
    f.set = set(&prepare(&f.reads, A, "a").await);
    let mut next = old.clone();
    next.request_id = "select-again".into();
    next.expected_selected_digest = Some(f.request.candidate_digest.clone());
    next.read_set = f.set.clone();
    next.claim_id = new["claim_id"].as_str().unwrap().into();
    next.fence = new["fence"].as_str().unwrap().into();
    next.lease_version = new["lease_version"].as_str().unwrap().into();
    let v = f
        .store
        .select_candidate(TENANT, PROJECT, A, next.clone())
        .await
        .unwrap();
    assert_eq!(v["data"]["selection_version"], "2");
    f.selection = next;
    f.request.selection_version = "2".into();
    f.request.read_set = f.set.clone();
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                request_id: "new-route".into(),
                read_set: f.set.clone(),
                expected_connector_version: "1".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "git".into(),
                    provider: "local_git".into(),
                    resource: f.selection.candidate.binding.target.resource.clone(),
                    principal_actor_id: "integrator".into(),
                    principal_client_id: "cli-worker".into(),
                    fact_source: FactSource::AdapterObservation,
                    enabled: true,
                    source_locator: None,
                },
            },
        )
        .await
        .unwrap();
    f.request.connector_version = "2".into();
}
async fn execute_again(f: &Fixture, result: &str) -> String {
    let c = &f.selection;
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","claim_id":c.claim_id,"expected_fence":c.fence,"expected_lease_version":c.lease_version,"expected_work_version":prepare(&f.reads,A,"a").await["data"]["runtime"]["work_version"],"input_digest":INPUT,"declared_scope":["src/api"]});
    let prepared = run(&f.reads, A, "r7-a", "execution.prepare", args.clone()).await;
    let x = prepared["execution_id"].as_str().unwrap();
    args.as_object_mut().unwrap().remove("input_digest");
    args.as_object_mut().unwrap().remove("declared_scope");
    args["expected_work_version"] =
        prepare(&f.reads, A, "a").await["data"]["runtime"]["work_version"].clone();
    args["execution_id"] = json!(x);
    args["expected_execution_version"] = prepared["execution_version"].clone();
    args["execution_mode"] = json!("caller_managed");
    let started = run(&f.reads, A, "r7-b", "execution.start", args).await;
    run(&f.reads,A,"r7-c","execution.report",json!({"session_id":"session-a","expected_session_version":"1","execution_id":x,"expected_execution_version":started["execution_version"],"outcome":"succeeded","output_digest":result,"observed_paths":["src/api/result.json"],"note":"Rebuilt package after rotation.","workspace_settlement":{"workspace_id":"synthetic-workspace-a","input_digest":INPUT,"environment_digest":"c".repeat(64),"claim_id":c.claim_id,"expected_fence":c.fence,"expected_lease_version":c.lease_version,"executor_stopped":true,"no_external_effects":true}})).await;
    x.to_owned()
}
async fn cross_epoch_attachment(replace: bool) {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let (_, old_id, _) = original_attachment(f).await;
    renew_selection(f).await;
    let fresh_exec = execute_again(f, &f.selection.candidate.manifest.entries[0].sha256).await;
    let fresh = if replace {
        Some(
            attached(f, "new-notes", NOTES, json!({}), Some(&fresh_exec)).await["artifact_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    } else {
        None
    };
    let primary = attached(
        f,
        "new-primary",
        CONTENT,
        json!({"check":"report","epoch_note":"second build"}),
        Some(&fresh_exec),
    )
    .await;
    let p = prepare(&f.reads, A, "a").await;
    let opened=f.reads.commands().execute(TENANT,PROJECT,A,command(&p,"new-review","review.open",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":primary["evidence_id"]}))).await;
    eprintln!(
        "rotated to {} reselected version {} replace={replace} review={:?}",
        f.set.coordinator_epoch,
        f.request.selection_version,
        opened.as_ref().map(|_| "opened")
    );
    if !replace && matches!(opened, Err(PgError::EvidenceInvalid | PgError::Protocol(_))) {
        return;
    }
    let round = opened.unwrap()["receipt"]["data"]["round_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dec=run(&f.reads,REVIEWER,"second-approval","review.decide",json!({"session_id":"session-reviewer","expected_session_version":"1","round_id":round,"decision":"approve","reason":"Reviewed the rebuilt package and supplied notes."})).await;
    f.request.evidence_id = primary["evidence_id"].as_str().unwrap().into();
    f.evidence = primary;
    f.request.review_round_id = round;
    f.request.review_decision_id = dec["decision_id"].as_str().unwrap().into();
    let green = batch(
        f,
        reserve(f, "green").await,
        "green",
        vec![verification(f, "after-rotation", "report", O::Passed)],
    );
    ingest(f, green).await.unwrap();
    let admission = admit(f, "prep-current").await;
    let chosen = chosen_notes(f).await;
    let epoch = if let Some(a) = &chosen {
        Some(f.admin.query_one("SELECT x.coordinator_epoch FROM awr_team.evidence e JOIN awr_team.executions x ON x.id=e.execution_id WHERE e.artifact_id=$1",&[a]).await.unwrap().get::<_,String>(0))
    } else {
        None
    };
    eprintln!(
        "old={old_id} current={fresh:?} chosen={chosen:?} chosen_epoch={epoch:?} project_epoch={} admission={:?}",
        f.set.coordinator_epoch,
        admission.as_ref().map(|_| "accepted")
    );
    if !replace && let Ok(ref prepared) = admission {
        let iid = prepared["data"]["integration_id"].as_str().unwrap();
        let leased = f.leased(iid).await;
        let dispatch = f
            .dispatched(iid, leased["lease_id"].as_str().unwrap())
            .await;
        assert!(dispatch.permit.is_some());
        let item = f.observation(iid, awr_team::delivery::IntegrationOutcome::Applied);
        let applied = ingest(
            f,
            batch(
                f,
                reserve(f, "r7-observation").await,
                "r7-observation",
                vec![item],
            ),
        )
        .await
        .unwrap();
        let fid = applied["data"]["observation_receipt"]["fact_ids"][0]
            .as_str()
            .unwrap();
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("r7-confirm", iid, fid),
            )
            .await
            .unwrap();
        let final_out = s.try_finalize("only-prior-notes").await;
        eprintln!(
            "old-only notes: dispatch permitted, integration confirmed, finalize={:?}, counts={:?}",
            final_out.as_ref().map(|_| "accepted"),
            persisted(&s.f).await
        );
    }
    if replace {
        assert!(admission.is_ok());
        assert_eq!(chosen, fresh, "prior-epoch row won over current upload");
    } else {
        assert!(
            admission.is_err() && chosen.is_none(),
            "only the prior-epoch attachment was available"
        );
    }
}
#[tokio::test]
async fn cross_epoch_only_old_attachment() {
    cross_epoch_attachment(false).await
}
#[tokio::test]
async fn cross_epoch_old_and_current_attachment() {
    cross_epoch_attachment(true).await
}

struct Legacy {
    _guard: std::sync::MutexGuard<'static, ()>,
    admin: tokio_postgres::Client,
    store: ReviewStore,
    facts: DeliveryReleaseStore,
    hash: String,
    output: String,
    selected: Option<String>,
}
impl Legacy {
    async fn new(selected: bool) -> Self {
        let (guard, admin, db, reads) = setup().await;
        enable_writes(&admin).await;
        admin.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES ('reader-tenant','r7-worker','system','R7 runner','active');
        UPDATE awr_team.project_memberships SET independent_review=true,role='developer' WHERE actor_id='reviewer';
        UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a';").await.unwrap();
        let cfg = common::with_app_role(&common::test_config(), &db);
        let mut c: awr_team::WorkContract = serde_json::from_value(
            prepare(&reads, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        c.completion_policy = "trusted_execution_and_review".into();
        c.required_completion_stages = vec![
            awr_team::CompletionStage::Verified,
            awr_team::CompletionStage::Approved,
        ];
        c.validate().unwrap();
        let hash = c.hash().unwrap();
        let output = format!("{:x}", Sha256::digest(CONTENT));
        assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(c),&hash]).await.unwrap(),1);
        let digest = if selected {
            let p = prepare(&reads, A, "a").await;
            let claim=run(&reads,A,"claim-r7","task.claim_available",json!({"session_id":"session-a","expected_session_version":"1","expected_responsibility_version":p["data"]["responsibility"]["version"],"expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":3600})).await;
            let rs = set(&prepare(&reads, A, "a").await);
            let m = awr_team::delivery::ArtifactManifest {
                entries: vec![ArtifactEntry {
                    artifact_id: "package".into(),
                    sha256: output.clone(),
                    byte_length: CONTENT.len().to_string(),
                    locator: "artifact:package".into(),
                }],
            };
            let cand=serde_json::from_value(json!({"binding":{"tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":rs.workstream_id,"work_id":"a","candidate_id":"r7-build","candidate_version":"1","contract_hash":hash,"manifest_digest":m.digest().unwrap(),"required_checks":["report"],"source_revision":{"resource":"fixture://r7","format":"git_sha256","value":"a".repeat(64)},"target":{"resource":"fixture://r7","reference":"main","precondition":{"kind":"missing"}}},"manifest":m})).unwrap();
            let resp = DeliverySyncStore::from_config(cfg.clone())
                .select_candidate(
                    TENANT,
                    PROJECT,
                    A,
                    SelectDeliveryCandidate {
                        request_id: "choose-r7".into(),
                        read_set: rs,
                        candidate: cand,
                        claim_id: claim["claim_id"].as_str().unwrap().into(),
                        fence: claim["fence"].as_str().unwrap().into(),
                        lease_version: claim["lease_version"].as_str().unwrap().into(),
                        session_id: "session-a".into(),
                        expected_selected_digest: None,
                    },
                )
                .await
                .unwrap();
            Some(
                resp["data"]["candidate_digest"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        } else {
            None
        };
        admin
            .batch_execute("UPDATE awr_team.workstream_modes SET enabled=false")
            .await
            .unwrap();
        Self {
            _guard: guard,
            admin,
            store: ReviewStore::from_config(cfg.clone()),
            facts: DeliveryReleaseStore::from_config(cfg),
            hash,
            output,
            selected: digest,
        }
    }
    async fn execution(&self, id: &str, ep: Option<&str>, fence: i64, out: &str) {
        self.admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,effect_key,fencing_class,declared_scope_json,scope_id,result_digest,coordinator_epoch)
        VALUES($1,$2,$3,'a',$4,$5,$6,'r7-worker','succeeded',$3,'hard_fence','[]','main',$7,$8)",&[&TENANT,&PROJECT,&id,&fence,&self.hash,&INPUT,&out,&ep]).await.unwrap();
    }
    fn payload(&self, mut extra: Value) -> Value {
        if let Some(d) = &self.selected {
            extra["delivery_candidate_digest"] = json!(d);
        }
        extra["output_digest"] = json!(self.output);
        extra
    }
    async fn evidence(&self, x: Option<&str>, extra: Value) -> String {
        self.store
            .record_evidence(
                TENANT,
                PROJECT,
                "r7-worker",
                "a",
                &self.hash,
                None,
                &self.payload(extra),
                Some(CONTENT.as_bytes()),
                Some(INPUT),
                false,
                x,
            )
            .await
            .unwrap()
            .id
    }
    async fn reviewed(&self, id: &str) {
        let round = self
            .store
            .open_review(TENANT, PROJECT, "agent", "a", id)
            .await
            .unwrap();
        self.store
            .decide_review(
                TENANT,
                PROJECT,
                "reviewer",
                &round.id,
                "approve",
                "Reviewed the submitted build and its checks.",
            )
            .await
            .unwrap();
    }
    async fn historical_approved(&self, id: &str) {
        assert!(matches!(
            self.store
                .open_review(TENANT, PROJECT, "agent", "a", id)
                .await,
            Err(PgError::EvidenceInvalid)
        ));
        self.admin
            .execute(
                "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                 SELECT tenant_id, $2, id, COALESCE(NULLIF(trim(display_name),''), id), 'active'
                 FROM awr_team.actors WHERE tenant_id=$1 AND id='reviewer'
                 ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        self.admin
            .execute(
                "INSERT INTO awr_team.review_rounds(
                     tenant_id, project_id, id, work_id, round_index, bundle_hash,
                     contract_hash, author_actor_id, state, evidence_id)
                 SELECT e.tenant_id, e.project_id, 'hist-' || e.id, e.work_id,
                        (SELECT COALESCE(max(round_index),0)+1 FROM awr_team.review_rounds
                         WHERE tenant_id=e.tenant_id AND project_id=e.project_id AND work_id=e.work_id),
                        e.digest, e.contract_hash, 'agent', 'approved', e.id
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &id],
            )
            .await
            .unwrap();
        self.admin
            .execute(
                "INSERT INTO awr_team.review_decisions(
                     tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                     reviewer_actor_id, decision, reason, reviewer_person_id,
                     independence_kind, approval_basis)
                 SELECT e.tenant_id, e.project_id, 'hist-dec-' || e.id, 'hist-' || e.id, e.work_id,
                        e.digest, 'reviewer', 'approve', 'Reviewed the submitted build and its checks.',
                        'reviewer', 'team_independent', 'human_independent_review'
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &id],
            )
            .await
            .unwrap();
    }
    async fn inspect(&self) -> Value {
        json!(
            self.facts
                .five_fact_projection(TENANT, PROJECT, "a")
                .await
                .unwrap()
        )
    }
    async fn close(&self, id: &str, key: &str) -> (bool, (i64, i64, i64)) {
        let v = self.inspect().await;
        let end = self
            .store
            .complete(
                TENANT,
                PROJECT,
                "reviewer",
                "r7-client",
                key,
                "a",
                "main",
                id,
                None,
                true,
            )
            .await;
        let r=self.admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.completion_evidence WHERE evidence_id=$1)",&[&id]).await.unwrap();
        let counts = (r.get(0), r.get(1), r.get(2));
        eprintln!(
            "{key} selected={} verified={} approved={} goal_closable={} complete={:?} (receipts,completed,mappings)={counts:?}",
            self.selected.is_some(),
            v["verified"]["status"],
            v["approved"]["status"],
            v["goal_closable"],
            end.as_ref().map(|_| "accepted")
        );
        assert_eq!(counts, if end.is_ok() { (1, 1, 1) } else { (0, 0, 0) });
        (end.is_ok(), counts)
    }
    // Model historical evidence at import time, including pre-epoch events and absent event history.
    async fn imported(&self, x: Option<&str>, event: &str) -> String {
        let p = self.payload(json!({"passed":true,"check":"report"}));
        let canonical=awr_team::canonical_json(&json!({"work_id":"a","contract_hash":self.hash,"input_digest":INPUT,"output_digest":self.output,"execution_result_digest":self.output,"payload":p})).unwrap();
        let digest = format!("{:x}", Sha256::digest(canonical));
        self.admin.execute("INSERT INTO awr_team.artifacts(tenant_id,project_id,id,object_key,sha256,byte_length,media_type,state,created_by,content) VALUES($1,$2,'r7-art','r7/item',$3,$4,'text/plain','finalized','r7-worker',$5)",&[&TENANT,&PROJECT,&self.output,&(CONTENT.len() as i64),&CONTENT.as_bytes()]).await.unwrap();
        self.admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,execution_id,artifact_id,contract_hash,input_digest,output_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by) VALUES($1,$2,'r7-ev','a',$3,'r7-art',$4,$5,$6,$6,'report','trusted_executor',$7,$8,'r7-worker')",&[&TENANT,&PROJECT,&x,&self.hash,&INPUT,&self.output,&digest,&p]).await.unwrap();
        if event != "absent" {
            let mut ev =
                json!({"evidence_id":"r7-ev","digest":digest,"trust_basis":"trusted_executor"});
            if event != "untagged" {
                ev["coordinator_epoch"] = json!(event);
            }
            self.admin.execute("WITH bump AS (UPDATE awr_team.projects SET project_revision=project_revision+1 WHERE tenant_id=$1 AND id=$2 RETURNING project_revision)
            INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json)
            SELECT $1,$2,'r7-origin',project_revision,0,'evidence.recorded','r7-worker','a',$3 FROM bump",&[&TENANT,&PROJECT,&ev]).await.unwrap();
        }
        "r7-ev".into()
    }
}
async fn epoch_matrix(selected: bool) {
    let mut disagreements = vec![];
    for x in ["epoch-a", "prior", "untagged", "absent"] {
        for event in ["epoch-a", "prior", "untagged", "absent"] {
            let l = Legacy::new(selected).await;
            let exec = (x != "absent").then_some("job");
            if let Some(id) = exec {
                l.execution(id, (x != "untagged").then_some(x), 1, &l.output)
                    .await;
            }
            let id = l.imported(exec, event).await;
            let selected_stale_admission = selected
                && (if exec.is_some() {
                    x != "epoch-a"
                } else {
                    event != "epoch-a"
                });
            if selected_stale_admission {
                l.historical_approved(&id).await;
            } else {
                l.reviewed(&id).await;
            }
            let v = l.inspect().await;
            let origin = match x {
                "epoch-a" | "prior" => x,
                _ => event,
            };
            let should_credit =
                origin == "epoch-a" || (!selected && matches!(origin, "untagged" | "absent"));
            assert_eq!(
                v["verified"]["status"] == "satisfied",
                should_credit,
                "{x}/{event}"
            );
            let (accepted, _) = l
                .close(&id, &format!("matrix-exec-{x}-event-{event}"))
                .await;
            let should_accept = exec.is_some()
                && if selected {
                    x == "epoch-a"
                } else {
                    should_credit
                };
            if accepted != should_accept {
                disagreements.push((x, event, accepted));
            }
        }
    }
    assert!(
        disagreements.is_empty(),
        "stale execution or stale event produced fresh receipt: {disagreements:?}"
    );
}
#[tokio::test]
async fn selected_epoch_matrix_16() {
    epoch_matrix(true).await
}
#[tokio::test]
async fn unselected_epoch_matrix_16() {
    epoch_matrix(false).await
}
#[tokio::test]
async fn unselected_failed_then_rotate_without_any_new_evidence() {
    let l = Legacy::new(false).await;
    l.execution("job", Some("epoch-a"), 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"check":"report","passed":true}))
        .await;
    l.reviewed(&id).await;
    l.evidence(
        Some("job"),
        json!({"failed_checks":[{"check":"report","reason":"mismatch"}]}),
    )
    .await;
    assert_eq!(l.inspect().await["verified"]["status"], "failed");
    assert_eq!(l.close(&id, "before-rotate").await.0, false);
    l.admin
        .batch_execute("UPDATE awr_team.projects SET coordinator_epoch='epoch-b'")
        .await
        .unwrap();
    let p = l.inspect().await;
    assert_eq!(p["verified"]["status"], "stale");
    assert_eq!(p["goal_closable"], false);
    assert!(
        !l.close(&id, "after-rotate").await.0,
        "epoch rotation released rejected evidence without a new run"
    );
}
#[tokio::test]
async fn selected_newer_different_result_cannot_resurrect_failed_old_result() {
    let l = Legacy::new(true).await;
    l.execution("job", Some("epoch-a"), 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"check":"report","passed":true}))
        .await;
    l.reviewed(&id).await;
    l.evidence(Some("job"), json!({"check":"report","passed":false}))
        .await;
    assert!(!l.close(&id, "before-different-job").await.0);
    l.execution("other", Some("epoch-a"), 1, &"b".repeat(64))
        .await;
    let p = l.inspect().await;
    assert_eq!(p["goal_closable"], false);
    assert_ne!(p["verified"]["status"], "satisfied");
    assert!(
        !l.close(&id, "after-different-job").await.0,
        "a different output re-enabled a rejected receipt"
    );
}
#[tokio::test]
async fn selected_current_untagged_execution_and_fresh_event() {
    let l = Legacy::new(true).await;
    l.execution("job", None, 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"check":"report","passed":true}))
        .await;
    l.historical_approved(&id).await;
    let p = l.inspect().await;
    let (allowed, _) = l.close(&id, "fresh-event-untagged-exec").await;
    assert!(!allowed);
    assert_ne!(
        p["goal_closable"], true,
        "fresh evidence event credited an execution with no origin that completion refuses"
    );
}
#[tokio::test]
async fn selected_fence_drift_and_wrong_target_fail_closed() {
    for drift in [true, false] {
        let l = Legacy::new(true).await;
        l.execution("job", Some("epoch-a"), 1, &l.output).await;
        let mut v = json!({"check":"report","passed":true});
        if !drift {
            v["target_reference"] = json!("other");
        }
        let id = l.evidence(Some("job"), v).await;
        if drift {
            l.reviewed(&id).await;
        } else {
            l.historical_approved(&id).await;
        }
        if drift {
            assert!(l.inspect().await["goal_closable"] == true);
            l.admin
                .batch_execute(
                    "UPDATE awr_team.work_runtime SET last_fence=last_fence+1 WHERE work_id='a'",
                )
                .await
                .unwrap();
        }
        assert_eq!(l.inspect().await["approved"]["status"], "invalidated");
        assert!(
            !l.close(&id, if drift { "stale-fence" } else { "wrong-target" })
                .await
                .0
        );
    }
}
#[tokio::test]
async fn current_legacy_distinct_structured_failure_and_control_recovery() {
    let l = Legacy::new(true).await;
    l.execution("job", Some("epoch-a"), 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"check":"report","passed":true}))
        .await;
    l.reviewed(&id).await;
    for (idx, shape) in [
        json!([{"check":"report"}]),
        json!([null]),
        json!([["report"]]),
        json!(["report",{"name":"lint"}]),
    ]
    .into_iter()
    .enumerate()
    {
        l.evidence(
            Some("job"),
            json!({"passed":true,"check":"report","failed_checks":shape}),
        )
        .await;
        assert_eq!(l.inspect().await["verified"]["status"], "failed");
        assert!(!l.close(&id, &format!("bad-list-{idx}")).await.0);
        l.evidence(
            Some("job"),
            json!({"passed":true,"verified_checks":["report","lint"]}),
        )
        .await;
        assert_eq!(l.inspect().await["verified"]["status"], "satisfied");
    }
    assert!(l.close(&id, "recovery").await.0);
}

#[tokio::test]
async fn typed_negative_report_bound_to_exact_candidate_without_optional_output() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    let d = &f.request.candidate_digest;
    let ev=run(&f.reads,A,"negative","delivery.evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"input_digest":INPUT,
        "delivery_payload":{"delivery_candidate_digest":d,"passed":false,"check":"report","failed_checks":[{"check":"report","reason":"assertion mismatch"}]}})).await;
    let r=f.admin.query_one("SELECT e.status,e.payload_json->>'delivery_candidate_digest',v.payload_json->>'coordinator_epoch' FROM awr_team.evidence e JOIN awr_team.events v ON v.payload_json->>'evidence_id'=e.id AND v.event_type='evidence.recorded' WHERE e.id=$1",&[&ev["evidence_id"].as_str().unwrap()]).await.unwrap();
    assert_eq!(r.get::<_, String>(0), "active");
    assert_eq!(r.get::<_, String>(1), *d);
    assert_eq!(r.get::<_, String>(2), f.set.coordinator_epoch);
    let p = projection(f).await;
    let shown = p["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["run_id"] == ev["evidence_id"]);
    let result = s.try_finalize("typed-failed").await;
    eprintln!(
        "exact digest, active, current event, passed=false, no optional output: counted={shown} verified={} finalize={:?} counts={:?}",
        p["verified"]["status"],
        result.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert!(
        result.is_err() && p["verified"]["status"] == "failed" && persisted(f).await == (0, 0, 0)
    );
}
#[tokio::test]
async fn typed_singleton_declared_failure_cannot_be_approved() {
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
    let v=run(&f.reads,A,"bad-typed","delivery.evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"input_digest":INPUT,"execution_id":exec,"artifact_text":CONTENT,
        "delivery_payload":{"delivery_candidate_digest":f.request.candidate_digest,"output_digest":f.selection.candidate.manifest.entries[0].sha256,"passed":true,"check":"report","failed_checks":{"check":"report","reason":"mismatch"}}})).await;
    let p = prepare(&f.reads, A, "a").await;
    let opened=f.reads.commands().execute(TENANT,PROJECT,A,command(&p,"typed-open","review.open",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":v["evidence_id"]}))).await;
    eprintln!(
        "typed singleton: verified={} review={:?}",
        projection(&f).await["verified"]["status"],
        opened.as_ref().map(|_| "opened")
    );
    assert!(opened.is_err());
}
#[tokio::test]
async fn old_review_with_new_current_pass_cannot_make_goal_closable() {
    let l = Legacy::new(true).await;
    l.execution("old", Some("prior"), 1, &l.output).await;
    let old = l.imported(Some("old"), "prior").await;
    l.historical_approved(&old).await;
    l.execution("fresh", Some("epoch-a"), 2, &l.output).await;
    l.evidence(
        Some("fresh"),
        json!({"passed":true,"check":"report","note":"new run, no new review"}),
    )
    .await;
    let v = l.inspect().await;
    assert_eq!(v["verified"]["status"], "satisfied");
    assert!(!l.close(&old, "old-review-new-run").await.0);
    assert_ne!(
        v["goal_closable"], true,
        "only an old-epoch review exists and its evidence is ineligible for completion"
    );
}
#[tokio::test]
async fn legacy_candidate_requires_verified_check_when_only_other_check_passed() {
    let l = Legacy::new(true).await;
    l.execution("job", Some("epoch-a"), 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"check":"lint","passed":true}))
        .await;
    l.reviewed(&id).await;
    let p = l.inspect().await;
    assert_eq!(p["verified"]["status"], "missing");
    assert_eq!(p["verified"]["missing_required_checks"], json!(["report"]));
    assert_eq!(p["goal_closable"], false);
    // Per contract.rs:416-419, required_completion_stages governs goal closure;
    // a never-observed check keeps goal_closable=false while legacy completion
    // only rejects failures and pending required reruns.
    let (accepted, counts) = l.close(&id, "only-lint").await;
    assert!(accepted && counts == (1, 1, 1));
    assert_eq!(l.inspect().await["goal_closable"], false);
}
#[tokio::test]
async fn current_legacy_revoked_only_recovery_reinstates_red() {
    let l = Legacy::new(true).await;
    l.execution("job", Some("epoch-a"), 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"check":"report","passed":true}))
        .await;
    l.reviewed(&id).await;
    l.evidence(Some("job"), json!({"failed_checks":[{"name":"report"}]}))
        .await;
    let green = l
        .evidence(
            Some("job"),
            json!({"passed":true,"check":"report","run":"recovered"}),
        )
        .await;
    assert_eq!(l.inspect().await["verified"]["status"], "satisfied");
    l.admin
        .query_one(
            "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    l.admin.query_one("SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Revoked rerun')",&[&TENANT,&PROJECT,&green]).await.unwrap();
    assert_eq!(l.inspect().await["verified"]["status"], "failed");
    assert!(!l.close(&id, "revoked-recovery").await.0);
}

async fn observed_clock(skew: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    f.check("green-before", O::Passed).await;
    let red = f.check("red-latest", O::Failed).await;
    let before = projection(f).await;
    assert_eq!(before["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("before-clock").await,
        Err(PgError::EvidenceInvalid)
    ));
    // Only vary server receipt timestamps in this isolated fixture. The two
    // applied generations, exact check, selection, connector and actual head stay fixed.
    let us = if skew { 1_i64 } else { 0_i64 };
    let n=f.admin.execute("UPDATE awr_team.delivery_inbox red SET recorded_at=green.recorded_at-($1::bigint*interval '1 microsecond') FROM awr_team.delivery_inbox green WHERE green.event_id='green-before' AND red.event_id='red-latest'",&[&us]).await.unwrap();
    assert_eq!(n, 1);
    let rows=f.admin.query("SELECT i.event_id,x.generation,(extract(epoch from i.recorded_at)*1000000)::bigint,h.fact_id FROM awr_team.delivery_inbox i JOIN awr_team.delivery_inspections x ON i.inspection_id=x.id JOIN awr_team.delivery_facts df ON df.inbox_id=i.id LEFT JOIN awr_team.delivery_fact_heads h ON df.id=h.fact_id WHERE i.event_id IN ('green-before','red-latest') AND i.state='applied' ORDER BY x.generation",&[]).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].get::<_, String>(3), red);
    let obs: Vec<(String, i64, i64)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let v = projection(f).await;
    let result = s.try_finalize("after-clock").await;
    eprintln!(
        "receipt clock: observations={obs:?} head=red-latest verified={} finalize={:?} counts={:?}",
        v["verified"]["status"],
        result.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert!(
        result.is_err() && v["verified"]["status"] == "failed" && persisted(f).await == (0, 0, 0),
        "older green generation overrode a newer failed head"
    );
}
#[tokio::test]
async fn tied_inbox_clock_uses_generation() {
    observed_clock(false).await
}
#[tokio::test]
async fn earlier_generation_cannot_revive_after_receipt_clock_step() {
    observed_clock(true).await
}

#[tokio::test]
async fn reconfigured_connector_history_not_current() {
    let mut f = setup_integration().await;
    f.ingest_record("red", verification(&f, "red", "format", O::Failed))
        .await;
    f.ingest_record("busy", verification(&f, "busy", "format", O::Running))
        .await;
    assert_eq!(projection(&f).await["verified"]["status"], "failed");
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                request_id: "new-connector-version".into(),
                read_set: f.set.clone(),
                expected_connector_version: "1".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "git".into(),
                    provider: "reference".into(),
                    resource: f.selection.candidate.binding.target.resource.clone(),
                    principal_actor_id: "integrator".into(),
                    principal_client_id: "cli-worker".into(),
                    fact_source: FactSource::AdapterObservation,
                    enabled: true,
                    source_locator: None,
                },
            },
        )
        .await
        .unwrap();
    f.request.connector_version = "2".into();
    assert!(admit(&f, "needs-v2").await.is_err());
    let req = batch(
        &f,
        reserve(&f, "current").await,
        "current",
        vec![verification(&f, "current", "report", O::Passed)],
    );
    ingest(&f, req).await.unwrap();
    let p = projection(&f).await;
    assert_eq!(p["verified"]["status"], "satisfied");
    assert!(
        p["verified"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| !matches!(v["run_id"].as_str(), Some("red" | "busy" | "initial-check")))
    );
    admit(&f, "v2-only").await.unwrap();
}
#[tokio::test]
async fn absent_or_null_failure_list_with_explicit_clean_pass() {
    shape_gate(
        "null-field",
        json!({"passed":true,"check":"report","failed_checks":null}),
        false,
    )
    .await;
    shape_gate(
        "omitted-field",
        json!({"passed":true,"check":"report"}),
        false,
    )
    .await;
}

#[tokio::test]
async fn different_result_via_commands_does_not_erase_failure_on_reviewed_build() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    submit(f,"red-on-reviewed-build",json!({"passed":false,"check":"report","failed_checks":[{"check":"report","reason":"mismatch"}]})).await;
    let b = projection(f).await;
    assert_eq!(b["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("blocked-for-red").await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(persisted(f).await, (0, 0, 0));
    let other = format!("{:x}", Sha256::digest("Different unreviewed build"));
    let new = execute_again(f, &other).await;
    let p = projection(f).await;
    assert_eq!(p["implemented"]["execution_id"], new);
    assert_eq!(p["implemented"]["artifact_digest"], other);
    let end = s.try_finalize("same-original-report").await;
    eprintln!(
        "current and original result differ, unchanged selection: verified {} -> {} goal_closable={} finalize={:?} counts={:?}",
        b["verified"]["status"],
        p["verified"]["status"],
        p["goal_closable"],
        end.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert!(
        end.is_err() && persisted(f).await == (0, 0, 0),
        "second successful execution without a verification rerun released the original failed candidate"
    );
}
#[tokio::test]
async fn typed_negative_report_matching_output_control() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    run(&f.reads,A,"negative-with-output","delivery.evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"input_digest":INPUT,
        "delivery_payload":{"delivery_candidate_digest":f.request.candidate_digest,"output_digest":f.selection.candidate.manifest.entries[0].sha256,"passed":false,"check":"report","failed_checks":[{"check":"report","reason":"assertion mismatch"}]}})).await;
    let v = projection(f).await;
    let end = s.try_finalize("typed-control").await;
    eprintln!(
        "same negative report with explicit output: verified={} finalize={:?} counts={:?}",
        v["verified"]["status"],
        end.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert!(
        matches!(end, Err(PgError::EvidenceInvalid))
            && v["verified"]["status"] == "failed"
            && persisted(f).await == (0, 0, 0)
    );
}
