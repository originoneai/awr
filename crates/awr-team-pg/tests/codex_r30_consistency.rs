//! Independent store and retained-state checks. Only the process-local fixture database is changed.
//! A rejected transition must preserve the business rows. Restore the isolated change and retry.
#![cfg(feature = "pg-tests")]
#![allow(clippy::await_holding_lock)]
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
use awr_team::delivery::{
    DELIVERY_PROTOCOL, DELIVERY_PROTOCOL_VERSION, DeliveryEnvelope, IntegrationOutcome,
};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER, setup_integration};
use serde_json::{Value, json};
use tokio_postgres::{Client, types::ToSql};

const MAX: i64 = 999_999_999_999_999_999;
type Args<'a> = &'a [&'a (dyn ToSql + Sync)];
type Outcome = PgResult<Value>;
fn key() -> String {
    format!("check-{}", awr_core::Id::new())
}
fn strval(v: &Value) -> &str {
    v.as_str().expect("string value")
}
fn label(r: &Outcome) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn one(db: &Client, stmt: &str, args: Args<'_>) {
    assert_eq!(db.execute(stmt, args).await.unwrap(), 1, "{stmt}");
}
async fn value(db: &Client, stmt: &str, args: Args<'_>) -> Value {
    db.query_one(stmt, args).await.unwrap().get(0)
}
// Compare counters and row identities, including effects written before the final receipt.
async fn state(db: &Client) -> Value {
    value(db,r#"SELECT jsonb_build_object(
        'rev',project_revision,'active',active_snapshot_id,
        'inspections',(SELECT count(*) FROM awr_team.delivery_inspections),
        'generation',(SELECT max(inspection_generation) FROM awr_team.delivery_connectors),
        'facts',(SELECT count(*) FROM awr_team.delivery_facts),
        'inbox',(SELECT count(*) FROM awr_team.delivery_inbox),
        'notices',(SELECT jsonb_agg(ARRAY[id,state] ORDER BY id) FROM awr_team.delivery_notifications),
        'intents',(SELECT jsonb_agg(jsonb_build_array(id,state,fence,result_json) ORDER BY id) FROM awr_team.delivery_sync_intents),
        'journals',(SELECT count(*) FROM awr_team.delivery_sync_requests),
        'audits',(SELECT count(*) FROM awr_team.ops_audit_records WHERE category='delivery'),
        'events',(SELECT count(*) FROM awr_team.events),
        'completed',(SELECT count(*) FROM awr_team.completion_receipts),
        'work',(SELECT jsonb_agg(jsonb_build_array(work_id,state,work_version,recovery_blocked) ORDER BY work_id) FROM awr_team.work_runtime),
        'runs',(SELECT jsonb_agg(jsonb_build_array(id,state,execution_version,cancel_requested,result_digest) ORDER BY id) FROM awr_team.executions),
        'reservations',(SELECT jsonb_agg(jsonb_build_array(id,state) ORDER BY id) FROM awr_team.resource_reservations),
        'history',(SELECT jsonb_agg(ARRAY[id,digest] ORDER BY id) FROM awr_team.execution_receipts))
        FROM awr_team.projects WHERE tenant_id=$1 AND id=$2"#,&[&TENANT,&PROJECT]).await
}
async fn stored(db: &Client, k: &str) -> Value {
    value(
        db,
        "SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id=$1",
        &[&k],
    )
    .await
}
async fn journal(db: &Client, k: &str, v: &Value) {
    one(
        db,
        "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1",
        &[&k, v],
    )
    .await
}
async fn summary(db: &Client, k: &str) -> Value {
    value(db,"SELECT summary_json FROM awr_team.ops_audit_records WHERE category='delivery' AND request_id=$1",&[&k]).await
}
async fn set_summary(db: &Client, k: &str, v: &Value) {
    one(db,"UPDATE awr_team.ops_audit_records SET summary_json=$2 WHERE category='delivery' AND request_id=$1",&[&k,v]).await
}
fn rev(v: &Value) -> i64 {
    strval(&v["committed_project_revision"]).parse().unwrap()
}
async fn event(db: &Client, r: i64, v: &Value) {
    one(
        db,
        "UPDATE awr_team.events SET payload_json=$2 WHERE project_revision=$1 AND event_index=0",
        &[&r, v],
    )
    .await
}
async fn lookup(f: &Fixture, actor: &str, k: &str) -> Outcome {
    let mut q = query("delivery.neutral.outcome");
    q.request_id = Some(k.into());
    q.work_id = Some("a".into());
    let answer = f.reads.query(TENANT, PROJECT, actor, q).await?;
    Ok(answer["data"]["receipt"].clone())
}
fn inspection(f: &Fixture, k: &str) -> ReserveDeliveryInspection {
    ReserveDeliveryInspection {
        connector_id: f.request.connector_id.clone(),
        read_set: f.set.clone(),
        candidate_digest: f.request.candidate_digest.clone(),
        connector_version: f.request.connector_version.clone(),
        request_id: k.into(),
        lease_seconds: 180,
    }
}
async fn reserve(f: &Fixture, k: &str) -> Outcome {
    f.store
        .reserve_inspection(TENANT, PROJECT, WORKER, inspection(f, k))
        .await
}
async fn ingest_input(f: &Fixture) -> IngestDeliveryFacts {
    let ticket = reserve(f, &key()).await.unwrap();
    let record = f.observation("warehouse-transfer", IntegrationOutcome::Applied);
    IngestDeliveryFacts {
        request_id: key(),
        read_set: f.set.clone(),
        connector_id: f.request.connector_id.clone(),
        inspection_id: strval(&ticket["data"]["inspection_id"]).into(),
        event_id: key(),
        records: vec![DeliveryEnvelope {
            record,
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
        }],
    }
}
// These public entry points all persist a commit receipt. A reservation additionally returns a live lease.
enum Op<'a> {
    Selection,
    Reservation(&'a str),
    Ingest(&'a IngestDeliveryFacts),
    Preparation,
}
impl Op<'_> {
    fn who(&self) -> &'static str {
        match self {
            Self::Selection => A,
            Self::Preparation => SUPERVISOR,
            _ => WORKER,
        }
    }
    fn id<'a>(&'a self, f: &'a Fixture) -> &'a str {
        match self {
            Self::Selection => &f.selection.request_id,
            Self::Reservation(k) => k,
            Self::Ingest(i) => &i.request_id,
            Self::Preparation => &f.request.request_id,
        }
    }
    async fn retry(&self, f: &Fixture) -> Outcome {
        match self {
            Self::Selection => {
                f.store
                    .select_candidate(TENANT, PROJECT, A, f.selection.clone())
                    .await
            }
            Self::Reservation(k) => reserve(f, k).await,
            Self::Ingest(i) => {
                f.store
                    .ingest_facts(TENANT, PROJECT, WORKER, (*i).clone())
                    .await
            }
            Self::Preparation => {
                f.store
                    .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
                    .await
            }
        }
    }
    async fn pair(&self, f: &Fixture) -> (Outcome, Outcome) {
        let b = state(&f.admin).await;
        let read = lookup(f, self.who(), self.id(f)).await;
        let exact = self.retry(f).await;
        assert_eq!(
            state(&f.admin).await,
            b,
            "historical request changed business state"
        );
        (read, exact)
    }
    async fn good(&self, f: &Fixture, original: &Value) {
        let (read, exact) = self.pair(f).await;
        assert_eq!(read.unwrap(), *original);
        let mut expected = original.clone();
        expected["replayed"] = json!(true);
        let mut replay = exact.unwrap();
        if matches!(self, Self::Reservation(_)) {
            assert_eq!(replay["inspection_lease"]["state_basis"], "at_read");
            replay.as_object_mut().unwrap().remove("inspection_lease");
        }
        assert_eq!(replay, expected);
    }
    async fn refused(&self, f: &Fixture, field: &str) {
        let (a, b) = self.pair(f).await;
        assert!(
            matches!(a, Err(PgError::SourceDivergence))
                && matches!(b, Err(PgError::SourceDivergence)),
            "{field}: lookup={} retry={}",
            label(&a),
            label(&b)
        );
    }
}
#[tokio::test]
async fn revision_absence_is_legacy_only_when_all_other_audit_fields_match() {
    let f = setup_integration().await;
    let req = ingest_input(&f).await;
    Op::Ingest(&req).retry(&f).await.unwrap();
    for op in [Op::Selection, Op::Ingest(&req)] {
        let k = op.id(&f);
        let saved = stored(&f.admin, k).await;
        let current = summary(&f.admin, k).await;
        let mut legacy = current.clone();
        assert_eq!(
            legacy
                .as_object_mut()
                .unwrap()
                .remove("committed_project_revision"),
            Some(saved["committed_project_revision"].clone())
        );
        assert_eq!(legacy, saved["data"]);
        set_summary(&f.admin, k, &legacy).await;
        op.good(&f, &saved).await;
        legacy["stale_field"] = json!(false);
        set_summary(&f.admin, k, &legacy).await;
        op.refused(&f, "legacy data mismatch").await;
        for bad in [
            json!(null),
            json!(rev(&saved)),
            json!(false),
            json!({}),
            json!(["1"]),
            json!(""),
            json!("0"),
            json!(format!("0{}", rev(&saved))),
            json!((rev(&saved) + 1).to_string()),
            json!("1000000000000000000"),
        ] {
            let mut altered = current.clone();
            altered["committed_project_revision"] = bad;
            set_summary(&f.admin, k, &altered).await;
            op.refused(&f, "present invalid revision").await;
        }
        set_summary(&f.admin, k, &current).await;
        op.good(&f, &saved).await;
        println!(
            "{}: legacy and current agree, malformed or different revisions rejected",
            saved["op"]
        );
    }
}
#[tokio::test]
async fn one_audit_per_request_and_one_owner_per_commit_revision() {
    let f = setup_integration().await;
    let db = &f.admin;
    let op = Op::Selection;
    let k = op.id(&f);
    let row = stored(db, k).await;
    let other = key();
    one(db,"INSERT INTO awr_team.ops_audit_records SELECT (jsonb_populate_record(NULL::awr_team.ops_audit_records,
        to_jsonb(a)||jsonb_build_object('id',$2::text))).* FROM awr_team.ops_audit_records a WHERE request_id=$1 AND category='delivery'",&[&k,&other]).await;
    op.refused(&f, "duplicate same request").await;
    one(
        db,
        "UPDATE awr_team.ops_audit_records SET request_id='no-journal' WHERE id=$1",
        &[&other],
    )
    .await;
    op.refused(&f, "orphan sharing revision").await;
    one(db,"UPDATE awr_team.ops_audit_records SET summary_json=summary_json-'committed_project_revision',request_id=$2 WHERE id=$1",&[&other,&k]).await;
    op.refused(&f, "current plus data-only duplicate").await;
    one(
        db,
        "DELETE FROM awr_team.ops_audit_records WHERE id=$1",
        &[&other],
    )
    .await;
    op.good(&f, &row).await;
    one(db,"UPDATE awr_team.ops_audit_records SET request_id='detached' WHERE category='delivery' AND request_id=$1",&[&k]).await;
    op.refused(&f, "absent audit").await;
    one(
        db,
        "UPDATE awr_team.ops_audit_records SET request_id=$1 WHERE request_id='detached'",
        &[&k],
    )
    .await;
    op.good(&f, &row).await;
}
#[tokio::test]
async fn lost_reservation_journal_cannot_increment_generation_again() {
    let f = setup_integration().await;
    for legacy in [true, false] {
        let k = key();
        reserve(&f, &k).await.unwrap();
        let db = &f.admin;
        let saved = stored(db, &k).await;
        if legacy {
            set_summary(db, &k, &saved["data"]).await;
        }
        let deleted=value(db,"DELETE FROM awr_team.delivery_sync_requests j WHERE request_id=$1 AND expires_at>now() RETURNING to_jsonb(j)",&[&k]).await;
        let b = state(db).await;
        assert!(lookup(&f, WORKER, &k).await.unwrap().is_null());
        for seconds in [180, 121, 180] {
            let mut i = inspection(&f, &k);
            i.lease_seconds = seconds;
            let reply = f.store.reserve_inspection(TENANT, PROJECT, WORKER, i).await;
            assert!(
                matches!(reply, Err(PgError::SourceDivergence)),
                "{}",
                label(&reply)
            );
            assert_eq!(state(db).await, b);
        }
        one(db,"INSERT INTO awr_team.delivery_sync_requests SELECT * FROM jsonb_populate_record(NULL::awr_team.delivery_sync_requests,$1)",&[&deleted]).await;
        Op::Reservation(&k).good(&f, &saved).await;
        println!(
            "legacy={legacy} restored journal, generation stayed {}",
            b["generation"]
        );
    }
}
#[tokio::test]
async fn finish_rolls_back_refresh_and_defer_when_only_the_audit_remains() {
    let x = SourceFixture::new(false).await;
    x.finalize(&key()).await;
    let f = &x.f;
    let db = &f.admin;
    for kind in ["refresh", "source"] {
        let lease = x.take(&key(), kind).await;
        let intent = lease.intent_id();
        let apply = || async {
            if kind == "refresh" {
                f.store
                    .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, &lease)
                    .await
            } else {
                f.store
                    .defer_sync_intent(TENANT, PROJECT, WORKER, &lease, "source_unavailable", 90)
                    .await
            }
        };
        let original = apply().await.unwrap();
        let k = strval(&original["request_id"]);
        assert_eq!(lookup(f, WORKER, k).await.unwrap(), original);
        one(
            db,
            "DELETE FROM awr_team.delivery_sync_requests WHERE request_id=$1",
            &[&k],
        )
        .await;
        // Model a partial restore of the queue to the original live lease.
        one(db,"UPDATE awr_team.delivery_sync_intents SET state='leased',result_json=NULL,retry_at=clock_timestamp(),failure_code=NULL WHERE id=$1",&[&intent]).await;
        if kind == "refresh" {
            set_summary(db, k, &original["data"]).await;
            one(
                db,
                "UPDATE awr_team.delivery_notifications SET state='pending' WHERE id=$1",
                &[&strval(&original["data"]["notification_id"])],
            )
            .await;
        }
        let b = state(db).await;
        let denied = apply().await;
        assert_eq!(state(db).await, b);
        assert!(
            matches!(denied, Err(PgError::SourceDivergence)),
            "{}",
            label(&denied)
        );
        // Same lease, without the retained conflict, exercises the success path.
        one(
            db,
            "DELETE FROM awr_team.ops_audit_records WHERE category='delivery' AND request_id=$1",
            &[&k],
        )
        .await;
        let control = apply().await.unwrap();
        assert_eq!(control["data"], original["data"]);
        assert_eq!(rev(&control), rev(&original) + 1);
        println!(
            "{} rolled back conflicting write, control committed",
            original["op"]
        );
    }
}

#[tokio::test]
async fn supervisor_can_reuse_a_neutral_key_for_finalization() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    f.integrate().await;
    let op = Op::Preparation;
    let k = op.id(f);
    let receipt = stored(&f.admin, k).await;
    op.good(f, &receipt).await;
    let final_result = x.try_finalize(k).await.unwrap();
    assert_eq!(final_result["receipt"]["data"]["task_complete"], true);
    let both=value(&f.admin,"SELECT jsonb_agg(action ORDER BY action) FROM awr_team.ops_audit_records
         WHERE request_id=$1 AND category='delivery' AND actor_id='supervisor' AND client_id='cli-supervisor'",&[&k]).await;
    assert_eq!(
        both,
        json!(["delivery.finalize", "delivery.integration.prepare"])
    );
    op.good(f, &receipt).await;
    println!("same actor, client, key and category: {both}");
}
#[tokio::test]
async fn retained_review_before_reservation_is_independent_of_the_neutral_key() {
    let f = setup_integration().await;
    let db = &f.admin;
    let k = "approve-review";
    assert!(lookup(&f, REVIEWER, k).await.unwrap().is_null());
    // Carry forward a review audit for the same actor/client as the sync worker.
    // The actual review and reviewer remain unchanged.
    let original=value(db,"SELECT to_jsonb(a) FROM awr_team.ops_audit_records a WHERE action='review.decide' AND request_id=$1",&[&k]).await;
    let mut prior = original.clone();
    prior["actor_id"] = json!("integrator");
    prior["client_id"] = json!("cli-worker");
    prior["id"] = json!(key());
    one(db,"INSERT INTO awr_team.ops_audit_records SELECT * FROM jsonb_populate_record(NULL::awr_team.ops_audit_records,$1)",&[&prior]).await;
    let first = reserve(&f, k).await.unwrap();
    assert_eq!(first["replayed"], false);
    let saved = stored(db, k).await;
    let op = Op::Reservation(k);
    op.good(&f, &saved).await;
    assert_eq!(
        value(
            db,
            "SELECT to_jsonb(a) FROM awr_team.ops_audit_records a WHERE id=$1",
            &[&strval(&prior["id"])]
        )
        .await,
        prior
    );
    assert!(lookup(&f, REVIEWER, k).await.unwrap().is_null());
    let mut changed = inspection(&f, k);
    changed.lease_seconds = 70;
    assert!(matches!(
        f.store
            .reserve_inspection(TENANT, PROJECT, WORKER, changed)
            .await,
        Err(PgError::IdempotencyConflict)
    ));
    op.good(&f, &saved).await;
}
#[tokio::test]
async fn fixed_commit_fields_are_required_and_typed_on_both_paths() {
    let f = setup_integration().await;
    let request = ingest_input(&f).await;
    Op::Ingest(&request).retry(&f).await.unwrap();
    for op in [Op::Selection, Op::Ingest(&request)] {
        let k = op.id(&f);
        let original = stored(&f.admin, k).await;
        let mut count = 0;
        for (field, want, wrong) in [
            (
                "protocol",
                json!("awr-delivery-sync-v1"),
                json!("awr-delivery-sync-v2"),
            ),
            ("state_basis", json!("at_commit"), json!("at_read")),
            ("replayed", json!(false), json!(true)),
            ("acceptance_ready", json!(false), json!(true)),
            ("execution_authorized", json!(false), json!(true)),
            ("source_synchronized", json!(false), json!(true)),
            ("request_id", json!(k), json!("another-request")),
        ] {
            assert_eq!(original[field], want);
            for bad in [
                None,
                Some(wrong),
                Some(Value::Null),
                Some(json!("false")),
                Some(json!(0)),
            ] {
                let mut changed = original.clone();
                if let Some(v) = bad {
                    changed[field] = v;
                } else {
                    changed.as_object_mut().unwrap().remove(field);
                }
                journal(&f.admin, k, &changed).await;
                op.refused(&f, field).await;
                count += 1;
            }
        }
        journal(&f.admin, k, &original).await;
        op.good(&f, &original).await;
        println!("{}: {count} rejected header changes", original["op"]);
    }
}
#[tokio::test]
async fn target_digest_payload_and_summary_bind_each_operation() {
    let f = setup_integration().await;
    let db = &f.admin;
    let ticket = key();
    reserve(&f, &ticket).await.unwrap();
    f.prepared().await;
    let input = ingest_input(&f).await;
    Op::Ingest(&input).retry(&f).await.unwrap();
    for op in [
        Op::Selection,
        Op::Reservation(&ticket),
        Op::Preparation,
        Op::Ingest(&input),
    ] {
        let k = op.id(&f);
        let saved = stored(db, k).await;
        let a = summary(db, k).await;
        let data = &saved["data"];
        op.good(&f, &saved).await;
        let original=value(db,"SELECT jsonb_build_object('target',target_id,'digest',digest) FROM awr_team.ops_audit_records WHERE category='delivery' AND request_id=$1",&[&k]).await;
        assert_eq!(original["digest"], digest_of(data));
        for field in ["target_id", "digest"] {
            for bad in [None, Some("inconsistent")] {
                let stmt = format!(
                    "UPDATE awr_team.ops_audit_records SET {field}=$2 WHERE category='delivery' AND request_id=$1"
                );
                let correct = original[if field == "target_id" {
                    "target"
                } else {
                    "digest"
                }]
                .as_str();
                if bad == correct {
                    continue;
                }
                one(db, &stmt, &[&k, &bad]).await;
                op.refused(&f, field).await;
                one(db, &stmt, &[&k, &correct]).await;
            }
        }
        let mut payload = data.clone();
        if matches!(op, Op::Ingest(_)) {
            payload["observation_receipt"]["fact_ids"] = json!([]);
        } else {
            payload["state"] = json!("not-current");
        }
        assert_ne!(data, &payload);
        let mut different = saved.clone();
        different["data"] = payload.clone();
        journal(db, k, &different).await;
        op.refused(&f, "journal payload").await;
        journal(db, k, &saved).await;
        event(db, rev(&saved), &payload).await;
        op.refused(&f, "event payload").await;
        event(db, rev(&saved), data).await;
        payload["committed_project_revision"] = saved["committed_project_revision"].clone();
        set_summary(db, k, &payload).await;
        op.refused(&f, "audit payload").await;
        set_summary(db, k, &a).await;
        op.good(&f, &saved).await;
        println!(
            "{}: independent target, digest, event, journal and summary comparisons",
            saved["op"]
        );
    }
}
#[tokio::test]
async fn last_supported_revision_commits_once_and_the_next_write_rolls_back() {
    let f = setup_integration().await;
    let db = &f.admin;
    one(
        db,
        "UPDATE awr_team.projects SET project_revision=$1 WHERE id=$2 AND tenant_id=$3",
        &[&(MAX - 1), &PROJECT, &TENANT],
    )
    .await;
    let k = key();
    let commit = reserve(&f, &k).await.unwrap();
    assert_eq!(rev(&commit), MAX);
    let saved = stored(db, &k).await;
    let op = Op::Reservation(&k);
    op.good(&f, &saved).await;
    let b = state(db).await;
    let next = reserve(&f, &key()).await;
    assert!(
        matches!(next, Err(PgError::PreconditionsChanged)),
        "{}",
        label(&next)
    );
    assert_eq!(b, state(db).await);
    for n in [
        json!(MAX),
        json!((MAX + 1).to_string()),
        json!("000000000000000001"),
        json!("0"),
    ] {
        let mut bad = saved.clone();
        bad["committed_project_revision"] = n;
        journal(db, &k, &bad).await;
        op.refused(&f, "receipt revision").await;
    }
    journal(db, &k, &saved).await;
    op.good(&f, &saved).await;
    println!("accepted {MAX}, refused next revision, generation and inspection count unchanged");
}
#[tokio::test]
async fn new_reservation_must_not_commit_an_already_recorded_revision() {
    let f = setup_integration().await;
    let db = &f.admin;
    let orphan = key();
    reserve(&f, &orphan).await.unwrap();
    one(
        db,
        "DELETE FROM awr_team.delivery_sync_requests WHERE request_id=$1",
        &[&orphan],
    )
    .await;
    let before = state(db).await;
    let next = before["rev"].as_i64().unwrap() + 1;
    // The retained audit is one revision ahead of the project counter.
    one(db,"UPDATE awr_team.ops_audit_records SET summary_json=jsonb_set(summary_json,'{committed_project_revision}',to_jsonb($2::text)) WHERE request_id=$1",&[&orphan,&next.to_string()]).await;
    let k = key();
    let commit = reserve(&f, &k).await;
    if let Ok(v) = &commit {
        assert_eq!(rev(v), next);
        let after = state(db).await;
        let (read, replay) = Op::Reservation(&k).pair(&f).await;
        let n=value(db,"SELECT to_jsonb(count(*)) FROM awr_team.ops_audit_records WHERE category='delivery' AND summary_json->>'committed_project_revision'=$1",&[&next.to_string()]).await;
        println!(
            "revision {} -> {next}, inspections {} -> {}, generation {} -> {}, audit rows {n}, lookup={} retry={}",
            before["rev"],
            before["inspections"],
            after["inspections"],
            before["generation"],
            after["generation"],
            label(&read),
            label(&replay)
        );
        assert_eq!(n, 2);
        assert!(
            matches!(read, Err(PgError::SourceDivergence))
                && matches!(replay, Err(PgError::SourceDivergence))
        );
        one(db,"UPDATE awr_team.ops_audit_records SET summary_json=jsonb_set(summary_json,'{committed_project_revision}',to_jsonb($2::text)) WHERE request_id=$1",&[&orphan,&(next-1).to_string()]).await;
        Op::Reservation(&k).good(&f, &stored(db, &k).await).await;
        panic!("committed a new inspection that neither historical path can recover");
    }
    assert!(matches!(
        commit,
        Err(PgError::SourceDivergence) | Err(PgError::PreconditionsChanged)
    ));
    assert_eq!(state(db).await, before);
}
#[tokio::test]
async fn exact_ingest_retry_never_returns_an_inconsistent_observation() {
    let f = setup_integration().await;
    let db = &f.admin;
    let req = ingest_input(&f).await;
    let k = req.request_id.as_str();
    let op = Op::Ingest(&req);
    let original = op.retry(&f).await.unwrap();
    op.good(&f, &original).await;
    let obs = &original["data"]["observation_receipt"];
    let inbox = value(
        db,
        "SELECT receipt_json FROM awr_team.delivery_inbox WHERE id=$1",
        &[&strval(&obs["receipt_id"])],
    )
    .await;
    assert_eq!(obs, &inbox);
    let mut wrong = Vec::new();
    for field in [
        "event_id",
        "input_digest",
        "candidate_digest",
        "notification_id",
    ] {
        for bad in [
            None,
            Some(json!(null)),
            Some(json!(123)),
            Some(json!({"other":true})),
            Some(json!("8".repeat(64))),
        ] {
            let mut altered = original.clone();
            let obj = altered["data"]["observation_receipt"]
                .as_object_mut()
                .unwrap();
            if let Some(v) = bad {
                obj.insert(field.into(), v);
            } else {
                obj.remove(field);
            }
            assert_ne!(altered, original);
            journal(db, k, &altered).await;
            let (read, exact) = op.pair(&f).await;
            assert!(matches!(read, Err(PgError::SourceDivergence)));
            let returned = exact
                .as_ref()
                .ok()
                .map(|v| &v["data"]["observation_receipt"]);
            let malformed = returned.is_some_and(|v| v != &inbox);
            println!(
                "{field}={:?} lookup={} exact={} returned changed observation={malformed}",
                altered["data"]["observation_receipt"].get(field),
                label(&read),
                label(&exact)
            );
            if malformed {
                let v = exact.unwrap();
                assert_eq!(v["replayed"], true);
                assert_eq!(v["data"], altered["data"]);
                wrong.push(field);
            } else if let Err(e) = exact {
                assert!(matches!(e, PgError::SourceDivergence));
            }
        }
    }
    journal(db, k, &original).await;
    op.good(&f, &original).await;
    assert!(
        wrong.is_empty(),
        "{} retries returned an observation different from the original commit",
        wrong.len()
    );
}
#[tokio::test]
async fn ingest_event_replay_checks_the_same_audit_as_an_original_request() {
    let f = setup_integration().await;
    let db = &f.admin;
    let mut req = ingest_input(&f).await;
    let first = Op::Ingest(&req).retry(&f).await.unwrap();
    let start = state(db).await;
    req.request_id = key();
    let op = Op::Ingest(&req);
    let k = &req.request_id;
    let replay = op.retry(&f).await.unwrap();
    assert_eq!(replay["data"]["event_replayed"], true);
    assert_eq!(
        replay["data"]["observation_receipt"],
        first["data"]["observation_receipt"]
    );
    let after = state(db).await;
    assert_eq!(start["inbox"], after["inbox"]);
    assert_eq!(start["facts"], after["facts"]);
    let original = summary(db, k).await;
    for field in [
        "input_digest",
        "candidate_digest",
        "event_id",
        "notification_id",
        "source_synchronized",
        "acceptance_ready",
    ] {
        let mut a = original.clone();
        a["observation_receipt"][field] = json!(true);
        set_summary(db, k, &a).await;
        op.refused(&f, field).await;
    }
    set_summary(db, k, &original).await;
    op.good(&f, &replay).await;
}

async fn boundary(db: &Client, snapshot: &str) -> (i64, Value) {
    let r = db
        .query_one(
            "SELECT project_revision,payload_json FROM awr_team.events
        WHERE event_type='source.activated' AND payload_json->>'snapshot_id'=$1 AND event_index=0",
            &[&snapshot],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}
async fn check_interval(f: &Fixture, receipt: &Value, point: &(i64, Value), field: &str) {
    let k = strval(&receipt["request_id"]);
    assert_eq!(point.1[field], receipt["source_snapshot_id"]);
    for bad in [
        None,
        Some(json!(null)),
        Some(json!(4)),
        Some(json!("different-source")),
    ] {
        let mut changed = point.1.clone();
        if let Some(v) = bad {
            changed[field] = v;
        } else {
            changed.as_object_mut().unwrap().remove(field);
        }
        event(&f.admin, point.0, &changed).await;
        let b = state(&f.admin).await;
        let out = lookup(f, A, k).await;
        assert!(
            matches!(out, Err(PgError::SourceDivergence)),
            "{field}: {}",
            label(&out)
        );
        assert_eq!(state(&f.admin).await, b);
    }
    event(&f.admin, point.0, &point.1).await;
    assert_eq!(lookup(f, A, k).await.unwrap(), *receipt);
}
#[tokio::test]
async fn adjacent_activations_bound_closed_open_and_pre_activation_commits() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let db = &f.admin;
    let first = stored(db, &f.selection.request_id).await;
    let lo = boundary(db, strval(&first["source_snapshot_id"])).await;
    assert!(lo.0 < rev(&first));
    check_interval(f, &first, &lo, "snapshot_id").await;
    let next = x.activate_successor(None).await;
    let hi = boundary(db, &next.snapshot_id).await;
    assert!(rev(&first) < hi.0);
    check_interval(f, &first, &lo, "snapshot_id").await;
    check_interval(f, &first, &hi, "previous_snapshot_id").await;
    let mut request = f.selection.clone();
    request.request_id = key();
    request.expected_selected_digest = Some(f.request.candidate_digest.clone());
    request.read_set = integration_fixture::set(&prepare(&f.reads, A, "a").await);
    let second = f
        .store
        .select_candidate(TENANT, PROJECT, A, request.clone())
        .await
        .unwrap();
    assert!(rev(&second) > hi.0);
    check_interval(f, &second, &hi, "snapshot_id").await;
    let n=db.execute("UPDATE awr_team.events SET event_type='archived.activation' WHERE event_type='source.activated' AND project_revision<$1",&[&rev(&first)]).await.unwrap();
    assert!(n > 0);
    check_interval(f, &first, &hi, "previous_snapshot_id").await;
    assert_eq!(db.execute("UPDATE awr_team.events SET event_type='source.activated' WHERE event_type='archived.activation'",&[]).await.unwrap(),n);
    // A second event at this commit cannot also activate a snapshot.
    let clash = key();
    one(db,"INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,payload_json)
        VALUES($1,$2,$3,$4,1,'source.activated','supervisor',$5)",&[&TENANT,&PROJECT,&clash,&rev(&second),&hi.1]).await;
    assert!(matches!(
        lookup(f, A, &request.request_id).await,
        Err(PgError::SourceDivergence)
    ));
    assert!(matches!(
        f.store
            .select_candidate(TENANT, PROJECT, A, request.clone())
            .await,
        Err(PgError::SourceDivergence)
    ));
    one(db, "DELETE FROM awr_team.events WHERE id=$1", &[&clash]).await;
    assert_eq!(lookup(f, A, &request.request_id).await.unwrap(), second);
    assert_eq!(
        f.store
            .select_candidate(TENANT, PROJECT, A, request)
            .await
            .unwrap()["replayed"],
        true
    );
    println!(
        "activation {} < selection {} < activation {} < selection {}, hidden earlier events {n}",
        lo.0,
        rev(&first),
        hi.0,
        rev(&second)
    );
}
#[tokio::test]
async fn open_and_empty_timelines_must_match_the_active_project() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let db = &f.admin;
    let k = &f.selection.request_id;
    let initial = stored(db, k).await;
    let newer = x.activate_successor(Some("c")).await;
    assert_ne!(initial["source_snapshot_id"], newer.snapshot_id);
    one(db,"UPDATE awr_team.events SET event_type='archived.activation' WHERE event_type='source.activated' AND payload_json->>'snapshot_id'=$1",&[&newer.snapshot_id]).await;
    // A valid prior boundary cannot overrule a different current snapshot.
    assert!(matches!(
        lookup(f, A, k).await,
        Err(PgError::SourceDivergence)
    ));
    assert!(db.execute("UPDATE awr_team.events SET event_type='archived.activation' WHERE event_type='source.activated'",&[]).await.unwrap()>0);
    assert!(matches!(
        lookup(f, A, k).await,
        Err(PgError::SourceDivergence)
    ));
    db.execute("UPDATE awr_team.events SET event_type='source.activated' WHERE event_type='archived.activation'",&[]).await.unwrap();
    assert_eq!(lookup(f, A, k).await.unwrap(), initial);
    drop(x);
    let f = setup_integration().await;
    let db = &f.admin;
    let saved = stored(db, &f.selection.request_id).await;
    db.execute("UPDATE awr_team.events SET event_type='archived.activation' WHERE event_type='source.activated'",&[]).await.unwrap();
    Op::Selection.good(&f, &saved).await;
}
// Start with real admitted work, a submitted report, evidence and a review.
// Only the fixture's supervisor is provisioned as a reconciliation operator.
async fn workspace() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    let db = &x.f.admin;
    one(
        db,
        "UPDATE awr_team.actors SET kind='human' WHERE id='supervisor'",
        &[],
    )
    .await;
    one(db,"UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor'",&[]).await;
    one(db,"UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE client_id='cli-supervisor'",&[]).await;
    x
}
async fn caller(f: &Fixture) -> Value {
    value(&f.admin,"SELECT jsonb_build_object('execution_id',e.id,'execution_version',e.execution_version::text,'receipt_id',h.id)
        FROM awr_team.evidence v JOIN awr_team.executions e ON e.id=v.execution_id
        JOIN awr_team.execution_receipts h ON h.execution_id=e.id WHERE v.id=$1 AND h.receipt_kind='caller_asserted'",&[&strval(&f.evidence["evidence_id"])]).await
}
async fn act(f: &Fixture, op: &str, run: &Value, mut args: Value) -> Outcome {
    let (actor, sid) = match op {
        "execution.reconcile" => (SUPERVISOR, "session-supervisor"),
        _ => (A, "session-a"),
    };
    let current = prepare(&f.reads, actor, "a").await;
    args["session_id"] = json!(sid);
    args["expected_session_version"] = json!("1");
    if !run.is_null() {
        args["execution_id"] = run["execution_id"].clone();
        args["expected_execution_version"] = run["execution_version"].clone();
    }
    if matches!(
        op,
        "execution.reconcile" | "execution.prepare" | "execution.start"
    ) {
        args["expected_work_version"] = current["data"]["runtime"]["work_version"].clone();
    }
    let answer = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, actor, command(&current, &key(), op, args))
        .await?;
    Ok(answer["receipt"]["data"].clone())
}
fn lease_args(f: &Fixture) -> Value {
    let s = &f.selection;
    json!({"expected_fence":s.fence,"claim_id":s.claim_id,"expected_lease_version":s.lease_version})
}
async fn system_run(f: &Fixture) -> Value {
    runner::trust(&f.admin).await;
    let mut plan = lease_args(f);
    plan["input_digest"] = json!(INPUT);
    plan["declared_scope"] = json!(["src/api"]);
    let latest = act(f, "execution.prepare", &Value::Null, plan)
        .await
        .unwrap();
    let mut mode = lease_args(f);
    mode["execution_mode"] = json!("reference_write_v1");
    mode["expected_input_digest"] = json!(INPUT);
    let started = act(f, "execution.start", &latest, mode).await.unwrap();
    assert_eq!(started["result_authority"], "trusted_executor");
    started
}
fn report_facts(f: &Fixture, stopped: Option<bool>) -> Value {
    let mut v = json!({"outcome":"succeeded","note":"Checked the recorded output and process status.",
        "observed_paths":["src/api/result.json"],"environment_digest":"c".repeat(64),
        "output_digest":f.selection.candidate.manifest.entries[0].sha256,"input_digest":INPUT});
    if let Some(stop) = stopped {
        v["executor_stopped"] = json!(stop);
    }
    v
}
async fn reconcile(f: &Fixture, run: &Value, stop: Option<bool>) -> Outcome {
    act(
        f,
        "execution.reconcile",
        run,
        json!({"reviewed_receipt_id":run["receipt_id"],
        "clear_recovery_block":true,"facts":report_facts(f,stop)}),
    )
    .await
}
async fn attest(f: &Fixture, run: &Value, target: &Value, stop: Option<bool>) -> Outcome {
    let mut args = json!({"facts":report_facts(f,stop)});
    if let Some(id) = target.get("receipt_id") {
        args["reviewed_receipt_id"] = id.clone();
    }
    act(f, "execution.attest", run, args).await
}
async fn pending(f: &Fixture, run: &Value) -> Value {
    let r = reconcile(f, run, Some(false)).await.unwrap();
    assert_eq!(r["state"], "unknown");
    assert_eq!(r["recovery_blocked"], true);
    r
}
async fn history(db: &Client, step: &Value) -> Value {
    value(
        db,
        "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
        &[&strval(&step["receipt_id"])],
    )
    .await
}
async fn edit_history(db: &Client, step: &Value, data: &Value) {
    let sum = awr_team::request_hash(data).unwrap();
    one(
        db,
        "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
        &[data, &sum, &strval(&step["receipt_id"])],
    )
    .await;
}
async fn run_status(f: &Fixture, step: &Value) -> Value {
    value(&f.admin,"SELECT jsonb_build_object('state',e.state,'version',e.execution_version,'blocked',w.recovery_blocked,
        'reservations',(SELECT jsonb_agg(state ORDER BY state) FROM awr_team.resource_reservations WHERE execution_id=e.id),
        'receipts',(SELECT count(*) FROM awr_team.execution_receipts WHERE execution_id=e.id),
        'revision',(SELECT project_revision FROM awr_team.projects WHERE id=$2 AND tenant_id=e.tenant_id))
        FROM awr_team.executions e JOIN awr_team.work_runtime w USING(tenant_id,project_id,work_id)
        WHERE e.id=$1 AND w.scope_id='main'",&[&strval(&step["execution_id"]),&PROJECT]).await
}
async fn refuse_both(f: &Fixture, run: &Value, target: &Value) {
    let prior = state(&f.admin).await;
    let a = attest(f, run, target, Some(true)).await;
    assert!(
        matches!(a, Err(PgError::PreconditionsChanged)),
        "attestation {}",
        label(&a)
    );
    assert_eq!(state(&f.admin).await, prior);
    let b = reconcile(f, run, Some(true)).await;
    assert!(
        matches!(b, Err(PgError::PreconditionsChanged)),
        "operator {}",
        label(&b)
    );
    assert_eq!(state(&f.admin).await, prior);
}
// Keep a single approved contract change across activation attempts.
struct Proposal {
    service: SourceStore,
    id: String,
    plan: awr_team::SourceActivationPlan,
}
impl Proposal {
    async fn build(x: &SourceFixture) -> Self {
        let f = &x.f;
        act(f, "claim.release", &Value::Null, lease_args(f))
            .await
            .unwrap();
        let path = x.root.0.join("ledger.yaml");
        let previous = std::fs::read_to_string(&path).unwrap();
        let revised = previous.replace("paths: [src/api]", "paths: [src/api, src/archive]");
        assert_ne!(previous, revised);
        std::fs::write(path, revised).unwrap();
        let bundle = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let service = SourceStore::from_config(f.config.clone());
        let proposal = service
            .ingest_publish_candidate(IngestRequest {
                parser_version: bundle.parser_version,
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                actor_id: "supervisor".into(),
                files: bundle
                    .files
                    .into_iter()
                    .map(|s| SourceFile {
                        path: s.path,
                        bytes: s.bytes,
                    })
                    .collect(),
            })
            .await
            .unwrap()
            .0;
        let id = proposal.proposal_id;
        service
            .approve(
                TENANT,
                PROJECT,
                &id,
                "integrator",
                &proposal.manifest_digest,
            )
            .await
            .unwrap();
        let plan = awr_team::SourceActivationPlan {
            expected_authority_epoch: proposal.base_epoch,
            parser_version: proposal.parser_version,
            candidate_digest: proposal.manifest_digest.clone(),
            approved_candidate_digest: proposal.manifest_digest,
        };
        Self { service, id, plan }
    }
    async fn apply(&self, f: &Fixture) -> Outcome {
        let before = state(&f.admin).await;
        let result = self
            .service
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.id, &self.plan)
            .await;
        let after = state(&f.admin).await;
        let out = result.map(|v| json!(v.snapshot_id));
        println!(
            "activation {} revision {} -> {}",
            label(&out),
            before["rev"],
            after["rev"]
        );
        if out.is_ok() {
            assert_ne!(before["active"], after["active"]);
        } else {
            assert_eq!(before, after);
        }
        out
    }
}
async fn completion(x: &SourceFixture, ok: bool) {
    let before = state(&x.f.admin).await;
    let r = x.try_finalize(&key()).await;
    let after = state(&x.f.admin).await;
    println!(
        "finalization {} completions {} -> {}",
        label(&r),
        before["completed"],
        after["completed"]
    );
    if ok {
        assert_eq!(r.unwrap()["receipt"]["data"]["task_complete"], true);
        assert_eq!(after["completed"], 1);
    } else {
        assert!(matches!(r, Err(PgError::EvidenceInvalid)));
        assert_eq!(after, before);
        x.assert_no_completion().await;
    }
}

#[tokio::test]
async fn retained_types_versions_and_self_links_are_rejected_by_both_writers() {
    let x = workspace().await;
    let f = &x.f;
    let db = &f.admin;
    let start = system_run(f).await;
    let root = pending(f, &start).await;
    let tip = attest(f, &root, &root, Some(false)).await.unwrap();
    let saved = history(db, &root).await;
    let other = history(db, &tip).await;
    assert_eq!(saved["execution_version"], "2");
    assert_eq!(other["execution_version"], "3");
    let mut checks = 0;
    for (field, values) in [
        (
            "execution_version",
            vec![
                json!(null),
                json!(2),
                json!("1"),
                json!("02"),
                json!("+2"),
                json!("3"),
                json!("4"),
                json!("1000000000000000000"),
            ],
        ),
        (
            "executor_stopped",
            vec![json!(null), json!(0), json!("false"), json!([])],
        ),
        (
            "reviewed_receipt_id",
            vec![
                json!(false),
                json!(""),
                root["receipt_id"].clone(),
                tip["receipt_id"].clone(),
            ],
        ),
        ("previous_receipt_id", vec![json!("absent"), json!(1)]),
    ] {
        for v in values {
            let mut altered = saved.clone();
            altered[field] = v;
            edit_history(db, &root, &altered).await;
            refuse_both(f, &tip, &root).await;
            checks += 1;
        }
        edit_history(db, &root, &saved).await;
    }
    for field in ["previous_receipt_id", "reviewed_receipt_id"] {
        for v in [
            json!(" "),
            json!(2),
            tip["receipt_id"].clone(),
            json!("unavailable"),
        ] {
            let mut altered = other.clone();
            altered[field] = v;
            edit_history(db, &tip, &altered).await;
            refuse_both(f, &tip, &root).await;
            checks += 1;
        }
        edit_history(db, &tip, &other).await;
    }
    one(
        db,
        "UPDATE awr_team.execution_receipts SET digest=$1 WHERE id=$2",
        &[&"9".repeat(64), &strval(&root["receipt_id"])],
    )
    .await;
    refuse_both(f, &tip, &root).await;
    edit_history(db, &root, &saved).await;
    let mut contradictory = other.clone();
    contradictory["effects_settled"] = json!(true);
    edit_history(db, &tip, &contradictory).await;
    refuse_both(f, &tip, &root).await;
    edit_history(db, &tip, &other).await;
    let closed = attest(f, &tip, &root, Some(true)).await.unwrap();
    assert_eq!(closed["recovery_blocked"], true);
    assert_eq!(
        reconcile(f, &closed, Some(true)).await.unwrap()["recovery_blocked"],
        false
    );
    println!(
        "{} rejected retained histories per writer, restored history settled",
        checks + 2
    );
}
#[tokio::test]
async fn legacy_break_allows_earlier_review_only_with_an_explicit_nearest_parent() {
    let x = workspace().await;
    let f = &x.f;
    let db = &f.admin;
    let started = system_run(f).await;
    let first = pending(f, &started).await;
    let middle = attest(f, &first, &Value::Null, Some(false)).await.unwrap();
    let stopped = act(f, "execution.cancel", &middle, json!({}))
        .await
        .unwrap();
    assert_eq!(stopped["stop_confirmed"], false);
    let sole = attest(f, &stopped, &middle, Some(false)).await.unwrap();
    let split = attest(f, &sole, &Value::Null, Some(false)).await.unwrap();
    let mut legacy = history(db, &split).await;
    assert_eq!(
        legacy
            .as_object_mut()
            .unwrap()
            .remove("previous_receipt_id"),
        Some(sole["receipt_id"].clone())
    );
    edit_history(db, &split, &legacy).await;
    let paired = attest(f, &split, &first, Some(false)).await.unwrap();
    let pair = history(db, &paired).await;
    assert_eq!(pair["previous_receipt_id"], split["receipt_id"]);
    assert_eq!(pair["reviewed_receipt_id"], first["receipt_id"]);
    let original = history(db, &sole).await;
    assert!(original["previous_receipt_id"].is_null());
    let mut skips = original.clone();
    skips["reviewed_receipt_id"] = first["receipt_id"].clone();
    edit_history(db, &sole, &skips).await;
    refuse_both(f, &paired, &paired).await;
    edit_history(db, &sole, &original).await;
    for (field, id) in [
        ("previous_receipt_id", &middle),
        ("reviewed_receipt_id", &paired),
    ] {
        let mut broken = pair.clone();
        broken[field] = id["receipt_id"].clone();
        edit_history(db, &paired, &broken).await;
        refuse_both(f, &paired, &first).await;
        edit_history(db, &paired, &pair).await;
    }
    let clear = reconcile(f, &paired, Some(true)).await.unwrap();
    assert_eq!(clear["recovery_blocked"], false);
    let proposal = Proposal::build(&x).await;
    edit_history(db, &sole, &skips).await;
    assert!(matches!(
        proposal.apply(f).await,
        Err(PgError::RecoveryBlocked)
    ));
    edit_history(db, &sole, &original).await;
    proposal.apply(f).await.unwrap();
}
#[tokio::test]
async fn omitted_stop_is_compatible_but_explicit_false_retains_the_barrier() {
    let x = workspace().await;
    let f = &x.f;
    let start = system_run(f).await;
    let waiting = attest(f, &start, &Value::Null, Some(false)).await.unwrap();
    let status = run_status(f, &waiting).await;
    assert_eq!(status["state"], "unknown");
    assert_eq!(status["blocked"], true);
    assert_eq!(status["reservations"], json!(["unknown"]));
    assert_eq!(waiting["resources_released"], 0);
    let legacy = reconcile(f, &waiting, None).await.unwrap();
    assert_eq!(legacy["recovery_blocked"], false);
    assert_eq!(legacy["resources_released"], 1);
    assert!(
        history(&f.admin, &legacy)
            .await
            .get("executor_stopped")
            .is_none()
    );
    assert_eq!(
        run_status(f, &legacy).await["reservations"],
        json!(["released"])
    );
    Proposal::build(&x).await.apply(f).await.unwrap();
}
#[tokio::test]
async fn controlled_confirmation_requires_the_current_connected_caller_chain() {
    for stale in [false, true] {
        let x = workspace().await;
        let f = &x.f;
        let start = system_run(f).await;
        let note = json!({"outcome":"unknown","observed_paths":["src/api/result.json"],"note":"Output file is still open."});
        let first = act(f, "execution.report", &start, note.clone())
            .await
            .unwrap();
        let last = act(f, "execution.report", &first, note).await.unwrap();
        let mut q = query("execution.inspect");
        q.execution_id = Some(strval(&last["execution_id"]).into());
        q.work_id = Some("a".into());
        let preview = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
        assert_eq!(preview["data"]["controlled_confirmation_available"], true);
        let target = if stale { &first } else { &last };
        let result = attest(f, &last, target, Some(true)).await.unwrap();
        assert_eq!(result["controlled_recovery_cleared"], !stale);
        assert_eq!(run_status(f, &last).await["blocked"], stale);
        let body = history(&f.admin, &result).await;
        assert_eq!(body["reviewed_receipt_id"], target["receipt_id"]);
        if stale {
            assert_eq!(body["previous_receipt_id"], last["receipt_id"]);
            assert_eq!(
                reconcile(f, &result, Some(true)).await.unwrap()["recovery_blocked"],
                false
            );
        }
        Proposal::build(&x).await.apply(f).await.unwrap();
    }
}
#[tokio::test]
async fn execution_receipt_ceiling_keeps_an_unsettled_attempt_recoverable() {
    let x = workspace().await;
    let f = &x.f;
    let mut start = system_run(f).await;
    let db = &f.admin;
    let run = strval(&start["execution_id"]).to_owned();
    one(
        db,
        "UPDATE awr_team.executions SET execution_version=$2 WHERE id=$1",
        &[&run, &MAX],
    )
    .await;
    start["execution_version"] = json!(MAX.to_string());
    let b = state(db).await;
    assert!(matches!(
        attest(f, &start, &Value::Null, Some(false)).await,
        Err(PgError::PreconditionsChanged)
    ));
    assert!(matches!(
        reconcile(f, &start, Some(false)).await,
        Err(PgError::PreconditionsChanged)
    ));
    assert_eq!(state(db).await, b);
    let terminal = attest(f, &start, &Value::Null, Some(true)).await.unwrap();
    assert_eq!(
        history(db, &terminal).await["execution_version"],
        MAX.to_string()
    );
    assert_eq!(terminal["execution_version"], (MAX + 1).to_string());
    assert_eq!(terminal["recovery_blocked"], false);
    Proposal::build(&x).await.apply(f).await.unwrap();
}
#[tokio::test]
async fn reconciled_completion_rechecks_retained_stop_type_and_receipt_edges() {
    let x = workspace().await;
    let f = &x.f;
    f.integrate().await;
    let root = caller(f).await;
    let middle = pending(f, &root).await;
    let settled = reconcile(f, &middle, Some(true)).await.unwrap();
    assert_eq!(settled["recovery_blocked"], false);
    let db = &f.admin;
    for step in [&middle, &settled] {
        let saved = history(db, step).await;
        for (field, wrong) in [
            ("executor_stopped", json!(null)),
            ("executor_stopped", json!("true")),
            ("execution_version", json!(3)),
            ("previous_receipt_id", root["receipt_id"].clone()),
            ("reviewed_receipt_id", Value::Null),
            ("effects_settled", json!("false")),
        ] {
            let mut bad = saved.clone();
            bad[field] = wrong;
            assert_ne!(bad, saved);
            edit_history(db, step, &bad).await;
            completion(&x, false).await;
        }
        edit_history(db, step, &saved).await;
    }
    completion(&x, true).await;
}

#[path = "fixtures/delivery_publication.rs"]
mod publication;

#[tokio::test]
async fn source_write_at_the_revision_limit_must_leave_the_ledger_unchanged() {
    let f = publication::setup_publisher().await;
    let db = &f.admin;
    // The preparation consumes the last representable revision.
    one(
        db,
        "UPDATE awr_team.projects SET project_revision=$2 WHERE id=$1 AND tenant_id=$3",
        &[&PROJECT, &(MAX - 1), &TENANT],
    )
    .await;
    let prepared = f.prepare(&key()).await;
    let request = f.step(&prepared, &key());
    let pid = &request.publication_id;
    let before = state(db).await;
    assert_eq!(before["rev"], MAX);
    let bytes = f.bytes();
    let images=db.query_one("SELECT before_bytes,after_bytes FROM awr_team.delivery_source_publications WHERE id=$1",&[&pid]).await.unwrap();
    let expected: Vec<u8> = images.get(1);
    assert_ne!(expected, bytes);
    assert_eq!(images.get::<_, Vec<u8>>(0), bytes);
    let write = f
        .store
        .write_source_publication(TENANT, PROJECT, A, request.clone())
        .await;
    let observed = f.bytes();
    let durable = value(
        db,
        "SELECT jsonb_build_object('phase',phase,'write_observed',source_written_observed,
        'journal',(SELECT count(*) FROM awr_team.delivery_sync_requests WHERE request_id=$2),
        'audit',(SELECT count(*) FROM awr_team.ops_audit_records WHERE request_id=$2))
        FROM awr_team.delivery_source_publications WHERE id=$1",
        &[&pid, &request.request_id],
    )
    .await;
    let after = state(db).await;
    let again = f
        .store
        .write_source_publication(TENANT, PROJECT, A, request.clone())
        .await;
    println!(
        "revision {} -> {}, write={} retry={}, file {} -> {} bytes, equals planned after image={}, database={durable}",
        before["rev"],
        after["rev"],
        label(&write),
        label(&again),
        bytes.len(),
        observed.len(),
        observed == expected
    );
    assert!(matches!(write, Err(PgError::PreconditionsChanged)));
    assert!(matches!(again, Err(PgError::PreconditionsChanged)));
    assert_eq!(after, before);
    assert_eq!(state(db).await, before);
    assert_eq!(
        durable,
        json!({"phase":"pending","write_observed":false,"journal":0,"audit":0})
    );
    assert!(
        observed == bytes,
        "refused write changed the physical source at the commit ceiling"
    );
}
#[tokio::test]
async fn a_normal_publication_commits_the_observed_bytes_and_replays_without_changes() {
    let f = publication::setup_publisher().await;
    let before = f.bytes();
    let prepared = f.prepare(&key()).await;
    let request = f.step(&prepared, &key());
    let original = f
        .store
        .write_source_publication(TENANT, PROJECT, A, request.clone())
        .await
        .unwrap();
    assert_eq!(original["data"]["phase"], "source_written");
    let after = f.bytes();
    assert_ne!(before, after);
    let confirm = f.step(&prepared, &key());
    let closed = f
        .store
        .confirm_source_publication(TENANT, PROJECT, A, confirm)
        .await
        .unwrap();
    assert_eq!(closed["data"]["phase"], "confirmed");
    let current = state(&f.admin).await;
    let saved = summary(&f.admin, &request.request_id).await;
    let mut changed = saved.clone();
    changed["phase"] = json!("confirmed");
    set_summary(&f.admin, &request.request_id, &changed).await;
    assert!(matches!(
        f.store
            .write_source_publication(TENANT, PROJECT, A, request.clone())
            .await,
        Err(PgError::SourceDivergence)
    ));
    set_summary(&f.admin, &request.request_id, &saved).await;
    let retry = f
        .store
        .write_source_publication(TENANT, PROJECT, A, request)
        .await
        .unwrap();
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["data"], original["data"]);
    assert_eq!(f.bytes(), after);
    assert_eq!(current, state(&f.admin).await);
}
// A successful clearance should be consumable with the same approved evidence. A refused
// clearance must be atomic. In either case restore the one changed row as a positive control.
async fn check_clearance(field: &str, replacement: Option<Value>) {
    let x = workspace().await;
    let f = &x.f;
    f.integrate().await;
    let first = caller(f).await;
    let waiting = pending(f, &first).await;
    let saved = history(&f.admin, &waiting).await;
    let mut changed = saved.clone();
    if let Some(v) = replacement {
        changed[field] = v;
    } else {
        changed.as_object_mut().unwrap().remove(field);
    }
    assert_ne!(saved, changed);
    edit_history(&f.admin, &waiting, &changed).await;
    let b = state(&f.admin).await;
    let old = run_status(f, &waiting).await;
    let answer = reconcile(f, &waiting, Some(true)).await;
    let new = run_status(f, &waiting).await;
    println!(
        "retained {field}={:?} reconcile={} before={old} after={new}",
        changed.get(field),
        label(&answer)
    );
    if let Err(e) = answer {
        assert!(matches!(
            e,
            PgError::PreconditionsChanged | PgError::SourceDivergence
        ));
        assert_eq!(state(&f.admin).await, b);
        edit_history(&f.admin, &waiting, &saved).await;
        assert_eq!(
            reconcile(f, &waiting, Some(true)).await.unwrap()["recovery_blocked"],
            false
        );
        completion(&x, true).await;
        return;
    }
    assert_eq!(answer.unwrap()["recovery_blocked"], false);
    assert_eq!(new["blocked"], false);
    assert_eq!(new["state"], "succeeded");
    completion(&x, false).await;
    edit_history(&f.admin, &waiting, &saved).await;
    completion(&x, true).await;
    panic!("operator cleared a history unusable for completion: {field}");
}
#[tokio::test]
async fn clearance_requires_a_boolean_settlement_marker() {
    check_clearance("effects_settled", Some(json!("false"))).await;
}
#[tokio::test]
async fn successful_unsettled_review_requires_an_explicit_running_executor() {
    check_clearance("executor_stopped", None).await;
}
#[tokio::test]
async fn retained_stop_confirmation_must_agree_with_unsettled_success() {
    check_clearance("executor_stopped", Some(json!(true))).await;
}
#[tokio::test]
async fn retained_operator_session_must_identify_the_recorded_reviewer() {
    check_clearance("session_id", Some(json!("session-a"))).await;
}
#[tokio::test]
async fn retained_invalid_stop_type_blocks_clearance_without_writes() {
    check_clearance("executor_stopped", Some(json!(null))).await;
}
async fn gap_without_cancel(legacy: bool) {
    let x = workspace().await;
    let f = &x.f;
    let db = &f.admin;
    let start = system_run(f).await;
    let head = pending(f, &start).await;
    let step = act(f, "execution.cancel", &head, json!({})).await.unwrap();
    assert_eq!(step["stop_confirmed"], false);
    let child = attest(f, &step, &head, Some(false)).await.unwrap();
    let h = history(db, &head).await;
    let c = history(db, &child).await;
    assert_eq!(h["execution_version"], "2");
    assert_eq!(c["execution_version"], "4");
    assert_eq!(c["reviewed_receipt_id"], head["receipt_id"]);
    assert!(c["previous_receipt_id"].is_null());
    let cursor = if legacy {
        let later = attest(f, &child, &Value::Null, Some(false)).await.unwrap();
        let mut old = history(db, &later).await;
        assert_eq!(
            old.as_object_mut().unwrap().remove("previous_receipt_id"),
            Some(child["receipt_id"].clone())
        );
        edit_history(db, &later, &old).await;
        later
    } else {
        child
    };
    let id = strval(&cursor["execution_id"]);
    let flag = "UPDATE awr_team.executions SET cancel_requested=$2 WHERE id=$1";
    one(db, flag, &[&id, &false]).await;
    let b = state(db).await;
    let status = run_status(f, &cursor).await;
    let result = reconcile(f, &cursor, Some(true)).await;
    println!(
        "legacy break={legacy}, no cancellation for 2 -> 4, reconcile={}, before={status}, after={}",
        label(&result),
        run_status(f, &cursor).await
    );
    if let Err(e) = result {
        assert!(matches!(
            e,
            PgError::PreconditionsChanged | PgError::SourceDivergence
        ));
        assert_eq!(b, state(db).await);
        one(db, flag, &[&id, &true]).await;
        assert_eq!(
            reconcile(f, &cursor, Some(true)).await.unwrap()["recovery_blocked"],
            false
        );
        Proposal::build(&x).await.apply(f).await.unwrap();
        return;
    }
    let clear = result.unwrap();
    assert_eq!(clear["recovery_blocked"], false);
    assert_eq!(clear["resources_released"], 1);
    let change = Proposal::build(&x).await;
    assert!(matches!(
        change.apply(f).await,
        Err(PgError::RecoveryBlocked)
    ));
    one(db, flag, &[&id, &true]).await;
    change.apply(f).await.unwrap();
    panic!("cleared a sole review link with an unexplained version gap");
}
#[tokio::test]
async fn sole_review_gap_on_the_active_chain_requires_cancellation() {
    gap_without_cancel(false).await;
}
#[tokio::test]
async fn sole_review_gap_before_a_legacy_break_requires_cancellation() {
    gap_without_cancel(true).await;
}
#[tokio::test]
async fn legacy_break_cannot_hide_an_earlier_settled_receipt() {
    let x = workspace().await;
    let f = &x.f;
    let db = &f.admin;
    let begin = system_run(f).await;
    let settled = reconcile(f, &begin, Some(true)).await.unwrap();
    let followup = pending(f, &settled).await;
    let last = attest(f, &followup, &Value::Null, Some(false))
        .await
        .unwrap();
    let original = history(db, &last).await;
    let mut cut = original.clone();
    assert_eq!(
        cut.as_object_mut().unwrap().remove("previous_receipt_id"),
        Some(followup["receipt_id"].clone())
    );
    edit_history(db, &last, &cut).await;
    let b = state(db).await;
    let prev = run_status(f, &last).await;
    let done = reconcile(f, &last, Some(true)).await;
    println!(
        "disconnected settled ancestor, reconcile={}, before={prev}, after={}",
        label(&done),
        run_status(f, &last).await
    );
    if let Err(e) = done {
        assert!(matches!(
            e,
            PgError::PreconditionsChanged | PgError::SourceDivergence
        ));
        assert_eq!(state(db).await, b);
        edit_history(db, &last, &original).await;
        assert_eq!(
            reconcile(f, &last, Some(true)).await.unwrap()["recovery_blocked"],
            false
        );
        Proposal::build(&x).await.apply(f).await.unwrap();
        return;
    }
    assert_eq!(done.unwrap()["recovery_blocked"], false);
    let change = Proposal::build(&x).await;
    assert!(matches!(
        change.apply(f).await,
        Err(PgError::RecoveryBlocked)
    ));
    edit_history(db, &last, &original).await;
    change.apply(f).await.unwrap();
    panic!("recovery cleared despite unreachable settlement");
}

#[tokio::test]
async fn final_attestation_slot_must_preserve_a_required_operator_clearance() {
    // Start close to the limit. No intervening receipt or command is edited.
    for attest_first in [false, true] {
        let x = workspace().await;
        let f = &x.f;
        let mut start = system_run(f).await;
        one(
            &f.admin,
            "UPDATE awr_team.executions SET execution_version=$2 WHERE id=$1",
            &[&strval(&start["execution_id"]), &(MAX - 1)],
        )
        .await;
        start["execution_version"] = json!((MAX - 1).to_string());
        let open = pending(f, &start).await;
        assert_eq!(open["execution_version"], MAX.to_string());
        let mut cursor = open.clone();
        if attest_first {
            let before = state(&f.admin).await;
            let attempt = attest(f, &open, &open, Some(true)).await;
            if let Ok(reported) = attempt {
                assert_eq!(reported["effects_settled"], true);
                assert_eq!(reported["controlled_recovery_cleared"], false);
                cursor = reported;
            } else {
                assert!(matches!(attempt, Err(PgError::PreconditionsChanged)));
                assert_eq!(before, state(&f.admin).await);
            }
        }
        let before = run_status(f, &cursor).await;
        let final_review = reconcile(f, &cursor, Some(true)).await;
        let after = run_status(f, &cursor).await;
        println!(
            "attest first={attest_first}, prior operator barrier, before clearance={before}, operator={}, after={after}",
            label(&final_review)
        );
        if final_review.is_err() {
            assert_eq!(before, after);
            assert_eq!(before["blocked"], true);
            assert_eq!(before["version"], MAX + 1);
        }
        assert_eq!(
            final_review.expect("operator must retain a usable version to clear the barrier")["recovery_blocked"],
            false
        );
    }
}
#[tokio::test]
async fn trusted_attestation_and_operator_must_agree_on_retained_settlement_type() {
    let x = workspace().await;
    let f = &x.f;
    let db = &f.admin;
    let start = system_run(f).await;
    let first = attest(f, &start, &Value::Null, Some(false)).await.unwrap();
    let saved = history(db, &first).await;
    let mut wrong = saved.clone();
    wrong["effects_settled"] = json!("false");
    edit_history(db, &first, &wrong).await;
    let b = state(db).await;
    let old = run_status(f, &first).await;
    let result = attest(f, &first, &first, Some(true)).await;
    println!(
        "retained string settlement, attestation={}, before={old} after={}",
        label(&result),
        run_status(f, &first).await
    );
    if let Err(e) = result {
        assert!(matches!(
            e,
            PgError::PreconditionsChanged | PgError::SourceDivergence
        ));
        assert_eq!(state(db).await, b);
        edit_history(db, &first, &saved).await;
        let done = attest(f, &first, &first, Some(true)).await.unwrap();
        assert_eq!(
            reconcile(f, &done, Some(true)).await.unwrap()["recovery_blocked"],
            false
        );
        Proposal::build(&x).await.apply(f).await.unwrap();
        return;
    }
    let reported = result.unwrap();
    assert_eq!(reported["resources_released"], 1);
    let clear = reconcile(f, &reported, Some(true)).await.unwrap();
    println!(
        "subsequent operator clearance={}",
        run_status(f, &clear).await
    );
    assert_eq!(clear["recovery_blocked"], false);
    let change = Proposal::build(&x).await;
    assert!(matches!(
        change.apply(f).await,
        Err(PgError::RecoveryBlocked)
    ));
    edit_history(db, &first, &saved).await;
    change.apply(f).await.unwrap();
    panic!("attestation and operator accepted a settlement marker activation cannot consume");
}

#[tokio::test]
async fn a_replayed_event_must_retain_its_committed_input_and_notification() {
    let f = setup_integration().await;
    let db = &f.admin;
    let mut req = ingest_input(&f).await;
    let first = Op::Ingest(&req).retry(&f).await.unwrap();
    req.request_id = key();
    let k = req.request_id.as_str();
    let op = Op::Ingest(&req);
    let second = op.retry(&f).await.unwrap();
    assert_eq!(second["data"]["event_replayed"], true);
    let original = &first["data"]["observation_receipt"];
    assert_eq!(second["data"]["observation_receipt"], *original);
    let mut inconsistent = second.clone();
    inconsistent["data"]["observation_receipt"]["notification_id"] = json!(null);
    inconsistent["data"]["observation_receipt"]["input_digest"] = json!(false);
    journal(db, k, &inconsistent).await;
    let (read, retry) = op.pair(&f).await;
    println!(
        "same event, second client request, lookup={}, retry={}, notification={:?}, input={:?}",
        label(&read),
        label(&retry),
        retry
            .as_ref()
            .ok()
            .map(|v| &v["data"]["observation_receipt"]["notification_id"]),
        retry
            .as_ref()
            .ok()
            .map(|v| &v["data"]["observation_receipt"]["input_digest"])
    );
    assert!(matches!(read, Err(PgError::SourceDivergence)));
    journal(db, k, &second).await;
    op.good(&f, &second).await;
    if let Ok(response) = retry {
        assert_eq!(
            response["data"]["observation_receipt"], *original,
            "event replay returned changed observation fields"
        );
    } else {
        assert!(matches!(retry, Err(PgError::SourceDivergence)));
    }
}
#[tokio::test]
async fn completed_integration_history_preserves_current_and_legacy_audits() {
    let f = setup_integration().await;
    let db = &f.admin;
    f.integrate().await;
    let b = state(db).await;
    let rows = db
        .query(
            "SELECT actor_id,request_id,result_json FROM awr_team.delivery_sync_requests
         WHERE tenant_id=$1 AND project_id=$2 ORDER BY request_id",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let mut operations = std::collections::BTreeSet::new();
    for row in rows {
        let actor = match row.get::<_, String>(0).as_str() {
            "agent" => A,
            "integrator" => WORKER,
            "supervisor" => SUPERVISOR,
            _ => panic!("unexpected principal"),
        };
        let k: String = row.get(1);
        let original: Value = row.get(2);
        let saved = summary(db, &k).await;
        assert_eq!(
            saved["committed_project_revision"],
            original["committed_project_revision"]
        );
        assert_eq!(lookup(&f, actor, &k).await.unwrap(), original);
        operations.insert(strval(&original["op"]).to_owned());
        let mut legacy = saved.clone();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("committed_project_revision");
        set_summary(db, &k, &legacy).await;
        assert_eq!(lookup(&f, actor, &k).await.unwrap(), original);
        let mut extra = legacy.clone();
        extra["old_state"] = json!("pending");
        set_summary(db, &k, &extra).await;
        assert!(matches!(
            lookup(&f, actor, &k).await,
            Err(PgError::SourceDivergence)
        ));
        set_summary(db, &k, &saved).await;
        let actual = digest_of(&original["data"]);
        one(
            db,
            "UPDATE awr_team.ops_audit_records SET digest=$2 WHERE request_id=$1 AND digest=$3",
            &[&k, &"0".repeat(64), &actual],
        )
        .await;
        assert!(matches!(
            lookup(&f, actor, &k).await,
            Err(PgError::SourceDivergence)
        ));
        one(db,"UPDATE awr_team.ops_audit_records SET digest=$2 WHERE request_id=$1 AND category='delivery'",&[&k,&actual]).await;
        assert_eq!(lookup(&f, actor, &k).await.unwrap(), original);
    }
    println!("checked stored operations {operations:?}");
    for name in [
        "candidate.select",
        "connector.configure",
        "inspection.reserve",
        "facts.ingest",
        "integration.prepare",
        "integration.lease",
        "integration.dispatch",
        "integration.confirm",
    ] {
        assert!(operations.contains(&format!("delivery.{name}")));
    }
    assert_eq!(state(db).await, b);
}
#[tokio::test]
async fn current_commit_is_independent_of_an_unrelated_malformed_audit_revision() {
    let f = setup_integration().await;
    let db = &f.admin;
    let op = Op::Selection;
    let original = stored(db, op.id(&f)).await;
    let peer = summary(db, "configure").await;
    for bad in [
        json!(null),
        json!({"prior":1}),
        json!("never-committed"),
        json!("123456789012345678901234567890"),
    ] {
        let mut broken = peer.clone();
        broken["committed_project_revision"] = bad;
        set_summary(db, "configure", &broken).await;
        assert!(matches!(
            lookup(&f, WORKER, "configure").await,
            Err(PgError::SourceDivergence)
        ));
        op.good(&f, &original).await;
    }
    set_summary(db, "configure", &peer).await;
    assert_eq!(
        lookup(&f, WORKER, "configure").await.unwrap(),
        stored(db, "configure").await
    );
}
