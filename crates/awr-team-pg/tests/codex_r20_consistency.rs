//! Independent PostgreSQL consistency checks for Round 20.
//! Each test uses the shared fixture's process-local database and regenerated schema.
//! SQL adjustments model persisted disagreements. Production stores perform the decisions.
#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use acceptance::SourceFixture;
use awr_team::{SourceActivationPlan, delivery::*, request_hash};
use awr_team_pg::*;
use fixture::{A, PROJECT as P, PROJECT, TENANT as T, TENANT, command, prepare, query, setup};
use integration_fixture::{Fixture, SUPERVISOR as LEAD, WORKER as BOT};
use serde_json::{Value, json};
use tokio_postgres::Client;

const MAX: i64 = 999_999_999_999_999_999;
const PASS: &str = "package-run-twenty";
fn key(v: &Value) -> String {
    v.as_str().expect("expected a text identifier").into()
}
fn status<T>(v: &PgResult<T>) -> String {
    v.as_ref()
        .map(|_| "ok".to_string())
        .unwrap_or_else(|e| format!("{e:?}"))
}
fn includes(v: &Value, k: &str, expected: &Value) -> bool {
    match v {
        Value::Object(m) => {
            m.get(k) == Some(expected) || m.values().any(|x| includes(x, k, expected))
        }
        Value::Array(xs) => xs.iter().any(|x| includes(x, k, expected)),
        _ => false,
    }
}
async fn package() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    x.f.check(PASS, VerificationOutcome::Passed).await;
    x
}
async fn one(c: &Client, sql: &str) {
    assert_eq!(
        c.execute(sql, &[]).await.unwrap(),
        1,
        "expected one changed row for {sql}"
    );
}
async fn scalar(c: &Client, sql: &str) -> Value {
    c.query_one(sql, &[]).await.unwrap().get(0)
}
async fn fact_change(f: &Fixture, id: &str, sql: &str) {
    assert_eq!(
        f.admin.execute(sql, &[&id]).await.unwrap(),
        1,
        "expected one fact-related row for {sql}"
    );
}
async fn snapshot(f: &Fixture) -> Value {
    scalar(&f.admin,"SELECT jsonb_build_object(
    'guard',(SELECT count(*) FROM awr_team.delivery_integration_target_guards),
    'intents',(SELECT jsonb_agg(jsonb_build_array(state,lease_id,dispatched_at,confirmation_fact_id,confirmation_current) ORDER BY id) FROM awr_team.delivery_integration_intents),
    'selection',(SELECT jsonb_build_array(selection_version,binding_digest) FROM awr_team.delivery_selections WHERE work_id='a'),
    'generation',(SELECT inspection_generation FROM awr_team.delivery_connectors WHERE id='git'),
    'inspections',(SELECT count(*) FROM awr_team.delivery_inspections),
    'completions',(SELECT count(*) FROM awr_team.completion_receipts),
    'journal',(SELECT count(*) FROM awr_team.delivery_sync_requests),
    'events',(SELECT count(*) FROM awr_team.events))").await
}
async fn projection(f: &Fixture) -> Value {
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    serde_json::to_value(store.five_fact_projection(T, P, "a").await.unwrap()).unwrap()
}
async fn view(f: &Fixture, op: &str) -> PgResult<Value> {
    let mut q = fixture::query(op);
    if op != "work.inbox" {
        q.work_id = Some("a".into())
    }
    let mut out = f.reads.query(T, P, LEAD, q).await?;
    Ok(out["data"].take())
}
async fn inspect(f: &Fixture, id: &str) -> PgResult<Value> {
    f.store.inspect_integration(T, P, LEAD, "a", id).await
}
async fn jobs(f: &Fixture) -> PgResult<Value> {
    f.store
        .schedule(
            T,
            P,
            BOT,
            DeliveryScheduleQuery {
                work_id: "a".into(),
                connector_id: "git".into(),
                limit: 10,
                cursor: None,
            },
        )
        .await
}
async fn begin(f: &Fixture) -> (String, String) {
    let i = key(&f.prepared().await["integration_id"]);
    let l = key(&f.leased(&i).await["lease_id"]);
    (i, l)
}
async fn issue(f: &Fixture, i: &str, l: &str, k: &str) -> PgResult<DeliveryIntegrationDispatch> {
    f.store
        .dispatch_integration(T, P, BOT, f.dispatch_request(k, i, l))
        .await
}
async fn withdraw(f: &Fixture, id: &str, req: &str) -> PgResult<Value> {
    f.store
        .reject_prepared_integration(
            T,
            P,
            LEAD,
            RejectPreparedDeliveryIntegration {
                request_id: req.into(),
                read_set: f.set.clone(),
                integration_id: id.into(),
                reason: "Withdraw this package for a revised review.".into(),
            },
        )
        .await
}
async fn confirm(f: &Fixture, id: &str, fact: &str, k: &str) -> PgResult<Value> {
    f.store
        .confirm_integration(T, P, BOT, f.confirm_request(k, id, fact))
        .await
}
async fn original_inspection(f: &Fixture, i: &str, k: &str) -> PgResult<Value> {
    let request = ReserveDeliveryInspection {
        request_id: k.into(),
        read_set: f.set.clone(),
        connector_version: f.request.connector_version.clone(),
        connector_id: f.request.connector_id.clone(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 45,
    };
    f.store
        .reserve_integration_inspection(T, P, BOT, i, request)
        .await
}
async fn observation(f: &Fixture, i: &str, outcome: IntegrationOutcome, name: &str) -> String {
    f.ingest_record(name, f.observation(i, outcome)).await
}
async fn dispatched(f: &Fixture) -> (String, String) {
    let (i, l) = begin(f).await;
    assert!(
        issue(f, &i, &l, "first-send")
            .await
            .unwrap()
            .permit
            .is_some()
    );
    (i, l)
}
async fn active_check_views(f: &Fixture, run: &str) -> Vec<&'static str> {
    let mut shown = vec![];
    for op in [
        "work.prepare",
        "work.observe",
        "work.snapshot",
        "work.inbox",
    ] {
        let d = view(f, op).await.unwrap();
        let live = if op == "work.snapshot" {
            &d["observation"]["collaboration"]
        } else if op == "work.inbox" {
            &d
        } else {
            &d["collaboration"]
        };
        if includes(live, "run_id", &json!(run)) {
            shown.push(op)
        }
    }
    shown
}
async fn neutral_current(f: &Fixture, id: &str) -> bool {
    let v = view(f, "delivery.neutral.inspect").await.unwrap();
    v["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["fact_id"] == id && r["current"] == true)
}
async fn published(f: &Fixture, id: &str) -> bool {
    f.admin.query_one("SELECT EXISTS(SELECT FROM awr_team.delivery_source_publications WHERE note_json->'fact_ids' ? $1)",&[&id]).await.unwrap().get(0)
}
async fn publish_observation(x: &SourceFixture, req: &str) -> PgResult<Value> {
    let mut request = x.request(req, "observation").await;
    request.completion_receipt_id = None;
    x.f.store
        .prepare_source_publication(T, P, BOT, request)
        .await
}
async fn verification_id(f: &Fixture) -> String {
    key(&scalar(&f.admin,"SELECT to_jsonb(id) FROM awr_team.delivery_facts WHERE envelope_json#>>'{record,kind}'='verification'").await)
}
async fn inbox_receipt(f: &Fixture, id: &str) -> Value {
    f.admin.query_one("SELECT i.receipt_json FROM awr_team.delivery_facts f JOIN awr_team.delivery_inbox i ON i.id=f.inbox_id WHERE f.id=$1",&[&id]).await.unwrap().get(0)
}
async fn write_inbox(f: &Fixture, id: &str, v: &Value) {
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET receipt_json=$2 WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$1)",&[&id,v]).await.unwrap(),1)
}

#[tokio::test]
async fn competing_dispatch_and_terminal_rejection_preserve_one_permit() {
    let f = integration_fixture::setup_integration().await;
    let (i, l) = begin(&f).await;
    let (left, right) = tokio::join!(issue(&f, &i, &l, "left"), issue(&f, &i, &l, "right"));
    let outcomes = [left, right];
    let permits = outcomes
        .iter()
        .filter(|v| v.as_ref().is_ok_and(|d| d.permit.is_some()))
        .count();
    eprintln!(
        "competing requests results={:?} permits={permits}",
        outcomes.iter().map(status).collect::<Vec<_>>()
    );
    assert_eq!(permits, 1);
    for name in ["left", "right", "new-id"] {
        assert!(issue(&f, &i, &l, name).await.unwrap().permit.is_none());
    }
    let prior = snapshot(&f).await;
    assert!(withdraw(&f, &i, "withdraw-late").await.is_err());
    assert_eq!(snapshot(&f).await, prior);
    for (n, (outcome, expected)) in [
        (IntegrationOutcome::Pending, "dispatched"),
        (IntegrationOutcome::Unknown, "unknown"),
        (IntegrationOutcome::Rejected, "rejected"),
    ]
    .into_iter()
    .enumerate()
    {
        let fact = observation(&f, &i, outcome, &format!("step-{n}")).await;
        let ack = confirm(&f, &i, &fact, &format!("confirm-{n}"))
            .await
            .unwrap();
        let detail = inspect(&f, &i).await.unwrap();
        assert_eq!(ack["data"]["state"], expected);
        assert_eq!(detail["state"], expected);
        assert_eq!(detail["confirmation_fact_id"], fact);
        assert_eq!(detail["dispatch_receipt"]["data"]["lease_id"], l);
        assert_eq!(f.guards().await, i64::from(n < 2));
        eprintln!(
            "observation {n} state={expected} guard_count={}",
            f.guards().await
        );
    }
    one(
        &f.admin,
        "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=NULL",
    )
    .await;
    assert!(matches!(
        inspect(&f, &i).await,
        Err(PgError::SourceDivergence)
    ));
    assert!(matches!(jobs(&f).await, Err(PgError::SourceDivergence)));
}

#[tokio::test]
async fn one_dispatch_marker_blocks_all_pre_dispatch_transitions() {
    let f = integration_fixture::setup_integration().await;
    let (i, l) = begin(&f).await;
    for (k, sql) in [
        (
            "time",
            "UPDATE awr_team.delivery_integration_intents SET dispatched_at=clock_timestamp()",
        ),
        (
            "receipt",
            "UPDATE awr_team.delivery_integration_intents SET dispatched_at=NULL,dispatch_receipt_json='{}'",
        ),
    ] {
        one(&f.admin, sql).await;
        let before = snapshot(&f).await;
        let send = issue(&f, &i, &l, &format!("send-{k}")).await;
        let stop = withdraw(&f, &i, &format!("withdraw-{k}")).await;
        let lease = f
            .store
            .lease_integration(T, P, BOT, f.lease_request(&format!("renew-{k}"), &i))
            .await;
        eprintln!(
            "partial marker {k} lease={} dispatch={} withdrawal={}",
            status(&lease),
            status(&send),
            status(&stop)
        );
        assert!(
            matches!(send, Err(PgError::SourceDivergence))
                && matches!(stop, Err(PgError::SourceDivergence))
                && matches!(lease, Err(PgError::SourceDivergence))
        );
        assert_eq!(snapshot(&f).await, before);
    }
    one(
        &f.admin,
        "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=NULL",
    )
    .await;
    assert_eq!(
        withdraw(&f, &i, "withdraw-ready").await.unwrap()["data"]["before_dispatch"],
        true
    );
    assert_eq!(f.guards().await, 0);
    assert!(issue(&f, &i, &l, "after-withdrawal").await.is_err());
}

#[tokio::test]
async fn committed_dispatch_still_has_a_unique_permit_after_an_older_row_is_restored() {
    let f = integration_fixture::setup_integration().await;
    let (i, l) = dispatched(&f).await;
    let original = issue(&f, &i, &l, "first-send").await.unwrap();
    assert!(original.permit.is_none());
    one(&f.admin,"UPDATE awr_team.delivery_integration_intents SET state='leased',dispatched_at=NULL,dispatch_receipt_json=NULL").await;
    let retry = issue(&f, &i, &l, "second-send").await;
    let fresh = retry.as_ref().is_ok_and(|r| r.permit.is_some());
    let journal=scalar(&f.admin,"SELECT jsonb_build_array(count(*),count(DISTINCT result_json#>>'{data,lease_id}'),count(DISTINCT result_json#>>'{data,integration_id}')) FROM awr_team.delivery_sync_requests WHERE result_json->>'op'='delivery.integration.dispatch'").await;
    let rechecked = if let Some(p) = retry.as_ref().ok().and_then(|r| r.permit.as_ref()) {
        f.store.recheck_integration(T, P, BOT, p).await.is_ok()
    } else {
        false
    };
    eprintln!(
        "original permit=true exact_replay_permit=false new_request={} new_permit={fresh} rechecked={rechecked} [receipts,leases,intents]={journal}",
        status(&retry)
    );
    assert!(
        !fresh && journal[0] == 1,
        "a previously dispatched lease received a second permit"
    );
}

#[tokio::test]
async fn withdrawn_lease_cannot_dispatch_while_another_intent_owns_the_target() {
    let f = integration_fixture::setup_integration().await;
    let (i, l) = begin(&f).await;
    withdraw(&f, &i, "withdraw-before-send").await.unwrap();
    assert!(issue(&f, &i, &l, "closed").await.is_err());
    let mut r = f.request.clone();
    r.request_id = "replacement".into();
    let second = f.store.prepare_integration(T, P, LEAD, r).await.unwrap();
    let other = key(&second["data"]["integration_id"]);
    assert_ne!(other, i);
    let newer = f
        .store
        .lease_integration(T, P, BOT, f.lease_request("new-lease", &other))
        .await
        .unwrap();
    let l2 = key(&newer["data"]["lease_id"]);
    fact_change(
        &f,
        &i,
        "UPDATE awr_team.delivery_integration_intents SET state='leased' WHERE id=$1",
    )
    .await;
    let a = issue(&f, &i, &l, "prior-lease").await;
    let b = issue(&f, &other, &l2, "current-lease").await;
    let mut allowed = vec![];
    for result in [&a, &b] {
        let valid = if let Some(p) = result.as_ref().ok().and_then(|r| r.permit.as_ref()) {
            f.store.recheck_integration(T, P, BOT, p).await.is_ok()
        } else {
            false
        };
        allowed.push(valid);
    }
    let owner = scalar(
        &f.admin,
        "SELECT to_jsonb(intent_id) FROM awr_team.delivery_integration_target_guards",
    )
    .await;
    assert_eq!(owner, other);
    eprintln!(
        "guard belongs to replacement=true prior_dispatch={} replacement_dispatch={} permit_rechecks={allowed:?}",
        status(&a),
        status(&b)
    );
    assert!(
        !a.as_ref().is_ok_and(|r| r.permit.is_some()),
        "withdrawn intent received a permit without owning the target"
    );
}

#[tokio::test]
async fn dispatch_receipt_metadata_stays_consistent_with_the_durable_result() {
    let f = integration_fixture::setup_integration().await;
    let (i, l) = dispatched(&f).await;
    let original = inspect(&f, &i).await.unwrap()["dispatch_receipt"].clone();
    let mut differences = vec![];
    for (index, (pointer, field)) in [
        ("/data/state", "prepared"),
        ("/data/lease_id", "previous"),
        ("/op", "delivery.integration.lease"),
        ("/work_id", "c"),
        ("/request_id", "other-send"),
        ("/source_snapshot_id", "other-snapshot"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut copy = original.clone();
        *copy.pointer_mut(pointer).unwrap() = json!(field);
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=$1",
                    &[&copy]
                )
                .await
                .unwrap(),
            1
        );
        let read = inspect(&f, &i).await;
        let queue = jobs(&f).await;
        let exact = issue(&f, &i, &l, "first-send").await.unwrap();
        let newer = issue(&f, &i, &l, &format!("read-{index}")).await;
        assert!(exact.permit.is_none() && !newer.as_ref().is_ok_and(|r| r.permit.is_some()));
        let differs = newer
            .as_ref()
            .is_ok_and(|r| r.receipt.pointer(pointer) != exact.receipt.pointer(pointer));
        eprintln!(
            "dispatch {pointer} inspect={} schedule={} different_request={} differs_from_commit={differs}",
            status(&read),
            status(&queue),
            status(&newer)
        );
        if differs || read.is_ok() || queue.is_ok() {
            differences.push(pointer)
        }
    }
    assert!(
        differences.is_empty(),
        "accepted conflicting dispatch metadata {differences:?}"
    );
}

#[tokio::test]
async fn confirmation_outcome_and_intent_state_agree_in_all_current_views() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = dispatched(f).await;
    let rejected = observation(f, &i, IntegrationOutcome::Rejected, "refusal").await;
    let ack = confirm(f, &i, &rejected, "record-refusal").await.unwrap();
    assert_eq!(ack["data"]["state"], "rejected");
    assert_eq!(ack["data"]["current"], true);
    one(
        &f.admin,
        "UPDATE awr_team.delivery_integration_intents SET state='confirmed'",
    )
    .await;
    let detail = inspect(f, &i).await;
    let scheduled = jobs(f).await;
    let d = detail.as_ref().ok().cloned().unwrap_or_default();
    let mut live = vec![];
    for op in [
        "work.prepare",
        "work.observe",
        "work.snapshot",
        "work.inbox",
        "delivery.neutral.inspect",
    ] {
        if let Ok(v) = view(f, op).await
            && includes(&v, "current_binding", &json!(true))
            && includes(&v, "state", &json!("confirmed"))
        {
            live.push(op)
        }
    }
    let p = projection(f).await;
    let finalize = x.try_finalize("finalize-refused").await;
    eprintln!(
        "stored outcome=rejected inspect={} state={} observation={} confirmation_current={} schedule={} current confirmed views={live:?} merged={} finalize={}",
        status(&detail),
        d["state"],
        d["confirmation"]["envelope"]["record"]["data"]["outcome"],
        d["confirmation_current"],
        status(&scheduled),
        p["merged"]["status"],
        status(&finalize)
    );
    assert!(finalize.is_err() && p["merged"]["status"] != "satisfied");
    assert!(
        detail.is_err() && scheduled.is_err() && live.is_empty(),
        "rejected confirmation was shown as current and confirmed"
    );
}

#[tokio::test]
async fn confirmation_marker_on_a_lease_prevents_dispatch() {
    let f = integration_fixture::setup_integration().await;
    let (i, l) = begin(&f).await;
    let fact = observation(
        &f,
        &i,
        IntegrationOutcome::Unknown,
        "unexpected-observation",
    )
    .await;
    fact_change(&f,&fact,"UPDATE awr_team.delivery_integration_intents SET confirmation_fact_id=$1,confirmation_current=true").await;
    let detail = inspect(&f, &i).await;
    let new = issue(&f, &i, &l, "dispatch-with-confirmation").await;
    let permitted = new.as_ref().is_ok_and(|r| r.permit.is_some());
    eprintln!(
        "lease has an existing unknown confirmation inspect={} dispatch={} permit={permitted}",
        status(&detail),
        status(&new)
    );
    assert!(
        detail.is_err() && !permitted,
        "dispatch accepted confirmation metadata in the leased state"
    );
}

async fn require_ineligible(f: &Fixture, i: &str, label: &str) {
    let detail = inspect(f, i).await;
    let scheduled = jobs(f).await;
    let observed = view(f, "work.observe").await;
    let current = observed
        .as_ref()
        .is_ok_and(|v| includes(v, "current_binding", &json!(true)));
    let before = snapshot(f).await;
    let reservation = original_inspection(f, i, &format!("inspect-{label}")).await;
    eprintln!(
        "pinned {label} inspect={} schedule={} observation_current={current} reservation={}",
        status(&detail),
        status(&scheduled),
        status(&reservation)
    );
    assert!(
        matches!(detail, Err(PgError::SourceDivergence))
            && matches!(scheduled, Err(PgError::SourceDivergence))
            && !current
    );
    assert!(matches!(reservation, Err(PgError::SourceDivergence)));
    assert_eq!(before, snapshot(f).await);
}

#[tokio::test]
async fn historical_check_resolution_is_independent_of_new_heads() {
    let x = package().await;
    let f = &x.f;
    let old = verification_id(f).await;
    let i = f.integrate().await;
    let newer = f.check("package-repeat", VerificationOutcome::Passed).await;
    assert_ne!(old, newer);
    assert!(neutral_current(f, &newer).await && !neutral_current(f, &old).await);
    assert!(inspect(f, &i).await.is_ok() && jobs(f).await.is_ok());
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    let original = inbox_receipt(f, &old).await;
    for field in [
        "receipt_id",
        "connector_id",
        "inspection_id",
        "generation",
        "state",
        "candidate_digest",
        "selection_version",
        "source_snapshot_id",
        "fact_source",
        "fact_ids",
    ] {
        let mut changed = original.clone();
        changed.as_object_mut().unwrap().remove(field).unwrap();
        write_inbox(f, &old, &changed).await;
        require_ineligible(f, &i, field).await;
        let p = projection(f).await;
        assert_ne!(p["merged"]["status"], "satisfied");
        assert!(neutral_current(f, &newer).await);
        let result = x.try_finalize(&format!("close-missing-{field}")).await;
        assert!(result.is_err());
        assert_eq!(snapshot(f).await["completions"], 0);
    }
    write_inbox(f, &old, &original).await;
    let row = f
        .admin
        .query_one(
            "SELECT envelope_json,slot FROM awr_team.delivery_facts WHERE id=$1",
            &[&old],
        )
        .await
        .unwrap();
    let env: Value = row.get(0);
    let slot: String = row.get(1);
    for (label, sql) in [
        (
            "retained-slot",
            "UPDATE awr_team.delivery_facts SET slot=repeat('e',64) WHERE id=$1",
        ),
        (
            "run",
            "UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,run_id}','\"package-repeat\"') WHERE id=$1",
        ),
        (
            "envelope",
            "UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,provenance,reference}','\"fixture://other\"') WHERE id=$1",
        ),
        (
            "failed",
            "UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,outcome}','\"failed\"') WHERE id=$1",
        ),
    ] {
        fact_change(f, &old, sql).await;
        require_ineligible(f, &i, label).await;
        assert_ne!(projection(f).await["merged"]["status"], "satisfied");
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.delivery_facts SET slot=$2,envelope_json=$3 WHERE id=$1",
                    &[&old, &slot, &env]
                )
                .await
                .unwrap(),
            1
        );
    }
    fact_change(f,&old,"UPDATE awr_team.delivery_inspections SET ownership_version=ownership_version+1 WHERE id=(SELECT inspection_id FROM awr_team.delivery_inbox i JOIN awr_team.delivery_facts d ON d.inbox_id=i.id WHERE d.id=$1)").await;
    require_ineligible(f, &i, "historical-owner").await;
    fact_change(f,&old,"UPDATE awr_team.delivery_inspections SET ownership_version=ownership_version-1 WHERE id=(SELECT inspection_id FROM awr_team.delivery_inbox i JOIN awr_team.delivery_facts d ON d.inbox_id=i.id WHERE d.id=$1)").await;
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    x.try_finalize("close-restored").await.unwrap();
    eprintln!(
        "restored original plus later verification, completion_count={}",
        snapshot(f).await["completions"]
    );
}

#[tokio::test]
async fn pinned_fact_count_identity_generation_and_run_match_before_a_lease() {
    let f = integration_fixture::setup_integration().await;
    let i = key(&f.prepared().await["integration_id"]);
    let row = f
        .admin
        .query_one(
            "SELECT eligibility_json,request_json FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap();
    let eligibility: Value = row.get(0);
    let request: Value = row.get(1);
    let update = "UPDATE awr_team.delivery_integration_intents SET eligibility_json=$1,eligibility_digest=$2,request_json=$3";
    for reason in [
        "empty",
        "extra",
        "generation",
        "absent",
        "digest",
        "check",
        "different-run",
        "no-checks",
    ] {
        let mut e = eligibility.clone();
        let mut q = request.clone();
        let v = &mut e["verification_facts"];
        let pair = json!([v[0], v[0]]);
        match reason {
            "empty" => *v = json!([]),
            "extra" => *v = pair,
            "generation" => v[0]["generation"] = json!("01"),
            "absent" => v[0]["fact_id"] = json!("not-recorded"),
            "digest" => v[0]["envelope_digest"] = json!("4".repeat(64)),
            "check" => q["request"]["verified_checks"][0]["check"] = json!("alternate"),
            "different-run" => q["request"]["verified_checks"][0]["run_id"] = json!("later"),
            _ => {
                q["request"]["verified_checks"] = json!([]);
                *v = json!([]);
            }
        }
        f.admin
            .execute(update, &[&e, &request_hash(&e).unwrap(), &q])
            .await
            .unwrap();
        let before = snapshot(&f).await;
        let lease = f
            .store
            .lease_integration(T, P, BOT, f.lease_request(&format!("lease-{reason}"), &i))
            .await;
        let read = inspect(&f, &i).await;
        let queue = jobs(&f).await;
        let stop = withdraw(&f, &i, &format!("withdraw-{reason}")).await;
        eprintln!(
            "pinned {reason} lease={} withdraw={} inspect={} schedule={}",
            status(&lease),
            status(&stop),
            status(&read),
            status(&queue)
        );
        assert!(lease.is_err() && read.is_err() && queue.is_err() && stop.is_err());
        assert_eq!(before, snapshot(&f).await);
    }
    f.admin
        .execute(
            update,
            &[&eligibility, &request_hash(&eligibility).unwrap(), &request],
        )
        .await
        .unwrap();
    assert_eq!(f.leased(&i).await["state"], "leased");
}

#[tokio::test]
async fn confirmation_receipt_source_is_checked_before_and_after_confirmation() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = dispatched(f).await;
    let obs = observation(f, &i, IntegrationOutcome::Applied, "apply-identity").await;
    let original = inbox_receipt(f, &obs).await;
    assert_eq!(original["fact_source"], "adapter_observation");
    let mut changed = original.clone();
    changed["fact_source"] = json!("caller_declared");
    write_inbox(f, &obs, &changed).await;
    let before = confirm(f, &i, &obs, "confirm-changed").await;
    assert!(matches!(before, Err(PgError::EvidenceInvalid)));
    assert_eq!(f.guards().await, 1);
    write_inbox(f, &obs, &original).await;
    let valid = confirm(f, &i, &obs, "confirm-restored").await.unwrap();
    assert_eq!(valid["data"]["current"], true);
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    write_inbox(f, &obs, &changed).await;
    let current = neutral_current(f, &obs).await;
    let p = projection(f).await;
    let end = x.try_finalize("finish-source-disagreement").await;
    let stored = snapshot(f).await;
    eprintln!(
        "confirmation receipt fact_source=caller_declared before={} after neutral_current={current} merged={} automatically_verified={} finalization={} stored_completions={}",
        status(&before),
        p["merged"]["status"],
        p["merged"]["automatically_verified"],
        status(&end),
        stored["completions"]
    );
    assert!(
        !current
            && p["merged"]["status"] != "satisfied"
            && end.is_err()
            && stored["completions"] == 0,
        "same inconsistent receipt received credit after confirmation"
    );
}

#[tokio::test]
async fn rewritten_content_requires_one_batch_with_both_original_fact_ids() {
    let f = integration_fixture::setup_content_integration().await;
    let (i, _) = dispatched(&f).await;
    let ids = f
        .ingest_records("content-result", f.rewritten_records(&i))
        .await;
    let original = inbox_receipt(&f, &ids[0]).await;
    assert_eq!(original["fact_ids"], json!(ids));
    for keep in [0, 1] {
        let mut reduced = original.clone();
        reduced["fact_ids"] = json!([ids[keep]]);
        write_inbox(&f, &ids[0], &reduced).await;
        let r = confirm(&f, &i, &ids[0], &format!("incomplete-{keep}")).await;
        eprintln!(
            "content receipt retained member={keep} confirmation={}",
            status(&r)
        );
        assert!(r.is_err() && f.guards().await == 1);
    }
    write_inbox(&f, &ids[0], &original).await;
    let slot: String = f
        .admin
        .query_one(
            "SELECT slot FROM awr_team.delivery_facts WHERE id=$1",
            &[&ids[1]],
        )
        .await
        .unwrap()
        .get(0);
    fact_change(
        &f,
        &ids[1],
        "UPDATE awr_team.delivery_facts SET slot=repeat('7',64) WHERE id=$1",
    )
    .await;
    assert!(confirm(&f, &i, &ids[0], "wrong-proof-slot").await.is_err());
    f.admin
        .execute(
            "UPDATE awr_team.delivery_facts SET slot=$1 WHERE id=$2",
            &[&slot, &ids[1]],
        )
        .await
        .unwrap();
    let r = confirm(&f, &i, &ids[0], "matched").await.unwrap();
    assert_eq!(r["data"]["content_proof"]["fact_id"], ids[1]);
    assert_eq!(projection(&f).await["merged"]["status"], "satisfied");
    let mut reduced = original.clone();
    reduced["fact_ids"] = json!([ids[0]]);
    write_inbox(&f, &ids[0], &reduced).await;
    let after = projection(&f).await;
    eprintln!(
        "confirmed content receipt without proof id merged={}",
        after["merged"]["status"]
    );
    assert_ne!(after["merged"]["status"], "satisfied");
}

async fn external(f: &Fixture, name: &str) -> String {
    let DeliveryRecord::IntegrationObservation(mut o) =
        f.observation(name, IntegrationOutcome::Applied)
    else {
        unreachable!()
    };
    o.request_id = None;
    f.ingest_record(name, DeliveryRecord::IntegrationObservation(o))
        .await
}
#[tokio::test]
async fn empty_receipt_cannot_restore_credit_to_a_noncanonical_external_observation() {
    let x = package().await;
    let f = &x.f;
    let id = external(f, "outcome-without-request").await;
    let original = projection(f).await;
    assert_eq!(original["merged"]["status"], "satisfied");
    assert!(neutral_current(f, &id).await);
    fact_change(
        f,
        &id,
        "UPDATE awr_team.delivery_facts SET slot='other-observation' WHERE id=$1",
    )
    .await;
    fact_change(
        f,
        &id,
        "UPDATE awr_team.delivery_fact_heads SET slot='other-observation' WHERE fact_id=$1",
    )
    .await;
    let first = projection(f).await;
    assert_ne!(first["merged"]["status"], "satisfied");
    write_inbox(f, &id, &json!({})).await;
    let p = projection(f).await;
    let current = neutral_current(f, &id).await;
    let prepared = publish_observation(&x, "publish-external").await;
    let in_note = published(f, &id).await;
    eprintln!(
        "external merge control={} changed_slot={} changed_slot_and_empty_receipt={} automatic={} current={current} publication={} included={in_note}",
        original["merged"]["status"],
        first["merged"]["status"],
        p["merged"]["status"],
        p["merged"]["automatically_verified"],
        status(&prepared)
    );
    assert!(
        !current && !in_note && p["merged"]["status"] != "satisfied",
        "clearing the receipt restored automatic merge credit"
    );
}

async fn verify_observation_order(f: &Fixture, earlier: &str, later: &str) {
    let row=f.admin.query_one(
        "SELECT count(DISTINCT (b.connector_id,d.slot,d.envelope_json#>>'{record,data,request_id}')),
            max(x.generation) FILTER (WHERE d.id=$1),max(x.generation) FILTER (WHERE d.id=$2),
            count(*) FILTER (WHERE h.fact_id=$2)
         FROM awr_team.delivery_facts d JOIN awr_team.delivery_inbox b ON b.id=d.inbox_id
         JOIN awr_team.delivery_inspections x ON x.id=b.inspection_id
         LEFT JOIN awr_team.delivery_fact_heads h ON h.fact_id=d.id
         WHERE d.id IN ($1,$2) AND b.state='applied'", &[&earlier,&later]).await.unwrap();
    let (keys, first, second, heads) = (
        row.get::<_, i64>(0),
        row.get::<_, i64>(1),
        row.get::<_, i64>(2),
        row.get::<_, i64>(3),
    );
    eprintln!(
        "distinct connector, slot and request tuples={keys} original_generation={first} newer_generation={second} newer_is_head={heads}"
    );
    assert!(keys == 1 && first < second && heads == 1);
}

#[tokio::test]
async fn newer_rejection_is_visible_when_recording_an_older_applied_observation() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = dispatched(f).await;
    let prior = observation(f, &i, IntegrationOutcome::Applied, "observed-apply").await;
    let latest = observation(f, &i, IntegrationOutcome::Rejected, "observed-refusal").await;
    assert!(!neutral_current(f, &prior).await && neutral_current(f, &latest).await);
    verify_observation_order(f, &prior, &latest).await;
    let ack = confirm(f, &i, &prior, "confirm-prior").await;
    let marked_current = ack.as_ref().is_ok_and(|r| r["data"]["current"] == true);
    let p = projection(f).await;
    let finish = x.try_finalize("finish-after-refusal").await;
    eprintln!(
        "same observation slot, two API submissions, latest=rejected earlier=applied earlier_head=false confirm={} marked_current={marked_current} merged={} finalize={} stored_completions={}",
        status(&ack),
        p["merged"]["status"],
        status(&finish),
        snapshot(f).await["completions"]
    );
    assert!(
        !marked_current && p["merged"]["status"] != "satisfied" && finish.is_err(),
        "earlier applied observation was credited despite a newer rejection at confirmation time"
    );
}

#[tokio::test]
async fn connector_and_slot_agreement_on_verification_and_source_notes() {
    for variant in [
        "baseline",
        "head",
        "inbox",
        "inspection",
        "slots",
        "receipt",
        "origin",
        "connector-work",
    ] {
        let x = package().await;
        let f = &x.f;
        let v = verification_id(f).await;
        let route = ConfigureDeliveryConnector {
            request_id: "add-mapping".into(),
            read_set: f.set.clone(),
            expected_connector_version: "0".into(),
            mapping: DeliveryConnectorMapping {
                connector_id: "review-copy".into(),
                provider: "local_git".into(),
                resource: f.selection.candidate.binding.target.resource.clone(),
                principal_actor_id: "integrator".into(),
                principal_client_id: "cli-worker".into(),
                fact_source: FactSource::AdapterObservation,
                enabled: true,
                source_locator: None,
            },
        };

        f.store.configure_connector(T, P, BOT, route).await.unwrap();
        let original = inbox_receipt(f, &v).await;
        match variant {
            "head"=>fact_change(f,&v,"UPDATE awr_team.delivery_fact_heads SET connector_id='review-copy' WHERE fact_id=$1").await,
            "inbox"=>fact_change(f,&v,"UPDATE awr_team.delivery_inbox SET connector_id='review-copy' WHERE id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$1)").await,
            "inspection"=>one(&f.admin,"UPDATE awr_team.delivery_inspections SET connector_id='review-copy' WHERE connector_id='git'").await,
            "slots"=>{
                fact_change(f,&v,"UPDATE awr_team.delivery_facts SET slot=repeat('1',64) WHERE id=$1").await;
                fact_change(f,&v,"UPDATE awr_team.delivery_fact_heads SET slot=repeat('1',64) WHERE fact_id=$1").await;
            },
            "receipt"=>{let mut copy=original;copy["selection_version"]=json!(1);write_inbox(f,&v,&copy).await;},
            "origin"=>fact_change(f,&v,"UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,provenance,source}','\"operator_recorded\"') WHERE id=$1").await,
            "connector-work"=>one(&f.admin,"UPDATE awr_team.delivery_connectors SET work_id='c' WHERE id='git'").await,
            _=>{}
        }
        let current = neutral_current(f, &v).await;
        let shown = active_check_views(f, PASS).await;
        let p = projection(f).await;
        let prep = f
            .store
            .prepare_integration(T, P, LEAD, f.request.clone())
            .await;
        let publication = publish_observation(&x, "publish-result").await;
        let included = published(f, &v).await;
        eprintln!(
            "verification {variant} neutral={current} shown={shown:?} verified_history={} prepare={} note={} included={included}",
            p["verified"]["status"],
            status(&prep),
            status(&publication)
        );
        if variant == "baseline" {
            assert!(current && shown.contains(&"work.observe") && prep.is_ok() && included);
        } else {
            assert!(
                !current && shown.is_empty() && prep.is_err() && !included,
                "inconsistent {variant} still received verification credit"
            );
        }
    }
}

#[tokio::test]
async fn event_and_input_identity_are_part_of_the_original_verification_receipt() {
    let mut retained = vec![];
    for k in [
        "event_id",
        "input_digest",
        "recorded_at_unix_ms",
        "fact_ids",
    ] {
        let x = package().await;
        let f = &x.f;
        let id = verification_id(f).await;
        let mut receipt = inbox_receipt(f, &id).await;
        let old = receipt[k].clone();
        receipt[k] = match k {
            "event_id" => json!("different-event"),
            "input_digest" => json!("0".repeat(64)),
            "recorded_at_unix_ms" => json!(0),
            "fact_ids" => json!([id, id, 123]),
            _ => unreachable!(),
        };
        assert_ne!(receipt[k], old);
        write_inbox(f, &id, &receipt).await;
        let now = neutral_current(f, &id).await;
        let visible = active_check_views(f, PASS).await;
        let summary = projection(f).await;
        let prepared = f
            .store
            .prepare_integration(T, P, LEAD, f.request.clone())
            .await;
        let mut permit = false;
        if let Ok(ref created) = prepared {
            let i = key(&created["data"]["integration_id"]);
            let l = f
                .store
                .lease_integration(T, P, BOT, f.lease_request("receipt-lease", &i))
                .await;
            if let Ok(v) = l {
                permit = issue(f, &i, &key(&v["data"]["lease_id"]), "receipt-dispatch")
                    .await
                    .is_ok_and(|d| d.permit.is_some());
            }
        }
        let note = publish_observation(&x, "record-results").await;
        let included = published(f, &id).await;
        eprintln!(
            "verification receipt field={k} current={now} views={visible:?} verified={} prepare={} permit={permit} publication={} included={included}",
            summary["verified"]["status"],
            status(&prepared),
            status(&note)
        );
        if now || permit || included {
            retained.push(k)
        }
    }
    assert!(
        retained.is_empty(),
        "inconsistent verification receipt fields received credit {retained:?}"
    );
}

async fn refresh_lease(f: &Fixture) -> DeliverySyncLease {
    let intents = f
        .store
        .sync_intents(T, P, BOT, f.set.workstream_id, 64, None)
        .await
        .unwrap();
    let source = intents["intents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["origin"] == "adapter_observation" && v["kind"] == "source")
        .max_by_key(|v| key(&v["generation"]).parse::<i64>().unwrap())
        .unwrap();
    f.store
        .claim_sync_intent(
            T,
            P,
            BOT,
            ClaimDeliverySyncIntent {
                request_id: "claim-recent".into(),
                worker_id: "publish-result".into(),
                read_set: serde_json::from_value(source["read_set"].clone()).unwrap(),
                intent_id: key(&source["intent_id"]),
                expected_fence: key(&source["fence"]),
                lease_seconds: 45,
            },
        )
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn source_refresh_uses_only_the_bound_inclusion_receipt() {
    let mut leaked = vec![];
    for field in [
        "control",
        "fact_ids",
        "source_snapshot_id",
        "connector_id",
        "fact_source",
        "event_id",
        "input_digest",
    ] {
        let x = package().await;
        let f = &x.f;
        let id = f.integrate().await;
        let done = x.try_finalize("record-completion").await.unwrap();
        let inclusion = observation(f, &id, IntegrationOutcome::Applied, "check-again").await;
        let lease = refresh_lease(f).await;
        if field != "control" {
            let mut v = inbox_receipt(f, &inclusion).await;
            v.as_object_mut().unwrap().remove(field).unwrap();
            write_inbox(f, &inclusion, &v).await;
        }
        let prepared = f.store.prepare_sync_source(T, P, BOT, &lease, 45).await;
        let row=scalar(&f.admin,"SELECT coalesce((SELECT note_json FROM awr_team.delivery_source_publications LIMIT 1),'null'::jsonb)").await;
        let retained =
            row["completion_reference"]["receipt_id"] == done["receipt"]["data"]["receipt_id"];
        let included = published(f, &inclusion).await;
        eprintln!(
            "refresh omitted={field} prepare={} carried_completion={retained} included_observation={included}",
            status(&prepared)
        );
        if field == "control" {
            assert!(retained && included && prepared.is_ok())
        } else if included || retained {
            leaked.push(field)
        }
    }
    assert!(
        leaked.is_empty(),
        "refresh carried a completion from incomplete inclusion receipts {leaked:?}"
    );
}

#[tokio::test]
async fn restored_candidate_body_is_required_before_reselection_and_inspection() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = dispatched(f).await;
    let mut alternate = f.selection.clone();
    alternate.request_id = "select-next-package".into();
    alternate.expected_selected_digest = Some(f.request.candidate_digest.clone());
    alternate.candidate.binding.candidate_version = "20".into();
    let next = f.store.select_candidate(T, P, A, alternate).await.unwrap();
    let mut back = f.selection.clone();
    back.expected_selected_digest = Some(key(&next["data"]["candidate_digest"]));
    let body = json!(back.candidate);
    for (n, pointer) in [
        "/manifest/entries/0/locator",
        "/binding/target/reference",
        "/binding/candidate_version",
    ]
    .into_iter()
    .enumerate()
    {
        let mut drift = body.clone();
        *drift.pointer_mut(pointer).unwrap() = json!("revision-20");
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE binding_digest=$2",
                    &[&drift, &f.request.candidate_digest]
                )
                .await
                .unwrap(),
            1
        );
        let before = snapshot(f).await;
        back.request_id = format!("return-to-package-{n}");
        let selected = f.store.select_candidate(T, P, A, back.clone()).await;
        let inspect = original_inspection(f, &i, &format!("inspect-package-{n}")).await;
        eprintln!(
            "candidate body {pointer} reselect={} inspection={} counts_unchanged={}",
            status(&selected),
            status(&inspect),
            before == snapshot(f).await
        );
        assert!(selected.is_err() && inspect.is_err());
        assert_eq!(before, snapshot(f).await);
    }
    f.admin
        .execute(
            "UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE binding_digest=$2",
            &[&body, &f.request.candidate_digest],
        )
        .await
        .unwrap();
    let normal = original_inspection(f, &i, "inspect-package-2")
        .await
        .unwrap();
    let again = original_inspection(f, &i, "inspect-package-2")
        .await
        .unwrap();
    assert_eq!(
        normal["data"]["inspection_id"],
        again["data"]["inspection_id"]
    );
    assert_eq!(
        f.store.select_candidate(T, P, A, back).await.unwrap()["data"]["selection_version"],
        "3"
    );
}

#[tokio::test]
async fn retained_candidate_columns_cannot_create_two_bodies_for_one_business_version() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = dispatched(f).await;
    let mut alternate = f.selection.clone();
    alternate.request_id = "initial-distinct-body".into();
    alternate.expected_selected_digest = Some(f.request.candidate_digest.clone());
    alternate
        .candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap()
        .value = "b".repeat(64);
    let baseline = f.store.select_candidate(T, P, A, alternate).await;
    eprintln!(
        "changed body with intact candidate version result={}",
        status(&baseline)
    );
    assert!(matches!(baseline, Err(PgError::IdempotencyConflict)));
    one(
        &f.admin,
        "UPDATE awr_team.delivery_candidates SET candidate_version='archived' WHERE work_id='a'",
    )
    .await;
    let before = snapshot(f).await;
    let inspect = original_inspection(f, &i, "inspect-column-version").await;
    let mut select = f.selection.clone();
    select.expected_selected_digest = Some(f.request.candidate_digest.clone());
    select.request_id = "reselect-column-version".into();
    let reused = f.store.select_candidate(T, P, A, select.clone()).await;
    let after = snapshot(f).await;
    select.request_id = "different-body-same-version".into();
    select
        .candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap()
        .value = "b".repeat(64);
    let another = f.store.select_candidate(T, P, A, select).await;
    let counts=scalar(&f.admin,"SELECT jsonb_build_array(count(*),count(DISTINCT (body_json#>>'{binding,candidate_id}',body_json#>>'{binding,candidate_version}')),count(DISTINCT binding_digest)) FROM awr_team.delivery_candidates").await;
    eprintln!(
        "version column differs from body inspection={} generation {} -> {} reselect={} changed-body selection={} [rows,body identities,digests]={counts}",
        status(&inspect),
        before["generation"],
        after["generation"],
        status(&reused),
        status(&another)
    );
    assert!(
        inspect.is_err() && reused.is_err() && another.is_err() && counts[0] == 1,
        "stored candidate identity was inconsistent with its immutable body"
    );
}

#[tokio::test]
async fn original_confirmation_cannot_release_a_target_against_a_later_applied_head() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = dispatched(f).await;
    let older = observation(f, &i, IntegrationOutcome::Rejected, "prior-rejection").await;
    let current = observation(f, &i, IntegrationOutcome::Applied, "later-application").await;
    assert!(neutral_current(f, &current).await && !neutral_current(f, &older).await);
    verify_observation_order(f, &older, &current).await;
    let result = confirm(f, &i, &older, "prior-decision").await;
    let guards = f.guards().await;
    let mut req = f.request.clone();
    req.request_id = "next-attempt".into();
    let replacement = f.store.prepare_integration(T, P, LEAD, req).await;
    let mut another_permit = false;
    if let Ok(ref receipt) = replacement {
        let second = key(&receipt["data"]["integration_id"]);
        let lease = f
            .store
            .lease_integration(T, P, BOT, f.lease_request("second-lease", &second))
            .await
            .unwrap();
        another_permit = issue(f, &second, &key(&lease["data"]["lease_id"]), "another-send")
            .await
            .unwrap()
            .permit
            .is_some();
    }
    eprintln!(
        "same observation slot latest=applied earlier=rejected confirmation={} guards_after_confirmation={guards} replacement={} replacement_permit={another_permit}",
        status(&result),
        status(&replacement)
    );
    assert!(
        guards == 1 && !another_permit,
        "a superseded rejection released the target and permitted a new attempt"
    );
}

async fn operate(
    store: &WorkstreamReadStore,
    actor: &str,
    action: &str,
    name: &str,
    mut input: Value,
) -> PgResult<Value> {
    let current = prepare(store, actor, "a").await;
    if matches!(
        action,
        "claim.acquire" | "execution.prepare" | "execution.start" | "execution.reconcile"
    ) {
        input["expected_work_version"] = current["data"]["runtime"]["work_version"]
            .as_str()
            .unwrap_or("0")
            .into();
    }
    input["session_id"] = if actor == LEAD {
        "session-supervisor"
    } else {
        "session-a"
    }
    .into();
    input["expected_session_version"] = "1".into();
    let cmd = command(&current, name, action, input);
    let mut response = store.commands().execute(T, P, actor, cmd).await?;
    Ok(response["receipt"]["data"].take())
}
async fn run_row(c: &Client, id: &str) -> Value {
    c.query_one("SELECT jsonb_build_object('state',e.state,'version',e.execution_version::text,'cancel',e.cancel_requested,'settled',e.workspace_effects_settled,
        'work_version',w.work_version,'blocked',w.recovery_blocked,
        'receipts',(SELECT jsonb_agg(r.payload_json->'execution_version' ORDER BY created_at,id) FROM awr_team.execution_receipts r WHERE r.execution_id=e.id),
        'reservations',(SELECT jsonb_agg(state ORDER BY id) FROM awr_team.resource_reservations WHERE execution_id=e.id))
        FROM awr_team.executions e JOIN awr_team.work_runtime w ON w.work_id=e.work_id WHERE e.id=$1",&[&id]).await.unwrap().get(0)
}
async fn set_version(c: &Client, id: &str, n: i64) {
    assert_eq!(
        c.execute(
            "UPDATE awr_team.executions SET execution_version=$2 WHERE id=$1",
            &[&id, &n]
        )
        .await
        .unwrap(),
        1
    );
}
fn claim_args(f: &Fixture) -> Value {
    json!({"claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version})
}
async fn prepared_run(store: &WorkstreamReadStore, mut args: Value) -> String {
    args["declared_scope"] = json!(["src/api"]);
    args["input_digest"] = json!(integration_fixture::INPUT);
    key(
        &operate(store, A, "execution.prepare", "prepare-round-twenty", args)
            .await
            .unwrap()["execution_id"],
    )
}
async fn start(
    store: &WorkstreamReadStore,
    mut args: Value,
    id: &str,
    version: i64,
) -> PgResult<Value> {
    args["execution_mode"] = json!("caller_managed");
    args["execution_id"] = json!(id);
    args["expected_execution_version"] = json!(version.to_string());
    operate(store, A, "execution.start", "start-round-twenty", args).await
}
fn version_args(id: &str, n: i64) -> Value {
    json!({"execution_id":id,"expected_execution_version":n.to_string()})
}
fn outcome_args(digest: &str, stopped: bool) -> Value {
    json!({"input_digest":integration_fixture::INPUT,"output_digest":digest,"environment_digest":"c".repeat(64),
        "outcome":"succeeded","observed_paths":["src/api/result.json"],"executor_stopped":stopped,
        "note":"Compared the package output with the recorded work."})
}
async fn enable_reconciliation(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
        UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor';
        UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE client_id='cli-supervisor'").await.unwrap();
}
async fn settle(f: &Fixture, id: &str, name: &str, stopped: bool) -> PgResult<Value> {
    let row=f.admin.query_one("SELECT execution_version,(SELECT id FROM awr_team.execution_receipts WHERE execution_id=e.id ORDER BY created_at DESC,id DESC LIMIT 1) FROM awr_team.executions e WHERE e.id=$1",&[&id]).await.unwrap();
    let mut args = version_args(id, row.get(0));
    args["reviewed_receipt_id"] = json!(row.get::<_, Option<String>>(1));
    args["clear_recovery_block"] = json!(stopped);
    args["facts"] = outcome_args(&key(&f.evidence["artifact_digest"]), stopped);
    operate(&f.reads, LEAD, "execution.reconcile", name, args).await
}
async fn caller_receipt(f: &Fixture) -> Value {
    scalar(
        &f.admin,
        "SELECT payload_json FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'",
    )
    .await
}
async fn rewrite_caller(f: &Fixture, v: &Value) {
    assert_eq!(f.admin.execute("UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE receipt_kind='caller_asserted'",&[v,&request_hash(v).unwrap()]).await.unwrap(),1);
}
#[tokio::test]
async fn last_running_version_accepts_only_a_settled_caller_report() {
    let x = package().await;
    let f = &x.f;
    let id = prepared_run(&f.reads, claim_args(f)).await;
    set_version(&f.admin, &id, MAX).await;
    let initial = run_row(&f.admin, &id).await;
    let refused = start(&f.reads, claim_args(f), &id, MAX).await;
    eprintln!(
        "start at limit={} state_unchanged={}",
        status(&refused),
        initial == run_row(&f.admin, &id).await
    );
    assert!(refused.is_err());
    assert_eq!(initial, run_row(&f.admin, &id).await);
    set_version(&f.admin, &id, MAX - 2).await;
    let launched = start(&f.reads, claim_args(f), &id, MAX - 2).await.unwrap();
    assert_eq!(launched["execution_version"], (MAX - 1).to_string());
    let cancel = operate(
        &f.reads,
        A,
        "execution.cancel",
        "signal-at-penultimate",
        version_args(&id, MAX - 1),
    )
    .await
    .unwrap();
    assert_eq!(cancel["stop_confirmed"], false);
    assert_eq!(cancel["execution_version"], MAX.to_string());
    let last = run_row(&f.admin, &id).await;
    let again = operate(
        &f.reads,
        A,
        "execution.cancel",
        "limit-cancel",
        version_args(&id, MAX),
    )
    .await;
    assert!(again.is_err());
    assert_eq!(last, run_row(&f.admin, &id).await);
    let policy = caller_receipt(f).await;
    let mut report = version_args(&id, MAX);
    for k in [
        "outcome",
        "output_digest",
        "observed_paths",
        "note",
        "workspace_settlement",
    ] {
        report[k] = policy[k].clone();
    }
    for field in [
        "missing",
        "executor_stopped",
        "no_external_effects",
        "unknown",
        "blank-note",
    ] {
        let mut attempt = report.clone();
        match field {
            "missing" => {
                attempt
                    .as_object_mut()
                    .unwrap()
                    .remove("workspace_settlement");
            }
            "unknown" => attempt["outcome"] = json!("unknown"),
            "blank-note" => attempt["note"] = json!("  \n"),
            _ => attempt["workspace_settlement"][field] = json!(false),
        }
        let r = operate(&f.reads, A, "execution.report", "last-report", attempt).await;
        eprintln!(
            "last report case={field} result={} row_unchanged={}",
            status(&r),
            last == run_row(&f.admin, &id).await
        );
        assert!(r.is_err());
        assert_eq!(last, run_row(&f.admin, &id).await);
    }
    let r = operate(&f.reads, A, "execution.report", "last-report", report)
        .await
        .unwrap();
    assert_eq!(r["effects_settled"], true);
    let terminal = run_row(&f.admin, &id).await;
    eprintln!(
        "cancel at limit={} settled caller={terminal}",
        status(&again)
    );
    assert_eq!(terminal["receipts"], json!([MAX.to_string()]));
    assert_eq!(terminal["version"], (MAX + 1).to_string());
    assert_eq!(terminal["reservations"], json!(["released"]));
}

#[tokio::test]
async fn recovery_can_settle_the_last_representable_receipt() {
    let x = package().await;
    let f = &x.f;
    enable_reconciliation(f).await;
    let mut caller = caller_receipt(f).await;
    let id = key(&caller["execution_id"]);
    caller["execution_version"] = json!((MAX - 2).to_string());
    rewrite_caller(f, &caller).await;
    set_version(&f.admin, &id, MAX - 1).await;
    let first = settle(f, &id, "still-open", false).await.unwrap();
    assert_eq!(first["state"], "unknown");
    let open = run_row(&f.admin, &id).await;
    assert_eq!(open["version"], MAX.to_string());
    let cannot = settle(f, &id, "finish", false).await;
    assert!(matches!(cannot, Err(PgError::PreconditionsChanged)));
    assert_eq!(open, run_row(&f.admin, &id).await);
    let finished = settle(f, &id, "finish", true).await.unwrap();
    let terminal = run_row(&f.admin, &id).await;
    eprintln!(
        "reconcile open at limit={} final={terminal}",
        status(&cannot)
    );
    assert_eq!(finished["effects_settled"], true);
    assert_eq!(terminal["receipts"][2], MAX.to_string());
    assert_eq!(terminal["version"], (MAX + 1).to_string());
    assert_eq!(terminal["blocked"], false);
}

#[tokio::test]
async fn trusted_attestation_at_the_last_version_preserves_the_terminal_path() {
    let (_guard, c, _, store) = setup().await;
    fixture::enable_writes(&c).await;
    c.batch_execute("UPDATE awr_team.actors SET kind='system' WHERE id='agent';
      UPDATE awr_team.workstream_grants SET can_attest_execution=true,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    let claim = operate(
        &store,
        A,
        "claim.acquire",
        "reserve-for-attest",
        json!({"ttl_seconds":300}),
    )
    .await
    .unwrap();
    let keys = json!({"claim_id":claim["claim_id"],"expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"]});
    let id = prepared_run(&store, keys.clone()).await;
    set_version(&c, &id, MAX - 1).await;
    let launched = start(&store, keys, &id, MAX - 1).await.unwrap();
    assert_eq!(launched["result_authority"], "trusted_executor");
    let original = run_row(&c, &id).await;
    for done in [false, true] {
        let mut args = version_args(&id, MAX);
        args["facts"] = outcome_args(&"1".repeat(64), done);
        let result = operate(&store, A, "execution.attest", "verify-result", args).await;
        let row = run_row(&c, &id).await;
        eprintln!(
            "last attestation stopped={done} result={} row={row}",
            status(&result)
        );
        if done {
            assert_eq!(result.unwrap()["state"], "succeeded");
            assert_eq!(row["receipts"], json!([MAX.to_string()]));
        } else {
            assert!(matches!(result, Err(PgError::PreconditionsChanged)));
            assert_eq!(original, row);
        }
    }
}

async fn reconciled_package() -> SourceFixture {
    let x = package().await;
    let f = &x.f;
    f.integrate().await;
    enable_reconciliation(f).await;
    let id = key(&caller_receipt(f).await["execution_id"]);
    assert_eq!(
        settle(f, &id, "first-review", false).await.unwrap()["state"],
        "unknown"
    );
    assert_eq!(
        settle(f, &id, "closing-review", true).await.unwrap()["state"],
        "succeeded"
    );
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
    x
}

#[tokio::test]
async fn reconciled_caller_requires_complete_declarations_and_valid_note() {
    let x = reconciled_package().await;
    let f = &x.f;
    let root = caller_receipt(f).await;
    let mut open = json!({});
    for k in [
        "note",
        "client_id",
        "session_id",
        "execution_version",
        "coordinator_epoch",
        "contract_hash",
        "ownership_version",
        "workstream_id",
        "outcome",
        "scope_violation",
        "observed_paths",
        "output_digest",
        "terminal_reported",
        "artifact_verified",
        "workspace_settlement",
    ] {
        open[k] = root[k].clone()
    }
    open["effects_settled"] = json!(false);
    open["workspace_settlement"]["executor_stopped"] = json!(false);
    rewrite_caller(f, &open).await;
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
    for (idx, (name, replacement)) in [
        ("workspace_settlement", None),
        ("note", None),
        ("note", Some(json!(false))),
        ("note", Some(json!(" \t"))),
        ("note", Some(json!("a".repeat(4097)))),
        ("terminal_reported", Some(json!(false))),
        ("artifact_verified", Some(json!(true))),
        ("workspace_settlement", Some(Value::Null)),
        ("terminal_reported", None),
        ("artifact_verified", None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut v = open.clone();
        if let Some(value) = replacement {
            v[name] = value
        } else {
            v.as_object_mut().unwrap().remove(name);
        }
        rewrite_caller(f, &v).await;
        let p = projection(f).await;
        let result = x.try_finalize(&format!("verify-caller-{idx}")).await;
        eprintln!(
            "reconciled root variant={idx} field={name} approval={} finalization={}",
            p["approved"]["status"],
            status(&result)
        );
        assert!(
            p["approved"]["status"] != "satisfied"
                && result.is_err()
                && snapshot(f).await["completions"] == 0
        );
    }
    open["note"] = json!("y".repeat(4096));
    rewrite_caller(f, &open).await;
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
    x.try_finalize("valid-declaration").await.unwrap();
}
#[tokio::test]
async fn reconciliation_notes_have_the_same_shape_on_write_and_review() {
    let x = reconciled_package().await;
    let f = &x.f;
    let rows=f.admin.query("SELECT id,payload_json FROM awr_team.execution_receipts WHERE receipt_kind='reconcile' ORDER BY created_at,id",&[]).await.unwrap();
    assert_eq!(rows.len(), 2);
    let mut retained = vec![];
    for (position, row) in rows.iter().enumerate() {
        let id: String = row.get(0);
        let before: Value = row.get(1);
        let mut after = before.clone();
        after.as_object_mut().unwrap().remove("note").unwrap();
        let write = "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3";
        f.admin
            .execute(write, &[&after, &request_hash(&after).unwrap(), &id])
            .await
            .unwrap();
        let p = projection(f).await;
        eprintln!(
            "reconciliation link={position} missing note approved={} closable={}",
            p["approved"]["status"], p["goal_closable"]
        );
        if p["approved"]["status"] == "satisfied" {
            retained.push(position)
        }
        if position == 0 {
            f.admin
                .execute(write, &[&before, &request_hash(&before).unwrap(), &id])
                .await
                .unwrap();
        }
    }
    let ack = x.try_finalize("finalize-no-reconciliation-note").await;
    eprintln!(
        "latest reconciliation has no note finalize={} stored_completions={}",
        status(&ack),
        snapshot(f).await["completions"]
    );
    assert!(
        retained.is_empty() && ack.is_err(),
        "review accepted reconciliation links without required notes {retained:?}"
    );
}

struct Upgrade {
    store: SourceStore,
    proposal: String,
    plan: SourceActivationPlan,
}
impl Upgrade {
    async fn prepare(x: &SourceFixture, session: &str) -> Self {
        let f = &x.f;
        let header = prepare(&f.reads, A, "a").await;
        let mut release = claim_args(f);
        release["session_id"] = json!("session-a");
        release["expected_session_version"] = json!(session);
        f.reads
            .commands()
            .execute(
                T,
                P,
                A,
                command(&header, "finish-package-claim", "claim.release", release),
            )
            .await
            .unwrap();
        let file = x.root.0.join("ledger.yaml");
        let content = std::fs::read_to_string(&file).unwrap();
        assert!(content.contains("paths: [src/api]"));
        std::fs::write(
            &file,
            content.replace("paths: [src/api]", "paths: [src/api, src/schema]"),
        )
        .unwrap();
        let package = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            P,
            &Default::default(),
        )
        .unwrap();
        let files = package
            .files
            .into_iter()
            .map(|entry| SourceFile {
                path: entry.path,
                bytes: entry.bytes,
            })
            .collect();
        let store = SourceStore::from_config(f.config.clone());
        let (review, _) = store
            .ingest_publish_candidate(IngestRequest {
                files,
                parser_version: package.parser_version,
                tenant_id: T.into(),
                project_id: P.into(),
                actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        store
            .approve(
                T,
                P,
                &review.proposal_id,
                "integrator",
                &review.manifest_digest,
            )
            .await
            .unwrap();
        let plan = SourceActivationPlan {
            candidate_digest: review.manifest_digest.clone(),
            approved_candidate_digest: review.manifest_digest,
            parser_version: review.parser_version,
            expected_authority_epoch: review.base_epoch,
        };
        Self {
            store,
            proposal: review.proposal_id,
            plan,
        }
    }
    async fn apply(&self, f: &Fixture, label: &str) -> bool {
        let sql = "SELECT to_jsonb(active_snapshot_id) FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'";
        let before = scalar(&f.admin, sql).await;
        let result = self
            .store
            .activate_workstreams(T, P, "supervisor", &self.proposal, &self.plan)
            .await;
        let changed = before != scalar(&f.admin, sql).await;
        eprintln!(
            "activation {label} result={} active_snapshot_changed={changed}",
            status(&result)
        );
        assert_eq!(changed, result.is_ok());
        if result.is_err() {
            assert!(matches!(result, Err(PgError::RecoveryBlocked)))
        }
        changed
    }
}
#[tokio::test]
async fn activation_checks_caller_flags_versions_note_policy_and_maximum_receipt() {
    let x = package().await;
    let f = &x.f;
    let u = Upgrade::prepare(&x, "1").await;
    let original = caller_receipt(f).await;
    for (k, v) in [
        ("terminal_reported", json!(false)),
        ("artifact_verified", json!(true)),
        ("note", json!("\t\n")),
        ("session_version", json!(1)),
        ("session_version", json!("01")),
        ("session_version", json!("0")),
        ("session_version", json!("+1")),
    ] {
        let mut receipt = original.clone();
        receipt[k] = v.clone();
        rewrite_caller(f, &receipt).await;
        assert!(!u.apply(f, &format!("caller {k}={v}")).await);
    }
    let mut altered = original.clone();
    altered["settlement_policy"]["mode"] = json!("independent_workspace_v2");
    rewrite_caller(f, &altered).await;
    one(&f.admin,"UPDATE awr_team.executions SET settlement_policy_json=jsonb_set(settlement_policy_json,'{mode}','\"independent_workspace_v2\"') WHERE work_id='a'").await;
    assert!(!u.apply(f, "repeated changed policy, original v1").await);
    one(&f.admin,"UPDATE awr_team.executions SET settlement_policy_json=jsonb_set(settlement_policy_json,'{mode}','\"independent_workspace_v1\"') WHERE work_id='a'").await;
    let mut last = original;
    last["execution_version"] = json!(MAX.to_string());
    rewrite_caller(f, &last).await;
    set_version(&f.admin, &key(&last["execution_id"]), MAX + 1).await;
    assert!(u.apply(f, "restored policy, terminal at maximum").await);
}

#[tokio::test]
async fn reconciled_activation_retains_the_original_workspace_contract() {
    let x = package().await;
    let f = &x.f;
    enable_reconciliation(f).await;
    let mut root = caller_receipt(f).await;
    let id = key(&root["execution_id"]);
    assert_eq!(
        settle(f, &id, "review-workspace", true).await.unwrap()["effects_settled"],
        true
    );
    assert_eq!(run_row(&f.admin, &id).await["settled"], true);
    let u = Upgrade::prepare(&x, "1").await;
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
    let actual=scalar(&f.admin,"SELECT c.contract_json->'execution_settlement' FROM awr_team.executions e JOIN awr_team.work_contracts c ON c.work_id=e.work_id AND c.contract_hash=e.contract_hash WHERE e.work_id='a'").await;
    assert_eq!(actual, root["settlement_policy"]);
    root["settlement_policy"]["mode"] = json!("independent_workspace_v2");
    rewrite_caller(f, &root).await;
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE id=$2",
                &[&root["settlement_policy"], &id]
            )
            .await
            .unwrap(),
        1
    );
    let p = projection(f).await;
    eprintln!(
        "settled workspace, latest receipt=reconcile, original={} stored={} approved={}",
        actual["mode"], root["settlement_policy"]["mode"], p["approved"]["status"]
    );
    assert_ne!(p["approved"]["status"], "satisfied");
    assert!(
        !u.apply(f, "reconciled policy disagreement").await,
        "activation accepted a policy different from the execution contract"
    );
}

#[tokio::test]
async fn session_version_domain_round_trips_through_report_and_activation() {
    let mut disagreements = vec![];
    for n in [MAX, MAX + 1] {
        let x = package().await;
        let f = &x.f;
        let id = prepared_run(&f.reads, claim_args(f)).await;
        let launched = start(&f.reads, claim_args(f), &id, 1).await.unwrap();
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.sessions SET session_version=$1 WHERE id='session-a'",
                    &[&n]
                )
                .await
                .unwrap(),
            1
        );
        let base = caller_receipt(f).await;
        let input = json!({"session_id":"session-a","expected_session_version":n.to_string(),
            "execution_id":id,"expected_execution_version":launched["execution_version"],
            "observed_paths":base["observed_paths"],"note":"Recorded the final output.","outcome":"succeeded",
            "workspace_settlement":base["workspace_settlement"],"output_digest":base["output_digest"]});
        let h = prepare(&f.reads, A, "a").await;
        let ack = f
            .reads
            .commands()
            .execute(
                T,
                P,
                A,
                command(&h, "record-session", "execution.report", input),
            )
            .await;
        if let Err(e) = ack {
            eprintln!("session_version={n} write refused {e:?}");
            assert!(n > MAX);
            continue;
        }
        assert_eq!(ack.unwrap()["receipt"]["data"]["effects_settled"], true);
        let v: Value = f
            .admin
            .query_one(
                "SELECT payload_json FROM awr_team.execution_receipts WHERE execution_id=$1",
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(v["session_version"], n.to_string());
        let u = Upgrade::prepare(&x, &n.to_string()).await;
        eprintln!("session_version={n} settled terminal receipt written by execution.report");
        if !u.apply(f, "writer-generated session version").await {
            let mut adjusted = v.clone();
            adjusted["session_version"] = json!(MAX.to_string());
            assert_eq!(f.admin.execute("UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE execution_id=$3",&[&adjusted,&request_hash(&adjusted).unwrap(),&id]).await.unwrap(),1);
            assert!(u.apply(f, "only receipt session width restored").await);
            disagreements.push(n);
        }
    }
    assert!(
        disagreements.is_empty(),
        "the writer committed a settled receipt rejected by source activation {disagreements:?}"
    );
}

#[tokio::test]
async fn operator_transitions_preserve_a_representable_reconciliation_version() {
    let mut stuck = vec![];
    for (quarantine, initial) in [
        (false, MAX - 1),
        (false, MAX),
        (true, MAX - 2),
        (true, MAX - 1),
        (true, MAX),
    ] {
        let mut x = package().await;
        let f = &mut x.f;
        enable_reconciliation(f).await;
        let id = prepared_run(&f.reads, claim_args(f)).await;
        start(&f.reads, claim_args(f), &id, 1).await.unwrap();
        // Represent a legacy execution that still has its actual session and claim.
        assert_eq!(f.admin.execute("UPDATE awr_team.executions SET workstream_id=NULL,ownership_version=NULL,executor_client_id=NULL,execution_version=$2 WHERE id=$1",&[&id,&initial]).await.unwrap(),1);
        if quarantine {
            let plan = OperatorQuarantine::preview(&mut f.admin, T, P, "release")
                .await
                .unwrap();
            let saved = OperatorQuarantine::apply(
                &mut f.admin,
                T,
                P,
                "hold-legacy",
                &key(&plan["state_digest"]),
                &key(&plan["plan_digest"]),
                "release",
            )
            .await;
            let held = run_row(&f.admin, &id).await;
            eprintln!(
                "operator hold before={initial} result={} after={} state={} blocked={}",
                status(&saved),
                held["version"],
                held["state"],
                held["blocked"]
            );
            if saved.is_err() {
                assert_eq!(held["version"], initial.to_string());
                continue;
            }
            if key(&held["version"]).parse::<i64>().unwrap() > MAX {
                stuck.push(("hold", initial));
            }
        }
        let plan = ExecutionAttributionPlan {
            protocol_version: 1,
            tenant_id: T.into(),
            project_id: P.into(),
            attributions: vec![ExecutionAttributionEntry {
                execution_id: id.clone(),
                executor_client_id: "cli-a".into(),
            }],
        };
        let proposed = OperatorExecutionAttribution::preview(&mut f.admin, &plan)
            .await
            .unwrap();
        assert_eq!(proposed["actionable"][0]["id"], id);
        let before = run_row(&f.admin, &id).await;
        let applied = OperatorExecutionAttribution::apply(
            &mut f.admin,
            &plan,
            "record-client",
            &key(&proposed["state_digest"]),
            &key(&proposed["plan_digest"]),
        )
        .await;
        if applied.is_err() {
            assert_eq!(run_row(&f.admin, &id).await, before);
            continue;
        }
        let after = run_row(&f.admin, &id).await;
        let finish = settle(f, &id, "settle-legacy", true).await;
        eprintln!(
            "operator attribution hold={quarantine} before={} after={} reconcile={} final={}",
            before["version"],
            after["version"],
            status(&finish),
            run_row(&f.admin, &id).await
        );
        if key(&after["version"]).parse::<i64>().unwrap() > MAX {
            assert!(finish.is_err());
            stuck.push(("attribute", initial));
        } else {
            assert!(finish.is_ok())
        }
    }
    assert!(
        stuck.is_empty(),
        "nonterminal operator transitions exceeded the receipt domain {stuck:?}"
    );
}

#[tokio::test]
async fn a_later_fact_with_the_same_run_name_cannot_replace_the_original_check() {
    let x = package().await;
    let f = &x.f;
    let old = verification_id(f).await;
    let i = f.integrate().await;
    let before = scalar(
        &f.admin,
        "SELECT eligibility_json FROM awr_team.delivery_integration_intents",
    )
    .await;
    assert_eq!(before["verification_facts"][0]["fact_id"], old);
    let original: Value = f
        .admin
        .query_one(
            "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
            &[&old],
        )
        .await
        .unwrap()
        .get(0);
    let env: DeliveryEnvelope = serde_json::from_value(original).unwrap();
    let later = f.ingest_record("observe-same-run-again", env.record).await;
    assert_ne!(later, old);
    let recorded=f.admin.query_one("SELECT f.envelope_json,x.generation::text,x.created_at>d.dispatched_at FROM awr_team.delivery_facts f JOIN awr_team.delivery_inbox b ON b.id=f.inbox_id JOIN awr_team.delivery_inspections x ON x.id=b.inspection_id CROSS JOIN awr_team.delivery_integration_intents d WHERE f.id=$1",&[&later]).await.unwrap();
    let later_body: Value = recorded.get(0);
    assert!(recorded.get::<_, bool>(2));
    let mut revised = before.clone();
    revised["verification_facts"][0] = json!({"fact_id":later,"generation":recorded.get::<_,String>(1),"envelope_digest":request_hash(&later_body).unwrap()});
    let save = "UPDATE awr_team.delivery_integration_intents SET eligibility_json=$1,eligibility_digest=$2,dispatch_receipt_json=jsonb_set(dispatch_receipt_json,'{data,eligibility_digest}',to_jsonb($2::text))";
    assert_eq!(
        f.admin
            .execute(save, &[&revised, &request_hash(&revised).unwrap()])
            .await
            .unwrap(),
        1
    );
    let commit=scalar(&f.admin,"SELECT result_json#>'{data,eligibility_digest}' FROM awr_team.delivery_sync_requests WHERE result_json->>'op'='delivery.integration.dispatch'").await;
    assert_eq!(commit, request_hash(&before).unwrap());
    assert_ne!(commit, request_hash(&revised).unwrap());
    let detail = inspect(f, &i).await;
    let queued = jobs(f).await;
    let p = projection(f).await;
    let result = x.try_finalize("close-later-check").await;
    eprintln!(
        "same run name, replacement inspection after dispatch=true durable digest disagrees=true inspect={} schedule={} merged={} finalize={} completions={}",
        status(&detail),
        status(&queued),
        p["merged"]["status"],
        status(&result),
        snapshot(f).await["completions"]
    );
    assert!(
        result.is_err() && p["merged"]["status"] != "satisfied",
        "a post-dispatch verification replaced the originally committed fact"
    );
}

#[tokio::test]
async fn reconciliation_cannot_convert_a_policy_bound_execution_to_an_undeclared_one() {
    let x = reconciled_package().await;
    let f = &x.f;
    let root = caller_receipt(f).await;
    let mut missing = json!({});
    for field in [
        "note",
        "client_id",
        "session_id",
        "execution_version",
        "coordinator_epoch",
        "contract_hash",
        "ownership_version",
        "workstream_id",
        "outcome",
        "scope_violation",
        "observed_paths",
        "output_digest",
        "terminal_reported",
        "artifact_verified",
    ] {
        missing[field] = root[field].clone();
    }
    missing["effects_settled"] = json!(false);
    rewrite_caller(f, &missing).await;
    let p = projection(f).await;
    assert_ne!(p["approved"]["status"], "satisfied");
    let contract=scalar(&f.admin,"SELECT c.contract_json->'execution_settlement' FROM awr_team.executions e JOIN awr_team.work_contracts c ON c.work_id=e.work_id AND c.contract_hash=e.contract_hash WHERE e.work_id='a'").await;
    assert_eq!(contract, root["settlement_policy"]);
    one(&f.admin,"UPDATE awr_team.executions SET settlement_policy_json=NULL WHERE admission_mode='caller_managed'").await;
    let end = projection(f).await;
    let finish = x.try_finalize("review-declaration").await;
    eprintln!(
        "original policy={} missing caller workspace, approved before={} after clearing stored policy={} finalize={} completions={}",
        contract["mode"],
        p["approved"]["status"],
        end["approved"]["status"],
        status(&finish),
        snapshot(f).await["completions"]
    );
    assert!(
        end["approved"]["status"] != "satisfied" && finish.is_err(),
        "null stored policy revived an incomplete caller report"
    );
}

#[tokio::test]
async fn withdrawal_cannot_release_an_attempt_that_has_confirmation_metadata() {
    let f = integration_fixture::setup_integration().await;
    let (i, _) = begin(&f).await;
    let seen = observation(&f, &i, IntegrationOutcome::Unknown, "observed-uncertainty").await;
    fact_change(&f,&seen,"UPDATE awr_team.delivery_integration_intents SET confirmation_fact_id=$1,confirmation_current=true").await;
    let r = withdraw(&f, &i, "withdraw-observed").await;
    let count = f.guards().await;
    eprintln!(
        "leased plus unknown confirmation withdrawal={} retained_guards={count}",
        status(&r)
    );
    assert!(
        r.is_err() && count == 1,
        "withdrawal released a target with an unresolved confirmation"
    );
}

#[tokio::test]
async fn newer_consistent_reobservation_preserves_the_committed_history() {
    let x = package().await;
    let f = &x.f;
    let (i, lease) = dispatched(f).await;
    let earlier = observation(f, &i, IntegrationOutcome::Applied, "applied-initial").await;
    let confirm_at_commit = confirm(f, &i, &earlier, "confirmed-initial").await.unwrap();
    assert_eq!(confirm_at_commit["data"]["current"], true);
    let later = observation(f, &i, IntegrationOutcome::Applied, "applied-again").await;
    verify_observation_order(f, &earlier, &later).await;
    let history = inspect(f, &i).await.unwrap();
    assert_eq!(history["confirmation_fact_id"], earlier);
    assert_eq!(history["confirmation_current"], true);
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    assert_eq!(f.guards().await, 0);
    assert!(
        issue(f, &i, &lease, "retrieve-existing")
            .await
            .unwrap()
            .permit
            .is_none()
    );
    assert!(x.try_finalize("finish-consistent-history").await.is_ok());
    eprintln!(
        "consistent observation after a committed confirmation retained the original fact, no new permit and one completion"
    );
    assert_eq!(snapshot(f).await["completions"], 1);
}

#[tokio::test]
async fn expired_lease_replacement_and_pre_dispatch_withdrawal_remain_distinct() {
    let f = integration_fixture::setup_integration().await;
    let (i, l) = begin(&f).await;
    one(&f.admin,"UPDATE awr_team.delivery_integration_intents SET lease_expires_at=clock_timestamp()-interval '10 milliseconds'").await;
    assert!(matches!(
        issue(&f, &i, &l, "expired-attempt").await,
        Err(PgError::LeaseExpired)
    ));
    let next = f
        .store
        .lease_integration(T, P, BOT, f.lease_request("replace-expired", &i))
        .await
        .unwrap();
    let l2 = key(&next["data"]["lease_id"]);
    assert_ne!(l, l2);
    assert!(matches!(
        issue(&f, &i, &l, "old-fence").await,
        Err(PgError::StaleFence)
    ));
    let stop = withdraw(&f, &i, "withdraw-after-replacement")
        .await
        .unwrap();
    assert_eq!(stop["data"]["before_dispatch"], true);
    assert_eq!(f.guards().await, 0);
    assert!(issue(&f, &i, &l2, "withdrawn-fence").await.is_err());
    let read = inspect(&f, &i).await.unwrap();
    assert_eq!(read["state"], "rejected");
    assert!(read["dispatch_receipt"].is_null() && read["dispatched_at"].is_null());
    assert!(jobs(&f).await.is_ok());
}
