//! Round 26. Each case uses the local PostgreSQL test fixture and public store operations.
//! Changes to retained values are confined to the database owned by this test process.
#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/scoped_runner.rs"]
mod runner;

use acceptance::SourceFixture;
use awr_team::{SourceActivationPlan, WorkContract, delivery::*, request_hash};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query};
use integration_fixture::{CONTENT, Fixture, INPUT, SUPERVISOR, WORKER, setup_content_integration};
use serde_json::{Value as J, json};
use tokio_postgres::{Client, types::ToSql};

fn string(v: &J) -> String {
    v.as_str().unwrap().to_owned()
}
fn describe<T>(out: &PgResult<T>) -> String {
    match out {
        Ok(_) => "accepted".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn value(db: &Client, sql: &str, args: &[&(dyn ToSql + Sync)]) -> J {
    db.query_one(sql, args)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        .get(0)
}
async fn change(db: &Client, sql: &str, args: &[&(dyn ToSql + Sync)]) {
    assert_eq!(db.execute(sql, args).await.unwrap(), 1, "{sql}");
}
async fn snapshot(db: &Client) -> J {
    value(
        db,
        "SELECT jsonb_build_object('rev',project_revision,'source',active_snapshot_id,
        'events',(SELECT count(*) FROM awr_team.events),
        'requests',(SELECT count(*) FROM awr_team.delivery_sync_requests),
        'facts',(SELECT count(*) FROM awr_team.delivery_facts),
        'notices',(SELECT count(*) FROM awr_team.delivery_notifications),
        'completed',(SELECT count(*) FROM awr_team.completion_receipts),
        'receipts',(SELECT count(*) FROM awr_team.execution_receipts))
        FROM awr_team.projects WHERE id=$1 AND tenant_id=$2",
        &[&PROJECT, &TENANT],
    )
    .await
}
async fn outcome(f: &Fixture, who: &str, id: &str) -> PgResult<J> {
    let mut q = query("delivery.neutral.outcome");
    q.request_id = Some(id.into());
    q.work_id = Some("a".into());
    f.reads
        .query(TENANT, PROJECT, who, q)
        .await
        .map(|v| v["data"].clone())
}
async fn request_result(f: &Fixture, key: &str) -> J {
    value(
        &f.admin,
        "SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id=$1",
        &[&key],
    )
    .await
}
async fn put_result(f: &Fixture, key: &str, result: &J) {
    change(
        &f.admin,
        "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1",
        &[&key, result],
    )
    .await;
}
#[tokio::test]
async fn outcome_and_exact_command_check_identity_and_types() {
    let f = setup_content_integration().await;
    let key = &f.selection.request_id;
    let original = request_result(&f, key).await;
    let before = snapshot(&f.admin).await;
    assert_eq!(outcome(&f, A, key).await.unwrap()["receipt"], original);
    assert_eq!(
        outcome(&f, A, "unsaved").await.unwrap()["outcome"],
        "unknown"
    );
    let mut gaps = vec![];
    for (field, new) in [
        ("request_id", Some(json!("other"))),
        ("request_id", Some(json!(true))),
        ("request_id", None),
        ("replayed", Some(json!("false"))),
        ("op", Some(json!(42))),
        ("op", None),
        ("op", Some(json!("delivery.facts.ingest"))),
        ("work_id", Some(json!(12))),
        ("work_id", Some(json!("c"))),
        ("work_id", None),
    ] {
        let mut modified = original.clone();
        match &new {
            Some(v) => modified[field] = v.clone(),
            None => {
                modified.as_object_mut().unwrap().remove(field);
            }
        }
        assert_ne!(modified, original);
        put_result(&f, key, &modified).await;
        let read = outcome(&f, A, key).await;
        let retry = f
            .store
            .select_candidate(TENANT, PROJECT, A, f.selection.clone())
            .await;
        println!(
            "field={field} stored={new:?} outcome={} exact={} committed={} replayed={}",
            describe(&read),
            describe(&retry),
            read.as_ref().is_ok_and(|v| v["outcome"] == "committed"),
            retry.as_ref().is_ok_and(|v| v["replayed"] == true)
        );
        if field != "op" {
            if field == "work_id" && new == Some(json!("c")) {
                assert!(matches!(read, Err(PgError::Forbidden)));
            } else {
                assert!(matches!(read, Err(PgError::SourceDivergence)));
            }
        }
        if field != "work_id" {
            assert!(matches!(retry, Err(PgError::SourceDivergence)));
        }
        if read.is_ok() || retry.is_ok() {
            gaps.push((field, new));
        }
        assert_eq!(before, snapshot(&f.admin).await);
    }
    put_result(&f, key, &original).await;
    assert_eq!(
        f.store
            .select_candidate(TENANT, PROJECT, A, f.selection.clone())
            .await
            .unwrap()["replayed"],
        true
    );
    assert_eq!(before, snapshot(&f.admin).await);
    assert!(
        gaps.is_empty(),
        "inconsistent stored identities returned to a caller: {gaps:?}"
    );
}

fn verification(f: &Fixture, id: &str) -> DeliveryRecord {
    DeliveryRecord::Verification(VerificationRun {
        binding: f.selection.candidate.binding.clone(),
        run_id: id.into(),
        check: "report".into(),
        result_artifact: Some(f.selection.candidate.manifest.entries[0].clone()),
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://report/{id}"),
            observed_at_unix_ms: None,
            recorded_at_unix_ms: 9,
        },
        outcome: VerificationOutcome::Passed,
    })
}
struct Batch {
    req: IngestDeliveryFacts,
    original: J,
    event: J,
    eid: String,
}
impl Batch {
    async fn new(f: &Fixture, records: Vec<DeliveryRecord>) -> Self {
        let reservation = ReserveDeliveryInspection {
            request_id: "sample-reserve".into(),
            connector_id: "git".into(),
            connector_version: "1".into(),
            candidate_digest: f.request.candidate_digest.clone(),
            read_set: f.set.clone(),
            lease_seconds: 180,
        };
        let inspection = f
            .store
            .reserve_inspection(TENANT, PROJECT, WORKER, reservation)
            .await
            .unwrap();
        let req = IngestDeliveryFacts {
            request_id: "26007".into(),
            read_set: f.set.clone(),
            connector_id: "git".into(),
            inspection_id: string(&inspection["data"]["inspection_id"]),
            event_id: "1026".into(),
            records: records
                .into_iter()
                .map(|record| DeliveryEnvelope {
                    protocol: DELIVERY_PROTOCOL.into(),
                    protocol_version: DELIVERY_PROTOCOL_VERSION,
                    record,
                })
                .collect(),
        };
        let original = f
            .store
            .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
            .await
            .unwrap();
        let obs = &original["data"]["observation_receipt"];
        let row=f.admin.query_one("SELECT id,payload_json FROM awr_team.events WHERE event_type='delivery.facts.ingest'
             AND payload_json#>>'{observation_receipt,receipt_id}'=$1",&[&string(&obs["receipt_id"])]).await.unwrap();
        let event: J = row.get(1);
        assert_eq!(event["observation_receipt"], *obs);
        assert_eq!(
            value(
                &f.admin,
                "SELECT receipt_json FROM awr_team.delivery_inbox WHERE id=$1",
                &[&string(&obs["receipt_id"])]
            )
            .await,
            *obs
        );
        Self {
            req,
            original,
            event,
            eid: row.get(0),
        }
    }
    fn receipt(&self) -> &J {
        &self.event["observation_receipt"]
    }
    async fn replace(&self, f: &Fixture, journal: bool, data: &J) {
        if journal {
            put_result(f, &self.req.request_id, data).await;
        } else {
            change(
                &f.admin,
                "UPDATE awr_team.events SET payload_json=$2 WHERE id=$1",
                &[&self.eid, data],
            )
            .await;
        }
    }
    async fn reread(&self, f: &Fixture, suffix: &str) -> PgResult<J> {
        let mut req = self.req.clone();
        req.request_id = format!("repeat-{suffix}");
        f.store.ingest_facts(TENANT, PROJECT, WORKER, req).await
    }
    async fn current(&self, f: &Fixture) -> bool {
        let got = f.store.inspect(TENANT, PROJECT, SUPERVISOR, "a").await;
        match got {
            Ok(info) => info["facts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["fact_id"] == self.receipt()["fact_ids"][0] && v["current"] == true),
            Err(PgError::SourceDivergence) => false,
            Err(e) => panic!("{e:?}"),
        }
    }
    async fn reject(&self, f: &Fixture, label: &str) {
        let before = snapshot(&f.admin).await;
        let r = self.reread(f, label).await;
        let visible = self.current(f).await;
        println!("{label} retry={} current={visible}", describe(&r));
        assert!(matches!(r, Err(PgError::SourceDivergence)));
        assert!(!visible);
        assert_eq!(snapshot(&f.admin).await, before);
    }
    async fn control(&self, f: &Fixture, label: &str) {
        let got = self.reread(f, label).await.unwrap();
        assert_eq!(got["data"]["event_replayed"], true);
        assert_eq!(got["data"]["observation_receipt"], *self.receipt());
        assert!(self.current(f).await);
        println!("{label} event_replayed=true current=true");
    }
}
#[tokio::test]
async fn original_observation_parity_for_both_copies() {
    let f = setup_content_integration().await;
    let b = Batch::new(&f, vec![verification(&f, "original")]).await;
    b.control(&f, "before").await;
    for journal in [true, false] {
        let base = if journal { &b.original } else { &b.event };
        for field in [
            "receipt_id",
            "fact_ids",
            "connector_id",
            "event_id",
            "input_digest",
            "inspection_id",
            "candidate_digest",
            "selection_version",
            "source_snapshot_id",
            "state",
            "fact_source",
            "notification_id",
            "acceptance_ready",
            "source_synchronized",
        ] {
            let mut copy = base.clone();
            let receipt = if journal {
                &mut copy["data"]["observation_receipt"]
            } else {
                &mut copy["observation_receipt"]
            };
            assert!(receipt.get(field).is_some());
            receipt[field] = match field {
                "fact_ids" => json!(["replaced"]),
                "event_id" => json!(1026),
                "selection_version" => {
                    json!(receipt[field].as_str().unwrap().parse::<i64>().unwrap())
                }
                "acceptance_ready" | "source_synchronized" => json!("false"),
                _ => json!("unrelated"),
            };
            assert_ne!(&copy, base);
            b.replace(&f, journal, &copy).await;
            b.reject(&f, &format!("journal-{journal}-{field}")).await;
            b.replace(&f, journal, base).await;
        }
    }
    for field in ["request_id", "work_id", "workstream_id"] {
        let mut record = b.original.clone();
        record[field] = json!("different");
        b.replace(&f, true, &record).await;
        b.reject(&f, &format!("outer-{field}")).await;
        b.replace(&f, true, &b.original).await;
    }
    change(
        &f.admin,
        "UPDATE awr_team.events SET workstream_id=$1 WHERE id=$2",
        &[&awr_core::Id::from(2).to_string(), &b.eid],
    )
    .await;
    b.reject(&f, "event-other-stream").await;
    change(
        &f.admin,
        "UPDATE awr_team.events SET workstream_id=$1 WHERE id=$2",
        &[&string(&b.original["workstream_id"]), &b.eid],
    )
    .await;
    b.control(&f, "after").await;
}

#[tokio::test]
async fn missing_original_string_fields_return_a_consistency_error() {
    let f = setup_content_integration().await;
    let b = Batch::new(&f, vec![verification(&f, "absence")]).await;
    let mut unexpected = vec![];
    for journal in [true, false] {
        let base = if journal { &b.original } else { &b.event };
        let mut copy = base.clone();
        let receipt = if journal {
            &mut copy["data"]["observation_receipt"]
        } else {
            &mut copy["observation_receipt"]
        };
        assert!(
            receipt
                .as_object_mut()
                .unwrap()
                .remove("candidate_digest")
                .is_some()
        );
        b.replace(&f, journal, &copy).await;
        let before = snapshot(&f.admin).await;
        let mut req = b.req.clone();
        req.request_id = format!("absent-{journal}");
        let store = DeliverySyncStore::from_config(f.config.clone());
        let result =
            tokio::spawn(async move { store.ingest_facts(TENANT, PROJECT, WORKER, req).await })
                .await;
        let label = match result {
            Ok(Err(PgError::SourceDivergence)) => "SourceDivergence",
            Err(e) if e.is_panic() => "panic",
            other => panic!("unexpected result {other:?}"),
        };
        println!("journal={journal} missing=candidate_digest event_retry={label}");
        if label != "SourceDivergence" {
            unexpected.push((journal, label));
        }
        assert_eq!(before, snapshot(&f.admin).await);
        b.replace(&f, journal, base).await;
    }
    b.control(&f, "restored-absence").await;
    assert!(
        unexpected.is_empty(),
        "missing string field handling: {unexpected:?}"
    );
}
#[tokio::test]
async fn numeric_request_identity_has_the_same_meaning_for_all_readers() {
    let f = setup_content_integration().await;
    let b = Batch::new(&f, vec![verification(&f, "typed")]).await;
    assert_eq!(b.original["request_id"], "26007");
    b.control(&f, "typed-before").await;
    let mut journal = b.original.clone();
    journal["request_id"] = json!(26007);
    b.replace(&f, true, &journal).await;
    let before = snapshot(&f.admin).await;
    let read = outcome(&f, WORKER, &b.req.request_id).await;
    let exact = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, b.req.clone())
        .await;
    let visible = b.current(&f).await;
    let event = b.reread(&f, "typed-retry").await;
    let after = snapshot(&f.admin).await;
    println!(
        "request_id string to number: outcome={} exact={} current={visible} event_retry={} before={before} after={after}",
        describe(&read),
        describe(&exact),
        describe(&event)
    );
    assert!(matches!(read, Err(PgError::SourceDivergence)));
    assert!(matches!(exact, Err(PgError::SourceDivergence)));
    b.replace(&f, true, &b.original).await;
    b.control(&f, "typed-after").await;
    assert!(!visible && matches!(event, Err(PgError::SourceDivergence)) && before == after);
}
#[tokio::test]
async fn mixed_batch_decoding_slot_and_proof_limits() {
    let f = setup_content_integration().await;
    let iid = string(&f.prepared().await["integration_id"]);
    let lease = f.leased(&iid).await;
    let dispatch = f.dispatched(&iid, &string(&lease["lease_id"])).await;
    assert!(dispatch.permit.is_some());
    let mut records = vec![verification(&f, "mixed")];
    records.extend(f.rewritten_records(&iid));
    let b = Batch::new(&f, records).await;
    let db = &f.admin;
    let id = string(&b.receipt()["fact_ids"][2]);
    let proof = value(
        db,
        "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
        &[&id],
    )
    .await;
    let clean_slot = string(
        &value(
            db,
            "SELECT to_jsonb(slot) FROM awr_team.delivery_facts WHERE id=$1",
            &[&id],
        )
        .await,
    );
    b.control(&f, "listed").await;
    for i in 1..=32 {
        let mut extra = proof.clone();
        let reference = format!("fixture://another-run/{i}");
        extra["record"]["data"]["observation_reference"] = json!(reference);
        serde_json::from_value::<DeliveryEnvelope>(extra.clone())
            .unwrap()
            .validate()
            .unwrap();
        let key = request_hash(&json!(["integration_content_proof", reference])).unwrap();
        change(db,"INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json)
          VALUES($1,$2,$3,$4,$5,$6)",&[&TENANT,&PROJECT,&format!("supplement-{i}"),&string(&b.receipt()["receipt_id"]),&key,&extra]).await;
        if i == 30 {
            b.control(&f, "total-31").await;
        }
        if i == 31 {
            b.control(&f, "total-32").await;
            change(
                db,
                "UPDATE awr_team.delivery_facts SET envelope_json='{}' WHERE id=$1",
                &[&id],
            )
            .await;
            b.reject(&f, "undecodable-listed-proof").await;
            change(
                db,
                "UPDATE awr_team.delivery_facts SET envelope_json=$2,slot=$3 WHERE id=$1",
                &[&id, &proof, &"9".repeat(64)],
            )
            .await;
            b.reject(&f, "mistyped-slot").await;
            change(
                db,
                "UPDATE awr_team.delivery_facts SET slot=$2 WHERE id=$1",
                &[&id, &clean_slot],
            )
            .await;
            b.control(&f, "restored-limit").await;
        }
    }
    b.reject(&f, "total-33").await;
    change(
        db,
        "DELETE FROM awr_team.delivery_facts WHERE id='supplement-32'",
        &[],
    )
    .await;
    b.control(&f, "boundary-restored").await;
}

use fixture::setup;
use serde_json::Value;
async fn perform(
    s: &WorkstreamReadStore,
    actor: &str,
    tag: &str,
    op: &str,
    mut args: J,
) -> PgResult<J> {
    let context = prepare(s, actor, "a").await;
    args["session_id"] = json!(if actor == A {
        "session-a"
    } else {
        "session-supervisor"
    });
    args["expected_session_version"] = json!("1");
    if matches!(
        op,
        "claim.acquire" | "execution.prepare" | "execution.start" | "execution.reconcile"
    ) {
        args["expected_work_version"] = context["data"]["runtime"]["work_version"].clone();
    }
    s.commands()
        .execute(TENANT, PROJECT, actor, command(&context, tag, op, args))
        .await
        .map(|v| v["receipt"]["data"].clone())
}
struct Receipt {
    id: String,
    kind: String,
    body: J,
}
impl Receipt {
    async fn from_id(db: &Client, id: String) -> Self {
        let row=db.query_one("SELECT receipt_kind,payload_json,digest FROM awr_team.execution_receipts WHERE id=$1",&[&id]).await.unwrap();
        let body: J = row.get(1);
        assert_eq!(request_hash(&body).unwrap(), row.get::<_, String>(2));
        Self {
            id,
            kind: row.get(0),
            body,
        }
    }
    async fn put(&self, db: &Client, body: &J) {
        change(db,"UPDATE awr_team.execution_receipts SET payload_json=$2,digest=$3,receipt_kind=$4 WHERE id=$1",
            &[&self.id,body,&request_hash(body).unwrap(),&self.kind]).await;
    }
    async fn set(&self, db: &Client, k: &str, v: J) {
        let mut next = self.body.clone();
        if k.starts_with('/') {
            *next.pointer_mut(k).unwrap() = v;
        } else {
            next[k] = v;
        }
        assert_ne!(next, self.body, "{k}");
        self.put(db, &next).await;
    }
    async fn restore(&self, db: &Client) {
        self.put(db, &self.body).await;
    }
    async fn duplicate(&self, db: &Client, kind: &str, version: &str) {
        let mut copy = self.body.clone();
        copy["execution_version"] = json!(version);
        change(db,"INSERT INTO awr_team.execution_receipts(tenant_id,project_id,id,execution_id,reporter_actor_id,receipt_kind,digest,payload_json)
            SELECT tenant_id,project_id,'additional-receipt',execution_id,reporter_actor_id,$2,$3,$4
            FROM awr_team.execution_receipts WHERE id=$1",&[&self.id,&kind,&request_hash(&copy).unwrap(),&copy]).await;
    }
}
async fn remove_duplicate(db: &Client) {
    change(
        db,
        "DELETE FROM awr_team.execution_receipts WHERE id='additional-receipt'",
        &[],
    )
    .await;
}
async fn history(db: &Client, execution: &str) -> Vec<Receipt> {
    let ids=db.query("SELECT id FROM awr_team.execution_receipts WHERE execution_id=$1 ORDER BY (payload_json->>'execution_version')::bigint",&[&execution]).await.unwrap();
    let mut list = vec![];
    for row in ids {
        list.push(Receipt::from_id(db, row.get(0)).await);
    }
    list
}
fn link_args(e: &J) -> J {
    json!({"execution_id":e["execution_id"],"expected_execution_version":e["execution_version"]})
}
async fn available(s: &WorkstreamReadStore, run: &J) -> bool {
    let mut q = query("execution.inspect");
    q.work_id = Some("a".into());
    q.execution_id = Some(string(&run["execution_id"]));
    s.query(TENANT, PROJECT, A, q).await.unwrap()["data"]["controlled_confirmation_available"]
        .as_bool()
        .unwrap()
}
async fn controlled(case: &str) -> (bool, bool) {
    let (_guard, db, _, s) = setup().await;
    runner::trust(&db).await;
    let initial = runner::request(&s, runner::writes()).await;
    let input = initial.plan.digest().unwrap();
    let mut step = s
        .commands()
        .execute(TENANT, PROJECT, A, initial.command)
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let mut trail = vec![];
    for n in 0..5 {
        let mut args = link_args(&step);
        args["outcome"] = json!("unknown");
        args["note"] = json!(format!("Observation {n}"));
        args["observed_paths"] = if case == "reported-outside" && n == 2 {
            json!(["src/other/result.txt"])
        } else {
            json!(["src/api/result.txt"])
        };
        let report = perform(&s, A, &format!("observation-{n}"), "execution.report", args)
            .await
            .unwrap();
        let receipt = Receipt::from_id(&db, string(&report["receipt_id"])).await;
        if n == 0 {
            assert_eq!(receipt.kind, "caller_asserted");
            assert!(receipt.body.get("reviewed_receipt_id").is_none());
        } else {
            assert_eq!(receipt.kind, "caller_observation");
            assert_eq!(receipt.body["reviewed_receipt_id"], step["receipt_id"]);
        }
        assert_eq!(receipt.body["execution_version"], (n + 2).to_string());
        trail.push(receipt);
        step = report;
    }
    assert_eq!(available(&s, &step).await, case != "reported-outside");
    let middle = &trail[2];
    match case {
        "matrix" => {
            for (key, v) in [
                ("client_id", json!("another")),
                ("coordinator_epoch", json!("other-epoch")),
                ("session_id", json!("other-session")),
                ("contract_hash", json!("0".repeat(64))),
                ("workstream_id", json!(awr_core::Id::from(2))),
                ("ownership_version", json!("01")),
                ("execution_version", json!("2")),
                ("execution_version", json!("04")),
                ("execution_version", json!(4)),
                ("scope_violation", json!(true)),
                ("reviewed_receipt_id", json!(trail[0].id)),
                ("reviewed_receipt_id", json!(middle.id)),
                ("reviewed_receipt_id", json!("absent")),
            ] {
                middle.set(&db, key, v.clone()).await;
                let flag = available(&s, &step).await;
                println!("controlled middle {key}={v} available={flag}");
                assert!(!flag);
                middle.restore(&db).await;
            }
            trail[0]
                .set(&db, "reviewed_receipt_id", json!(middle.id))
                .await;
            assert!(!available(&s, &step).await);
            trail[0].restore(&db).await;
            change(
                &db,
                "UPDATE awr_team.execution_receipts SET digest=$2 WHERE id=$1",
                &[&middle.id, &"8".repeat(64)],
            )
            .await;
            assert!(!available(&s, &step).await);
            middle.restore(&db).await;
            change(
                &db,
                "UPDATE awr_team.execution_receipts SET reporter_actor_id='reviewer' WHERE id=$1",
                &[&middle.id],
            )
            .await;
            assert!(!available(&s, &step).await);
            change(
                &db,
                "UPDATE awr_team.execution_receipts SET reporter_actor_id='agent' WHERE id=$1",
                &[&middle.id],
            )
            .await;
            for other in ["caller_asserted", "trusted_executor", "reconcile"] {
                change(
                    &db,
                    "UPDATE awr_team.execution_receipts SET receipt_kind=$2 WHERE id=$1",
                    &[&middle.id, &other],
                )
                .await;
                assert!(!available(&s, &step).await);
                middle.restore(&db).await;
            }
        }
        "reported-outside" => assert_eq!(middle.body["scope_violation"], true),
        "extra" => middle.duplicate(&db, "caller_observation", "3").await,
        "missing" => {
            middle
                .set(&db, "reviewed_receipt_id", json!("not-stored"))
                .await
        }
        "mixed" => {
            change(
                &db,
                "UPDATE awr_team.execution_receipts SET receipt_kind='reconcile' WHERE id=$1",
                &[&middle.id],
            )
            .await
        }
        "outside" => {
            middle
                .set(&db, "observed_paths", json!(["src/other/result.txt"]))
                .await
        }
        "settled" => middle.set(&db, "effects_settled", json!(true)).await,
        _ => unreachable!(),
    }
    let preview = available(&s, &step).await;
    let mut args = link_args(&step);
    args["reviewed_receipt_id"] = step["receipt_id"].clone();
    args["facts"] = json!({"input_digest":input,"output_digest":"5".repeat(64),"environment_digest":"6".repeat(64),
       "outcome":"succeeded","executor_stopped":true,"observed_paths":["src/api/result.txt"],"note":"Observed the completed write."});
    let applied = perform(&s, A, "attest-after-observation", "execution.attest", args).await;
    let blocked = value(
        &db,
        "SELECT to_jsonb(recovery_blocked) FROM awr_team.work_runtime WHERE work_id='a'",
        &[],
    )
    .await;
    let cleared = applied
        .as_ref()
        .is_ok_and(|x| x["controlled_recovery_cleared"] == true);
    println!(
        "controlled {case} reports=5 preview={preview} attest={} cleared={cleared} blocked={blocked}",
        describe(&applied)
    );
    assert_eq!(blocked, !cleared);
    (preview, cleared)
}
#[tokio::test]
async fn controlled_confirmation_tracks_the_connected_history() {
    assert_eq!(controlled("matrix").await, (true, true));
    for variant in ["extra", "missing", "mixed", "reported-outside"] {
        assert_eq!(controlled(variant).await, (false, false), "{variant}");
    }
}
#[tokio::test]
async fn controlled_confirmation_checks_the_observed_scope() {
    assert_eq!(controlled("outside").await, (false, false));
}
#[tokio::test]
async fn controlled_confirmation_requires_an_unsettled_observation() {
    assert_eq!(controlled("settled").await, (false, false));
}

fn claim_args(f: &Fixture) -> J {
    let c = &f.selection;
    json!({"claim_id":c.claim_id,"expected_fence":c.fence,"expected_lease_version":c.lease_version})
}
async fn allow_operator(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
       UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE actor_id='supervisor';
       UPDATE awr_team.project_memberships SET business_roles=NULL,role='admin' WHERE actor_id='supervisor'").await.unwrap();
}
fn artifact(f: &Fixture) -> &str {
    &f.selection.candidate.manifest.entries[0].sha256
}
async fn initial(f: &Fixture) -> J {
    value(&f.admin,"SELECT jsonb_build_object('execution_id',e.id,'execution_version',e.execution_version::text,'receipt_id',r.id)
        FROM awr_team.execution_receipts r JOIN awr_team.executions e ON e.id=r.execution_id WHERE e.work_id='a'",&[]).await
}
async fn begin(f: &Fixture) -> J {
    let mut preparation = claim_args(f);
    preparation["declared_scope"] = json!(["src/api"]);
    preparation["input_digest"] = json!(INPUT);
    let run = perform(&f.reads, A, "allocate", "execution.prepare", preparation)
        .await
        .unwrap();
    let mut start = link_args(&run);
    start
        .as_object_mut()
        .unwrap()
        .extend(claim_args(f).as_object().unwrap().clone());
    start["execution_mode"] = json!("caller_managed");
    perform(&f.reads, A, "begin", "execution.start", start)
        .await
        .unwrap()
}
async fn observe(f: &Fixture, last: &J, key: &str, stopped: bool) -> J {
    let mut declaration = claim_args(f);
    declaration["executor_stopped"] = json!(stopped);
    declaration["no_external_effects"] = json!(true);
    declaration["workspace_id"] = json!("synthetic-workspace-a");
    declaration["input_digest"] = json!(INPUT);
    declaration["environment_digest"] = json!("c".repeat(64));
    let mut args = link_args(last);
    args["workspace_settlement"] = declaration;
    args["observed_paths"] = json!(["src/api/result.json"]);
    args["note"] = json!(format!("Read result for {key}"));
    args["outcome"] = json!("succeeded");
    args["output_digest"] = json!(artifact(f));
    let v = perform(&f.reads, A, key, "execution.report", args)
        .await
        .unwrap();
    assert_eq!(
        v["effects_settled"],
        stopped && last["state"] != "unknown" && last["receipt_id"].is_null()
    );
    v
}
async fn review_effects(f: &Fixture, last: &J, key: &str, stopped: bool) -> J {
    let mut args = link_args(last);
    args["reviewed_receipt_id"] = last["receipt_id"].clone();
    args["clear_recovery_block"] = json!(stopped);
    args["facts"] = json!({"executor_stopped":stopped,"note":"Compared the output with the admitted work.",
        "outcome":"succeeded","input_digest":INPUT,"environment_digest":"c".repeat(64),
        "output_digest":artifact(f),"observed_paths":["src/api/result.json"]});
    let result = perform(&f.reads, SUPERVISOR, key, "execution.reconcile", args)
        .await
        .unwrap();
    assert_eq!(result["effects_settled"], stopped);
    result
}
async fn observed_run(f: &Fixture, interleaved: bool) -> (String, Vec<Receipt>) {
    allow_operator(f).await;
    let mut step = begin(f).await;
    for n in 0..4 {
        step = observe(f, &step, &format!("report-{n}"), n == 3).await;
        assert_eq!(step["state"], "unknown");
        if n == 1 && interleaved {
            step = review_effects(f, &step, "intermediate", false).await;
        }
    }
    step = review_effects(f, &step, "review-result", true).await;
    let id = string(&step["execution_id"]);
    let receipts = history(&f.admin, &id).await;
    assert_eq!(receipts.len(), if interleaved { 6 } else { 5 });
    assert_eq!(receipts[0].kind, "caller_asserted");
    assert!(receipts[0].body.get("reviewed_receipt_id").is_none());
    for pair in receipts.windows(2) {
        assert_eq!(pair[1].body["reviewed_receipt_id"], pair[0].id);
    }
    println!(
        "writer chain={:?}",
        receipts
            .iter()
            .map(|r| (&r.kind, &r.body["execution_version"]))
            .collect::<Vec<_>>()
    );
    (id, receipts)
}
async fn approve_new_run(f: &mut Fixture, id: &str) {
    let args = json!({"execution_id":id,"input_digest":INPUT,"artifact_text":CONTENT,"dirty_tree":false,
        "payload":{"delivery_candidate_digest":f.request.candidate_digest,"passed":true,"output_digest":artifact(f)}});
    f.evidence = perform(&f.reads, A, "record-output", "evidence.submit", args)
        .await
        .unwrap();
    let round = perform(
        &f.reads,
        A,
        "request-review",
        "review.open",
        json!({"evidence_id":f.evidence["evidence_id"]}),
    )
    .await
    .unwrap();
    f.request.evidence_id = string(&f.evidence["evidence_id"]);
    f.request.review_round_id = string(&round["round_id"]);
    f.request.review_decision_id.clear();
    f.approve_source_review_with_key("second-decision").await;
    f.check("second-verification", VerificationOutcome::Passed)
        .await;
}
async fn expect_refusal(x: &SourceFixture, label: &str) {
    let before = snapshot(&x.f.admin).await;
    let got = x.try_finalize(label).await;
    let after = snapshot(&x.f.admin).await;
    println!(
        "finalize {label}={} completed={} rows={}=>{}",
        describe(&got),
        got.as_ref()
            .is_ok_and(|v| v["receipt"]["data"]["task_complete"] == true),
        before["completed"],
        after["completed"]
    );
    assert!(
        matches!(got, Err(PgError::EvidenceInvalid)),
        "{label}: {}",
        describe(&got)
    );
    assert_eq!(before, snapshot(&x.f.admin).await);
    x.assert_no_completion().await;
}
async fn expect_completion(x: &SourceFixture) {
    let good = x.try_finalize("restored-completion").await.unwrap();
    assert_eq!(good["receipt"]["data"]["task_complete"], true);
    let after = snapshot(&x.f.admin).await;
    assert_eq!(after["completed"], 1);
    println!(
        "restored completion rows={} task_complete=true",
        after["completed"]
    );
}
async fn path_history(db: &Client, id: &str, records: &[Receipt], paths: &J) {
    for r in records {
        let mut v = r.body.clone();
        v["observed_paths"] = paths.clone();
        r.put(db, &v).await;
    }
    change(
        db,
        "UPDATE awr_team.executions SET observed_paths_json=$2 WHERE id=$1",
        &[&id, paths],
    )
    .await;
}
async fn narrow_claim(f: &Fixture) -> String {
    let id=string(&value(&f.admin,"SELECT to_jsonb(id) FROM awr_team.events WHERE work_id='a' AND payload_json->>'claim_id'=$1 ORDER BY project_revision LIMIT 1",&[&f.selection.claim_id]).await);
    let intent = json!({"channel_id":"local","declared_scope":["src/api/narrow"]});
    change(&f.admin,"UPDATE awr_team.events SET payload_json=jsonb_set(payload_json,'{parallel_intent}',$2) WHERE id=$1",&[&id,&intent]).await;
    id
}
async fn restore_claim(f: &Fixture, id: &str, previous: &J) {
    change(
        &f.admin,
        "UPDATE awr_team.events SET payload_json=$2 WHERE id=$1",
        &[&id, previous],
    )
    .await;
}
async fn claim_event(f: &Fixture) -> J {
    value(&f.admin,"SELECT payload_json FROM awr_team.events WHERE work_id='a' AND payload_json->>'claim_id'=$1 ORDER BY project_revision LIMIT 1",&[&f.selection.claim_id]).await
}
#[tokio::test]
async fn completion_checks_mixed_chain_membership_declarations_and_scope() {
    let mut x = SourceFixture::new(false).await;
    let (id, rows) = observed_run(&x.f, true).await;
    approve_new_run(&mut x.f, &id).await;
    x.f.integrate().await;
    let db = &x.f.admin;
    let mid = &rows[3];
    assert_eq!(mid.kind, "caller_observation");
    let cases = [
        ("outcome", json!("unknown")),
        ("output_digest", json!("2".repeat(64))),
        ("observed_paths", json!(["src/api/other"])),
        ("session_id", json!("another")),
        ("client_id", json!("other")),
        ("contract_hash", json!("1".repeat(64))),
        ("workstream_id", json!(awr_core::Id::from(2))),
        ("ownership_version", json!("2")),
        ("coordinator_epoch", json!("other")),
        ("execution_version", json!("05")),
        ("scope_violation", json!(true)),
        ("effects_settled", json!(true)),
        ("artifact_verified", json!(true)),
        ("session_version", json!("1")),
        ("lease_observation", J::Null),
        ("/workspace_settlement/expected_lease_version", json!("900")),
        ("/workspace_settlement/claim_id", json!("another")),
        ("reviewed_receipt_id", json!(rows[0].id)),
        ("reviewed_receipt_id", json!(mid.id)),
    ];
    for (n, (k, v)) in cases.into_iter().enumerate() {
        println!("observation field={k}");
        mid.set(db, k, v).await;
        expect_refusal(&x, &format!("invalid-observation-{n}")).await;
        mid.restore(db).await;
    }
    rows[0]
        .set(
            db,
            "/workspace_settlement/expected_lease_version",
            json!("999"),
        )
        .await;
    expect_refusal(&x, "future-root-lease").await;
    rows[0].restore(db).await;
    change(
        db,
        "UPDATE awr_team.execution_receipts SET reporter_actor_id='reviewer' WHERE id=$1",
        &[&mid.id],
    )
    .await;
    expect_refusal(&x, "different-reporter").await;
    change(
        db,
        "UPDATE awr_team.execution_receipts SET reporter_actor_id='agent',digest=$2 WHERE id=$1",
        &[&mid.id, &"3".repeat(64)],
    )
    .await;
    expect_refusal(&x, "wrong-digest").await;
    mid.restore(db).await;
    for kind in [
        "caller_observation",
        "reconcile",
        "trusted_executor",
        "caller_asserted",
    ] {
        mid.duplicate(db, kind, "3").await;
        expect_refusal(&x, &format!("extra-{kind}")).await;
        remove_duplicate(db).await;
    }
    for (label, paths) in [
        ("outside", json!(["src/elsewhere"])),
        ("sibling", json!(["src/api2/out"])),
        ("inconsistent-path", json!(["src/api/../api/out"])),
        ("too-many", json!(vec!["src/api/result.json"; 129])),
    ] {
        path_history(db, &id, &rows, &paths).await;
        expect_refusal(&x, label).await;
    }
    path_history(db, &id, &rows, &rows[0].body["observed_paths"]).await;
    let previous = claim_event(&x.f).await;
    let claim = narrow_claim(&x.f).await;
    expect_refusal(&x, "narrow-claim").await;
    restore_claim(&x.f, &claim, &previous).await;
    expect_completion(&x).await;
}

#[tokio::test]
async fn completion_rejects_an_observation_after_a_settled_reconciliation() {
    let mut x = SourceFixture::new(false).await;
    let (id, rows) = observed_run(&x.f, true).await;
    approve_new_run(&mut x.f, &id).await;
    x.f.integrate().await;
    let parent = &rows[2];
    assert_eq!(parent.kind, "reconcile");
    let mut changed = parent.body.clone();
    changed["effects_settled"] = json!(true);
    changed["executor_stopped"] = json!(true);
    parent.put(&x.f.admin, &changed).await;
    println!(
        "intermediate reconcile v4 settled=true stopped=true, child=v5 caller_observation, terminal=v7"
    );
    expect_refusal(&x, "after-settlement").await;
}
#[tokio::test]
async fn direct_completion_excludes_unvisited_receipts() {
    let x = SourceFixture::new(false).await;
    let run = initial(&x.f).await;
    let root = Receipt::from_id(&x.f.admin, string(&run["receipt_id"])).await;
    assert_eq!(root.body["execution_version"], "2");
    x.f.integrate().await;
    root.duplicate(&x.f.admin, "caller_observation", "1").await;
    println!("direct workspace root=v2, additional caller_observation=v1");
    expect_refusal(&x, "unvisited").await;
}
#[tokio::test]
async fn direct_completion_rechecks_the_claim_scope() {
    let x = SourceFixture::new(false).await;
    x.f.integrate().await;
    let old = claim_event(&x.f).await;
    let event = narrow_claim(&x.f).await;
    println!("retained claim scope=src/api/narrow observed=src/api/result.json");
    expect_refusal(&x, "claim-rescope").await;
    restore_claim(&x.f, &event, &old).await;
    expect_completion(&x).await;
}
#[tokio::test]
async fn settled_completion_limits_retained_counters_and_v1_shape() {
    for reviewed in [false, true] {
        let x = SourceFixture::new(false).await;
        let run = initial(&x.f).await;
        let r = Receipt::from_id(&x.f.admin, string(&run["receipt_id"])).await;
        if reviewed {
            allow_operator(&x.f).await;
            review_effects(&x.f, &run, "check-existing", true).await;
        }
        x.f.integrate().await;
        let counters = value(
            &x.f.admin,
            "SELECT jsonb_build_array(s.session_version,c.lease_version)
            FROM awr_team.claims c JOIN awr_team.sessions s ON s.id=c.session_id WHERE c.id=$1",
            &[&x.f.selection.claim_id],
        )
        .await;
        println!("reconciled={reviewed} session,lease={counters}");
        for (n,(k,v)) in [
            ("session_version",json!((counters[0].as_i64().unwrap()+1).to_string())),
            ("/workspace_settlement/expected_lease_version",json!((counters[1].as_i64().unwrap()+1).to_string())),
            ("session_version",json!("01")),("/workspace_settlement/expected_lease_version",json!("0")),
            ("lease_observation",J::Null),
            ("lease_observation",json!({"basis":"live","observed_at":"2026-01-01T00:00:00Z","expires_at":"2026-01-01T00:00:02Z"}))
        ].into_iter().enumerate(){
            println!("field={k} new={v}");
            r.set(&x.f.admin,k,v).await;
            expect_refusal(&x,&format!("version-{n}")).await;r.restore(&x.f.admin).await;
        }
        expect_completion(&x).await;
    }
}

struct Candidate {
    source: SourceStore,
    id: String,
    plan: SourceActivationPlan,
}
impl Candidate {
    async fn new(x: &SourceFixture) -> Self {
        let f = &x.f;
        perform(
            &f.reads,
            A,
            "release-after-review",
            "claim.release",
            claim_args(f),
        )
        .await
        .unwrap();
        let ledger = x.root.0.join("ledger.yaml");
        let prior = std::fs::read_to_string(&ledger).unwrap();
        let updated = prior.replace("paths: [src/api]", "paths: [src/api, src/new-output]");
        assert_ne!(updated, prior);
        std::fs::write(&ledger, updated).unwrap();
        let doc = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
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
            parser_version: doc.parser_version,
            files: doc
                .files
                .into_iter()
                .map(|file| SourceFile {
                    path: file.path,
                    bytes: file.bytes,
                })
                .collect(),
        };
        let (c, _) = source.ingest_publish_candidate(request).await.unwrap();
        source
            .approve(
                TENANT,
                PROJECT,
                &c.proposal_id,
                "integrator",
                &c.manifest_digest,
            )
            .await
            .unwrap();
        let plan = SourceActivationPlan {
            candidate_digest: c.manifest_digest.clone(),
            approved_candidate_digest: c.manifest_digest,
            parser_version: c.parser_version,
            expected_authority_epoch: c.base_epoch,
        };
        Self {
            source,
            id: c.proposal_id,
            plan,
        }
    }
    async fn check(&self, db: &Client, label: &str, permit: bool) {
        let before = snapshot(db).await;
        let result = self
            .source
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.id, &self.plan)
            .await;
        let after = snapshot(db).await;
        println!(
            "activation {label}={} active_snapshot_changed={} revision={}=>{}",
            describe(&result),
            before["source"] != after["source"],
            before["rev"],
            after["rev"]
        );
        if permit {
            result.unwrap();
            assert_ne!(before["source"], after["source"]);
        } else {
            assert!(
                matches!(result, Err(PgError::RecoveryBlocked)),
                "{label}: {}",
                describe(&result)
            );
            assert_eq!(before, after);
        }
    }
}
#[tokio::test]
async fn activation_checks_scope_and_unsettled_fields_at_each_level() {
    let x = SourceFixture::new(false).await;
    let (id, rows) = observed_run(&x.f, true).await;
    let candidate = Candidate::new(&x).await;
    let db = &x.f.admin;
    for (n, r) in rows.iter().enumerate() {
        let paths = json!(["src/api-adjacent/result.json"]);
        r.set(db, "observed_paths", paths.clone()).await;
        if n == rows.len() - 1 {
            change(
                db,
                "UPDATE awr_team.executions SET observed_paths_json=$2 WHERE id=$1",
                &[&id, &paths],
            )
            .await;
        }
        candidate
            .check(db, &format!("scope-{n}-{}", r.kind), false)
            .await;
        r.restore(db).await;
        if n == rows.len() - 1 {
            change(
                db,
                "UPDATE awr_team.executions SET observed_paths_json=$2 WHERE id=$1",
                &[&id, &r.body["observed_paths"]],
            )
            .await;
        }
    }
    for r in [&rows[0], &rows[4]] {
        for (key, v) in [
            ("session_version", json!("1")),
            ("lease_observation", J::Null),
            ("admission_mode", json!("caller_managed")),
            ("admission_lease_version", json!("1")),
            ("claim_id", json!(x.f.selection.claim_id)),
            ("fence", json!(x.f.selection.fence)),
            ("environment_digest", json!("c".repeat(64))),
            ("input_digest", json!(INPUT)),
            ("effects_settled", json!(true)),
            (
                "/workspace_settlement/expected_lease_version",
                json!("9999"),
            ),
        ] {
            r.set(db, key, v).await;
            candidate
                .check(db, &format!("{}-{key}", r.kind), false)
                .await;
            r.restore(db).await;
        }
    }
    let old = claim_event(&x.f).await;
    let event = narrow_claim(&x.f).await;
    candidate
        .check(db, "claim-narrower-than-declared", false)
        .await;
    restore_claim(&x.f, &event, &old).await;
    let mut settled = rows[2].body.clone();
    settled["effects_settled"] = json!(true);
    settled["executor_stopped"] = json!(true);
    rows[2].put(db, &settled).await;
    candidate
        .check(db, "observation-after-settled", false)
        .await;
    rows[2].restore(db).await;
    candidate.check(db, "full-mixed-history", true).await;
}
#[tokio::test]
async fn activation_checks_direct_and_reconciled_workspace_roots() {
    for reviewed in [false, true] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        let run = initial(f).await;
        if reviewed {
            allow_operator(f).await;
            review_effects(f, &run, "repeat-review", true).await;
        }
        let id = string(&run["execution_id"]);
        let rows = history(&f.admin, &id).await;
        let c = Candidate::new(&x).await;
        let db = &f.admin;
        println!("root reconciled={reviewed}");
        for (field, new) in [
            ("session_version", json!("6000")),
            (
                "/workspace_settlement/expected_lease_version",
                json!("6000"),
            ),
            (
                "lease_observation",
                json!({"basis":"expired_current","expires_at":"2026-01-01T00:00:00Z","observed_at":"2026-01-01T00:00:01Z"}),
            ),
            ("lease_observation", J::Null),
        ] {
            rows[0].set(db, field, new).await;
            c.check(db, field, false).await;
            rows[0].restore(db).await;
        }
        path_history(db, &id, &rows, &json!(["src/unrelated"])).await;
        c.check(db, "settled-paths-outside", false).await;
        path_history(db, &id, &rows, &rows[0].body["observed_paths"]).await;
        let old = claim_event(f).await;
        let event = narrow_claim(f).await;
        c.check(db, "narrowed-claim", false).await;
        restore_claim(f, &event, &old).await;
        if !reviewed {
            rows[0].duplicate(db, "caller_observation", "1").await;
            c.check(db, "unvisited-direct", false).await;
            remove_duplicate(db).await;
        }
        c.check(db, "restored-workspace", true).await;
    }
}

async fn run_with_review_gap(x: &SourceFixture, with_caller: bool) -> Vec<Receipt> {
    let f = &x.f;
    allow_operator(f).await;
    let mut step = begin(f).await;
    if with_caller {
        step = observe(f, &step, "initial-measurement", false).await;
    }
    step = review_effects(f, &step, "still-running", false).await;
    step = review_effects(f, &step, "finished", true).await;
    history(&f.admin, &string(&step["execution_id"])).await
}
#[tokio::test]
async fn activation_cannot_omit_an_intervening_recovery_record() {
    let x = SourceFixture::new(false).await;
    let rows = run_with_review_gap(&x, true).await;
    let [root, middle, last] = &rows[..] else {
        panic!()
    };
    let c = Candidate::new(&x).await;
    let db = &x.f.admin;
    last.set(db, "reviewed_receipt_id", json!(root.id)).await;
    c.check(db, "skipped-unsettled-version", false).await;
    for v in [json!(true), J::Null, json!("false")] {
        middle.set(db, "effects_settled", v.clone()).await;
        c.check(db, &format!("skipped-effects-{v}"), false).await;
    }
    middle.restore(db).await;
    change(
        db,
        "UPDATE awr_team.execution_receipts SET digest=$2 WHERE id=$1",
        &[&middle.id, &"6".repeat(64)],
    )
    .await;
    c.check(db, "skipped-bad-digest", false).await;
    change(db,"UPDATE awr_team.execution_receipts SET payload_json='{\"value\":1e450}'::jsonb WHERE id=$1",&[&middle.id]).await;
    c.check(db, "skipped-unreadable-json", false).await;
    middle.restore(db).await;
    last.restore(db).await;
    c.check(db, "complete-recovery-history", true).await;
}
#[tokio::test]
async fn activation_requires_a_comparable_version_for_an_omitted_record() {
    let x = SourceFixture::new(false).await;
    let rows = run_with_review_gap(&x, true).await;
    let [root, middle, last] = &rows[..] else {
        panic!()
    };
    let c = Candidate::new(&x).await;
    let db = &x.f.admin;
    last.set(db, "reviewed_receipt_id", json!(root.id)).await;
    c.check(db, "original-gap-two-to-four", false).await;
    middle.set(db, "execution_version", json!(3)).await;
    c.check(db, "same-gap-number-instead-of-string", false)
        .await;
}
#[tokio::test]
async fn activation_rejects_an_unlinked_latest_reconciliation_without_callers() {
    let x = SourceFixture::new(false).await;
    let rows = run_with_review_gap(&x, false).await;
    let [first, last] = &rows[..] else { panic!() };
    assert_eq!(first.kind, "reconcile");
    assert_eq!(last.body["reviewed_receipt_id"], first.id);
    let c = Candidate::new(&x).await;
    let db = &x.f.admin;
    last.set(db, "reviewed_receipt_id", J::Null).await;
    c.check(db, "unlinked-direct-reconciliation", false).await;
}
#[tokio::test]
async fn completion_allows_a_real_cancellation_request_between_matching_reports() {
    for cancel in [false, true] {
        let mut x = SourceFixture::new(false).await;
        let f = &mut x.f;
        allow_operator(f).await;
        let run = begin(f).await;
        let first = observe(f, &run, "partial", false).await;
        let cancelled = if cancel {
            perform(
                &f.reads,
                A,
                "request-stop",
                "execution.cancel",
                link_args(&first),
            )
            .await
            .unwrap()
        } else {
            first.clone()
        };
        assert_eq!(cancelled["state"], "unknown");
        if cancel {
            assert_eq!(cancelled["stop_confirmed"], false);
        }
        let second = observe(f, &cancelled, "last-measurement", true).await;
        let done = review_effects(f, &second, "review-after-cancel", true).await;
        assert_eq!(done["state"], "succeeded");
        let id = string(&run["execution_id"]);
        let rows = history(&f.admin, &id).await;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].body["reviewed_receipt_id"], rows[0].id);
        assert_eq!(rows[2].body["reviewed_receipt_id"], rows[1].id);
        println!(
            "cancel={cancel}, no receipt edits: receipt versions={:?} cancel advanced version {}=>{} stop_confirmed={} operator state={}",
            rows.iter()
                .map(|r| &r.body["execution_version"])
                .collect::<Vec<_>>(),
            first["execution_version"],
            cancelled["execution_version"],
            cancelled["stop_confirmed"],
            done["state"]
        );
        approve_new_run(f, &id).await;
        let before = snapshot(&f.admin).await;
        let r = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await;
        println!(
            "approved evidence, passed verification, prepare_integration={} unchanged={}",
            describe(&r),
            before == snapshot(&f.admin).await
        );
        assert!(
            r.is_ok(),
            "a cancel request has no receipt and is not a stop confirmation"
        );
    }
}
async fn v2_run(reviewed: bool, expired: bool) -> (SourceFixture, Receipt) {
    let mut x = SourceFixture::new(false).await;
    let path = x.root.0.join("ledger.yaml");
    let yaml = std::fs::read_to_string(&path).unwrap();
    let next = yaml.replace("independent_workspace_v1", "independent_workspace_v2");
    assert_ne!(yaml, next);
    std::fs::write(&path, next).unwrap();
    x.publish_successor(None).await;
    let f = &mut x.f;
    let p = prepare(&f.reads, A, "a").await;
    let contract: WorkContract =
        serde_json::from_value(p["data"]["published_contract"].clone()).unwrap();
    assert_eq!(
        contract.execution_settlement.unwrap().mode,
        awr_team::ExecutionSettlementMode::IndependentWorkspaceV2
    );
    let lease = perform(
        &f.reads,
        A,
        "v2-claim",
        "claim.acquire",
        json!({"ttl_seconds":900}),
    )
    .await
    .unwrap();
    f.set = integration_fixture::set(&prepare(&f.reads, A, "a").await);
    let s = &mut f.selection;
    s.request_id = "v2-selection".into();
    s.read_set = f.set.clone();
    s.expected_selected_digest = f
        .admin
        .query_opt(
            "SELECT binding_digest FROM awr_team.delivery_selections WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .map(|row| row.get(0));
    s.candidate.binding.candidate_version = "2".into();
    s.candidate.binding.contract_hash = f.set.contract_hash.clone();
    s.claim_id = string(&lease["claim_id"]);
    s.fence = string(&lease["fence"]);
    s.lease_version = string(&lease["lease_version"]);
    let result = f
        .store
        .select_candidate(TENANT, PROJECT, A, s.clone())
        .await
        .unwrap();
    f.request.read_set = f.set.clone();
    f.request.candidate_digest = string(&result["data"]["candidate_digest"]);
    f.request.selection_version = string(&result["data"]["selection_version"]);
    let run = begin(f).await;
    if expired {
        change(&f.admin, "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1", &[&f.selection.claim_id]).await;
    }
    let direct = observe(f, &run, "v2-result", true).await;
    let receipt = Receipt::from_id(&f.admin, string(&direct["receipt_id"])).await;
    assert_eq!(
        receipt.body["lease_observation"]["basis"],
        if expired { "expired_current" } else { "live" }
    );
    if reviewed {
        allow_operator(f).await;
        review_effects(f, &direct, "confirm-v2", true).await;
    }
    println!(
        "source-selected v2 reconciled={reviewed} observation={}",
        receipt.body["lease_observation"]
    );
    (x, receipt)
}
fn lease_cases(r: &Receipt) -> Vec<(&'static str, J)> {
    let mut out = vec![];
    for (field, new) in [
        ("basis", json!("expired_current")),
        ("basis", json!("other")),
        (
            "expires_at",
            r.body["lease_observation"]["observed_at"].clone(),
        ),
        ("observed_at", json!("unavailable")),
        ("observed_at", J::Null),
        ("extra", json!(true)),
    ] {
        let mut v = r.body.clone();
        v["lease_observation"][field] = new;
        out.push((field, v));
    }
    let mut removed = r.body.clone();
    removed.as_object_mut().unwrap().remove("lease_observation");
    out.push(("absent", removed));
    out
}
#[tokio::test]
async fn v2_policy_is_rechecked_before_activation() {
    for reviewed in [false, true] {
        let (x, r) = v2_run(reviewed, false).await;
        let c = Candidate::new(&x).await;
        let db = &x.f.admin;
        for (field, v) in lease_cases(&r) {
            r.put(db, &v).await;
            c.check(db, field, false).await;
            r.restore(db).await;
        }
        c.check(db, "original-live-v2", true).await;
    }
}
#[tokio::test]
async fn v2_policy_is_rechecked_before_completion() {
    for reviewed in [false, true] {
        let (mut x, r) = v2_run(reviewed, false).await;
        approve_new_run(&mut x.f, &string(&r.body["execution_id"])).await;
        x.f.integrate().await;
        for (n, (field, v)) in lease_cases(&r).into_iter().enumerate() {
            r.put(&x.f.admin, &v).await;
            expect_refusal(&x, &format!("lease-{field}-{n}")).await;
            r.restore(&x.f.admin).await;
        }
        expect_completion(&x).await;
    }
}

#[tokio::test]
async fn workstream_must_match_the_ingested_candidate() {
    let f = setup_content_integration().await;
    let b = Batch::new(&f, vec![verification(&f, "stream")]).await;
    b.control(&f, "original-stream").await;
    let other = awr_core::Id::from(2).to_string();
    let mut altered = b.original.clone();
    altered["workstream_id"] = json!(other);
    assert_ne!(b.original["workstream_id"], altered["workstream_id"]);
    b.replace(&f, true, &altered).await;
    change(
        &f.admin,
        "UPDATE awr_team.events SET workstream_id=$1 WHERE id=$2",
        &[&other, &b.eid],
    )
    .await;
    let before = snapshot(&f.admin).await;
    let retry = b.reread(&f, "other-stream").await;
    let current = b.current(&f).await;
    let after = snapshot(&f.admin).await;
    println!(
        "candidate={} event_and_journal={other} current={current} event_retry={} rev={}=>{}",
        f.selection.candidate.binding.workstream_id,
        describe(&retry),
        before["rev"],
        after["rev"]
    );
    assert!(!current && matches!(retry, Err(PgError::SourceDivergence)) && before == after);
}
#[tokio::test]
async fn completion_checks_operator_attribution_on_reconciliation() {
    let mut x = SourceFixture::new(false).await;
    let (id, rows) = observed_run(&x.f, true).await;
    approve_new_run(&mut x.f, &id).await;
    x.f.integrate().await;
    let operator = &rows[2];
    assert_eq!(operator.kind, "reconcile");
    let old = value(
        &x.f.admin,
        "SELECT to_jsonb(reporter_actor_id) FROM awr_team.execution_receipts WHERE id=$1",
        &[&operator.id],
    )
    .await;
    assert_eq!(old, "supervisor");
    assert_eq!(operator.body["session_id"], "session-supervisor");
    change(
        &x.f.admin,
        "UPDATE awr_team.execution_receipts SET reporter_actor_id='agent' WHERE id=$1",
        &[&operator.id],
    )
    .await;
    println!(
        "reconcile v4 reporter supervisor=>agent session={} client={} actor_kind={}",
        operator.body["session_id"], operator.body["client_id"], operator.body["actor_kind"]
    );
    expect_refusal(&x, "mismatched-operator").await;
}
#[tokio::test]
async fn writer_and_reference_agree_on_initial_and_follow_up_reports() {
    let x = SourceFixture::new(false).await;
    let (_, rows) = observed_run(&x.f, false).await;
    let reference = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/dev/reference/team-workstream-service.md"
    ))
    .unwrap();
    assert!(reference.contains("initial receipt as `caller_asserted`"));
    assert!(reference.contains("`caller_observation` linked via `reviewed_receipt_id`"));
    assert_eq!(rows[0].kind, "caller_asserted");
    for r in &rows[1..4] {
        assert_eq!(r.kind, "caller_observation");
        assert_eq!(r.body["effects_settled"], false);
    }
    println!("documented caller kinds, initial absence and immediate links match all four reports");
}

#[tokio::test]
async fn activation_accepts_elapsed_v2_without_renewing_the_claim() {
    for reviewed in [false, true] {
        let (x, root) = v2_run(reviewed, true).await;
        let db = &x.f.admin;
        let status=value(db,"SELECT jsonb_build_array(state,expires_at<=clock_timestamp(),lease_version::text) FROM awr_team.claims WHERE id=$1",&[&x.f.selection.claim_id]).await;
        assert_eq!(status, json!(["active", true, x.f.selection.lease_version]));
        println!("after V2 report claim state,elapsed,lease={status}");
        let c = Candidate::new(&x).await;
        root.set(db, "/lease_observation/basis", json!("live"))
            .await;
        c.check(db, "elapsed-marked-live", false).await;
        root.restore(db).await;
        c.check(db, "elapsed-current-restored", true).await;
    }
}
#[tokio::test]
async fn activation_accepts_command_generated_gap_from_requesting_cancellation() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    allow_operator(f).await;
    let run = begin(f).await;
    let first = observe(f, &run, "measured", false).await;
    let cancel = perform(
        &f.reads,
        A,
        "pause-request",
        "execution.cancel",
        link_args(&first),
    )
    .await
    .unwrap();
    assert_eq!(cancel["stop_confirmed"], false);
    let last = observe(f, &cancel, "last-output", true).await;
    let done = review_effects(f, &last, "result-confirmed", true).await;
    let rows = history(&f.admin, &string(&done["execution_id"])).await;
    let versions: Vec<_> = rows
        .iter()
        .map(|r| string(&r.body["execution_version"]))
        .collect();
    assert_eq!(versions, ["2", "4", "5"]);
    assert_eq!(rows[1].body["reviewed_receipt_id"], rows[0].id);
    assert_eq!(rows[2].body["reviewed_receipt_id"], rows[1].id);
    println!("unchanged command history versions={versions:?} cancel.stop_confirmed=false");
    Candidate::new(&x)
        .await
        .check(&f.admin, "cancel-between-reports", true)
        .await;
}
#[tokio::test]
async fn conflicting_observation_recorded_by_the_writer_is_not_completion_evidence() {
    let mut x = SourceFixture::new(false).await;
    let f = &mut x.f;
    allow_operator(f).await;
    let run = begin(f).await;
    let first = observe(f, &run, "measured-output", false).await;
    let mut args = link_args(&first);
    let mut declaration = claim_args(f);
    declaration["workspace_id"] = json!("synthetic-workspace-a");
    declaration["input_digest"] = json!(INPUT);
    declaration["environment_digest"] = json!("c".repeat(64));
    declaration["executor_stopped"] = json!(false);
    declaration["no_external_effects"] = json!(true);
    args["workspace_settlement"] = declaration;
    args["observed_paths"] = json!(["src/api/result.json"]);
    args["outcome"] = json!("succeeded");
    args["output_digest"] = json!("4".repeat(64));
    args["note"] = json!("Intermediate build produced different bytes.");
    let differing = perform(&f.reads, A, "different-output", "execution.report", args)
        .await
        .unwrap();
    assert_eq!(differing["receipt_kind"], "caller_observation");
    let last = observe(f, &differing, "new-measurement", true).await;
    let done = review_effects(f, &last, "operator-noted-output", true).await;
    let id = string(&done["execution_id"]);
    let rows = history(&f.admin, &id).await;
    assert_ne!(rows[1].body["output_digest"], rows[0].body["output_digest"]);
    assert_eq!(rows[2].body["output_digest"], rows[0].body["output_digest"]);
    approve_new_run(f, &id).await;
    let before = snapshot(&f.admin).await;
    let result = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    println!(
        "writer retained intermediate conflicting output, operator settled, prepare_integration={}",
        describe(&result)
    );
    assert!(matches!(result, Err(PgError::EvidenceInvalid)));
    assert_eq!(before, snapshot(&f.admin).await);
    x.assert_no_completion().await;
}
