//! Round 18 independent consistency checks. Each fixture owns a separate test schema.
//! Only the standard fixture modules are shared with the regression targets.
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
use integration_fixture::{CONTENT, Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER, run};
use serde_json::{Value, json};
use source_fixture::SourceFixture;
use tokio_postgres::Client;

const VIEWS: [&str; 8] = [
    "work.prepare",
    "work.observe",
    "work.snapshot",
    "work.inbox",
    "delivery.neutral.inspect",
    "delivery.submission.describe",
    "delivery.integration.inspect",
    "five_fact_projection",
];
const RUN: &str = "r18-package-verified";
fn id(v: &Value) -> String {
    v.as_str().expect("string field").to_owned()
}
fn result<T>(v: &PgResult<T>) -> String {
    match v {
        Ok(_) => "ok".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn sql(db: &Client, stmt: &str) {
    assert_eq!(db.execute(stmt, &[]).await.unwrap(), 1, "{stmt}");
}
async fn one(db: &Client, stmt: &str) -> Value {
    db.query_one(stmt, &[]).await.unwrap().get(0)
}
async fn baseline() -> SourceFixture {
    let s = SourceFixture::new(false).await;
    s.f.check(RUN, VerificationOutcome::Passed).await;
    s
}
async fn projection(f: &Fixture) -> PgResult<Value> {
    DeliveryReleaseStore::from_config(f.config.clone())
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .map(|p| json!(p))
}
async fn integrated() -> (SourceFixture, String) {
    let s = baseline().await;
    let key = s.f.integrate().await;
    let p = projection(&s.f).await.unwrap();
    assert_eq!(p["goal_closable"], true);
    for stage in ["verified", "approved", "merged"] {
        assert_eq!(p[stage]["status"], "satisfied");
    }
    (s, key)
}
async fn read(f: &Fixture, op: &str, key: &str) -> PgResult<Value> {
    if op == "five_fact_projection" {
        return projection(f).await;
    }
    let mut q = query(op);
    if op != "work.inbox" {
        q.work_id = Some("a".into());
    }
    if op == "delivery.integration.inspect" {
        q.request_id = Some(key.into());
    }
    f.reads
        .query(TENANT, PROJECT, SUPERVISOR, q)
        .await
        .map(|v| v["data"].clone())
}
async fn schedule(f: &Fixture) -> PgResult<Value> {
    f.store
        .schedule(
            TENANT,
            PROJECT,
            WORKER,
            DeliveryScheduleQuery {
                connector_id: "git".into(),
                work_id: "a".into(),
                limit: 8,
                cursor: None,
            },
        )
        .await
}
async fn finalize(f: &Fixture, header: &Value, label: &str) -> PgResult<Value> {
    let args = json!({"session_id":"session-supervisor","context_complete":true,
      "expected_session_version":"1","evidence_id":f.request.evidence_id});
    f.reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            command(header, label, "delivery.finalize", args),
        )
        .await
}
async fn completions(f: &Fixture) -> i64 {
    f.admin
        .query_one(
            "SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}
fn any(v: &Value, p: fn(&Value) -> bool) -> bool {
    p(v) || match v {
        Value::Object(m) => m.values().any(|x| any(x, p)),
        Value::Array(a) => a.iter().any(|x| any(x, p)),
        _ => false,
    }
}
fn exposes_run(v: &Value) -> bool {
    any(v, |o| o["run_id"] == RUN)
}
fn compact_run(v: &Value) -> bool {
    any(v, |x| x.get("verification").is_some_and(exposes_run))
}
fn inbox_work(v: &Value) -> Value {
    let Some(items) = v["items"].as_array() else {
        return json!("no items field");
    };
    json!(
        items
            .iter()
            .filter(|x| x["work_id"] == "a")
            .map(|x| json!([x["event_kind"], x["guidance"]["code"], x["action"]["op"]]))
            .collect::<Vec<_>>()
    )
}
fn current_observation(v: &Value, k: &str) -> bool {
    v["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["fact_id"] == k && x["current"] == true)
}
async fn admission(f: &Fixture, label: &str) -> PgResult<Value> {
    let mut req = f.request.clone();
    req.request_id = label.into();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
        .await
}

#[tokio::test]
async fn slot_agreement_and_repair() {
    let s = baseline().await;
    let f = &s.f;
    let pair=one(&f.admin,"SELECT jsonb_build_array(f.id,h.slot) FROM awr_team.delivery_fact_heads h JOIN awr_team.delivery_facts f ON f.id=h.fact_id WHERE h.work_id='a' AND f.slot=h.slot").await;
    let fact = id(&pair[0]);
    let original = id(&pair[1]);
    assert!(current_observation(
        &read(f, VIEWS[4], "").await.unwrap(),
        &fact
    ));
    let alternate = request_hash(&json!(["verification", "secondary-report"])).unwrap();
    for op in &VIEWS[..4] {
        let v = read(f, op, "").await.unwrap();
        eprintln!(
            "slot baseline {op} compact={} any_run={} inbox={}",
            compact_run(&v),
            exposes_run(&v),
            inbox_work(&v)
        );
        if *op == "work.observe" || *op == "work.snapshot" {
            assert!(compact_run(&v));
        }
    }
    for (n, (head, body)) in [
        (&alternate, &original),
        (&original, &alternate),
        (&alternate, &alternate),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.delivery_fact_heads SET slot=$1 WHERE fact_id=$2",
                    &[head, &fact]
                )
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.delivery_facts SET slot=$1 WHERE id=$2",
                    &[body, &fact]
                )
                .await
                .unwrap(),
            1
        );
        let p = projection(f).await.unwrap();
        let live = current_observation(&read(f, VIEWS[4], "").await.unwrap(), &fact);
        let mut runs = Vec::new();
        for op in &VIEWS[..4] {
            let view = read(f, op, "").await.unwrap();
            eprintln!(
                "slot {n} {op} compact={} any_run={} inbox={}",
                compact_run(&view),
                exposes_run(&view),
                inbox_work(&view)
            );
            if compact_run(&view) {
                runs.push(op);
            }
        }
        let a = admission(f, &format!("slot-prepare-{n}")).await;
        eprintln!(
            "slot case={n} head_original={} fact_original={} neutral_current={live} compact_runs={runs:?} projection_verified={} prepare={} guards={}",
            head == &original,
            body == &original,
            p["verified"]["status"],
            result(&a),
            f.guards().await
        );
        assert!(!live && runs.is_empty() && a.is_err() && f.guards().await == 0);
        if body != &original {
            assert_ne!(p["verified"]["status"], "satisfied");
        }
    }
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_fact_heads SET slot=$1 WHERE fact_id=$2",
                &[&original, &fact]
            )
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET slot=$1 WHERE id=$2",
                &[&original, &fact]
            )
            .await
            .unwrap(),
        1
    );
    admission(f, "slot-restored").await.unwrap();
    assert_eq!(f.guards().await, 1);
}
#[tokio::test]
async fn external_observation_requires_the_head_slot() {
    let s = baseline().await;
    let f = &s.f;
    let mut record = f.observation("outside-run", IntegrationOutcome::Applied);
    if let DeliveryRecord::IntegrationObservation(o) = &mut record {
        o.request_id = None;
    }
    let k = f.ingest_record("external-applied", record).await;
    assert_eq!(
        projection(f).await.unwrap()["merged"]["status"],
        "satisfied"
    );
    assert!(current_observation(
        &read(f, VIEWS[4], "").await.unwrap(),
        &k
    ));
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_fact_heads SET slot=repeat('9',64) WHERE fact_id=$1",
                &[&k]
            )
            .await
            .unwrap(),
        1
    );
    let neutral = read(f, VIEWS[4], "").await.unwrap();
    let p = projection(f).await.unwrap();
    eprintln!(
        "external head moved current={} merged={} closable={}",
        current_observation(&neutral, &k),
        p["merged"]["status"],
        p["goal_closable"]
    );
    assert!(!current_observation(&neutral, &k));
    assert_ne!(p["merged"]["status"], "satisfied");
}

#[derive(Clone)]
struct IntentCopy {
    req: Value,
    elig: Value,
    digest: String,
}
impl IntentCopy {
    async fn get(f: &Fixture) -> Self {
        let row=f.admin.query_one("SELECT request_json,eligibility_json,eligibility_digest FROM awr_team.delivery_integration_intents WHERE work_id='a'",&[]).await.unwrap();
        let saved = Self {
            req: row.get(0),
            elig: row.get(1),
            digest: row.get(2),
        };
        assert_eq!(request_hash(&saved.elig).unwrap(), saved.digest);
        assert_eq!(
            saved.req["prepare"]["review_decision_id"],
            saved.elig["review_decision_id"]
        );
        assert_eq!(saved.req["request"]["verified_checks"][0]["run_id"], RUN);
        saved
    }
    async fn apply(&self, f: &Fixture) {
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_integration_intents SET request_json=$1,eligibility_json=$2,eligibility_digest=$3 WHERE work_id='a'",&[&self.req,&self.elig,&self.digest]).await.unwrap(),1);
    }
    fn changed(&self, label: &str) -> Self {
        let mut d = self.clone();
        match label {
            "eligibility-only" => d.elig["scope_paths"] = json!(["src/other"]),
            "digest-only" => d.digest = "1".repeat(64),
            "missing-read-set" => {
                d.elig.as_object_mut().unwrap().remove("read_set");
            }
            "missing-request" => {
                d.req.as_object_mut().unwrap().remove("request");
            }
            "missing-binding" => {
                d.req["request"].as_object_mut().unwrap().remove("binding");
            }
            "missing-checks" => {
                d.req["request"]
                    .as_object_mut()
                    .unwrap()
                    .remove("verified_checks");
            }
            "missing-prepared-review" => {
                d.req["prepare"]
                    .as_object_mut()
                    .unwrap()
                    .remove("review_decision_id");
            }
            "typed-selection" => {
                d.elig["selection_version"] = json!(1);
                d.req["prepare"]["selection_version"] = json!(1);
                d.digest = request_hash(&d.elig).unwrap();
            }
            "typed-ownership" => {
                d.elig["read_set"]["ownership_version"] = json!(1);
                d.req["prepare"]["read_set"]["ownership_version"] = json!(1);
                d.digest = request_hash(&d.elig).unwrap();
            }
            "dual-copy" | "dual-rehashed" => {
                d.elig["read_set"]["authority_version"] = json!("56");
                d.req["prepare"]["read_set"]["authority_version"] = json!("56");
                if label == "dual-rehashed" {
                    d.digest = request_hash(&d.elig).unwrap();
                }
            }
            "request-id" => d.req["request"]["request_id"] = json!("other-integration"),
            "request-target" => {
                d.req["request"]["binding"]["target"]["reference"] = json!("other-branch")
            }
            "request-operation" => d.req["request"]["operation"] = json!("merge"),
            "request-decision" => d.req["request"]["review_decision_id"] = json!("other-decision"),
            "request-check" => {
                d.req["request"]["verified_checks"][0]["run_id"] = json!("other-run")
            }
            "prepare-evidence" => d.req["prepare"]["evidence_id"] = json!("other-evidence"),
            "both-reviews" => {
                for k in ["request", "prepare"] {
                    d.req[k]["review_round_id"] = json!("other-round");
                }
            }
            "eligibility-review" => {
                d.elig["review_decision_id"] = json!("other-decision");
                d.digest = request_hash(&d.elig).unwrap();
            }
            "missing-eligibility-evidence" => {
                d.elig.as_object_mut().unwrap().remove("evidence_id");
                d.digest = request_hash(&d.elig).unwrap();
            }
            _ => panic!("{label}"),
        }
        assert!(self.req != d.req || self.elig != d.elig || self.digest != d.digest);
        d
    }
}
async fn state(f: &Fixture) -> Value {
    one(&f.admin,"SELECT jsonb_build_array(state,confirmation_current,dispatch_receipt_json IS NOT NULL) FROM awr_team.delivery_integration_intents WHERE work_id='a'").await
}
async fn observed(f: &Fixture, key: &str) -> String {
    f.ingest_record(
        "r18-observation",
        f.observation(key, IntegrationOutcome::Applied),
    )
    .await
}

const SHAPE_CASES: [&str; 10] = [
    "eligibility-only",
    "digest-only",
    "missing-read-set",
    "missing-request",
    "missing-binding",
    "missing-checks",
    "missing-prepared-review",
    "typed-selection",
    "typed-ownership",
    "dual-copy",
];

#[tokio::test]
async fn structural_consistency_through_each_transition_and_replay() {
    let s = baseline().await;
    let f = &s.f;
    let key = id(&f.prepared().await["integration_id"]);
    let original = IntentCopy::get(f).await;
    let mut lease = String::new();
    let mut fact = String::new();
    for phase in ["prepared", "leased", "dispatched", "confirmed"] {
        let initial = state(f).await;
        assert_eq!(initial[0], phase);
        let header = prepare(&f.reads, SUPERVISOR, "a").await;
        for k in SHAPE_CASES {
            original.changed(k).apply(f).await;
            let label = format!("{phase}-{k}");
            let detail = read(f, VIEWS[6], &key).await;
            let jobs = schedule(f).await;
            let n = jobs
                .as_ref()
                .ok()
                .and_then(|x| x["integrations"].as_array())
                .map(Vec::len);
            let d = detail.as_ref().ok().map(|x| &x["current_binding"]);
            let before = f.guards().await;
            let step = match phase {
                "prepared" => f
                    .store
                    .lease_integration(TENANT, PROJECT, WORKER, f.lease_request(&label, &key))
                    .await
                    .map(drop),
                "leased" => f
                    .store
                    .dispatch_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.dispatch_request(&label, &key, &lease),
                    )
                    .await
                    .map(drop),
                "dispatched" => f
                    .store
                    .confirm_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.confirm_request(&label, &key, &fact),
                    )
                    .await
                    .map(drop),
                _ => {
                    let p = projection(f).await.unwrap();
                    eprintln!(
                        "replay {k} merged={} closable={}",
                        p["merged"]["status"], p["goal_closable"]
                    );
                    assert_ne!(p["merged"]["status"], "satisfied");
                    assert_eq!(p["goal_closable"], false);
                    finalize(f, &header, &label).await.map(drop)
                }
            };
            eprintln!(
                "structural {label} schedule={} rows={n:?} detail={} current={d:?} transition={} stored={} guards={}",
                result(&jobs),
                result(&detail),
                result(&step),
                state(f).await,
                f.guards().await
            );
            assert!(step.is_err(), "{label}");
            assert_eq!(state(f).await, initial);
            assert_eq!(f.guards().await, before);
            assert_eq!(completions(f).await, 0);
            original.apply(f).await;
        }
        match phase {
            "prepared" => lease = id(&f.leased(&key).await["lease_id"]),
            "leased" => {
                let first = f.dispatched(&key, &lease).await;
                assert!(first.permit.is_some());
                let replay = f.dispatched(&key, &lease).await;
                assert!(replay.permit.is_none());
                fact = observed(f, &key).await;
            }
            "dispatched" => {
                let req = f.confirm_request("control-confirm", &key, &fact);
                let confirmed = f
                    .store
                    .confirm_integration(TENANT, PROJECT, WORKER, req.clone())
                    .await
                    .unwrap();
                assert_eq!(confirmed["data"]["current"], true);
                let replay = f
                    .store
                    .confirm_integration(TENANT, PROJECT, WORKER, req)
                    .await
                    .unwrap();
                assert_eq!(confirmed["data"]["fact_id"], replay["data"]["fact_id"]);
            }
            _ => {
                s.try_finalize("clean-final").await.unwrap();
                assert_eq!(completions(f).await, 1);
            }
        }
    }
    eprintln!(
        "restored controls: lease, first permit, no repeat permit, confirmation replay and one completion"
    );
}

#[tokio::test]
async fn dispatch_uses_only_the_original_preparation() {
    let mut inconsistent = Vec::new();
    for k in [
        "request-target",
        "request-operation",
        "request-decision",
        "request-check",
        "request-id",
    ] {
        let s = baseline().await;
        let f = &s.f;
        let prepared = f.prepared().await;
        let key = id(&prepared["integration_id"]);
        let original = IntentCopy::get(f).await;
        let changed = original.changed(k);
        changed.apply(f).await;
        let j = schedule(f).await;
        let d = read(f, VIEWS[6], &key).await;
        let l = f
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request("check-lease", &key),
            )
            .await;
        eprintln!(
            "dispatch {k} schedule={} detail={} detail_current={} lease={}",
            result(&j),
            result(&d),
            d.as_ref()
                .ok()
                .map(|v| &v["current_binding"])
                .unwrap_or(&Value::Null),
            result(&l)
        );
        let lease = match l {
            Ok(v) => id(&v["data"]["lease_id"]),
            Err(_) => {
                original.apply(f).await;
                let lease = id(&f.leased(&key).await["lease_id"]);
                changed.apply(f).await;
                lease
            }
        };
        let dispatch = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("check-dispatch", &key, &lease),
            )
            .await;
        eprintln!(
            "dispatch {k} result={} stored={}",
            result(&dispatch),
            state(f).await
        );
        if let Ok(receipt) = dispatch {
            let permit = receipt.permit.expect("first dispatch");
            let check = f
                .store
                .recheck_integration(TENANT, PROJECT, WORKER, &permit)
                .await;
            let value = json!(permit.request());
            eprintln!(
                "permit {k} agrees_prepared={} agrees_candidate={} recheck={} original_target={} request_target={} original_op={} request_op={} stored_request_matches_permit={}",
                value == prepared["integration_request"],
                permit.request().binding == permit.candidate().binding,
                result(&check),
                prepared["integration_request"]["binding"]["target"]["reference"],
                value["binding"]["target"]["reference"],
                prepared["integration_request"]["operation"],
                value["operation"],
                value == changed.req["request"]
            );
            if value != prepared["integration_request"] {
                inconsistent.push(k);
            }
        }
    }
    assert!(
        inconsistent.is_empty(),
        "different first-dispatch requests: {inconsistent:?}"
    );
}

#[tokio::test]
async fn confirmation_rechecks_request_and_original_dispatch() {
    let mut inconsistent = Vec::new();
    for k in [
        "request-id",
        "request-check",
        "request-decision",
        "request-operation",
        "request-target",
        "both-reviews",
    ] {
        let s = baseline().await;
        let f = &s.f;
        let key = id(&f.prepared().await["integration_id"]);
        let lease = id(&f.leased(&key).await["lease_id"]);
        let sent = f.dispatched(&key, &lease).await.permit.unwrap();
        let fact = observed(f, &key).await;
        let original = IntentCopy::get(f).await;
        assert_eq!(json!(sent.request()), original.req["request"]);
        original.changed(k).apply(f).await;
        let c = f
            .store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("check-confirm", &key, &fact),
            )
            .await;
        let p = projection(f).await.unwrap();
        let now = state(f).await;
        eprintln!(
            "confirmation {k} result={} state={now} guards={} merged={} closable={}",
            result(&c),
            f.guards().await,
            p["merged"]["status"],
            p["goal_closable"]
        );
        if now[1] == true || p["merged"]["status"] == "satisfied" {
            inconsistent.push(k);
        }
    }
    assert!(
        inconsistent.is_empty(),
        "current credit for divergent requests: {inconsistent:?}"
    );
}

#[tokio::test]
async fn confirmed_request_semantics_and_completion() {
    let mut inconsistent = Vec::new();
    for k in [
        "request-target",
        "request-operation",
        "request-check",
        "request-decision",
        "prepare-evidence",
        "both-reviews",
        "eligibility-review",
        "missing-eligibility-evidence",
        "dual-rehashed",
        "request-id",
    ] {
        let (s, key) = integrated().await;
        let f = &s.f;
        let original = IntentCopy::get(f).await;
        let d = original.changed(k);
        let header = prepare(&f.reads, SUPERVISOR, "a").await;
        d.apply(f).await;
        let detail = read(f, VIEWS[6], &key).await;
        let jobs = schedule(f).await;
        let inbox = read(f, "work.inbox", "").await;
        eprintln!(
            "confirmed inbox {k} work={:?}",
            inbox.as_ref().ok().map(inbox_work)
        );
        let p = projection(f).await.unwrap();
        let finish = finalize(f, &header, "replay-integrity").await;
        let n = completions(f).await;
        eprintln!(
            "confirmed {k} hash_match={} original_digest={} schedule={} detail={} current={:?} merged={} closable={} finalize={} completion_rows={n}",
            request_hash(&d.elig).unwrap() == d.digest,
            d.digest == original.digest,
            result(&jobs),
            result(&detail),
            detail.as_ref().ok().map(|x| &x["current_binding"]),
            p["merged"]["status"],
            p["goal_closable"],
            result(&finish)
        );
        if p["merged"]["status"] == "satisfied"
            || p["goal_closable"] == true
            || finish.is_ok()
            || n != 0
        {
            inconsistent.push(k);
        }
    }
    assert!(
        inconsistent.is_empty(),
        "divergent confirmed records accepted: {inconsistent:?}"
    );
}

#[tokio::test]
async fn original_request_is_consistent_in_schedule_and_detail() {
    let s = baseline().await;
    let f = &s.f;
    let key = id(&f.prepared().await["integration_id"]);
    let lease = id(&f.leased(&key).await["lease_id"]);
    let first = f.dispatched(&key, &lease).await;
    let original = IntentCopy::get(f).await;
    assert_eq!(
        json!(first.permit.as_ref().unwrap().request()),
        original.req["request"]
    );
    let good = schedule(f).await.unwrap();
    assert_eq!(
        good["integrations"][0]["integration_request"],
        original.req["request"]
    );
    let mut different = Vec::new();
    for k in [
        "request-target",
        "request-operation",
        "request-decision",
        "missing-request",
        "missing-checks",
        "eligibility-only",
        "digest-only",
        "dual-copy",
        "typed-ownership",
        "typed-selection",
    ] {
        original.changed(k).apply(f).await;
        let d = read(f, VIEWS[6], &key).await;
        let jobs = schedule(f).await;
        let detail = d.as_ref().ok();
        let j = jobs.as_ref().ok().map(|x| &x["integrations"][0]);
        let request_conflict =
            detail.is_some_and(|v| v["integration_request"] != original.req["request"]);
        let job_conflict =
            j.is_some_and(|v| !v.is_null() && v["integration_request"] != original.req["request"]);
        let scope_conflict =
            detail.is_some_and(|v| v["scope_paths"] != original.elig["scope_paths"]);
        let replay = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("dispatch", &key, &lease),
            )
            .await;
        let recovered = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request(&format!("recover-{k}"), &key, &lease),
            )
            .await;
        for copy in [&replay, &recovered]
            .into_iter()
            .filter_map(|r| r.as_ref().ok())
        {
            assert!(copy.permit.is_none());
            assert_eq!(
                copy.receipt["data"]["integration_request"],
                original.req["request"]
            );
        }
        assert!(replay.is_ok());
        eprintln!(
            "history {k} exact_request_original=true different_key={} guard_count={}",
            result(&recovered),
            f.guards().await
        );
        eprintln!(
            "original {k} detail={} current={:?} request_diff={request_conflict} scope_diff={scope_conflict} schedule={} item={} schedule_diff={job_conflict} dispatch_replay={} repeat_permit=false",
            result(&d),
            detail.map(|v| &v["current_binding"]),
            result(&jobs),
            j.is_some_and(|v| !v.is_null()),
            result(&replay)
        );
        if request_conflict || scope_conflict || job_conflict {
            different.push(k);
        }
    }
    original.apply(f).await;
    assert!(
        f.store
            .recheck_integration(TENANT, PROJECT, WORKER, first.permit.as_ref().unwrap())
            .await
            .is_ok()
    );
    assert!(
        different.is_empty(),
        "original history differs from first permit: {different:?}"
    );
}

fn visible(v: &Value) -> [bool; 4] {
    [
        any(v, |x| {
            x["candidate"]["current"] == true
                || x["stored_selection"]["current"] == true
                || x["selected_current"] == true
                || x["candidate_current"] == true
        }),
        any(v, |x| x["current_binding"] == true),
        exposes_run(v),
        v["goal_closable"] == true,
    ]
}
async fn view_matrix(target: &str, cases: &[(&str, &str)]) {
    let (s, key) = integrated().await;
    let f = &s.f;
    let header = prepare(&f.reads, SUPERVISOR, "a").await;
    let column = if target == "work_contracts" {
        "contract_json"
    } else {
        "body_json"
    };
    let spec = if target == "work_contracts" {
        " AND snapshot_id=(SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project')"
    } else {
        ""
    };
    let table = format!("awr_team.{target}");
    let pred = format!("WHERE work_id='a'{spec}");
    let saved = one(&f.admin, &format!("SELECT {column} FROM {table} {pred}")).await;
    let mut issues = Vec::new();
    for op in VIEWS {
        let v = read(f, op, &key).await.unwrap();
        eprintln!(
            "control {target} {op} current=[candidate,integration,run,closable] {:?}",
            visible(&v)
        );
        if op == VIEWS[6] {
            assert_eq!(v["current_binding"], true);
        }
        if op == VIEWS[4] {
            assert_eq!(v["selected_current"], true);
        }
    }
    for (n, (name, expr)) in cases.iter().enumerate() {
        sql(
            &f.admin,
            &format!("UPDATE {table} SET {column}={expr} {pred}"),
        )
        .await;
        for op in VIEWS {
            let cfg = f.config.clone();
            let intent = key.clone();
            let job = tokio::spawn(async move {
                if op == "five_fact_projection" {
                    return DeliveryReleaseStore::from_config(cfg)
                        .five_fact_projection(TENANT, PROJECT, "a")
                        .await
                        .map(|p| json!(p));
                }
                let mut q = query(op);
                if op != "work.inbox" {
                    q.work_id = Some("a".into());
                }
                if op == "delivery.integration.inspect" {
                    q.request_id = Some(intent);
                }
                WorkstreamReadStore::from_config(cfg)
                    .query(TENANT, PROJECT, SUPERVISOR, q)
                    .await
                    .map(|v| v["data"].clone())
            })
            .await;
            match job {
                Err(e) => {
                    eprintln!("view {name} {op} task_failed={e}");
                    issues.push(format!("{name} {op} task"));
                }
                Ok(Err(e)) => eprintln!("view {name} {op} error={e:?}"),
                Ok(Ok(v)) => {
                    let flags = visible(&v);
                    if op == "work.inbox" {
                        eprintln!("inbox {name} items={}", inbox_work(&v));
                    }
                    eprintln!(
                        "view {name} {op} current={flags:?} approved={} merged={} verified={}",
                        v["approved"]["status"], v["merged"]["status"], v["verified"]["status"]
                    );
                    if flags[0]
                        || flags[1]
                        || flags[3]
                        || (&VIEWS[..4]).contains(&op) && flags[2]
                        || v["approved"]["status"] == "satisfied"
                        || v["merged"]["status"] == "satisfied"
                    {
                        issues.push(format!("{name} {op} live"));
                    }
                }
            }
        }
        let j = schedule(f).await;
        let a = admission(f, &format!("changed-{target}-{n}")).await;
        let end = finalize(f, &header, &format!("finish-{target}-{n}")).await;
        eprintln!(
            "view {name} schedule={} prepare={} finalize={} completion_rows={}",
            result(&j),
            result(&a),
            result(&end),
            completions(f).await
        );
        if a.is_ok() || end.is_ok() || completions(f).await > 0 {
            issues.push(format!("{name} write"));
        }
        assert_eq!(
            f.admin
                .execute(&format!("UPDATE {table} SET {column}=$1 {pred}"), &[&saved])
                .await
                .unwrap(),
            1
        );
    }
    assert_eq!(projection(f).await.unwrap()["goal_closable"], true);
    assert!(
        issues.is_empty(),
        "inconsistent views or writes: {issues:?}"
    );
}
#[tokio::test]
async fn live_contract_views() {
    view_matrix(
        "work_contracts",
        &[
            (
                "contract-identity",
                r#"jsonb_set(contract_json,'{work_id}','"c"')"#,
            ),
            (
                "contract-content",
                r#"jsonb_set(contract_json,'{acceptance}','["Other acceptance terms"]')"#,
            ),
            (
                "checks-absent",
                "contract_json - 'verification_requirements'",
            ),
            (
                "checks-null",
                "jsonb_set(contract_json,'{verification_requirements}','null')",
            ),
            (
                "checks-range",
                "jsonb_set(contract_json,'{verification_requirements,0}','1e430')",
            ),
            (
                "contract-range",
                "jsonb_set(contract_json,'{work_id}','1e430')",
            ),
        ],
    )
    .await;
}
#[tokio::test]
async fn live_candidate_views() {
    view_matrix(
        "delivery_candidates",
        &[
            ("no-manifest", "body_json - 'manifest'"),
            ("no-candidate-id", "body_json #- '{binding,candidate_id}'"),
            (
                "changed-reference",
                r#"jsonb_set(body_json,'{binding,target,reference}','"different-target"')"#,
            ),
            ("no-source", "body_json #- '{binding,source_revision}'"),
            (
                "manifest-range",
                "jsonb_set(body_json,'{manifest,entries,0,byte_length}','1e430')",
            ),
            (
                "candidate-range",
                "jsonb_set(body_json,'{binding,candidate_version}','1e430')",
            ),
        ],
    )
    .await;
}

async fn make_operator(f: &Fixture) {
    sql(
        &f.admin,
        "UPDATE awr_team.actors SET kind='human' WHERE id='supervisor'",
    )
    .await;
    sql(&f.admin,"UPDATE awr_team.project_memberships SET business_roles=NULL,role='admin' WHERE actor_id='supervisor'").await;
    assert!(f.admin.execute("UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE actor_id='supervisor'",&[]).await.unwrap()>0);
}
async fn submit_reconciliation(f: &Fixture, label: &str, stopped: bool) -> PgResult<Value> {
    let current = prepare(&f.reads, SUPERVISOR, "a").await;
    let row=one(&f.admin,"SELECT jsonb_build_object('id',e.id,'version',e.execution_version::text,'input_digest',e.input_digest,'output_digest',e.result_digest,'observed_paths',e.observed_paths_json,'environment_digest',e.environment_digest,'receipt',(SELECT id FROM awr_team.execution_receipts r WHERE r.execution_id=e.id ORDER BY created_at DESC,id DESC LIMIT 1)) FROM awr_team.executions e WHERE e.work_id='a'").await;
    let args = json!({"session_id":"session-supervisor","expected_session_version":"1","execution_id":row["id"],
        "expected_work_version":current["data"]["runtime"]["work_version"],"expected_execution_version":row["version"],
        "reviewed_receipt_id":row["receipt"],"clear_recovery_block":stopped,
        "facts":{"note":"Compared the package digest and the workspace inventory with the execution record.",
            "input_digest":row["input_digest"],"output_digest":row["output_digest"],"observed_paths":row["observed_paths"],
            "environment_digest":row["environment_digest"],"executor_stopped":stopped,"outcome":"succeeded"}});
    f.reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            command(&current, label, "execution.reconcile", args),
        )
        .await
        .map(|r| r["receipt"]["data"].clone())
}
async fn reconcile(f: &Fixture, label: &str, stopped: bool) -> String {
    let v = submit_reconciliation(f, label, stopped).await.unwrap();
    assert_eq!(v["effects_settled"], stopped);
    id(&v["receipt_id"])
}
struct Receipt {
    key: String,
    body: Value,
}
impl Receipt {
    async fn load(f: &Fixture, key: String) -> Self {
        let row = f
            .admin
            .query_one(
                "SELECT payload_json,digest FROM awr_team.execution_receipts WHERE id=$1",
                &[&key],
            )
            .await
            .unwrap();
        let body: Value = row.get(0);
        assert_eq!(request_hash(&body).unwrap(), row.get::<_, String>(1));
        Self { key, body }
    }
    async fn caller(f: &Fixture) -> Self {
        let key = f
            .admin
            .query_one(
                "SELECT id FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        Self::load(f, key).await
    }
    async fn put(&self, f: &Fixture, body: &Value) {
        let digest = request_hash(body).unwrap();
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
                    &[body, &digest, &self.key]
                )
                .await
                .unwrap(),
            1
        );
    }
    async fn version(&self, f: &Fixture, value: &Value) {
        let mut b = self.body.clone();
        b["execution_version"] = value.clone();
        self.put(f, &b).await;
    }
}
async fn chain(f: &Fixture) -> [Receipt; 3] {
    make_operator(f).await;
    let root = Receipt::caller(f).await;
    let mid = Receipt::load(f, reconcile(f, "observed-working", false).await).await;
    let end = Receipt::load(f, reconcile(f, "observed-stopped", true).await).await;
    let p = projection(f).await.unwrap();
    assert_eq!(p["approved"]["status"], "satisfied");
    assert_eq!(p["goal_closable"], true);
    [root, mid, end]
}
fn unsettled(body: &Value) -> Value {
    let mut root = body.clone();
    let keep = [
        "outcome",
        "output_digest",
        "observed_paths",
        "note",
        "client_id",
        "session_id",
        "workstream_id",
        "ownership_version",
        "execution_version",
        "coordinator_epoch",
        "contract_hash",
        "scope_violation",
        "workspace_settlement",
        "terminal_reported",
        "effects_settled",
        "artifact_verified",
    ];
    root.as_object_mut()
        .unwrap()
        .retain(|k, _| keep.contains(&k.as_str()));
    root["effects_settled"] = json!(false);
    root["workspace_settlement"]["executor_stopped"] = json!(false);
    root
}
fn workspace_cases(good: &Value) -> Vec<(String, Value)> {
    let mut bad = Vec::new();
    let template = unsettled(good);
    for k in [
        "admission_mode",
        "admission_lease_version",
        "lease_observation",
        "claim_id",
        "fence",
        "execution_id",
        "work_id",
        "session_version",
        "settlement_policy",
        "settlement_scope",
        "resource_proof",
    ] {
        let mut m = template.clone();
        m[k] = good[k].clone();
        bad.push((format!("retained-{k}"), m));
    }
    for (k, v) in [
        ("workspace_id", json!("other-workspace")),
        ("claim_id", json!("other-claim")),
        ("input_digest", json!("e".repeat(64))),
        ("expected_fence", json!("78")),
        ("expected_lease_version", json!("0")),
        ("environment_digest", json!("unavailable")),
        ("executor_stopped", Value::Null),
        ("no_external_effects", json!("true")),
        ("policy", json!("independent_workspace_v1")),
    ] {
        let mut m = template.clone();
        m["workspace_settlement"][k] = v;
        bad.push((format!("declaration-{k}"), m));
    }
    for k in ["terminal_reported", "artifact_verified", "effects_settled"] {
        let mut m = template.clone();
        m.as_object_mut().unwrap().remove(k);
        bad.push((format!("absent-{k}"), m));
    }
    for (k, v) in [
        ("environment_digest", json!("e".repeat(64))),
        ("input_digest", json!(INPUT)),
    ] {
        let mut m = template.clone();
        m[k] = v;
        bad.push((format!("retained-{k}"), m));
    }
    bad
}

#[tokio::test]
async fn retained_workspace_fields_and_reconciliation() {
    let (s, _) = integrated().await;
    let f = &s.f;
    let [root, _, _] = chain(f).await;
    let clean = unsettled(&root.body);
    root.put(f, &clean).await;
    let control = projection(f).await.unwrap();
    assert_eq!(control["approved"]["status"], "satisfied");
    assert_eq!(control["goal_closable"], true);
    eprintln!(
        "workspace matching unsettled declaration plus operator settlement approved and closable"
    );
    let mut issues = vec![];
    for (name, value) in workspace_cases(&root.body) {
        root.put(f, &value).await;
        let p = projection(f).await.unwrap();
        let credited = p["approved"]["status"] == "satisfied" || p["goal_closable"] == true;
        let mut outcome = "separate completion check".to_owned();
        if !credited {
            let end = s.try_finalize(&format!("attempt-{name}")).await;
            outcome = result(&end);
            if end.is_ok() || completions(f).await != 0 {
                issues.push(name.clone());
            }
        }
        eprintln!(
            "workspace {name} approved={} closable={} finalize={outcome} receipts={}",
            p["approved"]["status"],
            p["goal_closable"],
            completions(f).await
        );
        if credited {
            issues.push(name);
        }
    }
    root.put(f, &clean).await;
    s.try_finalize("consistent-unsettled").await.unwrap();
    assert_eq!(completions(f).await, 1);
    assert!(
        issues.is_empty(),
        "retained caller fields with live credit: {issues:?}"
    );
}

#[tokio::test]
async fn completion_rechecks_unsettled_report_shape() {
    let mut issues = Vec::new();
    for name in [
        "retained-environment_digest",
        "retained-input_digest",
        "absent-effects_settled",
        "declaration-workspace_id",
        "retained-lease_observation",
    ] {
        let (s, _) = integrated().await;
        let f = &s.f;
        let [root, _, _] = chain(f).await;
        let (_, body) = workspace_cases(&root.body)
            .into_iter()
            .find(|p| p.0 == name)
            .unwrap();
        root.put(f, &body).await;
        let p = projection(f).await.unwrap();
        let end = s.try_finalize("shape-completion").await;
        eprintln!(
            "workspace completion {name} effects={} environment_disagrees={} approved={} closable={} finalize={} rows={}",
            body["effects_settled"],
            body.get("environment_digest")
                .is_some_and(|d| d != &body["workspace_settlement"]["environment_digest"]),
            p["approved"]["status"],
            p["goal_closable"],
            result(&end),
            completions(f).await
        );
        if end.is_ok() || completions(f).await > 0 {
            issues.push(name);
        }
    }
    assert!(
        issues.is_empty(),
        "incomplete or mixed caller shape completed: {issues:?}"
    );
}

#[tokio::test]
async fn approval_record_and_derived_approval_are_separate() {
    for name in ["declaration-workspace_id", "retained-fence", "valid"] {
        let s = baseline().await;
        let f = &s.f;
        make_operator(f).await;
        let root = Receipt::caller(f).await;
        reconcile(f, "recovery-pending", false).await;
        reconcile(f, "recovery-finished", true).await;
        let execution = one(
            &f.admin,
            "SELECT to_jsonb(id) FROM awr_team.executions WHERE work_id='a'",
        )
        .await;
        let evidence=run(&f.reads,A,"new-review-evidence","evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","execution_id":execution,
            "artifact_text":CONTENT,"input_digest":INPUT,"dirty_tree":false,"payload":{"passed":true,"output_digest":f.evidence["artifact_digest"],
            "delivery_candidate_digest":f.request.candidate_digest,"revision":"additional-review"}})).await;
        let round=run(&f.reads,A,"additional-review","review.open",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence["evidence_id"]})).await;
        let data = if name == "valid" {
            unsettled(&root.body)
        } else {
            workspace_cases(&root.body)
                .into_iter()
                .find(|p| p.0 == name)
                .unwrap()
                .1
        };
        root.put(f, &data).await;
        let header = prepare(&f.reads, REVIEWER, "a").await;
        let args = json!({"round_id":round["round_id"],"session_id":"session-reviewer","expected_session_version":"1","decision":"approve","reason":"Compared the submitted package with the source requirements."});
        let approval = f
            .reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                REVIEWER,
                command(&header, "new-decision", "review.decide", args),
            )
            .await;
        let p = projection(f).await.unwrap();
        let mut req = f.request.clone();
        req.evidence_id = id(&evidence["evidence_id"]);
        req.review_round_id = id(&round["round_id"]);
        if let Ok(v) = &approval {
            req.review_decision_id = id(&v["receipt"]["data"]["decision_id"]);
        }
        let ready = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
            .await;
        eprintln!(
            "review {name} decision={} approved_fact={} prepare={}",
            result(&approval),
            p["approved"]["status"],
            result(&ready)
        );
        if name == "valid" {
            assert!(approval.is_ok());
            assert_eq!(p["approved"]["status"], "satisfied");
            assert!(ready.is_ok());
        } else {
            assert_ne!(p["approved"]["status"], "satisfied");
            assert!(ready.is_err());
        }
    }
}

fn invalid_versions() -> Vec<(Value, i64)> {
    vec![
        (json!("0"), 0),
        (json!("00"), 0),
        (json!("012"), 12),
        (json!("+12"), 12),
        (json!("12 "), 12),
        (json!("12\n"), 12),
        (json!("１２"), 12),
        (json!(""), 12),
        (json!(12), 12),
        (json!(false), 12),
        (Value::Null, 12),
        (json!(["12"]), 12),
        (json!({"version":"12"}), 12),
        (json!("1000000000000000000"), 1_000_000_000_000_000_000i64),
        (json!("99999999999999999999"), 12),
    ]
}
async fn runtime_version(f: &Fixture, n: i64) {
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.executions SET execution_version=$1 WHERE work_id='a'",
                &[&n]
            )
            .await
            .unwrap(),
        1
    );
}
async fn check_version(f: &Fixture, where_: &str, v: &Value, ok: bool, index: usize) {
    let p = projection(f).await.unwrap();
    let mut outcome = String::from("positive control");
    if !ok {
        let h = prepare(&f.reads, SUPERVISOR, "a").await;
        let attempt = finalize(f, &h, &format!("version-{where_}-{index}")).await;
        outcome = result(&attempt);
        assert!(attempt.is_err());
        assert_eq!(completions(f).await, 0);
    }
    eprintln!(
        "version {where_} value={v} expected={ok} approved={} closable={} finalize={outcome}",
        p["approved"]["status"], p["goal_closable"]
    );
    assert_eq!(p["approved"]["status"] == "satisfied", ok);
    assert_eq!(p["goal_closable"], ok);
}
#[tokio::test]
async fn decimal_domain_direct_receipt() {
    let (s, _) = integrated().await;
    let f = &s.f;
    let root = Receipt::caller(f).await;
    for (index, (v, n)) in invalid_versions().into_iter().enumerate() {
        root.version(f, &v).await;
        runtime_version(f, n + 1).await;
        check_version(f, "direct", &v, false, index).await;
    }
    for digits in 1..=18 {
        let n = 10i64.pow(digits) - 1;
        let v = json!(n.to_string());
        root.version(f, &v).await;
        runtime_version(f, n + 1).await;
        check_version(f, "direct", &v, true, digits as usize).await;
    }
    s.try_finalize("direct-max").await.unwrap();
    assert_eq!(completions(f).await, 1);
}
async fn set_chain(f: &Fixture, receipts: &[Receipt; 3], start: i64) {
    for (index, r) in receipts.iter().enumerate() {
        r.version(f, &json!((start + index as i64).to_string()))
            .await;
    }
    runtime_version(f, start + 3).await;
}
#[tokio::test]
async fn decimal_domain_reconciled_chain() {
    let (s, _) = integrated().await;
    let f = &s.f;
    let receipts = chain(f).await;
    for (i, label) in ["root", "intermediate", "terminal"].into_iter().enumerate() {
        for (j, (v, n)) in invalid_versions().into_iter().enumerate() {
            set_chain(f, &receipts, if n >= 3 { n - i as i64 } else { 5 }).await;
            receipts[i].version(f, &v).await;
            check_version(f, label, &v, false, j).await;
        }
    }
    for digits in 1..=18 {
        let last = 10i64.pow(digits) - 1;
        set_chain(f, &receipts, last - 2).await;
        check_version(f, "chain", &json!(last.to_string()), true, digits as usize).await;
    }
    s.try_finalize("chain-max").await.unwrap();
    assert_eq!(completions(f).await, 1);
}

struct Change {
    store: SourceStore,
    proposal: String,
    plan: awr_team::SourceActivationPlan,
}
impl Change {
    async fn stage(s: &SourceFixture) -> Self {
        let f = &s.f;
        run(&f.reads,A,"end-scope","claim.release",json!({"session_id":"session-a","expected_session_version":"1","claim_id":f.selection.claim_id,
            "expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version})).await;
        let ledger = s.root.0.join("ledger.yaml");
        let input = std::fs::read_to_string(&ledger).unwrap();
        let next = input.replace("paths: [src/api]", "paths: [src/api, src/reporting]");
        assert_ne!(next, input);
        std::fs::write(ledger, next).unwrap();
        let package = awr_source::prepare_publish_from_server_directory(
            &s.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(f.config.clone());
        let mut files = Vec::new();
        for file in package.files {
            files.push(SourceFile {
                path: file.path,
                bytes: file.bytes,
            });
        }
        let req = IngestRequest {
            files,
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "supervisor".into(),
            parser_version: package.parser_version,
        };
        let (c, _) = store.ingest_publish_candidate(req).await.unwrap();
        let proposal = c.proposal_id;
        store
            .approve(TENANT, PROJECT, &proposal, "integrator", &c.manifest_digest)
            .await
            .unwrap();
        Self {
            store,
            proposal,
            plan: awr_team::SourceActivationPlan {
                candidate_digest: c.manifest_digest.clone(),
                approved_candidate_digest: c.manifest_digest,
                expected_authority_epoch: c.base_epoch,
                parser_version: c.parser_version,
            },
        }
    }
    async fn attempt(&self, f: &Fixture, label: &str, value: &Value, expected: bool) {
        let out = self
            .store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.proposal, &self.plan)
            .await;
        let snapshot = one(
            &f.admin,
            "SELECT to_jsonb(active_snapshot_id) FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'",
        )
        .await;
        let changed = snapshot != f.set.source_snapshot_id;
        eprintln!(
            "activation {label} value={value} expected={expected} result={} changed={changed}",
            result(&out)
        );
        assert_eq!(changed, expected);
        assert_eq!(out.is_ok(), expected);
        if !expected {
            assert!(matches!(out, Err(PgError::RecoveryBlocked)));
        }
    }
}
#[tokio::test]
async fn source_activation_terminal_decimal_domain() {
    for via_operator in [false, true] {
        for digits in 1..=18 {
            let (s, _) = integrated().await;
            let f = &s.f;
            let entries = if via_operator {
                chain(f).await.into_iter().collect::<Vec<_>>()
            } else {
                make_operator(f).await;
                vec![Receipt::caller(f).await]
            };
            let label = if via_operator { "reconciled" } else { "direct" };
            let r = entries.last().unwrap();
            let change = Change::stage(&s).await;
            if digits == 18 {
                for (value, n) in invalid_versions() {
                    if via_operator && n > 2 {
                        entries[0].version(f, &json!((n - 2).to_string())).await;
                        entries[1].version(f, &json!((n - 1).to_string())).await;
                    }
                    r.version(f, &value).await;
                    runtime_version(f, n + 1).await;
                    change.attempt(f, label, &value, false).await;
                }
            }
            let n = 10i64.pow(digits) - 1;
            let value = json!(n.to_string());
            if via_operator {
                entries[0].version(f, &json!((n - 2).to_string())).await;
                entries[1].version(f, &json!((n - 1).to_string())).await;
            }
            r.version(f, &value).await;
            runtime_version(f, n + 1).await;
            assert_eq!(
                projection(f).await.unwrap()["approved"]["status"],
                "satisfied"
            );
            change.attempt(f, label, &value, true).await;
        }
    }
}

#[tokio::test]
async fn activation_basis_compared_with_chain_walk() {
    for i in [0usize, 1] {
        let (s, _) = integrated().await;
        let f = &s.f;
        let receipts = chain(f).await;
        let change = Change::stage(&s).await;
        let current = receipts[i].body["execution_version"].as_str().unwrap();
        let invalid = json!(format!("0{current}"));
        receipts[i].version(f, &invalid).await;
        let p = projection(f).await.unwrap();
        let out = change
            .store
            .activate_workstreams(
                TENANT,
                PROJECT,
                "supervisor",
                &change.proposal,
                &change.plan,
            )
            .await;
        let snapshot = one(
            &f.admin,
            "SELECT to_jsonb(active_snapshot_id) FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'",
        )
        .await;
        eprintln!(
            "activation history position={i} earlier_version={invalid} approved={} closable={} activation={} changed={}",
            p["approved"]["status"],
            p["goal_closable"],
            result(&out),
            snapshot != f.set.source_snapshot_id
        );
        assert_ne!(p["approved"]["status"], "satisfied");
        assert_eq!(out.is_ok(), snapshot != f.set.source_snapshot_id);
    }
}

#[tokio::test]
async fn matching_slot_with_a_prior_generation() {
    let mut issues = Vec::new();
    for (label, next) in [
        ("running", VerificationOutcome::Running),
        ("failed", VerificationOutcome::Failed),
        ("unknown", VerificationOutcome::Unknown),
        ("passed", VerificationOutcome::Passed),
    ] {
        let s = baseline().await;
        let f = &s.f;
        let old = one(
            &f.admin,
            "SELECT to_jsonb(fact_id) FROM awr_team.delivery_fact_heads WHERE work_id='a'",
        )
        .await;
        let later = f.check("more-recent-report", next).await;
        let control = if label == "passed" {
            let current = read(f, VIEWS[4], "").await.unwrap();
            assert!(current_observation(&current, &later));
            assert!(!current_observation(&current, &id(&old)));
            String::from("current-later-pass")
        } else {
            let a = admission(f, "newer-head").await;
            assert!(a.is_err());
            result(&a)
        };
        assert_eq!(f.guards().await, 0);
        let original = id(&old);
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.delivery_fact_heads SET fact_id=$1 WHERE fact_id=$2",
                    &[&original, &later]
                )
                .await
                .unwrap(),
            1
        );
        let copies=one(&f.admin,"SELECT jsonb_build_array(h.generation,x.generation,h.slot=f.slot) FROM awr_team.delivery_fact_heads h JOIN awr_team.delivery_facts f ON h.fact_id=f.id JOIN awr_team.delivery_inbox i ON i.id=f.inbox_id JOIN awr_team.delivery_inspections x ON i.inspection_id=x.id WHERE h.work_id='a'").await;
        assert_ne!(copies[0], copies[1]);
        assert_eq!(copies[2], true);
        let observed = read(f, "work.observe", "").await.unwrap();
        let live = current_observation(&read(f, VIEWS[4], "").await.unwrap(), &original);
        let p = projection(f).await.unwrap();
        let a = admission(f, "prior-head").await;
        let mut dispatch = String::from("none");
        if let Ok(v) = &a {
            let key = id(&v["data"]["integration_id"]);
            let lease = f
                .store
                .lease_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.lease_request("prior-lease", &key),
                )
                .await;
            if let Ok(v) = lease {
                let sent = f
                    .store
                    .dispatch_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.dispatch_request("prior-dispatch", &key, &id(&v["data"]["lease_id"])),
                    )
                    .await;
                if let Ok(d) = sent {
                    if let Some(permit) = d.permit {
                        let recheck = f
                            .store
                            .recheck_integration(TENANT, PROJECT, WORKER, &permit)
                            .await;
                        dispatch = format!(
                            "permit_run={} recheck={}",
                            permit.request().verified_checks[0].run_id,
                            result(&recheck)
                        );
                    }
                }
            }
        }
        eprintln!(
            "generation latest={label} before={} [head,inspection,same_slot]={copies} prior_current={live} compact_prior={} projection={} after={} guards={} {dispatch}",
            control,
            compact_run(&observed),
            p["verified"]["status"],
            result(&a),
            f.guards().await
        );
        if live || compact_run(&observed) || a.is_ok() {
            issues.push(label);
        }
    }
    assert!(
        issues.is_empty(),
        "current credit crossed generations: {issues:?}"
    );
}
#[tokio::test]
async fn declaration_matches_admitted_and_active_policy() {
    let mut issues = Vec::new();
    for k in [
        "stored-workspace",
        "stored-mode",
        "mode-mismatch",
        "missing-policy",
        "wrong-fence",
        "wrong-input",
    ] {
        let (s, _) = integrated().await;
        let f = &s.f;
        let [root, _, _] = chain(f).await;
        let mut body = unsettled(&root.body);
        let mut policy = root.body["settlement_policy"].clone();
        match k {
            "stored-workspace" => {
                policy["workspace_id"] = json!("other-workspace");
                body["workspace_settlement"]["workspace_id"] = json!("other-workspace");
            }
            "stored-mode" => policy["mode"] = json!("independent_workspace_v2"),
            "mode-mismatch" => {
                policy["mode"] = json!("independent_workspace_v2");
                body["workspace_settlement"]["environment_digest"] = json!("f".repeat(64));
            }
            "missing-policy" => policy = Value::Null,
            "wrong-fence" => body["workspace_settlement"]["expected_fence"] = json!("2"),
            _ => body["workspace_settlement"]["input_digest"] = json!("c".repeat(64)),
        }
        if k == "missing-policy" {
            sql(
                &f.admin,
                "UPDATE awr_team.executions SET settlement_policy_json=NULL WHERE work_id='a'",
            )
            .await;
        } else {
            assert_eq!(f.admin.execute("UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'",&[&policy]).await.unwrap(),1);
        }
        root.put(f, &body).await;
        let p = projection(f).await.unwrap();
        let done = s.try_finalize("policy-completion").await;
        eprintln!(
            "policy {k} original={} stored={} approved={} closable={} finalize={} rows={}",
            root.body["settlement_policy"],
            policy,
            p["approved"]["status"],
            p["goal_closable"],
            result(&done),
            completions(f).await
        );
        if done.is_ok() || p["approved"]["status"] == "satisfied" {
            issues.push(k);
        }
    }
    assert!(
        issues.is_empty(),
        "settlement policy drift granted credit: {issues:?}"
    );
}

#[tokio::test]
async fn receipt_writer_at_the_decimal_boundary() {
    let mut inconsistent = Vec::new();
    for n in [999_999_999_999_999_999i64, 1_000_000_000_000_000_000i64] {
        let (s, _) = integrated().await;
        let f = &s.f;
        make_operator(f).await;
        let root = Receipt::caller(f).await;
        root.version(f, &json!((n - 1).to_string())).await;
        runtime_version(f, n).await;
        let before = projection(f).await.unwrap();
        assert_eq!(before["goal_closable"], true);
        let r = submit_reconciliation(f, "record-version", true).await;
        let rows=one(&f.admin,"SELECT COALESCE(jsonb_agg(payload_json->'execution_version' ORDER BY created_at),'[]') FROM awr_team.execution_receipts WHERE receipt_kind='reconcile'").await;
        let current = one(
            &f.admin,
            "SELECT to_jsonb(execution_version::text) FROM awr_team.executions WHERE work_id='a'",
        )
        .await;
        let p = projection(f).await.unwrap();
        let end = s.try_finalize("after-reconciliation").await;
        eprintln!(
            "writer expected_version={n} before_closable=true reconcile={} persisted_versions={rows} runtime={current} approved={} closable={} finalize={}",
            result(&r),
            p["approved"]["status"],
            p["goal_closable"],
            result(&end)
        );
        if n.to_string().len() == 18 {
            assert!(r.is_ok() && end.is_ok());
            assert_eq!(rows, json!([n.to_string()]));
        } else if r.is_ok() || rows != json!([]) || current != n.to_string() {
            inconsistent.push(n);
        }
    }
    assert!(
        inconsistent.is_empty(),
        "new receipt outside the supported ordering range: {inconsistent:?}"
    );
}

#[tokio::test]
async fn confirmation_inbox_and_inspection_columns() {
    let (s, key) = integrated().await;
    let f = &s.f;
    let before = state(f).await;
    let h = prepare(&f.reads, SUPERVISOR, "a").await;
    for (i, (name, table, column, change)) in [
        ("ignored-event", "delivery_inbox", "state", "'superseded'"),
        (
            "old-inspection",
            "delivery_inspections",
            "created_at",
            "created_at-interval '1 day'",
        ),
        (
            "other-epoch",
            "delivery_inspections",
            "coordinator_epoch",
            "'unrelated-epoch'",
        ),
        (
            "other-selection",
            "delivery_inspections",
            "selection_version",
            "selection_version+1",
        ),
        (
            "other-owner",
            "delivery_inspections",
            "ownership_version",
            "ownership_version+1",
        ),
        (
            "other-connector-version",
            "delivery_inspections",
            "connector_version",
            "connector_version+1",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id_column = if table == "delivery_inbox" {
            "i.id"
        } else {
            "i.inspection_id"
        };
        let where_clause = format!(
            "WHERE id=(SELECT {id_column} FROM awr_team.delivery_integration_intents d JOIN awr_team.delivery_facts x ON x.id=d.confirmation_fact_id JOIN awr_team.delivery_inbox i ON i.id=x.inbox_id WHERE d.work_id='a')"
        );
        let original: String = f
            .admin
            .query_one(
                &format!("SELECT {column}::text FROM awr_team.{table} {where_clause}"),
                &[],
            )
            .await
            .unwrap()
            .get(0);
        sql(
            &f.admin,
            &format!("UPDATE awr_team.{table} SET {column}={change} {where_clause}"),
        )
        .await;
        let p = projection(f).await.unwrap();
        let end = finalize(f, &h, &format!("coordinate-{i}")).await;
        let detail = read(f, VIEWS[6], &key).await;
        eprintln!(
            "coordinate {name} merged={} closable={} finalize={} receipts={} historical_confirmation={:?}",
            p["merged"]["status"],
            p["goal_closable"],
            result(&end),
            completions(f).await,
            detail.as_ref().ok().map(|v| &v["confirmation_current"])
        );
        assert_eq!(p["goal_closable"], false);
        assert_ne!(p["merged"]["status"], "satisfied");
        assert!(end.is_err());
        assert_eq!(completions(f).await, 0);
        let ty = match column {
            "created_at" => "timestamptz",
            "state" | "coordinator_epoch" => "text",
            _ => "bigint",
        };
        assert_eq!(
            f.admin
                .execute(
                    &format!("UPDATE awr_team.{table} SET {column}=$1::text::{ty} {where_clause}"),
                    &[&original]
                )
                .await
                .unwrap(),
            1
        );
        assert_eq!(state(f).await, before);
        assert_eq!(projection(f).await.unwrap()["goal_closable"], true);
    }
    s.try_finalize("restore-inspection").await.unwrap();
}
#[tokio::test]
async fn unrepresentable_intent_values() {
    let s = baseline().await;
    let f = &s.f;
    let key = id(&f.prepared().await["integration_id"]);
    let original = IntentCopy::get(f).await;
    let mut l = String::new();
    let mut fact = String::new();
    for phase in 0..4 {
        for (index, (column, path)) in [
            ("request_json", "{request,verified_checks,0,run_id}"),
            ("eligibility_json", "{scope_paths,0}"),
            ("request_json", "{prepare,read_set,authority_version}"),
        ]
        .into_iter()
        .enumerate()
        {
            sql(&f.admin,&format!("UPDATE awr_team.delivery_integration_intents SET {column}=jsonb_set({column},'{path}','1e440') WHERE work_id='a'")).await;
            let saved = state(f).await;
            let j = schedule(f).await;
            let d = read(f, VIEWS[6], &key).await;
            let label = format!("out-of-range-{phase}-{index}");
            let r = match phase {
                0 => f
                    .store
                    .lease_integration(TENANT, PROJECT, WORKER, f.lease_request(&label, &key))
                    .await
                    .map(drop),
                1 => f
                    .store
                    .dispatch_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.dispatch_request(&label, &key, &l),
                    )
                    .await
                    .map(drop),
                2 => f
                    .store
                    .confirm_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.confirm_request(&label, &key, &fact),
                    )
                    .await
                    .map(drop),
                _ => {
                    let p = projection(f).await.unwrap();
                    assert_ne!(p["merged"]["status"], "satisfied");
                    s.try_finalize(&label).await.map(drop)
                }
            };
            eprintln!(
                "numeric-range phase={phase} {column} {path} schedule={} detail={} transition={} state={saved}",
                result(&j),
                result(&d),
                result(&r)
            );
            assert!(r.is_err() && d.is_err());
            assert_eq!(state(f).await, saved);
            original.apply(f).await;
        }
        match phase {
            0 => l = id(&f.leased(&key).await["lease_id"]),
            1 => {
                assert!(f.dispatched(&key, &l).await.permit.is_some());
                fact = observed(f, &key).await;
            }
            2 => {
                f.store
                    .confirm_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.confirm_request("valid-confirm", &key, &fact),
                    )
                    .await
                    .unwrap();
            }
            _ => {
                s.try_finalize("valid-finish").await.unwrap();
            }
        }
    }
}

async fn start_fresh_execution(f: &Fixture) -> String {
    let c = &f.selection;
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","claim_id":c.claim_id,
        "expected_fence":c.fence,"expected_lease_version":c.lease_version,
        "expected_work_version":prepare(&f.reads,A,"a").await["data"]["runtime"]["work_version"]});
    let mut input = args.clone();
    input["input_digest"] = json!(INPUT);
    input["declared_scope"] = json!(["src/api"]);
    let prep = run(&f.reads, A, "next-workspace", "execution.prepare", input).await;
    args["execution_mode"] = json!("caller_managed");
    args["expected_work_version"] =
        prepare(&f.reads, A, "a").await["data"]["runtime"]["work_version"].clone();
    args["execution_id"] = prep["execution_id"].clone();
    args["expected_execution_version"] = prep["execution_version"].clone();
    let started = run(&f.reads, A, "start-next", "execution.start", args).await;
    assert_eq!(started["state"], "running");
    id(&prep["execution_id"])
}
#[tokio::test]
async fn caller_report_writer_boundary() {
    let mut issues = Vec::new();
    for n in [999_999_999_999_999_999i64, 1_000_000_000_000_000_000i64] {
        let s = baseline().await;
        let f = &s.f;
        let execution = start_fresh_execution(f).await;
        assert_eq!(f.admin.execute("UPDATE awr_team.executions SET execution_version=$1 WHERE id=$2 AND state='running'",&[&n,&execution]).await.unwrap(),1);
        let p = prepare(&f.reads, A, "a").await;
        let args = json!({"session_id":"session-a","expected_session_version":"1","expected_execution_version":n.to_string(),
            "execution_id":execution,"outcome":"succeeded","output_digest":f.evidence["artifact_digest"],
            "note":"The revised package matches the declared paths.","observed_paths":["src/api/result.json"],
            "workspace_settlement":{"workspace_id":"synthetic-workspace-a","input_digest":INPUT,"environment_digest":"c".repeat(64),
            "claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version,
            "executor_stopped":true,"no_external_effects":true}});
        let r = f
            .reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(&p, "record-direct", "execution.report", args),
            )
            .await;
        let db:Value=f.admin.query_one("SELECT jsonb_build_array(e.state,e.workspace_effects_settled,e.execution_version::text,r.payload_json->'execution_version') FROM awr_team.executions e LEFT JOIN awr_team.execution_receipts r ON r.execution_id=e.id WHERE e.id=$1",&[&execution]).await.unwrap().get(0);
        eprintln!(
            "caller writer expected_version={n} report={} stored=[state,settled,runtime,version] {db}",
            result(&r)
        );
        if n.to_string().len() == 18 {
            assert!(r.is_ok());
            assert_eq!(db[1], true);
            assert_eq!(db[3], n.to_string());
        } else if r.is_ok() || !db[3].is_null() {
            issues.push(n);
        }
    }
    assert!(
        issues.is_empty(),
        "caller writer accepted unsupported receipt versions: {issues:?}"
    );
}

async fn reserve_case(f: &Fixture) -> PgResult<Value> {
    let request = ReserveDeliveryInspection {
        request_id: "reserve-consistency".into(),
        read_set: f.set.clone(),
        connector_id: f.request.connector_id.clone(),
        connector_version: f.request.connector_version.clone(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 60,
    };
    f.store
        .reserve_inspection(TENANT, PROJECT, WORKER, request)
        .await
}
#[tokio::test]
async fn applied_observations_still_match_the_selected_digest() {
    let mut issues = Vec::new();
    for phase in ["before-reservation", "after-reservation", "consistent"] {
        let s = baseline().await;
        let f = &s.f;
        let mut candidate = f.selection.candidate.clone();
        if phase != "consistent" {
            candidate.binding.target.reference = Some("other-target".into());
        }
        let expected = f.request.candidate_digest.clone();
        let actual = candidate.binding.digest().unwrap();
        assert_eq!(actual == expected, phase == "consistent");
        let old = one(
            &f.admin,
            "SELECT to_jsonb(fact_id) FROM awr_team.delivery_fact_heads WHERE work_id='a'",
        )
        .await;
        let earlier = if phase == "after-reservation" {
            Some(reserve_case(f).await.unwrap())
        } else {
            None
        };
        if phase != "consistent" {
            assert_eq!(f.admin.execute("UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE work_id='a' AND binding_digest=$2",&[&json!(candidate),&expected]).await.unwrap(),1);
        }
        let reserved = match earlier {
            Some(v) => Ok(v),
            None => reserve_case(f).await,
        };
        let Ok(v) = reserved else {
            eprintln!("observation {phase} reservation={}", result(&reserved));
            assert_ne!(phase, "consistent");
            continue;
        };
        let verification = VerificationRun {
            binding: candidate.binding.clone(),
            run_id: "second-inspection".into(),
            check: "report".into(),
            outcome: VerificationOutcome::Passed,
            result_artifact: Some(candidate.manifest.entries[0].clone()),
            provenance: FactProvenance {
                source: FactSource::AdapterObservation,
                reference: "fixture://package-second".into(),
                observed_at_unix_ms: None,
                recorded_at_unix_ms: 1,
            },
        };
        let input = IngestDeliveryFacts {
            request_id: "apply-observation".into(),
            read_set: f.set.clone(),
            connector_id: f.request.connector_id.clone(),
            inspection_id: id(&v["data"]["inspection_id"]),
            event_id: "package-second".into(),
            records: vec![DeliveryEnvelope {
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                record: DeliveryRecord::Verification(verification),
            }],
        };
        let ingested = f.store.ingest_facts(TENANT, PROJECT, WORKER, input).await;
        let new = one(
            &f.admin,
            "SELECT to_jsonb(fact_id) FROM awr_team.delivery_fact_heads WHERE work_id='a'",
        )
        .await;
        let receipt = ingested
            .as_ref()
            .ok()
            .map(|out| &out["data"]["observation_receipt"]);
        let applied = receipt.is_some_and(|r| r["state"] == "applied");
        let matches = receipt.is_some_and(|r| r["candidate_digest"] == actual);
        eprintln!(
            "observation {phase} body_matches_selection={} reservation=ok ingest={} applied={applied} receipt_matches_body={matches} head_changed={}",
            actual == expected,
            result(&ingested),
            old != new
        );
        if phase == "consistent" {
            assert!(applied && matches && old != new);
        } else if applied || old != new {
            issues.push(phase);
        }
    }
    assert!(
        issues.is_empty(),
        "observations under a different candidate digest updated the head: {issues:?}"
    );
}
#[tokio::test]
async fn same_binding_with_a_changed_manifest() {
    let (s, key) = integrated().await;
    let f = &s.f;
    let header = prepare(&f.reads, SUPERVISOR, "a").await;
    let mut candidate = f.selection.candidate.clone();
    candidate.manifest.entries[0].locator = "git-path:src/api/another.json".to_owned();
    assert_ne!(
        candidate.manifest.digest().unwrap(),
        candidate.binding.manifest_digest
    );
    assert!(
        DeliveryRecord::Candidate(candidate.clone())
            .validate()
            .is_err()
    );
    assert_eq!(
        candidate.binding.digest().unwrap(),
        f.request.candidate_digest
    );
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE work_id='a'",
                &[&json!(candidate)]
            )
            .await
            .unwrap(),
        1
    );
    let mut issues = Vec::new();
    for op in VIEWS {
        let v = read(f, op, &key).await;
        let flags = v.as_ref().ok().map(visible);
        eprintln!(
            "manifest {op} result={} [candidate,integration,run,closable]={flags:?} inbox={:?}",
            result(&v),
            v.as_ref().ok().map(inbox_work)
        );
        if flags.is_some_and(|x| x[0] || x[1] || x[3]) {
            issues.push(op);
        }
    }
    let j = schedule(f).await;
    let ready = admission(f, "changed-manifest").await;
    let end = finalize(f, &header, "finish-manifest").await;
    eprintln!(
        "manifest schedule={} prepare={} finalize={} completions={}",
        result(&j),
        result(&ready),
        result(&end),
        completions(f).await
    );
    if end.is_ok() || ready.is_ok() {
        issues.push("write");
    }
    assert!(
        issues.is_empty(),
        "changed manifest with original binding retained current credit: {issues:?}"
    );
}
