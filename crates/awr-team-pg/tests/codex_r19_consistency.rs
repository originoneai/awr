//! Round 19 consistency tests for persisted records, transitions, and current views.
//! Only the repository's general test infrastructure and fixture builders are shared.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/delivery_acceptance.rs"]
mod source_fixture;
use awr_team::delivery::*;
use awr_team::request_hash;
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER, run};
use serde_json::{Value, json};
use source_fixture::SourceFixture;
use tokio_postgres::Client;

const RUN_ID: &str = "package-check-19";
const LIMIT: i64 = 999_999_999_999_999_999;
const SUMMARY: [&str; 5] = [
    "work.prepare",
    "work.observe",
    "work.snapshot",
    "work.inbox",
    "delivery.neutral.inspect",
];
fn string(v: &Value) -> String {
    v.as_str().expect("expected a string").to_owned()
}
fn outcome<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("{e:?}"),
    }
}
fn has(v: &Value, key: &str, expected: &Value) -> bool {
    if v.get(key) == Some(expected) {
        return true;
    }
    match v {
        Value::Array(a) => a.iter().any(|item| has(item, key, expected)),
        Value::Object(m) => m.values().any(|item| has(item, key, expected)),
        _ => false,
    }
}
async fn change(db: &Client, stmt: &str) {
    assert_eq!(
        db.execute(stmt, &[]).await.unwrap(),
        1,
        "expected exactly one row for {stmt}"
    );
}
async fn data(db: &Client, sql: &str) -> Value {
    db.query_one(sql, &[]).await.unwrap().get(0)
}
async fn source() -> SourceFixture {
    let s = SourceFixture::new(false).await;
    s.f.check(RUN_ID, VerificationOutcome::Passed).await;
    s
}
async fn view(f: &Fixture, op: &str, id: &str) -> PgResult<Value> {
    let mut q = query(op);
    if op != "work.inbox" {
        q.work_id = Some("a".into())
    }
    if op == "delivery.integration.inspect" {
        q.request_id = Some(id.into())
    }
    if op == "review.inspect" {
        q.review_round_id = Some(f.request.review_round_id.clone())
    }
    let actor = if op == "review.inspect" {
        REVIEWER
    } else {
        SUPERVISOR
    };
    Ok(f.reads.query(TENANT, PROJECT, actor, q).await?["data"].take())
}
async fn projection(f: &Fixture) -> Value {
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    json!(
        store
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}
async fn schedule(f: &Fixture) -> PgResult<Value> {
    let q = DeliveryScheduleQuery {
        work_id: "a".into(),
        connector_id: "git".into(),
        limit: 3,
        cursor: None,
    };
    f.store.schedule(TENANT, PROJECT, WORKER, q).await
}
async fn prepare_intent(f: &Fixture, name: &str) -> PgResult<Value> {
    let mut req = f.request.clone();
    req.request_id = name.into();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
        .await
}
async fn cancel(f: &Fixture, id: &str, label: &str) -> PgResult<Value> {
    f.store
        .reject_prepared_integration(
            TENANT,
            PROJECT,
            SUPERVISOR,
            RejectPreparedDeliveryIntegration {
                request_id: label.into(),
                read_set: f.set.clone(),
                integration_id: id.into(),
                reason: "The selected package needs another review.".into(),
            },
        )
        .await
}
async fn workflow(f: &Fixture) -> Value {
    data(&f.admin,"SELECT jsonb_build_array(state,dispatched_at IS NOT NULL,dispatch_receipt_json IS NOT NULL,confirmation_current,(SELECT count(*) FROM awr_team.delivery_integration_target_guards),(SELECT count(*) FROM awr_team.completion_receipts)) FROM awr_team.delivery_integration_intents WHERE work_id='a'").await
}
async fn effects(f: &Fixture) -> Value {
    data(&f.admin,"SELECT jsonb_build_array((SELECT count(*) FROM awr_team.delivery_integration_intents),(SELECT count(*) FROM awr_team.delivery_integration_target_guards),(SELECT count(*) FROM awr_team.delivery_facts),(SELECT count(*) FROM awr_team.delivery_inspections),(SELECT count(*) FROM awr_team.review_rounds),(SELECT count(*) FROM awr_team.completion_receipts),(SELECT selection_version FROM awr_team.delivery_selections WHERE work_id='a'))").await
}
async fn binding_views(f: &Fixture, id: &str, label: &str) -> Vec<String> {
    let mut current = Vec::new();
    for op in SUMMARY.into_iter().chain(["delivery.integration.inspect"]) {
        let res = view(f, op, id).await;
        let flag = res
            .as_ref()
            .is_ok_and(|v| has(v, "current_binding", &json!(true)));
        let observed = match &res {
            Ok(_) if flag => "true",
            Ok(v) if has(v, "current_binding", &json!(false)) => "false",
            Ok(_) => "not exposed",
            Err(_) => "read refused",
        };
        eprintln!(
            "view {label} {op} result={} current_binding={observed}",
            outcome(&res)
        );
        if flag {
            current.push(op.into())
        }
    }
    current
}
async fn record(f: &Fixture) -> Value {
    data(&f.admin,"SELECT jsonb_build_object('request',request_json,'eligibility',eligibility_json,'digest',eligibility_digest,'dispatch',dispatch_receipt_json) FROM awr_team.delivery_integration_intents").await
}
async fn save(f: &Fixture, r: &Value) {
    let rc = (!r["dispatch"].is_null()).then(|| r["dispatch"].clone());
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_integration_intents SET request_json=$1,eligibility_json=$2,eligibility_digest=$3,dispatch_receipt_json=$4 WHERE work_id='a'",
        &[&r["request"],&r["eligibility"],&string(&r["digest"]),&rc]).await.unwrap(),1);
}
async fn dispatch(f: &Fixture) -> (String, String, DeliveryIntegrationPermit) {
    let key = string(&f.prepared().await["integration_id"]);
    let lease = string(&f.leased(&key).await["lease_id"]);
    let permit = f.dispatched(&key, &lease).await.permit.unwrap();
    assert!(f.dispatched(&key, &lease).await.permit.is_none());
    f.store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await
        .unwrap();
    (key, lease, permit)
}
async fn check_reads_refused(f: &Fixture, id: &str, label: &str) {
    let jobs = schedule(f).await;
    let detail = view(f, "delivery.integration.inspect", id).await;
    let live = binding_views(f, id, label).await;
    eprintln!(
        "records {label} schedule={} detail={} live={live:?}",
        outcome(&jobs),
        outcome(&detail)
    );
    assert!(matches!(jobs, Err(PgError::SourceDivergence)));
    assert!(matches!(detail, Err(PgError::SourceDivergence)));
    assert!(live.is_empty());
}

#[tokio::test]
async fn completion_rechecks_all_dispatch_fields_and_eligibility() {
    let s = source().await;
    let f = &s.f;
    let key = f.integrate().await;
    let saved = record(f).await;
    assert_eq!(
        request_hash(&saved["eligibility"]).unwrap(),
        saved["digest"]
    );
    assert_eq!(
        saved["dispatch"]["data"]["integration_request"],
        saved["request"]["request"]
    );
    assert_eq!(projection(f).await["goal_closable"], true);
    let clean = binding_views(f, &key, "valid").await;
    assert!(clean.contains(&"delivery.integration.inspect".to_owned()));
    assert_eq!(
        schedule(f).await.unwrap()["integrations"][0]["integration_id"],
        key
    );
    let initial = workflow(f).await;
    for field in [
        "integration_id",
        "candidate_digest",
        "eligibility_digest",
        "integration_request",
        "absent",
        "evidence",
        "approval",
        "body_digest",
    ] {
        let mut altered = saved.clone();
        match field {
            "absent" => altered["dispatch"] = Value::Null,
            "evidence" | "approval" => {
                let k = if field == "evidence" {
                    "evidence_id"
                } else {
                    "review_decision_id"
                };
                altered["eligibility"][k] = json!("different-record");
                altered["digest"] = json!(request_hash(&altered["eligibility"]).unwrap());
                altered["dispatch"]["data"]["eligibility_digest"] = altered["digest"].clone();
            }
            "body_digest" => {
                altered["eligibility"]["verification_facts"][0]["generation"] = json!("7")
            }
            "integration_request" => {
                altered["dispatch"]["data"][field]["verified_checks"][0]["run_id"] =
                    json!("other-check")
            }
            _ => altered["dispatch"]["data"][field] = json!("c".repeat(64)),
        }
        save(f, &altered).await;
        let submitted_state = workflow(f).await;
        check_reads_refused(f, &key, field).await;
        let p = projection(f).await;
        let ret = s.try_finalize(&format!("finish-{field}")).await;
        eprintln!(
            "completion field={field} merged={} closable={} finalize={} storage={}",
            p["merged"]["status"],
            p["goal_closable"],
            outcome(&ret),
            workflow(f).await
        );
        assert_ne!(p["merged"]["status"], "satisfied");
        assert_eq!(p["goal_closable"], false);
        assert!(ret.is_err());
        assert_eq!(workflow(f).await, submitted_state);
        assert_eq!(record(f).await, altered);
        save(f, &saved).await;
        assert_eq!(workflow(f).await, initial);
    }
    s.assert_no_completion().await;
    s.try_finalize("complete-restored").await.unwrap();
    assert_eq!(workflow(f).await[5], 1);
}

#[tokio::test]
async fn intent_transitions_recheck_the_persisted_copies() {
    let s = source().await;
    let f = &s.f;
    for (i, field) in ["decision", "round", "candidate", "evidence", "selection"]
        .iter()
        .enumerate()
    {
        let mut req = f.request.clone();
        req.request_id = format!("invalid-{i}");
        match *field {
            "decision" => req.review_decision_id = "new-decision".into(),
            "round" => req.review_round_id = "new-round".into(),
            "candidate" => req.candidate_digest = "d".repeat(64),
            "evidence" => req.evidence_id = "other-evidence".into(),
            _ => req.selection_version = "2".into(),
        }
        let res = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
            .await;
        eprintln!(
            "prepare field={field} result={} guards={}",
            outcome(&res),
            f.guards().await
        );
        assert!(res.is_err() && f.guards().await == 0);
    }
    let id = string(&f.prepared().await["integration_id"]);
    let mut lease = String::new();
    let mut permit = None;
    let mut fact = String::new();
    for phase in ["prepared", "leased", "dispatched"] {
        let base = record(f).await;
        let before = workflow(f).await;
        assert_eq!(before[0], phase);
        for k in ["review", "fact_count", "target", "early_receipt"] {
            let mut altered = base.clone();
            match k {
                "review" => altered["request"]["prepare"]["review_round_id"] = json!("other-round"),
                "fact_count" => altered["eligibility"]["verification_facts"] = json!([]),
                "target" => {
                    altered["request"]["request"]["binding"]["target"]["resource"] =
                        json!("fixture://other-repository")
                }
                _ => altered["dispatch"] = json!({"data":{"integration_id":id}}),
            }
            save(f, &altered).await;
            let tag = format!("{phase}-{k}");
            check_reads_refused(f, &id, &tag).await;
            let rejected = cancel(f, &id, &format!("cancel-{tag}")).await;
            let res = match phase {
                "prepared" => f
                    .store
                    .lease_integration(TENANT, PROJECT, WORKER, f.lease_request(&tag, &id))
                    .await
                    .map(drop),
                "leased" => f
                    .store
                    .dispatch_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.dispatch_request(&tag, &id, &lease),
                    )
                    .await
                    .map(drop),
                _ => {
                    let rc = f
                        .store
                        .recheck_integration(TENANT, PROJECT, WORKER, permit.as_ref().unwrap())
                        .await;
                    assert!(rc.is_err());
                    f.store
                        .confirm_integration(
                            TENANT,
                            PROJECT,
                            WORKER,
                            f.confirm_request(&tag, &id, &fact),
                        )
                        .await
                        .map(drop)
                }
            };
            eprintln!(
                "transition {tag} result={} cancel={} guards={}",
                outcome(&res),
                outcome(&rejected),
                f.guards().await
            );
            assert!(rejected.is_err() && res.is_err());
            save(f, &base).await;
            assert_eq!(workflow(f).await, before);
        }
        match phase {
            "prepared" => lease = string(&f.leased(&id).await["lease_id"]),
            "leased" => {
                permit = f.dispatched(&id, &lease).await.permit;
                f.store
                    .recheck_integration(TENANT, PROJECT, WORKER, permit.as_ref().unwrap())
                    .await
                    .unwrap();
                assert!(f.dispatched(&id, &lease).await.permit.is_none());
                fact = f
                    .ingest_record(
                        "adapter-refused",
                        f.observation(&id, IntegrationOutcome::Rejected),
                    )
                    .await;
            }
            _ => {
                assert!(cancel(f, &id, "too-late").await.is_err());
                let ret = f
                    .store
                    .confirm_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.confirm_request("refused", &id, &fact),
                    )
                    .await
                    .unwrap();
                assert_eq!(ret["data"]["state"], "rejected");
                assert_eq!(f.guards().await, 0);
                s.assert_no_completion().await;
            }
        }
    }
}

#[tokio::test]
async fn original_verification_run_is_bound_to_the_intent() {
    let s = source().await;
    let f = &s.f;
    let id = string(&f.prepared().await["integration_id"]);
    let base = record(f).await;
    let mut changed = base.clone();
    let fact=data(&f.admin,"SELECT jsonb_build_array(f.id,f.envelope_json#>>'{record,data,run_id}',f.envelope_json) FROM awr_team.delivery_facts f JOIN awr_team.delivery_fact_heads h ON h.fact_id=f.id").await;
    assert_eq!(
        base["eligibility"]["verification_facts"][0]["fact_id"],
        fact[0]
    );
    assert_eq!(
        base["eligibility"]["verification_facts"][0]["envelope_digest"],
        request_hash(&fact[2]).unwrap()
    );
    assert_eq!(
        base["request"]["request"]["verified_checks"][0]["run_id"],
        fact[1]
    );
    changed["request"]["request"]["verified_checks"][0]["run_id"] = json!("unrecorded-run");
    save(f, &changed).await;
    let live = binding_views(f, &id, "prepared-run").await;
    let jobs = schedule(f).await;
    let lease = f
        .store
        .lease_integration(TENANT, PROJECT, WORKER, f.lease_request("check-run", &id))
        .await;
    eprintln!(
        "prepared expected_run={} presented_run={} schedule={} current={live:?} lease={}",
        fact[1],
        changed["request"]["request"]["verified_checks"][0]["run_id"],
        outcome(&jobs),
        outcome(&lease)
    );
    assert!(lease.is_err());
    save(f, &base).await;
    let lease = string(&f.leased(&id).await["lease_id"]);
    save(f, &changed).await;
    let refused = f
        .store
        .dispatch_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.dispatch_request("new-run", &id, &lease),
        )
        .await;
    eprintln!("leased run mismatch dispatch={}", outcome(&refused));
    assert!(refused.is_err());
    save(f, &base).await;
    let first = f.dispatched(&id, &lease).await;
    let original = first.permit.unwrap();
    assert_eq!(original.request().verified_checks[0].run_id, RUN_ID);
    let event = f
        .ingest_record("result", f.observation(&id, IntegrationOutcome::Applied))
        .await;
    let confirmed = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-original", &id, &event),
        )
        .await
        .unwrap();
    assert_eq!(confirmed["data"]["current"], true);
    let mut after = record(f).await;
    after["request"]["request"] = changed["request"]["request"].clone();
    after["dispatch"]["data"]["integration_request"] = after["request"]["request"].clone();
    save(f, &after).await;
    let p = projection(f).await;
    let live_after = binding_views(f, &id, "confirmed-run").await;
    let jobs_after = schedule(f).await;
    let end = s.try_finalize("finish-other-run").await;
    eprintln!(
        "confirmed original_run={} recorded_fact={} request_and_receipt_run={} eligibility_unchanged={} schedule={} live={live_after:?} merged={} closable={} finalize={} db={}",
        original.request().verified_checks[0].run_id,
        fact[1],
        after["request"]["request"]["verified_checks"][0]["run_id"],
        after["eligibility"] == base["eligibility"],
        outcome(&jobs_after),
        p["merged"]["status"],
        p["goal_closable"],
        outcome(&end),
        workflow(f).await
    );
    assert!(
        end.is_err()
            && p["merged"]["status"] != "satisfied"
            && live_after.is_empty()
            && jobs_after.is_err()
            && live.is_empty()
            && jobs.is_err(),
        "the run in the intent differs from its retained eligibility fact"
    );
}

#[tokio::test]
async fn dispatch_metadata_is_consistent_with_lease_and_state() {
    let s = source().await;
    let f = &s.f;
    let (id, _, permit) = dispatch(f).await;
    let base = record(f).await;
    let mut accepted = vec![];
    for field in ["lease_id", "state"] {
        let mut row = base.clone();
        row["dispatch"]["data"][field] = json!(if field == "lease_id" {
            "another-lease"
        } else {
            "prepared"
        });
        save(f, &row).await;
        let detail = view(f, "delivery.integration.inspect", &id).await;
        let jobs = schedule(f).await;
        let live = f
            .store
            .recheck_integration(TENANT, PROJECT, WORKER, &permit)
            .await;
        let duplicate = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request(
                    &format!("read-{field}"),
                    &id,
                    &string(&base["dispatch"]["data"]["lease_id"]),
                ),
            )
            .await;
        eprintln!(
            "dispatch data.{field} schedule={} detail={} current={} recheck={} returned_modified_receipt={} repeat_permit={}",
            outcome(&jobs),
            outcome(&detail),
            detail.as_ref().is_ok_and(|x| x["current_binding"] == true),
            outcome(&live),
            duplicate
                .as_ref()
                .is_ok_and(|r| r.receipt == row["dispatch"]),
            duplicate.as_ref().is_ok_and(|r| r.permit.is_some())
        );
        assert!(!duplicate.as_ref().is_ok_and(|r| r.permit.is_some()));
        if live.is_ok() || detail.is_ok() || jobs.is_ok() {
            accepted.push(field)
        }
        save(f, &base).await;
    }
    f.store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await
        .unwrap();
    assert!(
        accepted.is_empty(),
        "inconsistent dispatch fields accepted: {accepted:?}"
    );
}

#[tokio::test]
async fn committed_dispatch_does_not_repeat_if_only_state_is_inconsistent() {
    let s = source().await;
    let f = &s.f;
    let (id, lease, permit) = dispatch(f).await;
    let later = f
        .store
        .dispatch_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.dispatch_request("repeat-current", &id, &lease),
        )
        .await
        .unwrap();
    assert!(later.permit.is_none());
    assert!(cancel(f, &id, "cancel-current").await.is_err());
    let previous = workflow(f).await;
    assert_eq!(previous, json!(["dispatched", true, true, null, 1, 0]));
    change(
        &f.admin,
        "UPDATE awr_team.delivery_integration_intents SET state='leased' WHERE state='dispatched'",
    )
    .await;
    let altered = workflow(f).await;
    let detail = view(f, "delivery.integration.inspect", &id).await;
    let jobs = schedule(f).await;
    let repeated = f
        .store
        .dispatch_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.dispatch_request("repeat-after-state-change", &id, &lease),
        )
        .await;
    let second = repeated.as_ref().ok().and_then(|r| r.permit.as_ref());
    let same = second.is_some_and(|p| p.request() == permit.request());
    let second_check = if let Some(p) = second {
        outcome(
            &f.store
                .recheck_integration(TENANT, PROJECT, WORKER, p)
                .await,
        )
    } else {
        "no permit".to_owned()
    };
    let checked = f
        .store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await;
    eprintln!(
        "dispatch state control={previous} normal_repeat_permit=false altered={altered} schedule={} detail={} repeat={} second_permit={} same_request={same} second_recheck={second_check} original_recheck={} final={}",
        outcome(&jobs),
        outcome(&detail),
        outcome(&repeated),
        second.is_some(),
        outcome(&checked),
        workflow(f).await
    );
    assert!(
        second.is_none(),
        "a previously dispatched request returned a second first-dispatch permit"
    );
}

#[tokio::test]
async fn cancellation_requires_absence_of_dispatch() {
    {
        let s = source().await;
        let f = &s.f;
        let id = string(&f.prepared().await["integration_id"]);
        cancel(f, &id, "clean-cancel").await.unwrap();
        assert_eq!(
            workflow(f).await,
            json!(["rejected", false, false, null, 0, 0])
        );
    }
    let s = source().await;
    let f = &s.f;
    let (id, _, _) = dispatch(f).await;
    change(&f.admin,"UPDATE awr_team.delivery_integration_intents SET state='prepared' WHERE state='dispatched'").await;
    let before = workflow(f).await;
    let reply = cancel(f, &id, "inconsistent-cancel").await;
    let after = workflow(f).await;
    eprintln!(
        "cancel control=ok persisted_before={before} result={} described_as_before_dispatch={} persisted_after={after}",
        outcome(&reply),
        reply
            .as_ref()
            .is_ok_and(|r| r["data"]["before_dispatch"] == true)
    );
    assert!(
        reply.is_err() && after == before,
        "dispatch already recorded, cancellation must retain the guard"
    );
}

#[tokio::test]
async fn pending_unknown_and_applied_observations_preserve_original_dispatch() {
    let s = source().await;
    let f = &s.f;
    let (id, _, _) = dispatch(f).await;
    let original = record(f).await;
    for (name, result, state, guard) in [
        ("pending", IntegrationOutcome::Pending, "dispatched", 1),
        ("uncertain", IntegrationOutcome::Unknown, "unknown", 1),
        ("finished", IntegrationOutcome::Applied, "confirmed", 0),
    ] {
        let fact = f.ingest_record(name, f.observation(&id, result)).await;
        let mut bad = original.clone();
        bad["dispatch"]["data"]["integration_id"] = json!("different-request");
        save(f, &bad).await;
        let before = workflow(f).await;
        let r = f
            .store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request(&format!("stale-{name}"), &id, &fact),
            )
            .await;
        assert!(r.is_err());
        assert_eq!(before, workflow(f).await);
        save(f, &original).await;
        let req = f.confirm_request(&format!("apply-{name}"), &id, &fact);
        let ok = f
            .store
            .confirm_integration(TENANT, PROJECT, WORKER, req.clone())
            .await
            .unwrap();
        let again = f
            .store
            .confirm_integration(TENANT, PROJECT, WORKER, req)
            .await
            .unwrap();
        assert_eq!(ok["data"], again["data"]);
        assert_eq!(ok["data"]["state"], state);
        assert_eq!(f.guards().await, guard);
        assert_eq!(record(f).await, original);
        assert!(cancel(f, &id, &format!("cancel-{name}")).await.is_err());
        eprintln!(
            "observation {name} mismatch={} state={state} guard={guard} stable_replay=true",
            outcome(&r)
        );
    }
    s.try_finalize("finish-sequence").await.unwrap();
    assert_eq!(workflow(f).await[5], 1);
}

async fn reservation(f: &Fixture, label: &str) -> PgResult<Value> {
    let req = ReserveDeliveryInspection {
        request_id: label.into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 120,
    };
    f.store
        .reserve_inspection(TENANT, PROJECT, WORKER, req)
        .await
}
async fn publication(s: &SourceFixture, label: &str, completion: Option<&str>) -> PgResult<Value> {
    let mut r = s.request(label, completion.unwrap_or("unused")).await;
    if completion.is_none() {
        r.completion_receipt_id = None
    }
    s.f.store
        .prepare_source_publication(TENANT, PROJECT, WORKER, r)
        .await
}
async fn body(f: &Fixture, v: &Value) {
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE binding_digest=$2",
                &[v, &f.request.candidate_digest]
            )
            .await
            .unwrap(),
        1
    );
}
async fn submit(f: &Fixture, header: &Value, name: &str) -> PgResult<Value> {
    let args = json!({"session_id":"session-a","expected_session_version":"1","evidence_id":f.request.evidence_id});
    f.reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(header, name, "delivery.submit_and_request_review", args),
        )
        .await
}

#[tokio::test]
async fn selected_body_stays_bound_during_reservation_ingestion_and_review() {
    let s = source().await;
    let f = &s.f;
    let initial = json!(&f.selection.candidate);
    let author = prepare(&f.reads, A, "a").await;
    let mut bad_input = f.selection.clone();
    bad_input.request_id = "changed-manifest".into();
    bad_input.expected_selected_digest = Some(f.request.candidate_digest.clone());
    bad_input.candidate.manifest.entries[0].locator = "git-path:src/api/alternative.json".into();
    let r = f
        .store
        .select_candidate(TENANT, PROJECT, A, bad_input)
        .await;
    assert!(r.is_err());
    eprintln!(
        "selection changed manifest={} selection_version={}",
        outcome(&r),
        effects(f).await[6]
    );
    let lease = reservation(f, "reserve-before-change").await.unwrap();
    let inspection = string(&lease["data"]["inspection_id"]);
    let e:DeliveryEnvelope=serde_json::from_value(data(&f.admin,"SELECT envelope_json FROM awr_team.delivery_facts WHERE envelope_json#>>'{record,kind}'='verification'").await).unwrap();
    let before = effects(f).await;
    let mut issues = vec![];
    for (field, pointer, value) in [
        ("entry", "/manifest/entries/0/byte_length", json!("23")),
        ("target", "/binding/target/reference", json!("release")),
        (
            "resource",
            "/binding/target/resource",
            json!("fixture://distinct-target"),
        ),
        (
            "revision",
            "/binding/source_revision/value",
            json!("b".repeat(64)),
        ),
        (
            "manifest",
            "/binding/manifest_digest",
            json!("c".repeat(64)),
        ),
        ("version", "/binding/candidate_version", json!("12")),
    ] {
        let mut changed = initial.clone();
        assert_ne!(changed.pointer(pointer), Some(&value));
        *changed.pointer_mut(pointer).unwrap() = value;
        body(f, &changed).await;
        let mut selection = f.selection.clone();
        selection.expected_selected_digest = Some(f.request.candidate_digest.clone());
        selection.request_id = format!("repeat-selection-{field}");
        let reselection = f
            .store
            .select_candidate(TENANT, PROJECT, A, selection)
            .await;
        let reserve = reservation(f, &format!("new-reservation-{field}")).await;
        let incoming = IngestDeliveryFacts {
            request_id: format!("ingest-{field}"),
            read_set: f.set.clone(),
            connector_id: "git".into(),
            inspection_id: inspection.clone(),
            event_id: format!("observation-{field}"),
            records: vec![e.clone()],
        };
        let ingest = f
            .store
            .ingest_facts(TENANT, PROJECT, WORKER, incoming)
            .await;
        let submitted = submit(f, &author, &format!("submit-{field}")).await;
        let pub_result = publication(&s, &format!("publish-{field}"), None).await;
        let admit = prepare_intent(f, &format!("prepare-{field}")).await;
        let checks = [
            outcome(&reselection),
            outcome(&reserve),
            outcome(&ingest),
            outcome(&submitted),
            outcome(&pub_result),
            outcome(&admit),
        ];
        eprintln!(
            "candidate {field} [select,reserve,ingest,submit,publish,prepare]={checks:?} counts={}",
            effects(f).await
        );
        if checks.iter().any(|x| x == "ok")
            || !matches!(pub_result, Err(PgError::EvidenceInvalid))
            || effects(f).await != before
        {
            issues.push(field.to_string())
        }
        for op in SUMMARY
            .into_iter()
            .chain(["review.inspect", "delivery.submission.describe"])
        {
            let r = view(f, op, "").await;
            let credited = r.as_ref().is_ok_and(|v| {
                has(v, "candidate_current", &json!(true))
                    || has(v, "selected_current", &json!(true))
                    || has(v, "run_id", &json!(RUN_ID))
                    || has(v, "current_binding", &json!(true))
                    || v["stored_selection"]["current"] == true
            });
            eprintln!("candidate {field} {op}={} current={credited}", outcome(&r));
            if credited {
                issues.push(format!("{field} {op}"))
            }
        }
        assert!(schedule(f).await.is_err());
        let p = projection(f).await;
        assert_ne!(p["goal_closable"], true);
        body(f, &initial).await;
    }
    let good = IngestDeliveryFacts {
        request_id: "ingest-restored".into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        inspection_id: inspection,
        event_id: "restored-row".into(),
        records: vec![e],
    };
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, good)
        .await
        .unwrap();
    assert_eq!(
        view(f, "delivery.neutral.inspect", "").await.unwrap()["selected_current"],
        true
    );
    let control = submit(f, &prepare(&f.reads, A, "a").await, "submit-unchanged").await;
    eprintln!(
        "candidate restored submit={} review={} reservation=ok ingestion=ok",
        outcome(&control),
        outcome(&view(f, "review.inspect", "").await)
    );
    assert!(issues.is_empty(), "unexpected candidate credit {issues:?}");
}

#[tokio::test]
async fn confirmed_candidate_changes_withdraw_live_credit() {
    let s = source().await;
    let f = &s.f;
    let id = f.integrate().await;
    let initial = json!(f.selection.candidate);
    let h = prepare(&f.reads, SUPERVISOR, "a").await;
    let counts = effects(f).await;
    for (name, path, v) in [
        (
            "entry",
            "/manifest/entries/0/locator",
            json!("git-path:src/api/renamed.json"),
        ),
        (
            "revision",
            "/binding/source_revision/value",
            json!("d".repeat(64)),
        ),
        ("target", "/binding/target/reference", json!("v2")),
    ] {
        let mut c = initial.clone();
        *c.pointer_mut(path).unwrap() = v;
        body(f, &c).await;
        check_reads_refused(f, &id, name).await;
        let p = projection(f).await;
        let end=f.reads.commands().execute(TENANT,PROJECT,SUPERVISOR,command(&h,&format!("finish-{name}"),"delivery.finalize",json!({"session_id":"session-supervisor","expected_session_version":"1","context_complete":true,"evidence_id":f.request.evidence_id}))).await;
        eprintln!(
            "confirmed candidate {name} merged={} closable={} finalize={}",
            p["merged"]["status"],
            p["goal_closable"],
            outcome(&end)
        );
        assert!(
            end.is_err() && p["merged"]["status"] != "satisfied" && p["goal_closable"] == false
        );
        assert_eq!(counts, effects(f).await);
        body(f, &initial).await;
    }
    s.try_finalize("finish-original").await.unwrap();
}

#[tokio::test]
async fn review_submission_on_a_fresh_round_needs_the_original_candidate() {
    let s = source().await;
    let f = &s.f;
    let ex = data(
        &f.admin,
        "SELECT to_jsonb(id) FROM awr_team.executions WHERE work_id='a'",
    )
    .await;
    let ev=run(&f.reads,A,"second-report","evidence.submit",json!({
        "session_id":"session-a","expected_session_version":"1","execution_id":ex,
        "input_digest":INPUT,"artifact_text":integration_fixture::CONTENT,"dirty_tree":false,
        "payload":{"output_digest":f.evidence["artifact_digest"],"delivery_candidate_digest":f.request.candidate_digest,"passed":true,"revision":"second"}
    })).await;
    let h = prepare(&f.reads, A, "a").await;
    let make = |key: &str| {
        command(
            &h,
            key,
            "delivery.submit_and_request_review",
            json!({"session_id":"session-a","expected_session_version":"1","evidence_id":ev["evidence_id"]}),
        )
    };
    let orig = json!(f.selection.candidate);
    let mut changed = orig.clone();
    changed["manifest"]["entries"][0]["artifact_id"] = json!("updated-package");
    let rows = effects(f).await;
    body(f, &changed).await;
    let r = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, A, make("submit-unbound"))
        .await;
    eprintln!(
        "new review changed artifact={} unchanged_rows={}",
        outcome(&r),
        rows == effects(f).await
    );
    assert!(r.is_err());
    assert_eq!(rows, effects(f).await);
    body(f, &orig).await;
    let ok = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, A, make("submit-original"))
        .await
        .unwrap();
    assert_eq!(ok["receipt"]["data"]["state"], "open");
    eprintln!("new review restored state=open");
}

async fn second_connector(f: &Fixture) {
    let mapping = DeliveryConnectorMapping {
        connector_id: "secondary".into(),
        provider: "local_git".into(),
        resource: f.selection.candidate.binding.target.resource.clone(),
        principal_actor_id: "integrator".into(),
        principal_client_id: "cli-worker".into(),
        fact_source: FactSource::AdapterObservation,
        enabled: true,
        source_locator: None,
    };
    let req = ConfigureDeliveryConnector {
        request_id: "register-secondary".into(),
        read_set: f.set.clone(),
        expected_connector_version: "0".into(),
        mapping,
    };
    f.store
        .configure_connector(TENANT, PROJECT, WORKER, req)
        .await
        .unwrap();
}
async fn alter_head(f: &Fixture, fact: &str, case: &str) {
    let sql = match case {
        "generation" => {
            "UPDATE awr_team.delivery_fact_heads SET generation=generation+1 WHERE fact_id=$1"
        }
        "head_slot" => {
            "UPDATE awr_team.delivery_fact_heads SET slot=repeat('5',64) WHERE fact_id=$1"
        }
        "fact_slot" => "UPDATE awr_team.delivery_facts SET slot=repeat('6',64) WHERE id=$1",
        "superseded" => {
            "UPDATE awr_team.delivery_inbox SET state='superseded' WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$1)"
        }
        "inspection" => {
            "UPDATE awr_team.delivery_inspections SET connector_id='secondary' WHERE id=(SELECT i.inspection_id FROM awr_team.delivery_inbox i JOIN awr_team.delivery_facts f ON f.inbox_id=i.id WHERE f.id=$1)"
        }
        "inbox" => {
            "UPDATE awr_team.delivery_inbox SET connector_id='secondary' WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$1)"
        }
        "head" => {
            "UPDATE awr_team.delivery_fact_heads SET connector_id='secondary' WHERE fact_id=$1"
        }
        "receipt" => {
            "UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{fact_ids}','[]') WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$1)"
        }
        "control" => return,
        _ => panic!("unknown coordinate"),
    };
    assert_eq!(f.admin.execute(sql, &[&fact]).await.unwrap(), 1);
}
async fn coordinates(f: &Fixture, fact: &str) -> Value {
    f.admin.query_one("SELECT jsonb_build_array(h.connector_id,i.connector_id,x.connector_id,h.generation,x.generation,h.slot=f.slot,i.state,i.receipt_json->'fact_ids' ? f.id)
        FROM awr_team.delivery_facts f JOIN awr_team.delivery_fact_heads h ON h.fact_id=f.id JOIN awr_team.delivery_inbox i ON f.inbox_id=i.id JOIN awr_team.delivery_inspections x ON x.id=i.inspection_id WHERE f.id=$1",&[&fact]).await.unwrap().get(0)
}
async fn current(f: &Fixture, fact: &str) -> bool {
    let v = view(f, "delivery.neutral.inspect", "").await.unwrap();
    v["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["fact_id"] == fact && a["current"] == true)
}
async fn note_includes(f: &Fixture, fact: &str) -> bool {
    f.admin.query_one("SELECT EXISTS(SELECT 1 FROM awr_team.delivery_source_publications WHERE note_json->'fact_ids' ? $1)",&[&fact]).await.unwrap().get(0)
}
async fn verify_head(case: &str) -> bool {
    let s = source().await;
    let f = &s.f;
    second_connector(f).await;
    let fact = string(
        &data(
            &f.admin,
            "SELECT to_jsonb(fact_id) FROM awr_team.delivery_fact_heads WHERE work_id='a'",
        )
        .await,
    );
    assert!(current(f, &fact).await);
    alter_head(f, &fact, case).await;
    let coordinates = coordinates(f, &fact).await;
    let now = current(f, &fact).await;
    let mut shown = vec![];
    for op in &SUMMARY[..4] {
        let v = view(f, op, "").await.unwrap();
        // The five-fact history is reduced separately. Inspect the current collaboration checks here.
        let collaboration = if *op == "work.snapshot" {
            &v["observation"]["collaboration"]
        } else {
            &v["collaboration"]
        };
        if has(&collaboration["verification"], "run_id", &json!(RUN_ID)) {
            shown.push(*op)
        }
    }
    let p = projection(f).await;
    let intent = prepare_intent(f, "prepare-checked").await;
    let mut permitted = false;
    if let Ok(ok) = &intent {
        let id = string(&ok["data"]["integration_id"]);
        let lease = f
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request("inspect-head", &id),
            )
            .await;
        if let Ok(lease) = lease {
            let r = f
                .store
                .dispatch_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.dispatch_request("dispatch-head", &id, &string(&lease["data"]["lease_id"])),
                )
                .await;
            permitted = r.is_ok_and(|v| v.permit.is_some());
        }
    }
    let publication = publication(&s, "publish-fact", None).await;
    let published = note_includes(f, &fact).await;
    eprintln!(
        "verification {case} [head,inbox,inspection,head_generation,inspection_generation,same_slot,state,receipt_lists_fact]={coordinates} neutral_current={now} current_check_views={shown:?} history_verified={} prepare={} permit={permitted} publication={} note_includes_fact={published}",
        p["verified"]["status"],
        outcome(&intent),
        outcome(&publication)
    );
    if case == "control" {
        assert!(
            now && shown.contains(&"work.observe")
                && shown.contains(&"work.snapshot")
                && permitted
                && published
        );
        return true;
    }
    !now && shown.is_empty() && intent.is_err() && !permitted && !published
}

#[tokio::test]
async fn current_verification_requires_matching_slots_generation_and_applied_inbox() {
    for case in [
        "control",
        "generation",
        "head_slot",
        "fact_slot",
        "superseded",
    ] {
        assert!(
            verify_head(case).await,
            "unexpected verification credit {case}"
        );
    }
}
#[tokio::test]
async fn connector_identity_is_consistent_for_verification() {
    let mut failed = vec![];
    for case in ["inbox", "inspection", "head"] {
        if !verify_head(case).await {
            failed.push(case)
        }
    }
    assert!(
        failed.is_empty(),
        "verification still used inconsistent connector columns {failed:?}"
    );
}
#[tokio::test]
async fn retained_inbox_receipt_lists_the_current_verification_fact() {
    assert!(
        verify_head("receipt").await,
        "receipt no longer lists the fact used for verification"
    );
}

async fn outside(f: &Fixture) -> String {
    let DeliveryRecord::IntegrationObservation(mut o) =
        f.observation("routine-update", IntegrationOutcome::Applied)
    else {
        unreachable!()
    };
    o.request_id = None;
    f.ingest_record("external-result", DeliveryRecord::IntegrationObservation(o))
        .await
}
#[tokio::test]
async fn external_observation_parity_across_projection_and_publication() {
    let mut failed = vec![];
    for case in [
        "control",
        "generation",
        "fact_slot",
        "superseded",
        "inbox",
        "inspection",
        "head",
        "both_slots",
    ] {
        let s = source().await;
        let f = &s.f;
        second_connector(f).await;
        let id = outside(f).await;
        assert_eq!(projection(f).await["merged"]["status"], "satisfied");
        if case == "both_slots" {
            let other = request_hash(&json!([
                "integration_observation",
                "fixture://another-observation"
            ]))
            .unwrap();
            assert_eq!(
                f.admin
                    .execute(
                        "UPDATE awr_team.delivery_fact_heads SET slot=$1 WHERE fact_id=$2",
                        &[&other, &id]
                    )
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                f.admin
                    .execute(
                        "UPDATE awr_team.delivery_facts SET slot=$1 WHERE id=$2",
                        &[&other, &id]
                    )
                    .await
                    .unwrap(),
                1
            );
        } else {
            alter_head(f, &id, case).await
        }
        let now = current(f, &id).await;
        let p = projection(f).await;
        let publish = publication(&s, "external-publication", None).await;
        let includes = note_includes(f, &id).await;
        eprintln!(
            "external {case} coordinates={} neutral_current={now} merged={} closable={} publication={} note_includes_fact={includes}",
            coordinates(f, &id).await,
            p["merged"]["status"],
            p["goal_closable"],
            outcome(&publish)
        );
        let expected = case == "control";
        if [now, p["merged"]["status"] == "satisfied", includes]
            .iter()
            .any(|v| *v != expected)
        {
            failed.push(case)
        }
    }
    assert!(
        failed.is_empty(),
        "external observation and publication disagree with the fact identity {failed:?}"
    );
}

#[tokio::test]
async fn confirmation_observation_uses_the_same_inspection_connector() {
    let s = source().await;
    let f = &s.f;
    second_connector(f).await;
    let (id, _, _) = dispatch(f).await;
    let fact = f
        .ingest_record("observed", f.observation(&id, IntegrationOutcome::Applied))
        .await;
    alter_head(f, &fact, "inspection").await;
    let coords = coordinates(f, &fact).await;
    let result = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("compare-connector", &id, &fact),
        )
        .await;
    let live = result.as_ref().is_ok_and(|v| v["data"]["current"] == true);
    let p = projection(f).await;
    let finish = s.try_finalize("finish-inspection").await;
    eprintln!(
        "confirmation [head,inbox,inspection,head_generation,inspection_generation,same_slot,state,receipt_lists_fact]={coords} confirm={} current={live} merged={} closable={} finalize={} storage={}",
        outcome(&result),
        p["merged"]["status"],
        p["goal_closable"],
        outcome(&finish),
        workflow(f).await
    );
    assert!(
        !live && p["merged"]["status"] != "satisfied" && finish.is_err(),
        "confirmation credited a different inspection connector"
    );
}

#[tokio::test]
async fn content_proof_must_come_from_the_observation_batch() {
    let f = integration_fixture::setup_content_integration().await;
    let (id, _, _) = dispatch(&f).await;
    let pair = f.rewritten_records(&id);
    let first = f.ingest_record("observation-alone", pair[0].clone()).await;
    f.ingest_record("proof-alone", pair[1].clone()).await;
    let r = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("split", &id, &first),
        )
        .await;
    eprintln!(
        "content proof split batch={} guard={}",
        outcome(&r),
        f.guards().await
    );
    assert!(r.is_err() && f.guards().await == 1);
    let ids = f.ingest_records("complete-batch", pair).await;
    let reply = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("combined", &id, &ids[0]),
        )
        .await
        .unwrap();
    assert_eq!(reply["data"]["content_proof"]["fact_id"], ids[1]);
    assert_eq!(reply["data"]["current"], true);
    assert_eq!(projection(&f).await["merged"]["status"], "satisfied");
    eprintln!("content proof same batch current=true confirmed=true");
}

#[tokio::test]
async fn observed_source_refresh_checks_the_current_inclusion_head() {
    let mut failed = vec![];
    for case in [
        "control",
        "generation",
        "head_slot",
        "superseded",
        "inspection",
        "inbox",
    ] {
        let s = source().await;
        let f = &s.f;
        second_connector(f).await;
        let id = f.integrate().await;
        let completed = s.try_finalize("complete-current").await.unwrap();
        let receipt = string(&completed["receipt"]["data"]["receipt_id"]);
        let fact = f
            .ingest_record(
                "fresh-inclusion",
                f.observation(&id, IntegrationOutcome::Applied),
            )
            .await;
        let queue = f
            .store
            .sync_intents(TENANT, PROJECT, WORKER, f.set.workstream_id, 64, None)
            .await
            .unwrap();
        let row = queue["intents"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["kind"] == "source" && r["origin"] == "adapter_observation")
            .max_by_key(|r| string(&r["generation"]).parse::<u64>().unwrap())
            .unwrap();
        let claim = ClaimDeliverySyncIntent {
            request_id: "refresh-check".into(),
            read_set: serde_json::from_value(row["read_set"].clone()).unwrap(),
            intent_id: string(&row["intent_id"]),
            worker_id: "refresh".into(),
            expected_fence: string(&row["fence"]),
            lease_seconds: 60,
        };
        let lease = f
            .store
            .claim_sync_intent(TENANT, PROJECT, WORKER, claim)
            .await
            .unwrap()
            .unwrap();
        alter_head(f, &fact, case).await;
        let r = f
            .store
            .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
            .await;
        let journal=data(&f.admin,"SELECT coalesce((SELECT note_json FROM awr_team.delivery_source_publications LIMIT 1),'{}'::jsonb)").await;
        let carried = journal["completion_reference"]["receipt_id"] == receipt;
        let included = note_includes(f, &fact).await;
        eprintln!(
            "source refresh {case} coordinates={} result={} completion_carried={carried} inclusion_published={included}",
            coordinates(f, &fact).await,
            outcome(&r)
        );
        if case == "control" {
            assert!(r.is_ok() && carried && included)
        } else if carried || included {
            failed.push(case)
        }
    }
    assert!(
        failed.is_empty(),
        "source refresh retained inconsistent target observations {failed:?}"
    );
}

async fn send(
    store: &WorkstreamReadStore,
    actor: &str,
    key: &str,
    op: &str,
    mut args: Value,
) -> PgResult<Value> {
    let h = prepare(store, actor, "a").await;
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "execution.reconcile" | "claim.acquire"
    ) {
        args["expected_work_version"] =
            json!(h["data"]["runtime"]["work_version"].as_str().unwrap_or("0"));
    }
    args["session_id"] = json!(if actor == SUPERVISOR {
        "session-supervisor"
    } else {
        "session-a"
    });
    args["expected_session_version"] = json!("1");
    let response = store
        .commands()
        .execute(TENANT, PROJECT, actor, command(&h, key, op, args))
        .await?;
    Ok(response["receipt"]["data"].clone())
}
async fn operator_fixture(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
        UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor';
        UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE client_id='cli-supervisor'").await.unwrap();
}
async fn caller(f: &Fixture) -> Value {
    data(
        &f.admin,
        "SELECT payload_json FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'",
    )
    .await
}
async fn put_caller(f: &Fixture, payload: &Value) {
    let checksum = request_hash(payload).unwrap();
    assert_eq!(f.admin.execute("UPDATE awr_team.execution_receipts SET digest=$1,payload_json=$2 WHERE receipt_kind='caller_asserted'",&[&checksum,payload]).await.unwrap(),1);
}
async fn set_counter(db: &Client, exec: &str, n: i64) {
    assert_eq!(
        db.execute(
            "UPDATE awr_team.executions SET execution_version=$1 WHERE id=$2",
            &[&n, &exec]
        )
        .await
        .unwrap(),
        1
    );
}
async fn run_status(db: &Client, exec: &str) -> Value {
    db.query_one("SELECT jsonb_build_array(e.state,e.execution_version::text,e.workspace_effects_settled,
        (SELECT count(*) FROM awr_team.execution_receipts WHERE execution_id=e.id),
        (SELECT count(*) FROM awr_team.resource_reservations WHERE execution_id=e.id AND state IN ('reserved','unknown')),
        (SELECT recovery_blocked FROM awr_team.work_runtime WHERE work_id=e.work_id)) FROM awr_team.executions e WHERE id=$1",&[&exec]).await.unwrap().get(0)
}
async fn reconcile(f: &Fixture, exec: &str, n: &str, key: &str, stopped: bool) -> PgResult<Value> {
    let row=f.admin.query_one("SELECT e.input_digest,e.result_digest,e.environment_digest,e.observed_paths_json,
       (SELECT id FROM awr_team.execution_receipts WHERE execution_id=e.id ORDER BY created_at DESC,id DESC LIMIT 1)
       FROM awr_team.executions e WHERE id=$1",&[&exec]).await.unwrap();
    let facts = json!({"input_digest":row.get::<_,String>(0),
      "output_digest":row.get::<_,Option<String>>(1).unwrap_or_else(||string(&f.evidence["artifact_digest"])),
      "environment_digest":row.get::<_,Option<String>>(2).unwrap_or_else(||"c".repeat(64)),
      "observed_paths":row.get::<_,Option<Value>>(3).unwrap_or_else(||json!(["src/api/result.json"])),
      "note":"Compared the recorded files to the package contents.","outcome":"succeeded","executor_stopped":stopped});
    send(&f.reads,SUPERVISOR,key,"execution.reconcile",json!({"execution_id":exec,"expected_execution_version":n,
        "facts":facts,"reviewed_receipt_id":row.get::<_,Option<String>>(4),"clear_recovery_block":stopped})).await
}
async fn reconciled() -> (SourceFixture, Value) {
    let s = source().await;
    let f = &s.f;
    f.integrate().await;
    operator_fixture(f).await;
    let root = caller(f).await;
    let id = string(&root["execution_id"]);
    for (label, stopped) in [("observe-progress", false), ("observe-stop", true)] {
        let row = run_status(&f.admin, &id).await;
        let v = reconcile(f, &id, &string(&row[1]), label, stopped)
            .await
            .unwrap();
        assert_eq!(v["effects_settled"], stopped);
    }
    assert_eq!(projection(f).await["goal_closable"], true);
    let mut retained = root.clone();
    for k in [
        "work_id",
        "execution_id",
        "session_version",
        "settlement_scope",
        "settlement_policy",
        "claim_id",
        "fence",
        "input_digest",
        "environment_digest",
        "admission_mode",
        "admission_lease_version",
        "resource_proof",
        "lease_observation",
    ] {
        retained.as_object_mut().unwrap().remove(k);
    }
    retained["workspace_settlement"]["no_external_effects"] = json!(false);
    retained["effects_settled"] = json!(false);
    put_caller(f, &retained).await;
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
    (s, retained)
}
async fn refusal(s: &SourceFixture, key: &str) -> bool {
    let f = &s.f;
    let p = projection(f).await;
    if p["approved"]["status"] == "satisfied" || p["goal_closable"] == true {
        eprintln!(
            "report {key} approved={} closable={} current_credit=true",
            p["approved"]["status"], p["goal_closable"]
        );
        return false;
    }
    let ret = s.try_finalize(key).await;
    eprintln!(
        "report {key} approved={} closable={} finalize={} rows={}",
        p["approved"]["status"],
        p["goal_closable"],
        outcome(&ret),
        workflow(f).await[5]
    );
    ret.is_err() && workflow(f).await[5] == 0
}
#[tokio::test]
async fn declaration_flags_active_policy_and_root_digest_fields() {
    let (s, root) = reconciled().await;
    let f = &s.f;
    let mut cases = vec![];
    for flag in ["effects_settled", "terminal_reported", "artifact_verified"] {
        for (kind, new) in [
            ("absent", None),
            ("null", Some(Value::Null)),
            ("other", Some(json!(!root[flag].as_bool().unwrap()))),
            ("text", Some(json!(root[flag].to_string()))),
        ] {
            let mut modified = root.clone();
            if let Some(v) = new {
                modified[flag] = v
            } else {
                modified.as_object_mut().unwrap().remove(flag);
            }
            cases.push((format!("{flag}-{kind}"), modified))
        }
    }
    for digest in ["input_digest", "environment_digest"] {
        for (kind, v) in [
            ("null", Value::Null),
            ("matching", root["workspace_settlement"][digest].clone()),
        ] {
            let mut altered = root.clone();
            altered[digest] = v;
            cases.push((format!("{digest}-{kind}"), altered));
        }
    }
    for key in [
        "executor_stopped",
        "no_external_effects",
        "claim_id",
        "expected_lease_version",
    ] {
        let mut changed = root.clone();
        changed["workspace_settlement"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        cases.push((format!("declaration-{key}"), changed));
    }
    let mut credited = Vec::new();
    for (name, body) in cases {
        put_caller(f, &body).await;
        if !refusal(&s, &name).await {
            credited.push(name)
        }
    }
    let stored = data(
        &f.admin,
        "SELECT settlement_policy_json FROM awr_team.executions WHERE work_id='a'",
    )
    .await;
    let mut other = stored.clone();
    other["workspace_id"] = json!("second-workspace");
    let mut changed = root.clone();
    changed["workspace_settlement"]["workspace_id"] = other["workspace_id"].clone();
    put_caller(f, &changed).await;
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'",
                &[&other]
            )
            .await
            .unwrap(),
        1
    );
    assert!(refusal(&s, "policy-different-from-contract").await);
    f.admin
        .execute(
            "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'",
            &[&stored],
        )
        .await
        .unwrap();
    put_caller(f, &root).await;
    s.assert_no_completion().await;
    s.try_finalize("restored-declaration").await.unwrap();
    assert!(credited.is_empty(), "unexpected report credit {credited:?}");
}

#[tokio::test]
async fn settled_receipt_is_checked_against_the_active_contract_and_declared_values() {
    let s = source().await;
    let f = &s.f;
    f.integrate().await;
    let root = caller(f).await;
    for (i, (key, v)) in [
        ("environment_digest", json!("f".repeat(64))),
        ("input_digest", Value::Null),
        ("artifact_verified", json!(true)),
        ("terminal_reported", json!(false)),
        ("effects_settled", json!(false)),
        ("work_id", json!("c")),
        (
            "settlement_policy",
            json!({"mode":"independent_workspace_v1","workspace_id":"other"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut x = root.clone();
        x[key] = v;
        put_caller(f, &x).await;
        assert!(refusal(&s, &format!("settled-{i}-{key}")).await);
    }
    put_caller(f, &root).await;
    let query = "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='a' AND snapshot_id=(SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project')";
    let original = data(&f.admin, query).await;
    let header = prepare(&f.reads, SUPERVISOR, "a").await;
    let update = "UPDATE awr_team.work_contracts SET contract_json=$1 WHERE work_id='a' AND snapshot_id=(SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project')";
    for name in ["work_id", "execution_settlement"] {
        let mut alternate = original.clone();
        if name == "work_id" {
            alternate[name] = json!("c")
        } else {
            alternate[name]["workspace_id"] = json!("unrelated-workspace")
        }
        assert_eq!(f.admin.execute(update, &[&alternate]).await.unwrap(), 1);
        let end=f.reads.commands().execute(TENANT,PROJECT,SUPERVISOR,command(&header,&format!("active-{name}"),"delivery.finalize",json!({"session_id":"session-supervisor","expected_session_version":"1","context_complete":true,"evidence_id":f.request.evidence_id}))).await;
        eprintln!(
            "settled active-contract {name} finalize={} receipts={}",
            outcome(&end),
            workflow(f).await[5]
        );
        assert!(end.is_err() && workflow(f).await[5] == 0);
        assert_eq!(f.admin.execute(update, &[&original]).await.unwrap(), 1);
    }
    s.try_finalize("settled-valid").await.unwrap();
}

#[tokio::test]
async fn reconciliation_does_not_replace_a_missing_workspace_declaration() {
    let (s, root) = reconciled().await;
    let f = &s.f;
    let mut partial = root.clone();
    partial
        .as_object_mut()
        .unwrap()
        .remove("workspace_settlement");
    let mut accepted = vec![];
    for variant in ["missing", "conflicting_flags", "missing_note", "empty_note"] {
        let mut x = if variant.ends_with("note") {
            root.clone()
        } else {
            partial.clone()
        };
        match variant {
            "conflicting_flags" => {
                x["artifact_verified"] = json!(true);
                x["terminal_reported"] = json!(false);
            }
            "missing_note" => {
                x.as_object_mut().unwrap().remove("note");
            }
            "empty_note" => x["note"] = json!("  "),
            _ => {}
        }
        put_caller(f, &x).await;
        let p = projection(f).await;
        eprintln!(
            "reconciled caller {variant} workspace_declared={} terminal={} artifact_verified={} approved={} closable={}",
            x.get("workspace_settlement").is_some(),
            x["terminal_reported"],
            x["artifact_verified"],
            p["approved"]["status"],
            p["goal_closable"]
        );
        if p["approved"]["status"] == "satisfied" {
            accepted.push(variant)
        }
    }
    partial["terminal_reported"] = json!(false);
    partial["artifact_verified"] = json!(true);
    put_caller(f, &partial).await;
    let r = s.try_finalize("missing-declaration").await;
    eprintln!(
        "reconciled caller conflicting_flags finalize={} rows={} projected_variants={accepted:?}",
        outcome(&r),
        workflow(f).await[5]
    );
    assert!(
        r.is_err() && accepted.is_empty(),
        "incomplete caller root still supports approval"
    );
}

async fn prepare_run(f: &Fixture) -> String {
    let sel = &f.selection;
    let p=send(&f.reads,A,"prepare-next","execution.prepare",json!({"claim_id":sel.claim_id,"expected_fence":sel.fence,
        "expected_lease_version":sel.lease_version,"input_digest":INPUT,"declared_scope":["src/api"]})).await.unwrap();
    string(&p["execution_id"])
}
async fn start_run(f: &Fixture, id: &str, version: &str) -> PgResult<Value> {
    let sel = &f.selection;
    send(&f.reads,A,"begin-next","execution.start",json!({"execution_mode":"caller_managed","execution_id":id,
        "claim_id":sel.claim_id,"expected_fence":sel.fence,"expected_lease_version":sel.lease_version,"expected_execution_version":version})).await
}
async fn report_run(
    f: &Fixture,
    id: &str,
    key: &str,
    version: &str,
    stopped: bool,
) -> PgResult<Value> {
    let sel = &f.selection;
    send(&f.reads,A,key,"execution.report",json!({"execution_id":id,"expected_execution_version":version,
        "observed_paths":["src/api/result.json"],"outcome":"succeeded","output_digest":f.evidence["artifact_digest"],
        "note":"Recorded the package and its observed output.",
        "workspace_settlement":{"workspace_id":"synthetic-workspace-a","input_digest":INPUT,"environment_digest":"c".repeat(64),
           "claim_id":sel.claim_id,"expected_fence":sel.fence,"expected_lease_version":sel.lease_version,
           "executor_stopped":stopped,"no_external_effects":true}})).await
}
fn invalid_numbers() -> Vec<String> {
    [
        "0",
        "01",
        "+2",
        "2 ",
        "２",
        "000000000000000001",
        "1000000000000000000",
        "9223372036854775807",
    ]
    .map(String::from)
    .to_vec()
}
async fn versions(db: &Client, id: &str) -> Value {
    db.query_one("SELECT coalesce(jsonb_agg(payload_json->'execution_version' ORDER BY created_at,id),'[]'::jsonb) FROM awr_team.execution_receipts WHERE execution_id=$1",&[&id]).await.unwrap().get(0)
}

#[tokio::test]
async fn writer_numeric_domains_and_terminal_counter() {
    let s = source().await;
    let f = &s.f;
    let id = prepare_run(f).await;
    let v = start_run(f, &id, "1").await.unwrap();
    assert_eq!(v["state"], "running");
    operator_fixture(f).await;
    for (i, bad) in invalid_numbers().iter().enumerate() {
        let n = bad.parse::<i64>().ok().filter(|n| *n > 0).unwrap_or(2);
        set_counter(&f.admin, &id, n).await;
        let before = run_status(&f.admin, &id).await;
        let direct = report_run(f, &id, &format!("report-invalid-{i}"), bad, true).await;
        let observed = reconcile(f, &id, bad, &format!("reconcile-invalid-{i}"), true).await;
        eprintln!(
            "decimal value={bad:?} report={} reconcile={} unchanged={}",
            outcome(&direct),
            outcome(&observed),
            before == run_status(&f.admin, &id).await
        );
        assert!(direct.is_err() && observed.is_err());
        assert_eq!(before, run_status(&f.admin, &id).await);
        assert_eq!(versions(&f.admin, &id).await, json!([]));
    }
    set_counter(&f.admin, &id, LIMIT).await;
    let settled = report_run(f, &id, "terminal-report", &LIMIT.to_string(), true)
        .await
        .unwrap();
    eprintln!(
        "terminal report settled={} receipt_versions={} runtime={}",
        settled["effects_settled"],
        versions(&f.admin, &id).await,
        run_status(&f.admin, &id).await
    );
    assert_eq!(settled["effects_settled"], true);
    assert_eq!(versions(&f.admin, &id).await, json!([LIMIT.to_string()]));
    assert_eq!(settled["execution_version"], (LIMIT + 1).to_string());
}

#[tokio::test]
async fn an_admitted_execution_has_a_representable_next_report() {
    let mut unreportable = vec![];
    for n in [LIMIT - 1, LIMIT, LIMIT + 1, i64::MAX - 1, i64::MAX] {
        let s = source().await;
        let f = &s.f;
        let id = prepare_run(f).await;
        set_counter(&f.admin, &id, n).await;
        let before = run_status(&f.admin, &id).await;
        let started = start_run(f, &id, &n.to_string()).await;
        let Ok(ref started_value) = started else {
            eprintln!(
                "start n={n} result={} state_unchanged={}",
                outcome(&started),
                run_status(&f.admin, &id).await == before
            );
            assert!(n >= LIMIT && run_status(&f.admin, &id).await == before);
            continue;
        };
        let next = string(&started_value["execution_version"]);
        let report = report_run(f, &id, "record-next", &next, true).await;
        let mut recovery_result = "unneeded".to_string();
        if report.is_err() {
            operator_fixture(f).await;
            let r = reconcile(f, &id, &next, "settle-next", true).await;
            recovery_result = outcome(&r);
            if r.is_err() {
                unreportable.push(n)
            }
        }
        eprintln!(
            "start n={n} result=ok next={next} report={} reconcile={recovery_result} [state,version,settled,receipts,held_resources,recovery_blocked]={}",
            outcome(&report),
            run_status(&f.admin, &id).await
        );
        if n == LIMIT - 1 {
            assert!(report.is_ok())
        }
    }
    assert!(
        unreportable.is_empty(),
        "accepted starts with no reportable running version {unreportable:?}"
    );
}

#[tokio::test]
async fn an_unsettled_receipt_leaves_room_for_reconciliation() {
    let mut blocked = Vec::new();
    for (name, n) in [
        ("report-control", LIMIT - 1),
        ("report", LIMIT),
        ("reconcile-control", LIMIT - 1),
        ("reconcile", LIMIT),
    ] {
        let s = source().await;
        let f = &s.f;
        let id = prepare_run(f).await;
        start_run(f, &id, "1").await.unwrap();
        operator_fixture(f).await;
        set_counter(&f.admin, &id, n).await;
        let first = if name.starts_with("report") {
            report_run(f, &id, "pending-report", &n.to_string(), false).await
        } else {
            reconcile(f, &id, &n.to_string(), "pending-observation", false).await
        };
        if first.is_err() {
            eprintln!(
                "{name} initial={n} first={} runtime={}",
                outcome(&first),
                run_status(&f.admin, &id).await
            );
            assert_eq!(n, LIMIT);
            continue;
        }
        let pending = run_status(&f.admin, &id).await;
        assert_eq!(pending[0], "unknown");
        let next = string(&pending[1]);
        let end = reconcile(f, &id, &next, "finished-observation", true).await;
        let after = run_status(&f.admin, &id).await;
        eprintln!(
            "{name} initial={n} first=ok pending={pending} reconcile={} after={after} receipt_versions={}",
            outcome(&end),
            versions(&f.admin, &id).await
        );
        if end.is_err() || after[0] != "succeeded" || after[5] != false {
            blocked.push(name)
        }
    }
    assert!(
        blocked.is_empty(),
        "unknown state cannot be reconciled at the resulting version {blocked:?}"
    );
}

#[tokio::test]
async fn attestation_receipt_domain_and_follow_up() {
    let mut blocked = vec![];
    for (n, stopped) in [(LIMIT, true), (LIMIT - 1, false), (LIMIT, false)] {
        let (_guard, db, _, store) = setup().await;
        fixture::enable_writes(&db).await;
        db.batch_execute("UPDATE awr_team.actors SET kind='system' WHERE id='agent';
            UPDATE awr_team.workstream_grants SET can_attest_execution=true,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
        let lease = send(
            &store,
            A,
            "acquire",
            "claim.acquire",
            json!({"ttl_seconds":600}),
        )
        .await
        .unwrap();
        let mut args = json!({"claim_id":lease["claim_id"],"expected_fence":lease["fence"],"expected_lease_version":lease["lease_version"]});
        let mut prep = args.clone();
        prep["input_digest"] = json!(INPUT);
        prep["declared_scope"] = json!(["src/api"]);
        let first = send(&store, A, "ready", "execution.prepare", prep)
            .await
            .unwrap();
        let id = string(&first["execution_id"]);
        args["execution_id"] = json!(id);
        args["expected_execution_version"] = first["execution_version"].clone();
        args["execution_mode"] = json!("caller_managed");
        let begun = send(&store, A, "start", "execution.start", args)
            .await
            .unwrap();
        assert_eq!(begun["result_authority"], "trusted_executor");
        let request = |v: &str, done: bool| {
            json!({"execution_id":id,"expected_execution_version":v,
            "facts":{"outcome":"succeeded","input_digest":INPUT,"output_digest":"b".repeat(64),"environment_digest":"c".repeat(64),
            "observed_paths":["src/api/result.json"],"executor_stopped":done,"note":"Measured the output package and current process state."}})
        };
        for (i, bad) in invalid_numbers().iter().enumerate() {
            let num = bad.parse::<i64>().ok().filter(|v| *v > 0).unwrap_or(2);
            set_counter(&db, &id, num).await;
            let initial = run_status(&db, &id).await;
            let r = send(
                &store,
                A,
                &format!("bad-attest-{i}"),
                "execution.attest",
                request(bad, true),
            )
            .await;
            eprintln!(
                "attest expected={bad:?} result={} unchanged={}",
                outcome(&r),
                run_status(&db, &id).await == initial
            );
            assert!(r.is_err() && run_status(&db, &id).await == initial);
        }
        set_counter(&db, &id, n).await;
        let ack = send(
            &store,
            A,
            "attest",
            "execution.attest",
            request(&n.to_string(), stopped),
        )
        .await;
        eprintln!(
            "attest n={n} stopped={stopped} result={} runtime={} receipt_versions={}",
            outcome(&ack),
            run_status(&db, &id).await,
            versions(&db, &id).await
        );
        if stopped {
            assert_eq!(ack.unwrap()["state"], "succeeded");
            assert_eq!(versions(&db, &id).await, json!([n.to_string()]));
        } else if let Ok(v) = ack {
            let final_ack = send(
                &store,
                A,
                "attest-again",
                "execution.attest",
                request(&string(&v["execution_version"]), true),
            )
            .await;
            eprintln!(
                "attest subsequent n={} result={} runtime={}",
                v["execution_version"],
                outcome(&final_ack),
                run_status(&db, &id).await
            );
            if final_ack.is_err() {
                blocked.push(n)
            }
        }
    }
    assert!(
        blocked.is_empty(),
        "attestation left an unrepresentable version {blocked:?}"
    );
}

async fn successor(s: &SourceFixture) -> (SourceStore, String, awr_team::SourceActivationPlan) {
    let f = &s.f;
    let c = &f.selection;
    send(&f.reads,A,"release-source","claim.release",json!({"claim_id":c.claim_id,"expected_fence":c.fence,"expected_lease_version":c.lease_version})).await.unwrap();
    let path = s.root.0.join("ledger.yaml");
    let prev = std::fs::read_to_string(&path).unwrap();
    let next = prev.replace("paths: [src/api]", "paths: [src/api, src/reports]");
    assert_ne!(next, prev);
    std::fs::write(path, next).unwrap();
    let package = awr_source::prepare_publish_from_server_directory(
        &s.root.0,
        "ledger.yaml",
        PROJECT,
        &Default::default(),
    )
    .unwrap();
    let source = SourceStore::from_config(f.config.clone());
    let request = IngestRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        actor_id: "supervisor".into(),
        parser_version: package.parser_version,
        files: package
            .files
            .into_iter()
            .map(|entry| SourceFile {
                path: entry.path,
                bytes: entry.bytes,
            })
            .collect(),
    };
    let (draft, _) = source.ingest_publish_candidate(request).await.unwrap();
    source
        .approve(
            TENANT,
            PROJECT,
            &draft.proposal_id,
            "integrator",
            &draft.manifest_digest,
        )
        .await
        .unwrap();
    let plan = awr_team::SourceActivationPlan {
        expected_authority_epoch: draft.base_epoch,
        parser_version: draft.parser_version,
        approved_candidate_digest: draft.manifest_digest.clone(),
        candidate_digest: draft.manifest_digest,
    };
    (source, draft.proposal_id, plan)
}
async fn active(f: &Fixture) -> String {
    f.admin
        .query_one(
            "SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0)
}
#[tokio::test]
async fn source_activation_respects_the_terminal_version_domain() {
    let s = source().await;
    let f = &s.f;
    let mut root = caller(f).await;
    let id = string(&root["execution_id"]);
    let (store, proposal, plan) = successor(&s).await;
    let start = active(f).await;
    for (v, n, expected) in [
        (json!(2), 3, false),
        (json!("02"), 3, false),
        (json!("+2"), 3, false),
        (json!("２"), 3, false),
        (json!((LIMIT + 1).to_string()), LIMIT + 2, false),
        (json!(LIMIT.to_string()), LIMIT, false),
        (json!(LIMIT.to_string()), LIMIT + 1, true),
    ] {
        root["execution_version"] = v.clone();
        put_caller(f, &root).await;
        set_counter(&f.admin, &id, n).await;
        let p = projection(f).await;
        let a = store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &proposal, &plan)
            .await;
        let changed = active(f).await != start;
        eprintln!(
            "activation version={v} runtime={n} approved={} result={} changed={changed}",
            p["approved"]["status"],
            outcome(&a)
        );
        assert_eq!(p["approved"]["status"] == "satisfied", expected);
        assert_eq!(a.is_ok(), expected);
        assert_eq!(changed, expected);
    }
}
#[tokio::test]
async fn activation_uses_a_consistent_terminal_report() {
    let mut differing = vec![];
    for field in [
        "terminal_reported",
        "artifact_verified",
        "session_version",
        "declarations",
    ] {
        let s = source().await;
        let f = &s.f;
        let mut root = caller(f).await;
        let (store, proposal, plan) = successor(&s).await;
        let old = active(f).await;
        assert_eq!(projection(f).await["approved"]["status"], "satisfied");
        match field {
            "terminal_reported" => root[field] = json!(false),
            "artifact_verified" => root[field] = json!(true),
            "session_version" => root[field] = json!("0"),
            _ => {
                root["workspace_settlement"]
                    .as_object_mut()
                    .unwrap()
                    .remove("no_external_effects");
            }
        }
        put_caller(f, &root).await;
        let p = projection(f).await;
        let result = store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &proposal, &plan)
            .await;
        let changed = active(f).await != old;
        eprintln!(
            "activation terminal shape field={field} approved={} result={} snapshot_changed={changed}",
            p["approved"]["status"],
            outcome(&result)
        );
        assert_eq!(result.is_ok(), changed);
        assert_ne!(p["approved"]["status"], "satisfied");
        if changed {
            differing.push(field)
        }
    }
    assert!(
        differing.is_empty(),
        "source activated using inconsistent terminal fields {differing:?}"
    );
}

async fn next_candidate(f: &Fixture) -> String {
    let mut req = f.selection.clone();
    req.expected_selected_digest = Some(f.request.candidate_digest.clone());
    req.request_id = "select-second".into();
    req.candidate.binding.candidate_version = "2".into();
    req.candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap()
        .value = "d".repeat(64);
    let result = f
        .store
        .select_candidate(TENANT, PROJECT, A, req)
        .await
        .unwrap();
    assert_eq!(result["data"]["selection_version"], "2");
    string(&result["data"]["candidate_digest"])
}
async fn selection_row(f: &Fixture) -> Value {
    data(&f.admin,"SELECT jsonb_build_array(selection_version,binding_digest) FROM awr_team.delivery_selections WHERE work_id='a'").await
}
#[tokio::test]
async fn returning_to_an_older_candidate_checks_its_stored_body() {
    let mut selected_invalid = vec![];
    for kind in ["unchanged", "manifest", "target", "revision"] {
        let s = source().await;
        let f = &s.f;
        let second = next_candidate(f).await;
        let before = selection_row(f).await;
        assert_eq!(before, json!([2, second]));
        let original = json!(f.selection.candidate);
        let mut older = original.clone();
        match kind {
            "manifest" => {
                older["manifest"]["entries"][0]["locator"] =
                    json!("git-path:src/api/different.json")
            }
            "target" => older["binding"]["target"]["reference"] = json!("old-release"),
            "revision" => older["binding"]["source_revision"]["value"] = json!("b".repeat(64)),
            _ => {}
        }
        body(f, &older).await;
        // The neutral view also reads the previous review. Check the selected row in the schedule.
        let current_job = schedule(f).await.unwrap();
        assert_eq!(current_job["selection"]["candidate_digest"], second);
        assert_eq!(current_job["selection_state"], "current");
        let original_view = view(f, "delivery.neutral.inspect", "").await;
        eprintln!(
            "reselection {kind} initial_schedule=current initial_inspect={}",
            outcome(&original_view)
        );
        let mut req = f.selection.clone();
        req.expected_selected_digest = Some(second.clone());
        req.request_id = "restore-previous".into();
        let result = f.store.select_candidate(TENANT, PROJECT, A, req).await;
        let after = selection_row(f).await;
        let read = view(f, "delivery.neutral.inspect", "").await;
        let reserve = reservation(f, "reserve-after-return").await;
        let mut recovery = "not needed".to_owned();
        if kind != "unchanged" && result.is_ok() {
            let mut repair = f.selection.clone();
            repair.request_id = "select-replacement".into();
            repair.expected_selected_digest = Some(f.request.candidate_digest.clone());
            repair.candidate.binding.candidate_version = "3".into();
            recovery = outcome(&f.store.select_candidate(TENANT, PROJECT, A, repair).await);
        }
        eprintln!(
            "reselection {kind} before_version={} result={} receipt_state={} after_version={} original_selected={} inspect={} reserve={} replacement={recovery}",
            before[0],
            outcome(&result),
            result
                .as_ref()
                .ok()
                .map(|v| v["data"]["state"].clone())
                .unwrap_or_default(),
            after[0],
            after[1] == f.request.candidate_digest,
            outcome(&read),
            outcome(&reserve)
        );
        if kind == "unchanged" {
            assert!(result.is_ok() && read.is_ok() && reserve.is_ok());
            assert_eq!(after, json!([3, f.request.candidate_digest]));
        } else if result.is_ok() || after != before {
            selected_invalid.push(kind)
        }
        body(f, &original).await;
        assert!(view(f, "delivery.neutral.inspect", "").await.is_ok());
    }
    assert!(
        selected_invalid.is_empty(),
        "selection committed an invalid retained candidate {selected_invalid:?}"
    );
}
#[tokio::test]
async fn original_dispatch_inspection_checks_the_retained_candidate_before_reservation() {
    let mut drift = vec![];
    for case in ["control", "manifest", "revision"] {
        let s = source().await;
        let f = &s.f;
        let (id, _, _) = dispatch(f).await;
        let orig = json!(f.selection.candidate);
        let mut c = orig.clone();
        match case {
            "manifest" => c["manifest"]["entries"][0]["artifact_id"] = json!("later-package"),
            "revision" => c["binding"]["source_revision"]["value"] = json!("f".repeat(64)),
            _ => {}
        }
        body(f, &c).await;
        let initial = effects(f).await;
        let gen_query = "SELECT to_jsonb(inspection_generation) FROM awr_team.delivery_connectors WHERE id='git'";
        let previous_gen = data(&f.admin, gen_query).await;
        let req = ReserveDeliveryInspection {
            request_id: "reserve-result".into(),
            read_set: f.set.clone(),
            candidate_digest: f.request.candidate_digest.clone(),
            connector_id: "git".into(),
            connector_version: "1".into(),
            lease_seconds: 60,
        };
        let r = f
            .store
            .reserve_integration_inspection(TENANT, PROJECT, WORKER, &id, req)
            .await;
        let mut applied = false;
        let mut result = "none".to_string();
        if let Ok(row) = &r {
            let req = IngestDeliveryFacts {
                request_id: "record-result".into(),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                inspection_id: string(&row["data"]["inspection_id"]),
                event_id: "observe-result".into(),
                records: vec![DeliveryEnvelope {
                    protocol: DELIVERY_PROTOCOL.into(),
                    protocol_version: DELIVERY_PROTOCOL_VERSION,
                    record: f.observation(&id, IntegrationOutcome::Applied),
                }],
            };
            let recorded = f.store.ingest_facts(TENANT, PROJECT, WORKER, req).await;
            result = outcome(&recorded);
            applied =
                recorded.is_ok_and(|v| v["data"]["observation_receipt"]["state"] == "applied");
        }
        let after = effects(f).await;
        let current_gen = data(&f.admin, gen_query).await;
        let detail = view(f, "delivery.integration.inspect", &id).await;
        eprintln!(
            "original inspection {case} detail={} reserved={} ingest={result} applied={applied} inspections_before={} inspections_after={} generation_before={previous_gen} generation_after={current_gen} guard={}",
            outcome(&detail),
            outcome(&r),
            initial[3],
            after[3],
            f.guards().await
        );
        if case == "control" {
            assert!(applied && r.is_ok() && detail.is_ok())
        } else if r.is_ok() || after != initial || previous_gen != current_gen {
            drift.push(case)
        }
        body(f, &orig).await;
    }
    assert!(
        drift.is_empty(),
        "original inspection reserved a generation for an unreadable candidate {drift:?}"
    );
}

#[tokio::test]
async fn execution_cancellation_preserves_a_reportable_version() {
    let mut stuck = vec![];
    for n in [LIMIT - 1, LIMIT] {
        let s = source().await;
        let f = &s.f;
        let id = prepare_run(f).await;
        start_run(f, &id, "1").await.unwrap();
        set_counter(&f.admin, &id, n).await;
        let cancel = send(
            &f.reads,
            A,
            "request-stop",
            "execution.cancel",
            json!({"execution_id":id,"expected_execution_version":n.to_string()}),
        )
        .await;
        let state = run_status(&f.admin, &id).await;
        let finish = report_run(f, &id, "final-observation", &string(&state[1]), true).await;
        let after = run_status(&f.admin, &id).await;
        eprintln!(
            "execution.cancel n={n} result={} pending={state} terminal_report={} after={after}",
            outcome(&cancel),
            outcome(&finish)
        );
        if cancel.is_ok() && finish.is_err() {
            stuck.push(n)
        }
    }
    assert!(
        stuck.is_empty(),
        "a cancellation request stranded the running execution {stuck:?}"
    );
}

#[tokio::test]
async fn current_checks_and_published_facts_use_the_same_semantic_slot() {
    let mut published = vec![];
    for variant in [
        "control",
        "unrelated_check",
        "unrelated_observation",
        "unlisted_fact",
    ] {
        let s = source().await;
        let f = &s.f;
        let fact = if variant == "unrelated_observation" {
            outside(f).await
        } else {
            string(
                &data(
                    &f.admin,
                    "SELECT to_jsonb(fact_id) FROM awr_team.delivery_fact_heads",
                )
                .await,
            )
        };
        if variant == "unlisted_fact" {
            alter_head(f, &fact, "receipt").await
        } else if variant != "control" {
            let topic = if variant == "unrelated_observation" {
                "integration_observation"
            } else {
                "verification"
            };
            let other = request_hash(&json!([topic, "different-slot"])).unwrap();
            for (table, key) in [("delivery_fact_heads", "fact_id"), ("delivery_facts", "id")] {
                let stmt = format!("UPDATE awr_team.{table} SET slot=$1 WHERE {key}=$2");
                assert_eq!(f.admin.execute(&stmt, &[&other, &fact]).await.unwrap(), 1);
            }
        }
        let live = current(f, &fact).await;
        let file = s.root.0.join("ledger.yaml");
        let before = std::fs::read(&file).unwrap();
        let staged = publication(&s, "stage-note", None).await;
        assert_eq!(before, std::fs::read(&file).unwrap());
        let mut committed = false;
        if let Ok(prepared) = &staged {
            let step = &prepared["data"];
            let write = f
                .store
                .write_source_publication(TENANT, PROJECT, WORKER, s.step("write-note", step))
                .await;
            if write.is_ok() {
                let confirmation = f
                    .store
                    .confirm_source_publication(
                        TENANT,
                        PROJECT,
                        WORKER,
                        s.step("confirm-note", step),
                    )
                    .await;
                committed = confirmation.is_ok_and(|v| v["data"]["phase"] == "confirmed");
            }
        }
        let on_disk = std::fs::read_to_string(&file).unwrap().contains(&fact);
        let status = f
            .store
            .source_publication_status(TENANT, PROJECT, WORKER, "a")
            .await
            .unwrap();
        eprintln!(
            "source note case={variant} neutral_current={live} prepare={} confirmed={committed} ledger_contains_fact={on_disk} source_synchronized={}",
            outcome(&staged),
            status["source_synchronized"]
        );
        if variant == "control" {
            assert!(live && committed && on_disk && status["source_synchronized"] == true)
        } else if on_disk {
            published.push(variant)
        }
    }
    assert!(
        published.is_empty(),
        "the temporary source ledger includes inconsistent facts {published:?}"
    );
}

#[tokio::test]
async fn source_write_and_confirmation_recheck_candidate_bytes() {
    let s = source().await;
    let f = &s.f;
    let receipt = string(&s.finalize("finalize-current").await["receipt_id"]);
    let file = s.root.0.join("ledger.yaml");
    let original = std::fs::read(&file).unwrap();
    let p = publication(&s, "prepare-write", Some(&receipt))
        .await
        .unwrap()["data"]
        .clone();
    let c = json!(f.selection.candidate);
    let mut changed = c.clone();
    changed["manifest"]["entries"][0]["sha256"] = json!("d".repeat(64));
    body(f, &changed).await;
    let write = f
        .store
        .write_source_publication(TENANT, PROJECT, WORKER, s.step("check-write", &p))
        .await;
    let unchanged = std::fs::read(&file).unwrap() == original;
    eprintln!(
        "candidate changed after preparation write={} source_unchanged={unchanged}",
        outcome(&write)
    );
    assert!(write.is_err() && unchanged);
    body(f, &c).await;
    let written = f
        .store
        .write_source_publication(TENANT, PROJECT, WORKER, s.step("write-restored", &p))
        .await;
    eprintln!("restored candidate write={}", outcome(&written));
    if written.is_err() {
        let phase = data(
            &f.admin,
            "SELECT to_jsonb(phase) FROM awr_team.delivery_source_publications",
        )
        .await;
        assert!(phase == "failed" || phase == "conflict");
        let retry = publication(&s, "prepare-again", Some(&receipt))
            .await
            .unwrap()["data"]
            .clone();
        f.store
            .write_source_publication(TENANT, PROJECT, WORKER, s.step("write-again", &retry))
            .await
            .unwrap();
        assert_ne!(original, std::fs::read(&file).unwrap());
        return;
    }
    let next = std::fs::read(&file).unwrap();
    assert_ne!(original, next);
    body(f, &changed).await;
    let ack = f
        .store
        .confirm_source_publication(TENANT, PROJECT, WORKER, s.step("check-confirm", &p))
        .await;
    let phase = data(
        &f.admin,
        "SELECT to_jsonb(phase) FROM awr_team.delivery_source_publications",
    )
    .await;
    eprintln!(
        "candidate changed after write confirm={} persisted_phase={phase}",
        outcome(&ack)
    );
    assert!(ack.is_err() && phase != "confirmed" && next == std::fs::read(&file).unwrap());
    body(f, &c).await;
}

#[tokio::test]
async fn new_check_after_dispatch_keeps_original_history_separate() {
    let s = source().await;
    let f = &s.f;
    let (id, _, permit) = dispatch(f).await;
    f.check("replacement-verification", VerificationOutcome::Passed)
        .await;
    let refreshed = f
        .store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await;
    assert!(refreshed.is_err());
    let result = f
        .ingest_record(
            "observed-later",
            f.observation(&id, IntegrationOutcome::Applied),
        )
        .await;
    let reply = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("historical", &id, &result),
        )
        .await
        .unwrap();
    let p = projection(f).await;
    let finish = s.try_finalize("finish-historical").await;
    let history = view(f, "delivery.integration.inspect", &id).await.unwrap();
    eprintln!(
        "new run after dispatch recheck={} original_run={} confirmation_current={} merged={} finalize={} receipts={}",
        outcome(&refreshed),
        history["integration_request"]["verified_checks"][0]["run_id"],
        reply["data"]["current"],
        p["merged"]["status"],
        outcome(&finish),
        workflow(f).await[5]
    );
    assert_eq!(
        history["integration_request"]["verified_checks"][0]["run_id"],
        RUN_ID
    );
    assert_eq!(reply["data"]["current"], false);
    assert!(finish.is_err() && p["merged"]["status"] != "satisfied");
    s.assert_no_completion().await;
}

#[tokio::test]
async fn original_observation_receipt_and_confirmation_refer_to_the_same_fact() {
    let mut credited = Vec::new();
    for field in [
        "control",
        "fact_ids",
        "inspection_id",
        "candidate_digest",
        "generation",
        "connector_id",
        "state",
    ] {
        let s = source().await;
        let f = &s.f;
        let (id, _, _) = dispatch(f).await;
        let fact = f
            .ingest_record(
                "observed-package",
                f.observation(&id, IntegrationOutcome::Applied),
            )
            .await;
        let mut inbox:Value=f.admin.query_one("SELECT receipt_json FROM awr_team.delivery_inbox WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$1)",&[&fact]).await.unwrap().get(0);
        assert_eq!(inbox["fact_ids"][0], fact);
        if field != "control" {
            inbox[field] = match field {
                "fact_ids" => json!([]),
                "candidate_digest" => json!("d".repeat(64)),
                "generation" => json!("15"),
                "state" => json!("superseded"),
                _ => json!("other-record"),
            };
            assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET receipt_json=$1 WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$2)",&[&inbox,&fact]).await.unwrap(),1);
        }
        let neutral = current(f, &fact).await;
        let r = f
            .store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("check-receipt", &id, &fact),
            )
            .await;
        let confirmed = r.as_ref().is_ok_and(|v| v["data"]["current"] == true);
        let p = projection(f).await;
        let finish = s.try_finalize("complete-receipt").await;
        eprintln!(
            "observation receipt {field} neutral_current={neutral} confirmed_current={confirmed} merged={} finalize={} rows={}",
            p["merged"]["status"],
            outcome(&finish),
            workflow(f).await[5]
        );
        if field == "control" {
            assert!(confirmed && finish.is_ok() && neutral)
        } else if confirmed || finish.is_ok() || p["merged"]["status"] == "satisfied" {
            credited.push(field)
        }
    }
    assert!(
        credited.is_empty(),
        "a contradictory inbox receipt still backs the confirmation {credited:?}"
    );
}

#[tokio::test]
async fn terminal_report_writer_requires_the_declaration_before_reconciliation() {
    let s = source().await;
    let f = &s.f;
    let id = prepare_run(f).await;
    let started = start_run(f, &id, "1").await.unwrap();
    let version = string(&started["execution_version"]);
    let status = run_status(&f.admin, &id).await;
    let args = json!({"execution_id":id,"expected_execution_version":version,"outcome":"succeeded","output_digest":f.evidence["artifact_digest"],"observed_paths":["src/api/result.json"],"note":"Checked the output files."});
    let no_declaration = send(&f.reads, A, "missing-workspace", "execution.report", args).await;
    eprintln!(
        "caller writer missing declaration={} state_unchanged={}",
        outcome(&no_declaration),
        status == run_status(&f.admin, &id).await
    );
    assert!(no_declaration.is_err() && status == run_status(&f.admin, &id).await);
    let stored = report_run(f, &id, "missing-workspace", &version, false)
        .await
        .unwrap();
    assert_eq!(stored["state"], "unknown");
    let v: Value = f
        .admin
        .query_one(
            "SELECT payload_json FROM awr_team.execution_receipts WHERE execution_id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        v.get("workspace_settlement").is_some()
            && v.get("input_digest").is_none()
            && v.get("environment_digest").is_none()
    );
    assert_eq!(v["effects_settled"], false);
    assert_eq!(v["terminal_reported"], true);
    assert_eq!(v["artifact_verified"], false);
    operator_fixture(f).await;
    let done = reconcile(
        f,
        &id,
        &string(&stored["execution_version"]),
        "resolve-report",
        true,
    )
    .await
    .unwrap();
    eprintln!(
        "caller writer declaration present flags=[{},{},{}] reconciled_state={}",
        v["effects_settled"], v["terminal_reported"], v["artifact_verified"], done["state"]
    );
    assert_eq!(done["state"], "succeeded");
}

#[tokio::test]
async fn confirmed_eligibility_still_identifies_its_original_verification() {
    let mut inconsistent = Vec::new();
    for field in [
        "control",
        "absent",
        "empty",
        "fact_id",
        "generation",
        "envelope_digest",
    ] {
        let s = source().await;
        let f = &s.f;
        let id = f.integrate().await;
        let mut row = record(f).await;
        let retained = data(&f.admin,"SELECT jsonb_build_array(f.id,x.generation::text,f.envelope_json) FROM awr_team.delivery_facts f JOIN awr_team.delivery_inbox i ON i.id=f.inbox_id JOIN awr_team.delivery_inspections x ON x.id=i.inspection_id WHERE f.envelope_json#>>'{record,kind}'='verification'").await;
        let refs = &row["eligibility"]["verification_facts"];
        assert_eq!(refs.as_array().unwrap().len(), 1);
        assert_eq!(refs[0]["fact_id"], retained[0]);
        assert_eq!(refs[0]["generation"], retained[1]);
        assert_eq!(
            refs[0]["envelope_digest"],
            request_hash(&retained[2]).unwrap()
        );
        assert_eq!(
            row["request"]["request"]["verified_checks"][0]["run_id"],
            retained[2]["record"]["data"]["run_id"]
        );
        match field {
            "control" => {}
            "absent" => {
                row["eligibility"]
                    .as_object_mut()
                    .unwrap()
                    .remove("verification_facts");
            }
            "empty" => row["eligibility"]["verification_facts"] = json!([]),
            "fact_id" => row["eligibility"]["verification_facts"][0][field] = json!("unused-fact"),
            "generation" => row["eligibility"]["verification_facts"][0][field] = json!("82"),
            _ => row["eligibility"]["verification_facts"][0][field] = json!("e".repeat(64)),
        }
        let digest = json!(request_hash(&row["eligibility"]).unwrap());
        assert_eq!(digest == row["digest"], field == "control");
        row["digest"] = digest.clone();
        row["dispatch"]["data"]["eligibility_digest"] = digest;
        save(f, &row).await;
        assert_eq!(record(f).await, row);
        let detail = view(f, "delivery.integration.inspect", &id).await;
        let live = detail.as_ref().is_ok_and(|v| v["current_binding"] == true);
        let jobs = schedule(f).await;
        let p = projection(f).await;
        let r = s.try_finalize("complete-fact-reference").await;
        let count = workflow(f).await[5].clone();
        eprintln!(
            "eligibility evidence {field} detail_current={live} schedule={} merged={} finalize={} receipts={count}",
            outcome(&jobs),
            p["merged"]["status"],
            outcome(&r)
        );
        if field == "control" {
            assert!(r.is_ok() && live && jobs.is_ok() && count == 1);
        } else if live || p["merged"]["status"] == "satisfied" || r.is_ok() || count != 0 {
            inconsistent.push(field);
        }
    }
    assert!(
        inconsistent.is_empty(),
        "unresolved original verification references received current credit {inconsistent:?}"
    );
}

#[tokio::test]
async fn rewritten_content_uses_the_recorded_observation_and_proof_batch() {
    let mut inconsistent = vec![];
    for case in [
        "control",
        "generation",
        "fact_slot",
        "head_slot",
        "both_slots",
        "proof_unlisted",
        "inspection",
        "superseded",
    ] {
        let f = integration_fixture::setup_content_integration().await;
        second_connector(&f).await;
        let (id, _, _) = dispatch(&f).await;
        let pair = f.rewritten_records(&id);
        let ids = f.ingest_records("revised-package", pair).await;
        assert_eq!(ids.len(), 2);
        let obs = &ids[0];
        let proof = &ids[1];
        let inbox:Value = f.admin.query_one("SELECT i.receipt_json FROM awr_team.delivery_inbox i JOIN awr_team.delivery_facts f ON f.inbox_id=i.id WHERE f.id=$1",&[&proof]).await.unwrap().get(0);
        assert_eq!(inbox["fact_ids"], json!(ids));
        assert!(current(&f, proof).await);
        match case {
            "both_slots" => {
                let other = request_hash(&json!([
                    "integration_content_proof",
                    "fixture://different-result"
                ]))
                .unwrap();
                assert_eq!(
                    f.admin
                        .execute(
                            "UPDATE awr_team.delivery_facts SET slot=$1 WHERE id=$2",
                            &[&other, &proof]
                        )
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(
                    f.admin
                        .execute(
                            "UPDATE awr_team.delivery_fact_heads SET slot=$1 WHERE fact_id=$2",
                            &[&other, &proof]
                        )
                        .await
                        .unwrap(),
                    1
                );
            }
            "proof_unlisted" => {
                assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{fact_ids}',$1) WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$2)",&[&json!([obs]),&proof]).await.unwrap(),1);
            }
            _ => alter_head(&f, proof, case).await,
        }
        let proof_live = current(&f, proof).await;
        let obs_live = current(&f, obs).await;
        let r = f
            .store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("match-batch", &id, obs),
            )
            .await;
        let bound = r
            .as_ref()
            .is_ok_and(|v| v["data"]["content_proof"]["fact_id"] == *proof);
        let credited = r.as_ref().is_ok_and(|v| v["data"]["current"] == true);
        let p = projection(&f).await;
        eprintln!(
            "content batch {case} proof_coordinates={} observation_current={obs_live} proof_current={proof_live} confirm={} proof_linked={bound} confirmed_current={credited} merged={}",
            coordinates(&f, proof).await,
            outcome(&r),
            p["merged"]["status"]
        );
        // Historical proof resolution uses the batch. A head-only change must still remove current head status.
        if case == "control" {
            assert!(
                obs_live && proof_live && bound && credited && p["merged"]["status"] == "satisfied"
            );
        } else if matches!(case, "generation" | "head_slot") {
            assert!(!proof_live);
        } else if credited || proof_live || p["merged"]["status"] == "satisfied" {
            inconsistent.push(case);
        }
    }
    assert!(
        inconsistent.is_empty(),
        "inconsistent proof or observation batch credited {inconsistent:?}"
    );
}

#[tokio::test]
async fn activation_compares_the_admitted_policy_with_the_original_contract() {
    let mut accepted = vec![];
    for case in ["control", "receipt_only", "other_mode", "unrecognized_mode"] {
        let s = source().await;
        let f = &s.f;
        let mut report = caller(f).await;
        let (store, proposal, plan) = successor(&s).await;
        let original = active(f).await;
        let contract = data(&f.admin, "SELECT contract_json->'execution_settlement' FROM awr_team.work_contracts c JOIN awr_team.projects p ON p.id=c.project_id AND p.tenant_id=c.tenant_id AND p.active_snapshot_id=c.snapshot_id WHERE c.work_id='a'").await;
        assert_eq!(contract, report["settlement_policy"]);
        assert_eq!(contract["mode"], "independent_workspace_v1");
        let stored_sql = "SELECT settlement_policy_json FROM awr_team.executions WHERE work_id='a'";
        assert_eq!(data(&f.admin, stored_sql).await, contract);
        if case != "control" {
            report["settlement_policy"]["mode"] = json!(if case == "unrecognized_mode" {
                "unsupported_mode"
            } else {
                "independent_workspace_v2"
            });
            if case != "receipt_only" {
                let changed = f.admin.execute("UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'", &[&report["settlement_policy"]]).await;
                if case == "unrecognized_mode" {
                    let error = changed
                        .expect_err("unsupported policy should be refused by the execution row");
                    assert_eq!(
                        error.as_db_error().and_then(|e| e.constraint()),
                        Some("executions_settlement_policy_check")
                    );
                    assert_eq!(data(&f.admin, stored_sql).await, contract);
                    assert_eq!(active(f).await, original);
                    eprintln!(
                        "activation policy {case} database_constraint=executions_settlement_policy_check record_unchanged=true"
                    );
                    continue;
                }
                assert_eq!(changed.unwrap(), 1);
            }
            put_caller(f, &report).await;
        }
        let recorded = data(&f.admin, stored_sql).await;
        let p = projection(f).await;
        let activated = store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &proposal, &plan)
            .await;
        let changed = active(f).await != original;
        eprintln!(
            "activation policy {case} contract={} execution={} receipt={} approved={} result={} snapshot_changed={changed}",
            contract["mode"],
            recorded["mode"],
            report["settlement_policy"]["mode"],
            p["approved"]["status"],
            outcome(&activated)
        );
        assert_eq!(activated.is_ok(), changed);
        if case == "control" {
            assert!(changed && p["approved"]["status"] == "satisfied");
        } else if changed || p["approved"]["status"] == "satisfied" {
            accepted.push(case);
        }
    }
    assert!(
        accepted.is_empty(),
        "activation retained a policy different from the original work contract {accepted:?}"
    );
}
