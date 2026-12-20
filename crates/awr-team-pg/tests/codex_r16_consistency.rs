//! Round 16. Compare data returned to readers with the subsequent command and
//! durable rows. Each scenario uses the package's isolated PostgreSQL fixture.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/delivery_acceptance.rs"]
mod source_fixture;

use VerificationOutcome::{Failed, Passed, Running, Unknown};
use awr_team::{CompletionStage, WorkContract, delivery::*};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{CONTENT, Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use source_fixture::SourceFixture;
use tokio_postgres::{Client, Config};

fn status<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "accepted".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn one(db: &Client, sql: &str) {
    assert_eq!(db.execute(sql, &[]).await.unwrap(), 1, "{sql}");
}
async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(db: &Client, sql: &str) -> T {
    db.query_one(sql, &[]).await.unwrap().get(0)
}
async fn receipts(db: &Client) -> i64 {
    scalar(
        db,
        "select count(*) from awr_team.completion_receipts where work_id='a'",
    )
    .await
}
async fn project(cfg: &Config) -> PgResult<Value> {
    let mut c = cfg.clone();
    c.options("-c default_transaction_read_only=on");
    DeliveryReleaseStore::from_config(c)
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .map(|v| json!(v))
}
async fn projection(f: &Fixture) -> Value {
    project(&f.config).await.unwrap()
}
fn stages(v: &Value) -> Value {
    json!([
        v["implemented"]["status"],
        v["verified"]["status"],
        v["approved"]["status"],
        v["merged"]["status"],
        v["released_or_delivered"]["status"],
        v["goal_closable"]
    ])
}
async fn read(f: &Fixture, op: &str) -> PgResult<Value> {
    let mut q = query(op);
    q.work_id = Some("a".into());
    f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await
}
async fn action(
    api: &WorkstreamReadStore,
    user: &str,
    sid: &str,
    key: &str,
    op: &str,
    mut args: Value,
    header: Option<&Value>,
) -> PgResult<Value> {
    let ctx;
    let current = match header {
        Some(x) => x,
        None => {
            let mut q = query("work.prepare");
            q.work_id = Some("a".into());
            ctx = api.query(TENANT, PROJECT, user, q).await?;
            &ctx
        }
    };
    args["session_id"] = json!(sid);
    args["expected_session_version"] = json!("1");
    api.commands()
        .execute(TENANT, PROJECT, user, command(current, key, op, args))
        .await
        .map(|x| x["receipt"]["data"].clone())
}
async fn finish(f: &Fixture, key: &str, ctx: Option<&Value>) -> PgResult<Value> {
    action(
        &f.reads,
        SUPERVISOR,
        "session-supervisor",
        key,
        "delivery.finalize",
        json!({"evidence_id":f.request.evidence_id,"context_complete":true}),
        ctx,
    )
    .await
}
async fn admit(f: &Fixture, key: &str) -> PgResult<Value> {
    let mut r = f.request.clone();
    r.request_id = key.into();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, r)
        .await
}
async fn active() -> SourceFixture {
    let s = SourceFixture::new(false).await;
    s.f.check("initial-green", Passed).await;
    s.f.integrate().await;
    let v = projection(&s.f).await;
    assert_eq!(v["goal_closable"], true, "{}", stages(&v));
    assert_eq!(receipts(&s.f.admin).await, 0);
    s
}
async fn dispatch(f: &Fixture) -> String {
    let id = f.prepared().await["integration_id"]
        .as_str()
        .unwrap()
        .to_string();
    let lease = f.leased(&id).await;
    f.dispatched(&id, lease["lease_id"].as_str().unwrap()).await;
    id
}
async fn confirm(f: &Fixture, id: &str, fact: &str, key: &str) -> PgResult<Value> {
    f.store
        .confirm_integration(TENANT, PROJECT, WORKER, f.confirm_request(key, id, fact))
        .await
}
async fn neutral(f: &Fixture) -> PgResult<Value> {
    f.store.inspect(TENANT, PROJECT, A, "a").await.map(|r| {
        if r["data"].is_object() {
            r["data"].clone()
        } else {
            r
        }
    })
}
fn marked_current(v: &Value, id: &str) -> bool {
    v["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["fact_id"] == id && x["current"] == true)
}
async fn set_envelope(f: &Fixture, id: &str, env: &Value) {
    assert_eq!(
        f.admin
            .execute(
                "update awr_team.delivery_facts set envelope_json=$2 where id=$1",
                &[&id, env]
            )
            .await
            .unwrap(),
        1
    );
}
async fn envelope(f: &Fixture, id: &str) -> Value {
    f.admin
        .query_one(
            "select envelope_json from awr_team.delivery_facts where id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0)
}
async fn large_time(f: &Fixture, id: &str) {
    assert_eq!(f.admin.execute("update awr_team.delivery_facts set envelope_json=jsonb_set(envelope_json,'{record,data,provenance,recorded_at_unix_ms}','1e410') where id=$1",&[&id]).await.unwrap(),1);
}
async fn observation_id(f: &Fixture) -> String {
    scalar(&f.admin,"select confirmation_fact_id from awr_team.delivery_integration_intents where confirmation_current").await
}
async fn change_inbox(f: &Fixture, id: &str, state: &str) {
    assert_eq!(f.admin.execute("update awr_team.delivery_inbox i set state=$2 from awr_team.delivery_facts f where f.id=$1 and i.id=f.inbox_id",&[&id,&state]).await.unwrap(),1);
}
async fn expect_no_merge(f: &Fixture, label: &str) -> bool {
    let v = projection(f).await;
    let r = finish(f, label, None).await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "{label} stages={} finalize={} rows={n}",
        stages(&v),
        status(&r)
    );
    v["merged"]["status"] != "satisfied" && r.is_err() && n == 0
}

#[tokio::test]
async fn dispatch_times_form_an_inclusive_lower_bound() {
    let s = active().await;
    let f = &s.f;
    for (inspection, inbox) in [(-1_i32, 0_i32), (0, -1), (-1, -1), (0, 0)] {
        let sql = "with bounds as (select d.dispatched_at t, i.id, i.inspection_id from awr_team.delivery_integration_intents d join awr_team.delivery_facts a on a.id=d.confirmation_fact_id join awr_team.delivery_inbox i on i.id=a.inbox_id), x as (update awr_team.delivery_inspections set created_at=bounds.t+($1::int * interval '1 microsecond') from bounds where delivery_inspections.id=bounds.inspection_id returning bounds.id,bounds.t) update awr_team.delivery_inbox set recorded_at=x.t+($2::int * interval '1 microsecond') from x where delivery_inbox.id=x.id";
        assert_eq!(
            f.admin.execute(sql, &[&inspection, &inbox]).await.unwrap(),
            1
        );
        if (inspection, inbox) != (0, 0) {
            assert!(expect_no_merge(f, &format!("time-{inspection}-{inbox}")).await);
        }
    }
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    finish(f, "equal-time", None).await.unwrap();
    assert_eq!(receipts(&f.admin).await, 1);
}

#[tokio::test]
async fn prepared_read_set_and_connector_version_are_preserved() {
    let mut errors = Vec::new();
    for field in [
        "work_id",
        "workstream_id",
        "source_snapshot_id",
        "ownership_version",
        "contract_hash",
        "coordinator_epoch",
        "connector_version",
        "candidate_digest",
        "selection_version",
        "authority_version",
    ] {
        let s = active().await;
        let f = &s.f;
        let mut req:Value=scalar(&f.admin,"select request_json from awr_team.delivery_integration_intents where confirmation_current").await;
        let location = if matches!(
            field,
            "connector_version" | "candidate_digest" | "selection_version"
        ) {
            &mut req["prepare"]
        } else {
            &mut req["prepare"]["read_set"]
        };
        let old = location[field].as_str().unwrap().to_string();
        location[field] = match field {
            "workstream_id" => json!(awr_core::Id::from(2)),
            "work_id" => json!("c"),
            "candidate_digest" | "contract_hash" => json!("f".repeat(64)),
            "source_snapshot_id" | "coordinator_epoch" => json!("other"),
            _ => json!((old.parse::<i64>().unwrap() + 1).to_string()),
        };
        assert_ne!(location[field], old);
        assert_eq!(f.admin.execute("update awr_team.delivery_integration_intents set request_json=$1 where confirmation_current",&[&req]).await.unwrap(),1);
        if !expect_no_merge(f, &format!("changed-{field}")).await {
            errors.push(field);
        }
    }
    assert!(
        errors.is_empty(),
        "changed prepared fields still credited {errors:?}"
    );
}

#[tokio::test]
async fn inspection_selection_must_agree_with_confirmed_delivery() {
    let mut errors = Vec::new();
    for field in [
        "connector_version",
        "selection_version",
        "ownership_version",
        "coordinator_epoch",
        "source_snapshot_id",
    ] {
        let s = active().await;
        let f = &s.f;
        let value = if matches!(field, "coordinator_epoch" | "source_snapshot_id") {
            "'previous'".to_string()
        } else {
            format!("x.{field}+3")
        };
        one(&f.admin,&format!("update awr_team.delivery_inspections x set {field}={value} from awr_team.delivery_integration_intents d join awr_team.delivery_facts a on a.id=d.confirmation_fact_id join awr_team.delivery_inbox i on i.id=a.inbox_id where x.id=i.inspection_id")).await;
        let id = observation_id(f).await;
        let visible = marked_current(&neutral(f).await.unwrap(), &id);
        eprintln!("inspection field={field} neutral_current={visible}");
        let refused = expect_no_merge(f, &format!("inspection-{field}")).await;
        if visible || !refused {
            errors.push(field);
        }
    }
    assert!(
        errors.is_empty(),
        "inspection drift still credited {errors:?}"
    );
}

#[tokio::test]
async fn moved_intent_excludes_both_reference_forms() {
    for keep_fact in [true, false] {
        let s = active().await;
        let f = &s.f;
        one(&f.admin,"update awr_team.delivery_integration_intents set work_id='c',confirmation_current=false where confirmation_current").await;
        if keep_fact {
            one(&f.admin,"update awr_team.delivery_facts set envelope_json=envelope_json #- '{record,data,request_id}' where envelope_json#>>'{record,kind}'='integration_observation'").await;
        } else {
            one(&f.admin,"update awr_team.delivery_integration_intents set state='unknown',confirmation_fact_id=null where work_id='c'").await;
        }
        assert!(expect_no_merge(f, "moved").await);
    }
}

#[tokio::test]
async fn intent_history_keeps_the_only_matching_confirmation() {
    let s = active().await;
    let f = &s.f;
    let n=f.admin.execute("insert into awr_team.delivery_integration_intents(tenant_id,project_id,id,work_id,connector_id,request_json,eligibility_json,eligibility_digest,issuer_credential_id,issuer_secret_hash,issuer_authority_binding,state,dispatched_at,confirmation_fact_id,confirmation_current,created_at)
        select tenant_id,project_id,'later-'||n,work_id,connector_id,jsonb_set(request_json,'{prepare,selection_version}',to_jsonb((n+10)::text)),eligibility_json,eligibility_digest,issuer_credential_id,issuer_secret_hash,issuer_authority_binding,state,dispatched_at,confirmation_fact_id,true,created_at+n*interval '1 second' from awr_team.delivery_integration_intents,generate_series(1,70) n where confirmation_current",&[]).await.unwrap();
    assert_eq!(n, 70);
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    finish(f, "history", None).await.unwrap();
    assert_eq!(receipts(&f.admin).await, 1);
}

#[tokio::test]
async fn superseded_observation_after_confirmation_is_historical() {
    let s = active().await;
    let f = &s.f;
    let fact = observation_id(f).await;
    assert!(marked_current(&neutral(f).await.unwrap(), &fact));
    change_inbox(f, &fact, "superseded").await;
    assert!(!marked_current(&neutral(f).await.unwrap(), &fact));
    assert!(expect_no_merge(f, "superseded-integration").await);
}

async fn reserve(f: &Fixture, key: &str) -> PgResult<String> {
    let req = ReserveDeliveryInspection {
        request_id: key.into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 60,
    };
    f.store
        .reserve_inspection(TENANT, PROJECT, WORKER, req)
        .await
        .map(|v| v["data"]["inspection_id"].as_str().unwrap().to_owned())
}
async fn deliver(
    f: &Fixture,
    rid: &str,
    event: &str,
    batch: Vec<DeliveryRecord>,
) -> PgResult<Value> {
    let req = IngestDeliveryFacts {
        request_id: format!("publish-{event}"),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        inspection_id: rid.into(),
        event_id: event.into(),
        records: batch
            .into_iter()
            .map(|record| DeliveryEnvelope {
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                record,
            })
            .collect(),
    };
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, req)
        .await
        .map(|v| v["data"]["observation_receipt"].clone())
}

#[tokio::test]
async fn delayed_integration_observation_cannot_replace_a_newer_inspection() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("checked", Passed).await;
    let id = dispatch(f).await;
    let earlier = reserve(f, "first-inspection").await.unwrap();
    let later = reserve(f, "second-inspection").await.unwrap();
    let active = deliver(
        f,
        &later,
        "newer",
        vec![f.observation(&id, IntegrationOutcome::Rejected)],
    )
    .await
    .unwrap();
    let old = deliver(
        f,
        &earlier,
        "delayed",
        vec![f.observation(&id, IntegrationOutcome::Applied)],
    )
    .await
    .unwrap();
    assert_eq!(active["state"], "applied");
    assert_eq!(old["state"], "superseded");
    let fact = old["fact_ids"][0].as_str().unwrap();
    let h = neutral(f).await.unwrap();
    assert!(
        marked_current(&h, active["fact_ids"][0].as_str().unwrap()) && !marked_current(&h, fact)
    );
    let c = confirm(f, &id, fact, "confirm-delayed").await;
    let p = projection(f).await;
    let r = finish(f, "delayed-finish", None).await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "API only: newer rejection generation={} inbox={} delayed applied generation={} inbox={} confirm={} current={:?} stages={} finalize={} receipts={n}",
        active["generation"],
        active["state"],
        old["generation"],
        old["state"],
        status(&c),
        c.as_ref().ok().map(|x| &x["data"]["current"]),
        stages(&p),
        status(&r)
    );
    assert!(
        !c.as_ref().is_ok_and(|v| v["data"]["current"] == true)
            && p["merged"]["status"] != "satisfied"
            && n == 0
            && r.is_err()
    );
}

fn proof_batch(f: &Fixture, id: &str, len: usize) -> Vec<DeliveryRecord> {
    let mut b = f.rewritten_records(id);
    let DeliveryRecord::IntegrationContentProof(proof) = b[1].clone() else {
        unreachable!()
    };
    for n in 2..len {
        let mut other = proof.clone();
        other.observation_reference = format!("fixture://run/{n}");
        b.push(DeliveryRecord::IntegrationContentProof(other));
    }
    b
}
#[tokio::test]
async fn rewritten_result_accepts_full_batch_and_rejects_a_larger_input() {
    let f = integration_fixture::setup_content_integration().await;
    let id = dispatch(&f).await;
    let reservation = reserve(&f, "size").await.unwrap();
    let too_many = deliver(&f, &reservation, "large", proof_batch(&f, &id, 33)).await;
    assert!(too_many.is_err());
    let ok = deliver(&f, &reservation, "limit", proof_batch(&f, &id, 32))
        .await
        .unwrap();
    let list = ok["fact_ids"].as_array().unwrap();
    assert_eq!(list.len(), 32);
    let c = confirm(&f, &id, list[0].as_str().unwrap(), "confirm-full")
        .await
        .unwrap();
    assert_eq!(c["data"]["current"], true);
    assert_eq!(projection(&f).await["merged"]["status"], "satisfied");
    let details = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
        .await
        .unwrap();
    assert!(details.to_string().contains(list[1].as_str().unwrap()));
    finish(&f, "full", None).await.unwrap();
    assert_eq!(receipts(&f.admin).await, 1);
}
#[tokio::test]
async fn proof_cardinality_is_the_same_before_and_after_confirmation() {
    for count in [0, 2] {
        let f = integration_fixture::setup_content_integration().await;
        let id = dispatch(&f).await;
        let ids = f.ingest_records("content", proof_batch(&f, &id, 17)).await;
        let slot = if count == 0 { 1 } else { 16 };
        let original = envelope(&f, &ids[slot]).await;
        let changed = envelope(&f, &ids[if count == 0 { 16 } else { 1 }]).await;
        set_envelope(&f, &ids[slot], &changed).await;
        let first = confirm(&f, &id, &ids[0], "before").await;
        assert!(matches!(first, Err(PgError::EvidenceInvalid)));
        set_envelope(&f, &ids[slot], &original).await;
        confirm(&f, &id, &ids[0], "restored").await.unwrap();
        assert_eq!(projection(&f).await["merged"]["status"], "satisfied");
        set_envelope(&f, &ids[slot], &changed).await;
        assert!(expect_no_merge(&f, "after").await);
        set_envelope(&f, &ids[slot], &original).await;
        finish(&f, "restored-complete", None).await.unwrap();
    }
}
#[tokio::test]
async fn external_observation_behind_many_pending_heads() {
    let f = integration_fixture::setup_content_integration().await;
    let mut batch = Vec::new();
    for n in 0..23 {
        let DeliveryRecord::IntegrationObservation(mut o) = f.observation(
            "outside",
            if n == 0 {
                IntegrationOutcome::Applied
            } else {
                IntegrationOutcome::Pending
            },
        ) else {
            unreachable!()
        };
        o.request_id = None;
        o.external_reference = format!("fixture://independent/{n}");
        if n == 0 {
            f.ingest_record(
                "independent-applied",
                DeliveryRecord::IntegrationObservation(o),
            )
            .await;
        } else {
            batch.push(DeliveryRecord::IntegrationObservation(o));
        }
    }
    f.ingest_records("pending", batch).await;
    assert_eq!(projection(&f).await["merged"]["status"], "satisfied");
    one(&f.admin,"update awr_team.delivery_inbox set state='superseded' where event_id='independent-applied'").await;
    let v = projection(&f).await;
    eprintln!(
        "external observation rank=23, superseded stages={}",
        stages(&v)
    );
    assert_ne!(v["merged"]["status"], "satisfied");
}

#[tokio::test]
async fn claim_epoch_is_consistent_before_and_after_confirmation() {
    for integrated in [false, true] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.check("before-rotation", Passed).await;
        if integrated {
            f.integrate().await;
        }
        assert_eq!(neutral(f).await.unwrap()["selected_current"], true);
        let ctx = read(f, "work.prepare").await.unwrap();
        one(&f.admin,"update awr_team.claims c set coordinator_epoch='old' from awr_team.delivery_selections s where s.claim_id=c.id and s.work_id='a'").await;
        let n = neutral(f).await.unwrap();
        let p = projection(f).await;
        let res = reserve(f, "on-old-claim").await;
        let a = admit(f, "old-claim").await;
        let r = finish(f, "outdated", Some(&ctx)).await;
        let k = receipts(&f.admin).await;
        eprintln!(
            "already_confirmed={integrated} selected_current={} stages={} reserve={} prepare={} finalize={} receipts={k}",
            n["selected_current"],
            stages(&p),
            status(&res),
            status(&a),
            status(&r)
        );
        assert_eq!(n["selected_current"], false);
        assert!(
            n["facts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["current"] == false)
        );
        assert!(p["goal_closable"] == false && res.is_err() && a.is_err() && r.is_err() && k == 0);
        one(
            &f.admin,
            "update awr_team.claims set coordinator_epoch='epoch-a' where coordinator_epoch='old'",
        )
        .await;
        if !integrated {
            f.integrate().await;
        }
        finish(f, "claim-restored", None).await.unwrap();
    }
}
#[tokio::test]
async fn applied_verification_only_for_selection_and_prepare() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("needs-retest", Failed).await;
    let pass = f.check("corrected", Passed).await;
    change_inbox(f, &pass, "superseded").await;
    assert!(!marked_current(&neutral(f).await.unwrap(), &pass));
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    assert!(admit(f, "superseded-check").await.is_err());
    let view = read(f, "work.snapshot").await.unwrap();
    assert!(!view.to_string().contains("\"run_id\":\"corrected\""));
    change_inbox(f, &pass, "applied").await;
    assert!(marked_current(&neutral(f).await.unwrap(), &pass));
    assert_eq!(projection(f).await["verified"]["status"], "satisfied");
    admit(f, "applied-check").await.unwrap();
}

async fn check_drift(kind: VerificationOutcome, which: &str) -> bool {
    let s = active().await;
    let f = &s.f;
    let id = f.check("new-result", kind.clone()).await;
    let v = projection(f).await;
    assert_eq!(v["goal_closable"], false);
    let ctx = read(f, "work.prepare").await.unwrap();
    let mut obj = envelope(f, &id).await;
    let sql = "select h.slot=f.slot and i.state='applied' from awr_team.delivery_fact_heads h join awr_team.delivery_facts f on h.fact_id=f.id join awr_team.delivery_inbox i on f.inbox_id=i.id where h.slot=$1 and f.id=$2";
    let slot = awr_team::request_hash(&json!(["verification", "report"])).unwrap();
    assert!(
        f.admin
            .query_one(sql, &[&slot, &id])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    match which {
        "protocol" => obj["protocol"] = json!("future-version"),
        "source" => obj["record"]["data"]["provenance"]["source"] = json!("operator_recorded"),
        "binding" => obj["record"]["data"]["binding"]["contract_hash"] = json!("9".repeat(64)),
        "envelope" => obj["record"]["data"]["run_id"] = json!({"id":12}),
        "kind" => obj["record"]["kind"] = json!("other"),
        "check" => obj["record"]["data"]["check"] = Value::Null,
        "empty" => obj["record"]["data"]["check"] = json!(""),
        "renamed" => obj["record"]["data"]["check"] = json!("format"),
        "large" => {}
        _ => unreachable!(),
    }
    if which == "large" {
        large_time(f, &id).await;
    } else {
        set_envelope(f, &id, &obj).await;
    }
    let p = projection(f).await;
    let n = neutral(f).await;
    let snapshot = read(f, "work.snapshot").await;
    let result = finish(f, "check-drift", Some(&ctx)).await;
    let rows = receipts(&f.admin).await;
    let mut recovered = false;
    if result.is_err() {
        f.check("renewed", Passed).await;
        recovered = finish(f, "after-renewal", None).await.is_ok();
    }
    let current = n.as_ref().is_ok_and(|v| marked_current(v, &id));
    eprintln!(
        "outcome={kind:?} drift={which} slot=report before={} after={} neutral_current={current} snapshot={} finalize={} rows={rows} fresh_pass={recovered}",
        stages(&v),
        stages(&p),
        status(&snapshot),
        status(&result)
    );
    p["verified"]["status"] != "satisfied"
        && p["goal_closable"] == false
        && result.is_err()
        && rows == 0
        && recovered
}
#[tokio::test]
async fn nonpassing_results_keep_their_place_until_a_valid_rerun() {
    let mut lost = Vec::new();
    for outcome in [Failed, Running, Unknown] {
        for field in ["protocol", "source", "envelope", "binding", "large"] {
            if !check_drift(outcome.clone(), field).await {
                lost.push((outcome.clone(), field));
            }
        }
    }
    assert!(
        lost.is_empty(),
        "non-passing head lost or recovery refused {lost:?}"
    );
}
#[tokio::test]
async fn immutable_slot_survives_a_missing_or_changed_check_name() {
    let mut lost = Vec::new();
    for outcome in [Failed, Running, Unknown] {
        for field in ["check", "empty", "renamed", "kind"] {
            if !check_drift(outcome.clone(), field).await {
                lost.push((outcome.clone(), field));
            }
        }
    }
    assert!(
        lost.is_empty(),
        "verification head or renewal inconsistent {lost:?}"
    );
}
#[tokio::test]
async fn positive_envelope_checks_match_neutral_and_work_reads() {
    let mut issues = Vec::new();
    for field in ["protocol", "source", "check", "large"] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.check("prior-failure", Failed).await;
        let fact = f.check("next-pass", Passed).await;
        let mut env = envelope(f, &fact).await;
        match field {
            "protocol" => env["protocol_version"] = json!(530),
            "source" => env["record"]["data"]["provenance"]["source"] = json!("operator_recorded"),
            "check" => env["record"]["data"]["check"] = json!("unrelated"),
            _ => {}
        }
        if field == "large" {
            large_time(f, &fact).await;
        } else {
            set_envelope(f, &fact, &env).await;
        }
        let p = projection(f).await;
        let n = neutral(f).await;
        let current = n.as_ref().is_ok_and(|x| marked_current(x, &fact));
        let a = admit(f, "test-admission").await;
        let mut advertised = Vec::new();
        for op in [
            "work.prepare",
            "work.observe",
            "work.snapshot",
            "work.inbox",
        ] {
            let mut q = query(op);
            if op != "work.inbox" {
                q.work_id = Some("a".into());
            }
            let view = f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await;
            if view
                .as_ref()
                .is_ok_and(|v| v.to_string().contains("\"run_id\":\"next-pass\""))
            {
                advertised.push(op);
            }
            eprintln!("positive drift={field} {op}={}", status(&view));
        }
        eprintln!(
            "positive drift={field} stages={} neutral_current={current} check_visible={advertised:?} prepare_integration={}",
            stages(&p),
            status(&a)
        );
        if current || p["verified"]["status"] == "satisfied" || a.is_ok() || !advertised.is_empty()
        {
            issues.push(field);
        }
    }
    assert!(
        issues.is_empty(),
        "current positive shown on a mismatched basis {issues:?}"
    );
}

#[tokio::test]
async fn large_observation_and_proof_have_typed_results() {
    for pos in [0, 1] {
        let f = integration_fixture::setup_content_integration().await;
        let id = dispatch(&f).await;
        let ids = f.ingest_records("rewrite", f.rewritten_records(&id)).await;
        let original = envelope(&f, &ids[pos]).await;
        large_time(&f, &ids[pos]).await;
        let r = confirm(&f, &id, &ids[0], "large-number").await;
        let state: String = scalar(
            &f.admin,
            "select state from awr_team.delivery_integration_intents",
        )
        .await;
        assert!(r.is_err() && state == "dispatched");
        set_envelope(&f, &ids[pos], &original).await;
        confirm(&f, &id, &ids[0], "regular").await.unwrap();
        let ctx = read(&f, "work.prepare").await.unwrap();
        large_time(&f, &ids[pos]).await;
        let p = projection(&f).await;
        let n = neutral(&f).await;
        let d = f
            .store
            .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
            .await;
        let end = finish(&f, "after-change", Some(&ctx)).await;
        eprintln!(
            "large JSONB at batch index={pos} confirm={} state={state} neutral={} detail={} stages={} finalize={}",
            status(&r),
            status(&n),
            status(&d),
            stages(&p),
            status(&end)
        );
        assert!(
            p["merged"]["status"] != "satisfied" && end.is_err() && receipts(&f.admin).await == 0
        );
        set_envelope(&f, &ids[pos], &original).await;
        finish(&f, "repaired", None).await.unwrap();
    }
}

#[tokio::test]
async fn large_inbox_receipt_is_handled_by_inspection_readers() {
    let s = active().await;
    let f = &s.f;
    let id: String = scalar(
        &f.admin,
        "select id from awr_team.delivery_integration_intents",
    )
    .await;
    let cfg = f.config.clone();
    let check = |cfg: Config, id: String, detailed: bool| {
        tokio::spawn(async move {
            let api = DeliverySyncStore::from_config(cfg);
            if detailed {
                api.inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
                    .await
            } else {
                api.inspect(TENANT, PROJECT, SUPERVISOR, "a").await
            }
        })
    };
    for detailed in [false, true] {
        check(cfg.clone(), id.clone(), detailed)
            .await
            .unwrap()
            .unwrap();
    }
    one(&f.admin,"update awr_team.delivery_inbox i set receipt_json=jsonb_set(receipt_json,'{recorded_at_unix_ms}','1e415') from awr_team.delivery_facts a join awr_team.delivery_integration_intents d on a.id=d.confirmation_fact_id where a.inbox_id=i.id").await;
    let mut panics = Vec::new();
    for detailed in [false, true] {
        let result = check(cfg.clone(), id.clone(), detailed).await;
        let label = if detailed {
            "integration.inspect"
        } else {
            "neutral.inspect"
        };
        eprintln!(
            "{label} large receipt panic={} result={:?}",
            result.is_err(),
            result.as_ref().ok().map(status)
        );
        if result.is_err() {
            panics.push(label);
        }
    }
    assert!(
        panics.is_empty(),
        "JSONB receipt caused a task panic {panics:?}"
    );
}

#[tokio::test]
async fn large_receipt_does_not_interrupt_fact_event_replay() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    let rid = reserve(f, "reserved-for-replay").await.unwrap();
    let r = f.observation("independent-1", IntegrationOutcome::Applied);
    let mut req = IngestDeliveryFacts {
        request_id: "first-recording".into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        inspection_id: rid,
        event_id: "same-event".into(),
        records: vec![DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record: r,
        }],
    };
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
        .await
        .unwrap();
    req.request_id = "repeat-before".into();
    let replay = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
        .await
        .unwrap();
    assert_eq!(replay["data"]["event_replayed"], true);
    one(&f.admin,"update awr_team.delivery_inbox set receipt_json=jsonb_set(receipt_json,'{recorded_at_unix_ms}','1e420') where event_id='same-event'").await;
    let store = DeliverySyncStore::from_config(f.config.clone());
    req.request_id = "repeat-after".into();
    let reply =
        tokio::spawn(async move { store.ingest_facts(TENANT, PROJECT, WORKER, req).await }).await;
    let n: i64 = scalar(
        &f.admin,
        "select count(*) from awr_team.delivery_inbox where event_id='same-event'",
    )
    .await;
    eprintln!(
        "event replay large receipt panic={} unique_rows={n}",
        reply.is_err()
    );
    assert!(reply.is_ok() && n == 1);
}

async fn reconciliation_fixture() -> SourceFixture {
    let s = active().await;
    let db = &s.f.admin;
    one(
        db,
        "update awr_team.actors set kind='human' where id='supervisor'",
    )
    .await;
    one(db,"update awr_team.project_memberships set business_roles=null,role='admin' where actor_id='supervisor'").await;
    assert!(db.execute("update awr_team.workstream_grants set can_reconcile_execution=true,can_manage=true where client_id='cli-supervisor'",&[]).await.unwrap()>0);
    s
}
async fn execution(f: &Fixture) -> Value {
    let mut q = query("execution.inspect");
    q.work_id = Some("a".into());
    q.execution_id = Some(
        scalar(
            &f.admin,
            "select id from awr_team.executions where work_id='a'",
        )
        .await,
    );
    f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await.unwrap()["data"].clone()
}
async fn reconcile(f: &Fixture, key: &str, outcome: &str, stopped: Option<bool>) -> Value {
    let run = execution(f).await;
    let h = read(f, "work.prepare").await.unwrap();
    let row=f.admin.query_one("select input_digest,result_digest,environment_digest,observed_paths_json from awr_team.executions where id=$1",&[&run["execution_id"].as_str().unwrap()]).await.unwrap();
    let mut facts = json!({"note":"Compared the recorded output with the completed work.","outcome":outcome,
        "input_digest":row.get::<_,String>(0),"output_digest":row.get::<_,String>(1),
        "environment_digest":row.get::<_,String>(2),"observed_paths":row.get::<_,Value>(3)});
    if let Some(b) = stopped {
        facts["executor_stopped"] = json!(b);
    }
    action(&f.reads,SUPERVISOR,"session-supervisor",key,"execution.reconcile",
        json!({"execution_id":run["execution_id"],"expected_work_version":h["data"]["runtime"]["work_version"],
        "expected_execution_version":run["execution_version"],"facts":facts,
        "reviewed_receipt_id":run["latest_receipt"]["receipt_id"],
        "clear_recovery_block":outcome=="succeeded" && stopped!=Some(false)}),Some(&h)).await.unwrap_or_else(|e|panic!("reconcile {key} {outcome}/{stopped:?} failed: {e:?}"))
}
async fn receipt_data(db: &Client, id: &str) -> Value {
    let row = db
        .query_one(
            "select payload_json,digest from awr_team.execution_receipts where id=$1",
            &[&id],
        )
        .await
        .unwrap();
    let data: Value = row.get(0);
    assert_eq!(
        awr_team::request_hash(&data).unwrap(),
        row.get::<_, String>(1)
    );
    data
}
async fn replace_receipt(db: &Client, id: &str, body: &Value) {
    let checksum = awr_team::request_hash(body).unwrap();
    assert_eq!(
        db.execute(
            "update awr_team.execution_receipts set payload_json=$2,digest=$3 where id=$1",
            &[&id, body, &checksum]
        )
        .await
        .unwrap(),
        1
    );
}
async fn check_receipt_change(
    f: &Fixture,
    receipt: &str,
    label: &str,
    change: impl FnOnce(&mut Value),
) -> bool {
    let prior = receipt_data(&f.admin, receipt).await;
    let mut altered = prior.clone();
    change(&mut altered);
    assert_ne!(altered, prior);
    let ctx = read(f, "work.prepare").await.unwrap();
    replace_receipt(&f.admin, receipt, &altered).await;
    let current = projection(f).await;
    let done = finish(f, label, Some(&ctx)).await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "{label} internally consistent digest, stages={} finalize={} rows={n}",
        stages(&current),
        status(&done)
    );
    replace_receipt(&f.admin, receipt, &prior).await;
    current["approved"]["status"] != "satisfied" && done.is_err() && n == 0
}
#[tokio::test]
async fn reconciliation_walk_handles_reverse_time_and_known_and_unknown_links() {
    let s = reconciliation_fixture().await;
    let f = &s.f;
    for j in 0..11 {
        let (outcome, stop) = match j % 4 {
            0 => ("succeeded", Some(false)),
            1 => ("unknown", Some(true)),
            2 => ("unknown", None),
            _ => ("succeeded", Some(true)),
        };
        let v = reconcile(f, &format!("recheck-{j}"), outcome, stop).await;
        let settled = j % 4 == 3;
        assert_eq!(v["effects_settled"], settled);
        assert_eq!(v["recovery_blocked"], !settled);
        f.admin.execute("update awr_team.execution_receipts set created_at=timestamptz '2026-01-01 00:00:00Z' - (payload_json->>'execution_version')::integer * interval '2 minutes'",&[]).await.unwrap();
        assert_eq!(
            execution(f).await["latest_receipt"]["receipt_id"],
            v["receipt_id"]
        );
        if !settled {
            assert!(finish(f, &format!("incomplete-{j}"), None).await.is_err());
            assert_eq!(receipts(&f.admin).await, 0);
        }
    }
    let terminal = reconcile(f, "last-verified", "succeeded", Some(true)).await;
    assert_eq!(terminal["state"], "succeeded");
    let p = projection(f).await;
    let r = finish(f, "after-chain", None).await;
    eprintln!(
        "mixed chain backwards time version={} stages={} finalize={}",
        terminal["execution_version"],
        stages(&p),
        status(&r)
    );
    assert!(p["goal_closable"] == true && r.is_ok() && receipts(&f.admin).await == 1);
}
#[tokio::test]
async fn malformed_links_and_workspace_declarations_do_not_settle() {
    let s = reconciliation_fixture().await;
    let f = &s.f;
    let root = execution(f).await["latest_receipt"]["receipt_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let settled = reconcile(f, "settled", "succeeded", Some(true)).await;
    reconcile(f, "initial-unsettled", "succeeded", Some(false)).await;
    let uncertain = reconcile(f, "working", "unknown", Some(false)).await;
    let terminal = reconcile(f, "terminal", "succeeded", Some(true)).await;
    let refs = [settled, uncertain, terminal];
    for (index, field, bad) in [
        (0, "executor_stopped", json!(false)),
        (0, "outcome", json!("unknown")),
        (1, "effects_settled", json!("false")),
        (1, "executor_stopped", json!(0)),
        (1, "outcome", json!("other")),
        (1, "execution_version", json!("not-a-version")),
        (2, "effects_settled", Value::Null),
        (2, "executor_stopped", Value::Null),
        (2, "reviewed_receipt_id", json!(root)),
        (2, "outcome", json!("unknown")),
    ] {
        let id = refs[index]["receipt_id"].as_str().unwrap();
        let name = format!("link-{index}-{field}");
        assert!(
            check_receipt_change(f, id, &name, |v| v[field] = bad).await,
            "{name}"
        );
    }
    for (field, bad) in [
        ("expected_fence", json!("900")),
        ("no_external_effects", json!(false)),
        ("workspace_id", json!("other")),
        ("executor_stopped", json!("true")),
    ] {
        assert!(
            check_receipt_change(
                f,
                &root,
                &format!("root-{field}"),
                |v| v["workspace_settlement"][field] = bad
            )
            .await
        );
    }
    assert_eq!(projection(f).await["goal_closable"], true);
    finish(f, "repaired-chain", None).await.unwrap();
}
#[tokio::test]
async fn retained_workspace_fields_are_still_authoritative_after_recovery() {
    let s = reconciliation_fixture().await;
    let f = &s.f;
    let root = execution(f).await["latest_receipt"]["receipt_id"]
        .as_str()
        .unwrap()
        .to_owned();
    reconcile(f, "initial-unsettled", "succeeded", Some(false)).await;
    reconcile(f, "uncertain", "unknown", Some(false)).await;
    reconcile(f, "settled", "succeeded", Some(true)).await;
    assert!(
        !scalar::<bool>(
            &f.admin,
            "select workspace_effects_settled from awr_team.executions where work_id='a'"
        )
        .await
    );
    assert!(
        check_receipt_change(f, &root, "partial-workspace", |v| {
            assert_eq!(v["effects_settled"], true);
            v.as_object_mut()
                .unwrap()
                .remove("settlement_scope")
                .unwrap();
            v["effects_settled"] = json!("true");
            v["workspace_settlement"]["expected_fence"] = json!("900");
        })
        .await
    );
}
#[tokio::test]
async fn execution_epoch_copy_agrees_with_activation() {
    let s = reconciliation_fixture().await;
    let f = &s.f;
    let receipt = reconcile(f, "reconciled", "succeeded", Some(true)).await;
    let rid = receipt["receipt_id"].as_str().unwrap();
    assert!(
        check_receipt_change(f, rid, "execution-epoch", |v| {
            assert_eq!(v["execution_coordinator_epoch"], "epoch-a");
            v["execution_coordinator_epoch"] = json!("previous");
        })
        .await
    );
}
async fn activate_change(s: &SourceFixture) -> PgResult<()> {
    release_for_change(s).await?;
    activate_released(s).await
}
async fn release_for_change(s: &SourceFixture) -> PgResult<()> {
    let f = &s.f;
    action(
        &f.reads,
        A,
        "session-a",
        "handover",
        "claim.release",
        json!({"claim_id":f.selection.claim_id,
        "expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version}),
        None,
    )
    .await?;
    Ok(())
}
async fn activate_released(s: &SourceFixture) -> PgResult<()> {
    let f = &s.f;
    let path = s.root.0.join("ledger.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        path,
        text.replace("paths: [src/api]", "paths: [src/api, docs/notes]"),
    )
    .unwrap();
    let source = awr_source::prepare_publish_from_server_directory(
        &s.root.0,
        "ledger.yaml",
        PROJECT,
        &Default::default(),
    )
    .unwrap();
    let store = SourceStore::from_config(f.config.clone());
    let (c, _) = store
        .ingest_publish_candidate(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "supervisor".into(),
            parser_version: source.parser_version,
            files: source
                .files
                .into_iter()
                .map(|x| SourceFile {
                    path: x.path,
                    bytes: x.bytes,
                })
                .collect(),
        })
        .await?;
    store
        .approve(
            TENANT,
            PROJECT,
            &c.proposal_id,
            "integrator",
            &c.manifest_digest,
        )
        .await?;
    let plan = awr_team::SourceActivationPlan {
        candidate_digest: c.manifest_digest.clone(),
        approved_candidate_digest: c.manifest_digest,
        expected_authority_epoch: c.base_epoch,
        parser_version: c.parser_version,
    };
    store
        .activate_workstreams(TENANT, PROJECT, "supervisor", &c.proposal_id, &plan)
        .await
        .map(drop)
}
#[tokio::test]
async fn activation_uses_the_version_and_validates_the_terminal_link() {
    for change in ["none", "stop", "epoch", "version"] {
        let s = reconciliation_fixture().await;
        let f = &s.f;
        reconcile(f, "initial-unsettled", "succeeded", Some(false)).await;
        reconcile(f, "observed", "unknown", Some(false)).await;
        let r = reconcile(f, "checked", "succeeded", Some(true)).await;
        let rid = r["receipt_id"].as_str().unwrap();
        f.admin.execute("update awr_team.execution_receipts set created_at=clock_timestamp() + interval '1 hour' where receipt_kind='caller_asserted'",&[]).await.unwrap();
        assert_eq!(execution(f).await["latest_receipt"]["receipt_id"], rid);
        let mut body = receipt_data(&f.admin, rid).await;
        match change {
            "none" => {}
            "stop" => body["executor_stopped"] = json!([]),
            "epoch" => body["execution_coordinator_epoch"] = json!("previous"),
            "version" => body["execution_version"] = json!("0"),
            _ => unreachable!(),
        }
        replace_receipt(&f.admin, rid, &body).await;
        let p = projection(f).await;
        let a = activate_change(&s).await;
        let current: String = scalar(
            &f.admin,
            "select active_snapshot_id from awr_team.projects where tenant_id='reader-tenant'",
        )
        .await;
        eprintln!(
            "change={change} stages={} activate={} snapshot_changed={}",
            stages(&p),
            status(&a),
            current != f.set.source_snapshot_id
        );
        assert_eq!(a.is_ok(), change == "none");
        assert_eq!(current != f.set.source_snapshot_id, change == "none");
        if change != "none" {
            assert!(matches!(a, Err(PgError::RecoveryBlocked)));
        }
    }
}

const REPORT: &[u8] = b"Shipment totals checked against warehouse receipts.";
fn report_hash() -> String {
    format!("{:x}", Sha256::digest(REPORT))
}
struct ReviewCase {
    _guard: std::sync::MutexGuard<'static, ()>,
    db: Client,
    cfg: Config,
    stream: WorkstreamReadStore,
    legacy: ReviewStore,
    contract: WorkContract,
}
impl ReviewCase {
    async fn start(ordinary: bool) -> Self {
        let (guard, db, name, stream) = setup().await;
        enable_writes(&db).await;
        let cfg = common::with_app_role(&common::test_config(), &name);
        let mut contract: WorkContract = serde_json::from_value(
            prepare(&stream, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        contract.verification_requirements = vec!["report".into()];
        contract.completion_policy = if ordinary {
            "ordinary_confirm"
        } else {
            "independent_review"
        }
        .into();
        contract.required_completion_stages = if ordinary {
            vec![CompletionStage::Verified]
        } else {
            vec![
                CompletionStage::Implemented,
                CompletionStage::Verified,
                CompletionStage::Approved,
            ]
        };
        let hash = contract.hash().unwrap();
        assert_eq!(db.execute("update awr_team.work_contracts set contract_hash=$1,contract_json=$2 where work_id='a'",&[&hash,&json!(contract)]).await.unwrap(),1);
        db.batch_execute("insert into awr_team.actors(tenant_id,id,kind,display_name,status) values('reader-tenant','warehouse','system','Warehouse','active');
        insert into awr_team.project_memberships(tenant_id,project_id,actor_id,role) values('reader-tenant','reader-project','warehouse','admin');
        update awr_team.project_memberships set role='developer',independent_review=true,membership_version=membership_version+1 where actor_id='reviewer';
        update awr_team.workstream_grants set can_manage=true where client_id='cli-a';
        insert into awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
            select tenant_id,project_id,'reviewer','review-terminal',workstream_id,authority_version,true,true from awr_team.workstream_grants where client_id='cli-a';
        insert into awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
            select tenant_id,project_id,'session-inspect',scope_id,work_id,'reviewer','review-terminal','inspection','active',workstream_id,ownership_version from awr_team.sessions where id='session-a';
        update awr_team.workstream_modes set enabled=false where tenant_id='reader-tenant';").await.unwrap();
        db.execute("insert into awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) values($1,'integration-reviewer','reviewer','review-terminal',$2)",&[&TENANT,&workstream_credential_hash(REVIEWER).unwrap()]).await.unwrap();
        if !ordinary {
            db.execute("insert into awr_team.executions(tenant_id,project_id,id,scope_id,work_id,executor_actor_id,contract_hash,input_digest,result_digest,coordinator_epoch,state,fence) values($1,$2,'tally','main','a','warehouse',$3,$4,$5,'epoch-a','succeeded',1)",&[&TENANT,&PROJECT,&hash,&INPUT,&report_hash()]).await.unwrap();
        }
        Self {
            _guard: guard,
            db,
            legacy: ReviewStore::from_config(cfg.clone()),
            cfg,
            stream,
            contract,
        }
    }
    async fn record(&self, note: &str) -> String {
        let run = (self.contract.completion_policy != "ordinary_confirm").then_some("tally");
        let body =
            json!({"note":note,"check":"report","output_digest":report_hash(),"passed":true});
        self.legacy
            .record_evidence(
                TENANT,
                PROJECT,
                "warehouse",
                "a",
                &self.contract.hash().unwrap(),
                None,
                &body,
                Some(REPORT),
                Some(INPUT),
                false,
                run,
            )
            .await
            .unwrap()
            .id
    }
    async fn mode(&self, ws: bool) {
        assert_eq!(self.db.execute("update awr_team.workstream_modes set enabled=$1 where tenant_id=$2 and project_id=$3",&[&ws,&TENANT,&PROJECT]).await.unwrap(),1);
    }
    async fn open(&self, ws: bool, e: &str, key: &str) -> PgResult<String> {
        if ws {
            action(
                &self.stream,
                A,
                "session-a",
                key,
                "review.open",
                json!({"evidence_id":e}),
                None,
            )
            .await
            .map(|v| v["round_id"].as_str().unwrap().into())
        } else {
            self.legacy
                .open_review(TENANT, PROJECT, "agent", "a", e)
                .await
                .map(|r| r.id)
        }
    }
    async fn decide(&self, ws: bool, round: &str, key: &str) -> PgResult<()> {
        let reason = "All shipment totals match the supporting records.";
        if ws {
            action(
                &self.stream,
                REVIEWER,
                "session-inspect",
                key,
                "review.decide",
                json!({"round_id":round,"decision":"approve","reason":reason}),
                None,
            )
            .await
            .map(drop)
        } else {
            self.legacy
                .decide_review(TENANT, PROJECT, "reviewer", round, "approve", reason)
                .await
                .map(drop)
        }
    }
    async fn complete(&self, ws: bool, e: &str, key: &str) -> PgResult<()> {
        if ws {
            action(
                &self.stream,
                A,
                "session-a",
                key,
                "work.complete",
                json!({"evidence_id":e,"context_complete":true}),
                None,
            )
            .await
            .map(drop)
        } else {
            self.legacy
                .complete(
                    TENANT, PROJECT, "agent", "cli-a", key, "a", "main", e, None, true,
                )
                .await
                .map(drop)
        }
    }
    async fn approved(ws: bool) -> (Self, String, String) {
        let case = Self::start(false).await;
        let e = case.record("verified").await;
        case.mode(ws).await;
        let id = case.open(ws, &e, "initial-open").await.unwrap();
        case.decide(ws, &id, "initial-review").await.unwrap();
        assert_eq!(project(&case.cfg).await.unwrap()["goal_closable"], true);
        (case, e, id)
    }
    async fn set_body(&self, body: &Value) {
        assert_eq!(
            self.db
                .execute(
                    "update awr_team.work_contracts set contract_json=$1 where work_id='a'",
                    &[body]
                )
                .await
                .unwrap(),
            1
        );
    }
}
#[tokio::test]
async fn read_and_write_paths_agree_on_a_changed_acceptance_body() {
    let mut issues = Vec::new();
    for ws in [true, false] {
        let c = ReviewCase::start(false).await;
        let e = c.record("initial").await;
        c.mode(ws).await;
        let mut changed = c.contract.clone();
        changed
            .acceptance
            .push("Compare the carrier receipt.".into());
        assert_ne!(changed.hash().unwrap(), c.contract.hash().unwrap());
        let valid = json!(c.contract);
        let body = json!(changed);
        let opener = if ws {
            Some(prepare(&c.stream, A, "a").await)
        } else {
            None
        };
        c.set_body(&body).await;
        let open = if let Some(header) = opener {
            action(
                &c.stream,
                A,
                "session-a",
                "changed-open",
                "review.open",
                json!({"evidence_id":e}),
                Some(&header),
            )
            .await
            .map(drop)
        } else {
            c.open(false, &e, "changed-open").await.map(drop)
        };
        c.set_body(&valid).await;
        let id = c.open(ws, &e, "valid-open").await.unwrap();
        let reviewer = if ws {
            Some(prepare(&c.stream, REVIEWER, "a").await)
        } else {
            None
        };
        c.set_body(&body).await;
        let vote = if let Some(header) = reviewer {
            action(
                &c.stream,
                REVIEWER,
                "session-inspect",
                "changed-vote",
                "review.decide",
                json!({"round_id":id,"decision":"approve","reason":"The shipment records agree."}),
                Some(&header),
            )
            .await
            .map(drop)
        } else {
            c.decide(false, &id, "changed-vote").await
        };
        c.set_body(&valid).await;
        c.decide(ws, &id, "valid-vote").await.unwrap();
        let h = if ws {
            Some(prepare(&c.stream, A, "a").await)
        } else {
            None
        };
        c.set_body(&body).await;
        let p = project(&c.cfg).await;
        if ws {
            let mut q = query("review.inspect");
            q.work_id = Some("a".into());
            q.review_round_id = Some(id.clone());
            let r = c.stream.query(TENANT, PROJECT, REVIEWER, q).await;
            eprintln!(
                "historical review.inspect on changed body={} round_state={:?}",
                status(&r),
                r.as_ref().ok().map(|v| &v["data"]["review"]["state"])
            );
        }
        let result = if let Some(header) = h {
            action(
                &c.stream,
                A,
                "session-a",
                "changed-end",
                "work.complete",
                json!({"evidence_id":e,"context_complete":true}),
                Some(&header),
            )
            .await
            .map(drop)
        } else {
            c.complete(false, &e, "changed-end").await
        };
        eprintln!(
            "acceptance changed ws={ws} open={} approve={} projection={:?} complete={} receipts={}",
            status(&open),
            status(&vote),
            p.as_ref().ok().map(stages),
            status(&result),
            receipts(&c.db).await
        );
        if open.is_ok()
            || vote.is_ok()
            || result.is_ok()
            || p.as_ref().is_ok_and(|v| v["goal_closable"] == true)
        {
            issues.push(ws);
        }
        if result.is_err() {
            c.set_body(&valid).await;
            c.complete(ws, &e, "original-body").await.unwrap();
        }
    }
    assert!(
        issues.is_empty(),
        "changed contract still received credit {issues:?}"
    );
}
#[tokio::test]
async fn incomplete_typed_contract_cannot_turn_into_a_legacy_contract() {
    let (c, e, _) = ReviewCase::approved(false).await;
    let mut body = json!(c.contract);
    assert!(body["codec"].is_string());
    body.as_object_mut().unwrap().remove("work_id").unwrap();
    c.set_body(&body).await;
    let result = c.complete(false, &e, "missing-work").await;
    let n = receipts(&c.db).await;
    eprintln!(
        "typed contract missing work_id, codec={} legacy complete={} receipts={n}",
        body["codec"],
        status(&result)
    );
    assert!(result.is_err() && n == 0);
}
#[tokio::test]
async fn unreadable_or_inconsistent_replacement_preserves_approved_evidence() {
    for ws in [false, true] {
        let (c, e, round) = ReviewCase::approved(ws).await;
        for (i, assignment) in [
            "content=null",
            "byte_length=byte_length+1",
            "sha256=repeat('8',64)",
            "content=decode('010203','hex')",
            "payload",
        ]
        .iter()
        .enumerate()
        {
            c.mode(false).await;
            let id = c.record(&format!("revision-{i}")).await;
            c.mode(ws).await;
            let body: Value =
                c.db.query_one(
                    "select payload_json from awr_team.evidence where id=$1",
                    &[&id],
                )
                .await
                .unwrap()
                .get(0);
            let sql = if *assignment == "payload" {
                "update awr_team.evidence set payload_json=payload_json || '{\"note\":\"revised\"}' where id=$1".to_owned()
            } else {
                format!(
                    "update awr_team.artifacts set {assignment} where id=(select artifact_id from awr_team.evidence where id=$1)"
                )
            };
            assert_eq!(c.db.execute(&sql, &[&id]).await.unwrap(), 1);
            let result = c.open(ws, &id, &format!("other-{i}")).await;
            let state: String =
                c.db.query_one(
                    "select state from awr_team.review_rounds where id=$1",
                    &[&round],
                )
                .await
                .unwrap()
                .get(0);
            eprintln!(
                "ws={ws} replacement={assignment} open={} original={state}",
                status(&result)
            );
            assert!(matches!(result, Err(PgError::EvidenceInvalid)) && state == "approved");
            // Restore only the newer check so its unreadable data cannot independently block completion.
            assert_eq!(c.db.execute("update awr_team.artifacts set sha256=$2,content=$3,byte_length=$4 where id=(select artifact_id from awr_team.evidence where id=$1)",&[&id,&report_hash(),&REPORT,&(REPORT.len() as i64)]).await.unwrap(),1);
            assert_eq!(
                c.db.execute(
                    "update awr_team.evidence set payload_json=$2 where id=$1",
                    &[&id, &body]
                )
                .await
                .unwrap(),
                1
            );
        }
        assert_eq!(
            scalar::<i64>(&c.db, "select count(*) from awr_team.review_rounds").await,
            1
        );
        c.complete(ws, &e, "keep-original").await.unwrap();
        assert_eq!(receipts(&c.db).await, 1);
    }
}
#[tokio::test]
async fn artifact_readability_is_rechecked_at_vote_and_completion() {
    for ws in [true, false] {
        let c = ReviewCase::start(false).await;
        let e = c.record("before").await;
        c.mode(ws).await;
        let round = c.open(ws, &e, "opened").await.unwrap();
        one(
            &c.db,
            "update awr_team.artifacts set byte_length=byte_length+1 where id in (select artifact_id from awr_team.evidence where work_id='a' and created_by='warehouse')",
        )
        .await;
        let d = c.decide(ws, &round, "unreadable").await;
        assert!(d.is_err());
        assert_eq!(
            scalar::<i64>(&c.db, "select count(*) from awr_team.review_decisions").await,
            0
        );
        one(
            &c.db,
            "update awr_team.artifacts set byte_length=byte_length-1 where id in (select artifact_id from awr_team.evidence where work_id='a' and created_by='warehouse')",
        )
        .await;
        c.decide(ws, &round, "readable").await.unwrap();
        one(
            &c.db,
            "update awr_team.artifacts set byte_length=byte_length+1 where id in (select artifact_id from awr_team.evidence where work_id='a' and created_by='warehouse')",
        )
        .await;
        let p = project(&c.cfg).await.unwrap();
        let end = c.complete(ws, &e, "recheck").await;
        eprintln!(
            "artifact length changed ws={ws} decide={} stages={} complete={}",
            status(&d),
            stages(&p),
            status(&end)
        );
        assert!(end.is_err() && p["goal_closable"] == false && receipts(&c.db).await == 0);
        one(
            &c.db,
            "update awr_team.artifacts set byte_length=byte_length-1 where id in (select artifact_id from awr_team.evidence where work_id='a' and created_by='warehouse')",
        )
        .await;
        c.complete(ws, &e, "repaired").await.unwrap();
    }
}
#[tokio::test]
async fn conflicting_or_shared_author_identity_cannot_earn_independent_credit() {
    for ws in [true, false] {
        for count in [1, 2] {
            let c = ReviewCase::start(false).await;
            let e = c.record("author review").await;
            c.mode(ws).await;
            c.db.batch_execute("insert into awr_team.persons(tenant_id,project_id,id,display_name,status)
                values('reader-tenant','reader-project','reviewer','Reviewer','active'),('reader-tenant','reader-project','partner','Partner','active') on conflict do nothing").await.unwrap();
            for i in 0..count {
                let person = ["reviewer", "partner"][i];
                c.db.execute("insert into awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) values($1,$2,$3,$4,'agent','active')",&[&TENANT,&PROJECT,&format!("person-{i}"),&person]).await.unwrap();
            }
            let round = c.open(ws, &e, "same-person").await;
            let mut accepted = false;
            eprintln!("ws={ws} author bindings={count} open={}", status(&round));
            if let Ok(id) = &round {
                let d = c.decide(ws, id, "try-vote").await;
                let pin: Option<String> =
                    c.db.query_one(
                        "select author_person_id from awr_team.review_rounds where id=$1",
                        &[id],
                    )
                    .await
                    .unwrap()
                    .get(0);
                eprintln!(
                    "ws={ws} bindings={count} pin={pin:?} decision={}",
                    status(&d)
                );
                accepted = d.is_ok();
                if count == 2 {
                    assert!(pin.is_none());
                }
            }
            let result = c.complete(ws, &e, "without-review").await;
            assert!(!accepted && result.is_err() && receipts(&c.db).await == 0);
        }
    }
}
#[tokio::test]
async fn selected_evidence_without_execution_does_not_replace_the_real_round() {
    let mut issues = Vec::new();
    for ws in [true, false] {
        let s = active().await;
        let f = &s.f;
        let args = json!({"input_digest":INPUT,"artifact_text":CONTENT,"dirty_tree":false,
            "payload":{"check":"report","passed":true,"note":"additional record","output_digest":f.selection.candidate.manifest.entries[0].sha256,"delivery_candidate_digest":f.request.candidate_digest}});
        let ev = action(
            &f.reads,
            A,
            "session-a",
            "also-record",
            "evidence.submit",
            args,
            None,
        )
        .await
        .unwrap();
        let e = ev["evidence_id"].as_str().unwrap();
        assert!(
            f.admin
                .query_one(
                    "select execution_id is null from awr_team.evidence where id=$1",
                    &[&e]
                )
                .await
                .unwrap()
                .get::<_, bool>(0)
        );
        let legacy = ReviewStore::from_config(f.config.clone());
        if !ws {
            one(&f.admin,"update awr_team.workstream_modes set enabled=false where tenant_id='reader-tenant' and project_id='reader-project'").await;
        }
        let result = if ws {
            action(
                &f.reads,
                A,
                "session-a",
                "without-execution",
                "review.open",
                json!({"evidence_id":e}),
                None,
            )
            .await
            .map(|v| v["round_id"].as_str().unwrap().to_owned())
        } else {
            legacy
                .open_review(TENANT, PROJECT, "agent", "a", e)
                .await
                .map(|x| x.id)
        };
        let previous: String = f
            .admin
            .query_one(
                "select state from awr_team.review_rounds where id=$1",
                &[&f.request.review_round_id],
            )
            .await
            .unwrap()
            .get(0);
        if let Ok(id) = &result {
            let d = legacy
                .decide_review(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    id,
                    "approve",
                    "The attachment is readable.",
                )
                .await;
            eprintln!("legacy vote={}", status(&d));
        }
        if !ws {
            one(&f.admin,"update awr_team.workstream_modes set enabled=true where tenant_id='reader-tenant' and project_id='reader-project'").await;
        }
        let p = projection(f).await;
        let r = finish(f, "original-selected", None).await;
        eprintln!(
            "selected null execution ws={ws} open={} prior_round={previous} stages={} original_finalize={} receipts={}",
            status(&result),
            stages(&p),
            status(&r),
            receipts(&f.admin).await
        );
        if result.is_ok() || previous != "approved" || r.is_err() {
            issues.push(ws);
        }
    }
    assert!(
        issues.is_empty(),
        "selected evidence admitted or valid approval lost {issues:?}"
    );
}

async fn duplicate_epoch(db: &Client, id: &str, value: &Value) {
    let sql="insert into awr_team.events (tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json)
        select tenant_id,project_id,'later-copy',project_revision,event_index+101,event_type,actor_id,work_id,jsonb_set(payload_json,'{coordinator_epoch}',$2)
        from awr_team.events where event_type='evidence.recorded' and payload_json->>'evidence_id'=$1";
    assert_eq!(db.execute(sql, &[&id, value]).await.unwrap(), 1);
}
#[tokio::test]
async fn empty_and_null_event_epochs_do_not_change_the_last_known_fact() {
    for ws in [true, false] {
        for old in [false, true] {
            let c = ReviewCase::start(true).await;
            let id = c.record("event report").await;
            c.mode(ws).await;
            if old {
                one(&c.db,"update awr_team.events set payload_json=payload_json || '{\"coordinator_epoch\":\"previous\"}' where event_type='evidence.recorded'").await;
            }
            let before = project(&c.cfg).await.unwrap();
            assert_eq!(before["goal_closable"], !old);
            for copy in [Value::Null, json!("")] {
                duplicate_epoch(&c.db, &id, &copy).await;
                assert_eq!(stages(&project(&c.cfg).await.unwrap()), stages(&before));
                if old {
                    assert!(
                        c.complete(
                            ws,
                            &id,
                            if copy.is_null() {
                                "null-event"
                            } else {
                                "blank-event"
                            }
                        )
                        .await
                        .is_err()
                    );
                }
                one(&c.db, "delete from awr_team.events where id='later-copy'").await;
            }
            duplicate_epoch(&c.db, &id, &Value::Null).await;
            let result = c.complete(ws, &id, "final-event").await;
            eprintln!(
                "ws={ws} prior_stale={old} duplicate=null complete={} rows={}",
                status(&result),
                receipts(&c.db).await
            );
            assert_eq!(result.is_ok(), !old);
            assert_eq!(receipts(&c.db).await, if old { 0 } else { 1 });
        }
    }
}

#[tokio::test]
async fn non_string_duplicate_is_not_a_string_epoch() {
    let mut bad = Vec::new();
    for ws in [true, false] {
        for duplicate in [json!(37), json!(true)] {
            let c = ReviewCase::start(true).await;
            let id = c.record("original epoch").await;
            let project_epoch = duplicate.to_string();
            assert_eq!(c.db.execute("update awr_team.projects set coordinator_epoch=$1 where tenant_id=$2 and id=$3",&[&project_epoch,&TENANT,&PROJECT]).await.unwrap(),1);
            c.mode(ws).await;
            let p0 = project(&c.cfg).await.unwrap();
            let first = c.complete(ws, &id, "earlier-epoch").await;
            assert!(first.is_err() && p0["goal_closable"] == false && receipts(&c.db).await == 0);
            duplicate_epoch(&c.db, &id, &duplicate).await;
            let p = project(&c.cfg).await.unwrap();
            let result = c.complete(ws, &id, "after-copy").await;
            let n = receipts(&c.db).await;
            eprintln!(
                "ws={ws} project_epoch={project_epoch:?} duplicate_json={duplicate} initial={} before={} after={} complete={} rows={n}",
                status(&first),
                stages(&p0),
                stages(&p),
                status(&result)
            );
            if p["goal_closable"] == true || n != 0 || result.is_ok() {
                bad.push((ws, duplicate));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "non-string duplicate restored a stale report {bad:?}"
    );
}
#[tokio::test]
async fn selected_event_duplicate_rechecks_the_submission_without_changing_history() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    let extra=action(&f.reads,A,"session-a","extra","evidence.submit",json!({"input_digest":INPUT,"artifact_text":CONTENT,"dirty_tree":false,
        "payload":{"delivery_candidate_digest":f.request.candidate_digest,"output_digest":f.selection.candidate.manifest.entries[0].sha256,"note":"attachment"}}),None).await.unwrap();
    let id = extra["evidence_id"].as_str().unwrap();
    let before = neutral(f).await.unwrap();
    assert_eq!(before["submission"]["candidate_current"], true);
    for copy in [json!(""), Value::Null, json!({}), json!([1]), json!(false)] {
        duplicate_epoch(&f.admin, id, &copy).await;
        let view = neutral(f).await.unwrap();
        eprintln!(
            "selected event copy={copy} candidate_current={} reason={}",
            view["submission"]["candidate_current"], view["submission"]["reason"]
        );
        if copy.is_null() || copy == "" {
            assert_eq!(view["submission"]["candidate_current"], true);
        } else {
            assert_ne!(view["submission"]["candidate_current"], true);
        }
        one(
            &f.admin,
            "delete from awr_team.events where id='later-copy'",
        )
        .await;
    }
    assert_eq!(
        neutral(f).await.unwrap()["submission"]["candidate_current"],
        true
    );
}
fn manual_release(v: &str) -> RecordReleaseRequest {
    RecordReleaseRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        completion_receipt_id: None,
        target_environment: "warehouse".into(),
        recipient: None,
        release_version: v.into(),
        artifact_digest: report_hash(),
        delivery_receipt_ref: format!("fixture://dispatch/{v}"),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: ReleaseTrustLevel::OperatorRecorded,
        automatically_verified: false,
        recorded_by_actor_id: "agent".into(),
        reason: Some("Delivery logged in the dispatch register.".into()),
    }
}
fn opt_in(c: &mut WorkContract) {
    c.manual_attestation_policy = Some(awr_team::ManualAttestationPolicy {
        allow_operator_recorded_release: true,
        allow_operator_recorded_integration: true,
        ..Default::default()
    });
}
#[tokio::test]
async fn historical_policy_is_inactive_for_release_rollback_and_integration() {
    let f = integration_fixture::setup_content_integration().await;
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    assert!(matches!(
        store.record_release(&manual_release("before")).await,
        Err(PgError::Forbidden)
    ));
    let mut c: WorkContract = serde_json::from_value(
        scalar::<Value>(
            &f.admin,
            "select contract_json from awr_team.work_contracts where work_id='a'",
        )
        .await,
    )
    .unwrap();
    let DeliveryRecord::IntegrationObservation(mut ext) =
        f.observation("outside", IntegrationOutcome::Applied)
    else {
        unreachable!()
    };
    ext.request_id = None;
    let id = f
        .ingest_record(
            "delivery-reference",
            DeliveryRecord::IntegrationObservation(ext),
        )
        .await;
    opt_in(&mut c);
    let hash = c.hash().unwrap();
    assert_eq!(f.admin.execute("update awr_team.work_contracts set contract_json=$1,contract_hash=$2 where work_id='a'",&[&json!(c),&hash]).await.unwrap(),1);
    // Model an unselected external delivery with one manually recorded observation.
    one(
        &f.admin,
        "delete from awr_team.delivery_selections where work_id='a'",
    )
    .await;
    let mut env = envelope(&f, &id).await;
    env["record"]["data"]["binding"]["contract_hash"] = json!(hash);
    env["record"]["data"]["provenance"]["source"] = json!("operator_recorded");
    serde_json::from_value::<DeliveryEnvelope>(env.clone())
        .unwrap()
        .validate()
        .unwrap();
    set_envelope(&f, &id, &env).await;
    one(
        &f.admin,
        "update awr_team.delivery_connectors set fact_source='operator_recorded' where id='git'",
    )
    .await;
    let r = store.record_release(&manual_release("one")).await.unwrap();
    let valid = projection(&f).await;
    assert_eq!(valid["merged"]["status"], "satisfied");
    assert_eq!(valid["released_or_delivered"]["status"], "satisfied");
    assert_eq!(valid["merged"]["automatically_verified"], false);
    one(&f.admin,"update awr_team.projects set active_snapshot_id=null where tenant_id='reader-tenant' and active_snapshot_id is not null").await;
    let history = projection(&f).await;
    let again = store.record_release(&manual_release("two")).await;
    let roll = RecordRollbackRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        rollback_of_release_id: r.release_id,
        restored_release_version: "prior".into(),
        restored_artifact_digest: "7".repeat(64),
        delivery_receipt_ref: "fixture://dispatch/previous".into(),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: ReleaseTrustLevel::OperatorRecorded,
        automatically_verified: false,
        recorded_by_actor_id: "agent".into(),
        reason: "Restore previous shipment.".into(),
    };
    let rollback = store.record_rollback(&roll).await;
    eprintln!(
        "manual policy live={} historical={} release={} rollback={}",
        stages(&valid),
        stages(&history),
        status(&again),
        status(&rollback)
    );
    assert!(
        history["merged"]["status"] != "satisfied"
            && history["released_or_delivered"]["status"] != "satisfied"
    );
    assert!(again.is_err() && rollback.is_err());
    assert_eq!(
        scalar::<i64>(&f.admin, "select count(*) from awr_team.delivery_releases").await,
        1
    );
}
#[tokio::test]
async fn manual_release_requires_the_body_matching_the_stored_contract_hash() {
    let c = ReviewCase::start(true).await;
    let store = DeliveryReleaseStore::from_config(c.cfg.clone());
    let request = manual_release("audit");
    assert!(matches!(
        store.record_release(&request).await,
        Err(PgError::Forbidden)
    ));
    let mut changed = c.contract.clone();
    opt_in(&mut changed);
    assert_ne!(c.contract.hash().unwrap(), changed.hash().unwrap());
    c.set_body(&json!(changed)).await;
    let r = store.record_release(&request).await;
    let p = project(&c.cfg).await;
    let n: i64 = scalar(
        &c.db,
        "select count(*) from awr_team.delivery_releases where is_current_effective",
    )
    .await;
    eprintln!(
        "only body changed, stored hash unchanged manual release={} projection={:?} effective={n}",
        status(&r),
        p.as_ref().ok().map(stages)
    );
    assert!(r.is_err() && n == 0);
}
#[tokio::test]
async fn selected_work_contract_drift_across_readers_and_integration() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    let id = f.check("reference", Passed).await;
    let ctx = read(f, "work.prepare").await.unwrap();
    let mut changed: WorkContract =
        serde_json::from_value(ctx["data"]["published_contract"].clone()).unwrap();
    changed.acceptance.push("Verify carrier documents.".into());
    assert_ne!(changed.hash().unwrap(), f.set.contract_hash);
    assert_eq!(f.admin.execute("update awr_team.work_contracts set contract_json=$1 where work_id='a' and snapshot_id=$2",&[&json!(changed),&f.set.source_snapshot_id]).await.unwrap(),1);
    let p = project(&f.config).await;
    let n = neutral(f).await;
    let current = n
        .as_ref()
        .is_ok_and(|v| v["selected_current"] == true && marked_current(v, &id));
    let a = admit(f, "changed-body").await;
    let mut reads = Vec::new();
    for op in ["work.prepare", "work.observe", "work.snapshot"] {
        let r = read(f, op).await;
        reads.push((op, status(&r)));
    }
    eprintln!(
        "selected contract body drift projection={:?} neutral_selected_and_fact_current={current} prepare_integration={} readers={reads:?}",
        p.as_ref().ok().map(stages),
        status(&a)
    );
    assert!(
        a.is_err()
            && !current
            && !p
                .as_ref()
                .is_ok_and(|v| v["approved"]["status"] == "satisfied")
    );
}

#[tokio::test]
async fn pre_dispatch_reservation_is_ineligible_even_if_ingested_after_dispatch() {
    let f = integration_fixture::setup_content_integration().await;
    let id = f.prepared().await["integration_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let lease = f.leased(&id).await;
    let early = reserve(&f, "reserved-early").await.unwrap();
    f.dispatched(&id, lease["lease_id"].as_str().unwrap()).await;
    let event = deliver(
        &f,
        &early,
        "old-reservation",
        vec![f.observation(&id, IntegrationOutcome::Applied)],
    )
    .await
    .unwrap();
    let denied = confirm(
        &f,
        &id,
        event["fact_ids"][0].as_str().unwrap(),
        "first-confirm",
    )
    .await;
    assert!(matches!(denied, Err(PgError::EvidenceInvalid)));
    assert_eq!(f.guards().await, 1);
    let late = f
        .ingest_record(
            "new-reservation",
            f.observation(&id, IntegrationOutcome::Applied),
        )
        .await;
    let c = confirm(&f, &id, &late, "second-confirm").await.unwrap();
    assert_eq!(c["data"]["current"], true);
    assert_eq!(f.guards().await, 0);
    finish(&f, "timely-observation", None).await.unwrap();
}
#[tokio::test]
async fn claim_epoch_change_after_dispatch_remains_historical() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("report-pass", Passed).await;
    let id = dispatch(f).await;
    let ticket = reserve(f, "before-change").await.unwrap();
    one(&f.admin,"update awr_team.claims c set coordinator_epoch='previous' from awr_team.delivery_selections s where c.id=s.claim_id").await;
    let old = deliver(
        f,
        &ticket,
        "after-change",
        vec![f.observation(&id, IntegrationOutcome::Applied)],
    )
    .await
    .unwrap();
    assert_eq!(old["state"], "superseded");
    let c = confirm(
        f,
        &id,
        old["fact_ids"][0].as_str().unwrap(),
        "after-epoch-change",
    )
    .await;
    let p = projection(f).await;
    let current = c.as_ref().is_ok_and(|v| v["data"]["current"] == true);
    let done = finish(f, "stale-claim", None).await;
    eprintln!(
        "claim epoch changed between reservation and ingest: inbox={} confirmation={} current={current} stages={} finalize={}",
        old["state"],
        status(&c),
        stages(&p),
        status(&done)
    );
    assert!(
        !current
            && p["merged"]["status"] != "satisfied"
            && done.is_err()
            && receipts(&f.admin).await == 0
    );
}
#[tokio::test]
async fn oversized_observation_does_not_publish_a_completion_reference() {
    let s = active().await;
    let f = &s.f;
    finish(f, "before-refresh", None).await.unwrap();
    let id = observation_id(f).await;
    let queue = f
        .store
        .sync_intents(TENANT, PROJECT, WORKER, awr_core::Id::from(1), 64, None)
        .await
        .unwrap();
    let row = queue["intents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["kind"] == "source"
                && r["origin"] != "domain_acceptance"
                && r["binding_current"] == true
        })
        .unwrap();
    let lease = f
        .store
        .claim_sync_intent(
            TENANT,
            PROJECT,
            WORKER,
            ClaimDeliverySyncIntent {
                request_id: "inspect-source".into(),
                read_set: serde_json::from_value(row["read_set"].clone()).unwrap(),
                intent_id: row["intent_id"].as_str().unwrap().into(),
                worker_id: "inspector".into(),
                expected_fence: row["fence"].as_str().unwrap().into(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap()
        .unwrap();
    let path = s.root.0.join("ledger.yaml");
    let before = std::fs::read(&path).unwrap();
    let regular = envelope(f, &id).await;
    large_time(f, &id).await;
    let r = f
        .store
        .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
        .await;
    let n: i64 = scalar(
        &f.admin,
        "select count(*) from awr_team.delivery_source_publications",
    )
    .await;
    eprintln!(
        "large observation source refresh={} journals={n}",
        status(&r)
    );
    assert!(r.is_err() && n == 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    set_envelope(f, &id, &regular).await;
    f.store
        .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
        .await
        .unwrap();
}
#[tokio::test]
async fn execution_receipt_numbers_do_not_interrupt_reads_or_completion() {
    let s = active().await;
    let f = &s.f;
    let ctx = read(f, "work.prepare").await.unwrap();
    let mut q = query("execution.inspect");
    q.work_id = Some("a".into());
    q.execution_id = Some(
        scalar(
            &f.admin,
            "select id from awr_team.executions where work_id='a'",
        )
        .await,
    );
    f.reads
        .query(TENANT, PROJECT, SUPERVISOR, q.clone())
        .await
        .unwrap();
    one(&f.admin,"update awr_team.execution_receipts set payload_json=jsonb_set(payload_json,'{execution_version}','1e420') where receipt_kind='caller_asserted'").await;
    let api = WorkstreamReadStore::from_config(f.config.clone());
    let inspect =
        tokio::spawn(async move { api.query(TENANT, PROJECT, SUPERVISOR, q).await }).await;
    let cfg = f.config.clone();
    let projection = tokio::spawn(async move { project(&cfg).await }).await;
    let api = WorkstreamReadStore::from_config(f.config.clone());
    let args = json!({"context_complete":true,"evidence_id":f.request.evidence_id});
    let complete = tokio::spawn(async move {
        action(
            &api,
            SUPERVISOR,
            "session-supervisor",
            "large-version",
            "work.complete",
            args,
            Some(&ctx),
        )
        .await
    })
    .await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "large execution version inspect_panic={} projection_panic={} completion_panic={} rows={n}",
        inspect.is_err(),
        projection.is_err(),
        complete.is_err()
    );
    assert!(inspect.is_ok() && projection.is_ok() && matches!(complete, Ok(Err(_))) && n == 0);
}
#[tokio::test]
async fn large_integration_metadata_returns_a_typed_error() {
    let mut failures = Vec::new();
    for column in ["dispatch_receipt_json", "request_json", "eligibility_json"] {
        let f = integration_fixture::setup_content_integration().await;
        let id = dispatch(&f).await;
        let fact = f
            .ingest_record("metadata", f.observation(&id, IntegrationOutcome::Applied))
            .await;
        let c = f.confirm_request("metadata-confirm", &id, &fact);
        let sql = format!(
            "update awr_team.delivery_integration_intents set {column}=jsonb_set({column},'{{diagnostic_value}}','1e450') where state='dispatched'"
        );
        one(&f.admin, &sql).await;
        let reader = DeliverySyncStore::from_config(f.config.clone());
        let write = DeliverySyncStore::from_config(f.config.clone());
        let inspection = tokio::spawn(async move {
            reader
                .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
                .await
        })
        .await;
        let confirmation =
            tokio::spawn(
                async move { write.confirm_integration(TENANT, PROJECT, WORKER, c).await },
            )
            .await;
        eprintln!(
            "column={column} inspect_panic={} confirm_panic={} confirm_result={:?}",
            inspection.is_err(),
            confirmation.is_err(),
            confirmation.as_ref().ok().map(status)
        );
        if inspection.is_err() || confirmation.is_err() {
            failures.push(column);
        }
    }
    assert!(
        failures.is_empty(),
        "JSONB metadata interrupted these operations {failures:?}"
    );
}

#[tokio::test]
async fn original_authority_read_set_is_checked_on_both_sides_of_confirmation() {
    for before in [true, false] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.check("verified", Passed).await;
        let id = dispatch(f).await;
        let fact = f
            .ingest_record("ready", f.observation(&id, IntegrationOutcome::Applied))
            .await;
        let edit = "update awr_team.delivery_integration_intents set request_json=jsonb_set(request_json,'{prepare,read_set,authority_version}',to_jsonb('99'::text)) where request_json#>>'{prepare,read_set,authority_version}'=eligibility_json#>>'{read_set,authority_version}' and request_json#>>'{prepare,read_set,authority_version}'<>'99'";
        if before {
            one(&f.admin, edit).await;
        }
        let accepted = confirm(f, &id, &fact, "verify-authority").await;
        if !before {
            one(&f.admin, edit).await;
        }
        let current = accepted
            .as_ref()
            .is_ok_and(|v| v["data"]["current"] == true);
        let p = projection(f).await;
        let done = finish(f, "compare-authority", None).await;
        let n = receipts(&f.admin).await;
        eprintln!(
            "changed_before_confirmation={before} original_eligibility_unchanged=true confirm={} current_at_confirmation={current} stages={} finalize={} rows={n}",
            status(&accepted),
            stages(&p),
            status(&done)
        );
        assert!(p["merged"]["status"] != "satisfied" && done.is_err() && n == 0);
    }
}
#[tokio::test]
async fn original_connector_reference_is_preserved_during_replay() {
    let s = active().await;
    let f = &s.f;
    one(&f.admin,"update awr_team.delivery_integration_intents set request_json=jsonb_set(request_json,'{prepare,connector_id}',to_jsonb('other-connector'::text)) where connector_id=request_json#>>'{prepare,connector_id}' and confirmation_current").await;
    let id: String = scalar(
        &f.admin,
        "select id from awr_team.delivery_integration_intents where confirmation_current",
    )
    .await;
    let details = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
        .await;
    eprintln!(
        "original connector ID no longer agrees with preparation, inspection={}",
        status(&details)
    );
    assert!(expect_no_merge(f, "connector-reference").await);
}

#[tokio::test]
async fn inspection_basis_at_confirmation_matches_the_observed_selection() {
    let mut credited = Vec::new();
    for field in [
        "selection_version",
        "source_snapshot_id",
        "ownership_version",
        "coordinator_epoch",
        "binding_digest",
        "connector_version",
    ] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.check("verified", Passed).await;
        let id = dispatch(f).await;
        let observed = f
            .ingest_record("measured", f.observation(&id, IntegrationOutcome::Applied))
            .await;
        let value = match field {
            "source_snapshot_id" | "coordinator_epoch" => "'other'".into(),
            "binding_digest" => {
                let mut other = f.selection.candidate.clone();
                other.binding.candidate_version = "920".into();
                let digest = other.binding.digest().unwrap();
                assert_ne!(digest, f.request.candidate_digest);
                assert_eq!(f.admin.execute("insert into awr_team.delivery_candidates(tenant_id,project_id,binding_digest,work_id,candidate_id,candidate_version,body_json) values ($1,$2,$3,'a',$4,$5,$6)",&[&TENANT,&PROJECT,&digest,&other.binding.candidate_id.as_str(),&other.binding.candidate_version,&json!(other)]).await.unwrap(),1);
                "(select binding_digest from awr_team.delivery_candidates where work_id='a' and candidate_version='920')".into()
            }
            _ => format!("x.{field}+1"),
        };
        one(&f.admin,&format!("update awr_team.delivery_inspections x set {field}={value} from awr_team.delivery_inbox i where i.event_id='measured' and i.inspection_id=x.id")).await;
        let inspection = neutral(f).await.unwrap();
        let summary = marked_current(&inspection, &observed);
        let confirmed = confirm(f, &id, &observed, "check-observation").await;
        let current = confirmed
            .as_ref()
            .is_ok_and(|v| v["data"]["current"] == true);
        let p = projection(f).await;
        let end = finish(f, "check-completion", None).await;
        let n = receipts(&f.admin).await;
        eprintln!(
            "before confirmation field={field} neutral_current={summary} confirm={} current={current} stages={} completion={} receipts={n}",
            status(&confirmed),
            stages(&p),
            status(&end)
        );
        if current || summary || p["merged"]["status"] == "satisfied" || end.is_ok() || n != 0 {
            credited.push(field);
        }
    }
    assert!(
        credited.is_empty(),
        "inspection changes still credited {credited:?}"
    );
}

#[tokio::test]
async fn delayed_rewritten_batch_stays_historical_with_one_matching_proof() {
    let f = integration_fixture::setup_content_integration().await;
    let id = dispatch(&f).await;
    let first = reserve(&f, "prior").await.unwrap();
    let second = reserve(&f, "latest").await.unwrap();
    let current = deliver(
        &f,
        &second,
        "newer-result",
        vec![f.observation(&id, IntegrationOutcome::Rejected)],
    )
    .await
    .unwrap();
    let old = deliver(&f, &first, "previous-result", f.rewritten_records(&id))
        .await
        .unwrap();
    assert_eq!(current["state"], "applied");
    assert_eq!(old["state"], "superseded");
    let accepted = confirm(&f, &id, old["fact_ids"][0].as_str().unwrap(), "check-batch").await;
    let p = projection(&f).await;
    let end = finish(&f, "complete-batch", None).await;
    let n = receipts(&f.admin).await;
    let guard = f.guards().await;
    let is_current = accepted
        .as_ref()
        .is_ok_and(|v| v["data"]["current"] == true);
    eprintln!(
        "API only rewritten batch state={} confirm={} current={is_current} guards={guard} stages={} finalize={} receipts={n}",
        old["state"],
        status(&accepted),
        stages(&p),
        status(&end)
    );
    assert!(!is_current && p["merged"]["status"] != "satisfied" && end.is_err() && n == 0);
}

#[tokio::test]
async fn author_of_the_original_round_cannot_become_its_independent_reviewer() {
    let mut issues = Vec::new();
    for ws in [true, false] {
        let c = ReviewCase::start(false).await;
        let e = c.record("shipment reconciliation").await;
        c.mode(ws).await;
        c.db.batch_execute("insert into awr_team.persons(tenant_id,project_id,id,display_name,status)
             values ('reader-tenant','reader-project','reviewer','Reviewer','active'),('reader-tenant','reader-project','second','Second','active') on conflict do nothing;
             insert into awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
             values ('reader-tenant','reader-project','first','reviewer','agent','active')").await.unwrap();
        let r = c.open(ws, &e, "bound").await.unwrap();
        let pin: Option<String> = scalar(
            &c.db,
            "select author_person_id from awr_team.review_rounds where work_id='a'",
        )
        .await;
        let original = c.decide(ws, &r, "original").await;
        assert!(matches!(original, Err(PgError::AuthorCannotReview)));
        one(&c.db,"update awr_team.person_agent_bindings set person_id='second' where id='first' and person_id='reviewer' and agent_id='agent'").await;
        let d = c.decide(ws, &r, "same-round").await;
        let view = project(&c.cfg).await.unwrap();
        let result = c.complete(ws, &e, "same-person-end").await;
        let n = receipts(&c.db).await;
        let kind: Option<String> = scalar(
            &c.db,
            "select max(independence_kind) from awr_team.review_decisions where work_id='a'",
        )
        .await;
        eprintln!(
            "ws={ws} original_person=reviewer pin={pin:?} original={} after_reassignment={} kind={kind:?} stages={} complete={} receipts={n}",
            status(&original),
            status(&d),
            stages(&view),
            status(&result)
        );
        if d.is_ok() || result.is_ok() || n > 0 {
            issues.push(ws);
        }
    }
    assert!(
        issues.is_empty(),
        "original author credited after reassignment {issues:?}"
    );
}

#[tokio::test]
async fn claim_epoch_agrees_in_integration_detail_and_selection() {
    let s = active().await;
    let f = &s.f;
    let id: String = scalar(
        &f.admin,
        "select id from awr_team.delivery_integration_intents where confirmation_current",
    )
    .await;
    let initial = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
        .await
        .unwrap();
    assert_eq!(initial["current_binding"], true);
    one(&f.admin,"update awr_team.claims c set coordinator_epoch='other' from awr_team.delivery_selections s where c.id=s.claim_id and s.work_id='a'").await;
    let n = neutral(f).await.unwrap();
    let d = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
        .await
        .unwrap();
    let detail = &d;
    let p = projection(f).await;
    let result = finish(f, "old-claim-epoch", None).await;
    let mut select = f.selection.clone();
    select.request_id = "stale-selection".into();
    select.expected_selected_digest = Some(f.request.candidate_digest.clone());
    let reselect = f.store.select_candidate(TENANT, PROJECT, A, select).await;
    eprintln!(
        "neutral selected_current={} integration current_binding={} at_commit={} stages={} complete={} reselect={} receipts={}",
        n["selected_current"],
        detail["current_binding"],
        detail["confirmation_current"],
        stages(&p),
        status(&result),
        status(&reselect),
        receipts(&f.admin).await
    );
    assert_eq!(n["selected_current"], false);
    assert!(result.is_err() && reselect.is_err() && receipts(&f.admin).await == 0);
    assert_eq!(detail["current_binding"], false);
}

#[tokio::test]
async fn changed_contract_body_does_not_admit_a_new_selection_or_inspection() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    let v = read(f, "work.prepare").await.unwrap();
    let mut contract: WorkContract =
        serde_json::from_value(v["data"]["published_contract"].clone()).unwrap();
    assert_eq!(contract.hash().unwrap(), f.set.contract_hash);
    contract
        .acceptance
        .push("Reconcile the itemized totals.".to_owned());
    assert_ne!(contract.hash().unwrap(), f.set.contract_hash);
    assert_eq!(f.admin.execute("update awr_team.work_contracts set contract_json=$1 where work_id='a' and snapshot_id=$2",&[&json!(contract),&f.set.source_snapshot_id]).await.unwrap(),1);
    let before: i64 = scalar(
        &f.admin,
        "select selection_version from awr_team.delivery_selections where work_id='a'",
    )
    .await;
    let ticket = reserve(f, "new-contract-reservation").await;
    let mut select = f.selection.clone();
    select.request_id = "new-contract-selection".into();
    select.expected_selected_digest = Some(f.request.candidate_digest.clone());
    let selection = f.store.select_candidate(TENANT, PROJECT, A, select).await;
    let after: i64 = scalar(
        &f.admin,
        "select selection_version from awr_team.delivery_selections where work_id='a'",
    )
    .await;
    eprintln!(
        "changed body under previous hash reserve={} selection={} versions={before}/{after}",
        status(&ticket),
        status(&selection)
    );
    assert!(ticket.is_err() && selection.is_err() && after == before);
}

#[tokio::test]
async fn other_proofs_in_a_batch_receive_the_same_validation_on_replay() {
    let f = integration_fixture::setup_content_integration().await;
    let id = dispatch(&f).await;
    let ids = f.ingest_records("batch", proof_batch(&f, &id, 3)).await;
    let prev = envelope(&f, &ids[2]).await;
    let mut altered = prev.clone();
    altered["protocol_version"] = json!(92);
    set_envelope(&f, &ids[2], &altered).await;
    let first = confirm(&f, &id, &ids[0], "nonmatching-invalid").await;
    assert!(matches!(first, Err(PgError::EvidenceInvalid)));
    set_envelope(&f, &ids[2], &prev).await;
    let good = confirm(&f, &id, &ids[0], "all-readable").await.unwrap();
    assert_eq!(good["data"]["current"], true);
    set_envelope(&f, &ids[2], &altered).await;
    eprintln!(
        "one matching proof, another proof with invalid protocol: confirm={}",
        status(&first)
    );
    assert!(expect_no_merge(&f, "same-batch-replay").await);
}

#[tokio::test]
async fn admission_lease_and_dispatch_return_errors_on_large_request_numbers() {
    let mut failures = Vec::new();
    for phase in ["lease", "dispatch"] {
        let f = integration_fixture::setup_content_integration().await;
        let id = f.prepared().await["integration_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let lease = if phase == "dispatch" {
            f.leased(&id).await["lease_id"].as_str().unwrap().to_owned()
        } else {
            String::new()
        };
        let lease_request = f.lease_request("new-lease", &id);
        let dispatch_request = f.dispatch_request("new-dispatch", &id, &lease);
        one(&f.admin,"update awr_team.delivery_integration_intents set request_json=jsonb_set(request_json,'{prepare,selection_version}','1e418')").await;
        let api = DeliverySyncStore::from_config(f.config.clone());
        let result = tokio::spawn(async move {
            if phase == "lease" {
                api.lease_integration(TENANT, PROJECT, WORKER, lease_request)
                    .await
                    .map(drop)
            } else {
                api.dispatch_integration(TENANT, PROJECT, WORKER, dispatch_request)
                    .await
                    .map(drop)
            }
        })
        .await;
        let state: String = scalar(
            &f.admin,
            "select state from awr_team.delivery_integration_intents",
        )
        .await;
        eprintln!(
            "phase={phase} panic={} result={:?} state={state}",
            result.is_err(),
            result.as_ref().ok().map(status)
        );
        if !matches!(result, Ok(Err(_))) || state == "dispatched" {
            failures.push(phase);
        }
    }
    assert!(
        failures.is_empty(),
        "large request interrupted phases {failures:?}"
    );
}

#[tokio::test]
async fn retry_result_and_neutral_outcome_return_typed_json_errors() {
    let f = integration_fixture::setup_content_integration().await;
    let req = ReserveDeliveryInspection {
        request_id: "reserve-original".into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 60,
    };
    let before = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, req.clone())
        .await
        .unwrap();
    let replay = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, req.clone())
        .await
        .unwrap();
    assert_eq!(
        before["data"]["inspection_id"],
        replay["data"]["inspection_id"]
    );
    assert_eq!(replay["replayed"], true);
    one(&f.admin,"update awr_team.delivery_sync_requests set result_json=jsonb_set(result_json,'{data,generation}','1e410') where request_id='reserve-original'").await;
    let api = DeliverySyncStore::from_config(f.config.clone());
    let again =
        tokio::spawn(async move { api.reserve_inspection(TENANT, PROJECT, WORKER, req).await })
            .await;
    let mut q = query("delivery.neutral.outcome");
    q.work_id = Some("a".into());
    q.request_id = Some("reserve-original".into());
    let reader = WorkstreamReadStore::from_config(f.config.clone());
    let detail = tokio::spawn(async move { reader.query(TENANT, PROJECT, WORKER, q).await }).await;
    let rows: i64 = scalar(
        &f.admin,
        "select count(*) from awr_team.delivery_sync_requests where request_id='reserve-original'",
    )
    .await;
    eprintln!(
        "reservation replay panic={} outcome panic={} outcome={:?} records={rows}",
        again.is_err(),
        detail.is_err(),
        detail.as_ref().ok().map(status)
    );
    assert!(again.is_ok() && detail.is_ok() && rows == 1);
}

#[tokio::test]
async fn execution_version_format_is_consistent_with_source_activation() {
    let mut accepted = Vec::new();
    for mode in ["completion", "activation"] {
        let s = reconciliation_fixture().await;
        let f = &s.f;
        let r = reconcile(f, "checked", "succeeded", Some(true)).await;
        let id = r["receipt_id"].as_str().unwrap();
        let mut payload = receipt_data(&f.admin, id).await;
        let padded = format!("0{}", payload["execution_version"].as_str().unwrap());
        payload["execution_version"] = json!(padded);
        replace_receipt(&f.admin, id, &payload).await;
        let p = projection(f).await;
        let answer = if mode == "completion" {
            finish(f, "check-version", None).await.map(drop)
        } else {
            activate_change(&s).await
        };
        let n = receipts(&f.admin).await;
        eprintln!(
            "version={padded} mode={mode} stages={} result={} rows={n}",
            stages(&p),
            status(&answer)
        );
        if answer.is_ok() {
            accepted.push(mode);
        }
    }
    assert!(
        accepted.is_empty(),
        "noncanonical receipt version accepted {accepted:?}"
    );
}

#[tokio::test]
async fn manual_integration_projection_requires_matching_contract_bytes() {
    let f = integration_fixture::setup_content_integration().await;
    let DeliveryRecord::IntegrationObservation(mut ext) =
        f.observation("external", IntegrationOutcome::Applied)
    else {
        unreachable!()
    };
    ext.request_id = None;
    let id = f
        .ingest_record(
            "observed-target",
            DeliveryRecord::IntegrationObservation(ext),
        )
        .await;
    let mut record = envelope(&f, &id).await;
    record["record"]["data"]["provenance"]["source"] = json!("operator_recorded");
    serde_json::from_value::<DeliveryEnvelope>(record.clone())
        .unwrap()
        .validate()
        .unwrap();
    set_envelope(&f, &id, &record).await;
    one(
        &f.admin,
        "update awr_team.delivery_connectors set fact_source='operator_recorded' where id='git'",
    )
    .await;
    let before = projection(&f).await;
    assert_ne!(before["merged"]["status"], "satisfied");
    let mut contract: WorkContract = serde_json::from_value(
        scalar::<Value>(
            &f.admin,
            "select contract_json from awr_team.work_contracts where work_id='a'",
        )
        .await,
    )
    .unwrap();
    assert_eq!(contract.hash().unwrap(), f.set.contract_hash);
    opt_in(&mut contract);
    assert_ne!(contract.hash().unwrap(), f.set.contract_hash);
    assert_eq!(f.admin.execute("update awr_team.work_contracts set contract_json=$1 where work_id='a' and contract_hash=$2",&[&json!(contract),&f.set.contract_hash]).await.unwrap(),1);
    let after = project(&f.config).await;
    eprintln!(
        "manual integration same stored hash before={} after={:?}",
        stages(&before),
        after.as_ref().ok().map(stages)
    );
    assert!(!after.is_ok_and(|p| p["merged"]["status"] == "satisfied"));
}

#[tokio::test]
async fn a_superseded_verification_cannot_restore_a_failed_required_check() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    let first = reserve(f, "verification-earlier").await.unwrap();
    let failed = f.check("verification-later", Failed).await;
    let mut old = envelope(f, &failed).await;
    old["record"]["data"]["outcome"] = json!("passed");
    old["record"]["data"]["result_artifact"] = json!(f.selection.candidate.manifest.entries[0]);
    old["record"]["data"]["run_id"] = json!("verification-earlier");
    let v: DeliveryEnvelope = serde_json::from_value(old).unwrap();
    let receipt = deliver(f, &first, "late-pass", vec![v.record])
        .await
        .unwrap();
    assert_eq!(receipt["state"], "superseded");
    let p = projection(f).await;
    let n = neutral(f).await.unwrap();
    let denied = admit(f, "before-fresh-verification").await;
    eprintln!(
        "API only delayed verification={} stages={} prepare={}",
        receipt["state"],
        stages(&p),
        status(&denied)
    );
    assert!(marked_current(&n, &failed) && p["verified"]["status"] == "failed" && denied.is_err());
    f.check("latest-verification", Passed).await;
    f.integrate().await;
    finish(f, "corrected", None).await.unwrap();
    assert_eq!(receipts(&f.admin).await, 1);
}

#[tokio::test]
async fn unsettled_success_has_a_consistent_stopped_declaration() {
    let mut errors = Vec::new();
    for stopped in [Some(true), None] {
        let s = reconciliation_fixture().await;
        let f = &s.f;
        let pending = reconcile(f, "pending", "succeeded", Some(false)).await;
        assert_eq!(pending["effects_settled"], false);
        let terminal = reconcile(f, "terminal", "succeeded", Some(true)).await;
        assert_eq!(terminal["effects_settled"], true);
        let key = if stopped.is_some() {
            "contradictory-stop"
        } else {
            "omitted-stop"
        };
        if !check_receipt_change(f, pending["receipt_id"].as_str().unwrap(), key, |v| {
            assert_eq!(v["outcome"], "succeeded");
            assert_eq!(v["effects_settled"], false);
            assert_eq!(v["executor_stopped"], false);
            if let Some(value) = stopped {
                v["executor_stopped"] = json!(value);
            } else {
                v.as_object_mut().unwrap().remove("executor_stopped");
            }
        })
        .await
        {
            errors.push(key);
        }
    }
    assert!(
        errors.is_empty(),
        "inconsistent intermediate receipt accepted {errors:?}"
    );
}

#[tokio::test]
async fn rollback_checks_the_same_contract_as_the_original_release() {
    let c = ReviewCase::start(true).await;
    let store = DeliveryReleaseStore::from_config(c.cfg.clone());
    let mut adapter = manual_release("release-two");
    adapter.trust_level = ReleaseTrustLevel::AdapterObservation;
    adapter.automatically_verified = true;
    let prior = store.record_release(&adapter).await.unwrap();
    let req = RecordRollbackRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        rollback_of_release_id: prior.release_id,
        restored_release_version: "release-one".into(),
        restored_artifact_digest: "e".repeat(64),
        delivery_receipt_ref: "fixture://dispatch/restore".into(),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: ReleaseTrustLevel::OperatorRecorded,
        automatically_verified: false,
        recorded_by_actor_id: "agent".into(),
        reason: "Return to the prior delivery.".into(),
    };
    let denied = store.record_rollback(&req).await;
    assert!(matches!(denied, Err(PgError::Forbidden)));
    let mut changed = c.contract.clone();
    opt_in(&mut changed);
    assert_ne!(changed.hash().unwrap(), c.contract.hash().unwrap());
    c.set_body(&json!(changed)).await;
    let r = store.record_rollback(&req).await;
    let n:i64=scalar(&c.db,"select count(*) from awr_team.delivery_releases where rollback_of_release_id is not null and is_current_effective").await;
    eprintln!(
        "unchanged hash, manual rollback before={} after={} effective_rollbacks={n}",
        status(&denied),
        status(&r)
    );
    assert!(r.is_err() && n == 0);
}

#[tokio::test]
async fn activation_handles_large_jsonb_in_the_terminal_receipt() {
    let s = reconciliation_fixture().await;
    let f = &s.f;
    let r = reconcile(f, "checked", "succeeded", Some(true)).await;
    assert_eq!(r["effects_settled"], true);
    release_for_change(&s).await.unwrap();
    one(&f.admin,"update awr_team.execution_receipts set payload_json=jsonb_set(payload_json,'{executor_stopped}','1e422') where receipt_kind='reconcile'").await;
    let old_snapshot = f.set.source_snapshot_id.clone();
    let keep = std::rc::Rc::new(s);
    let run = keep.clone();
    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(async move {
            tokio::task::spawn_local(async move { activate_released(&run).await }).await
        })
        .await;
    let snapshot: String = scalar(
        &keep.f.admin,
        "select active_snapshot_id from awr_team.projects where tenant_id='reader-tenant'",
    )
    .await;
    eprintln!(
        "activation large receipt panic={} result={:?} snapshot_changed={}",
        result.is_err(),
        result.as_ref().ok().map(status),
        snapshot != old_snapshot
    );
    assert!(matches!(result, Ok(Err(_))) && snapshot == old_snapshot);
}
