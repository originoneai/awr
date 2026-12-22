//! Independent R32 consistency checks. Only run with the repository's loopback fixture.
//! SQL introduces retained discrepancies and boundary counters. Product stores make decisions.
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
use integration_fixture::{Fixture, INPUT, SUPERVISOR, WORKER, setup_integration};
use serde_json::{Value, json};
use tokio_postgres::{Client, types::ToSql};
type Res = PgResult<Value>;
const LIMIT: i64 = 999_999_999_999_999_999;
fn uid() -> String {
    format!("probe32-{}", awr_core::Id::new())
}
fn txt(v: &Value) -> &str {
    v.as_str().expect("text field")
}
fn label<T>(v: &PgResult<T>) -> String {
    v.as_ref()
        .map(|_| "ok".to_string())
        .unwrap_or_else(|e| format!("{e:?}"))
}
async fn edit(db: &Client, sql: &str, args: &[&(dyn ToSql + Sync)]) {
    assert_eq!(db.execute(sql, args).await.unwrap(), 1, "{sql}");
}
async fn scalar(db: &Client, sql: &str, args: &[&(dyn ToSql + Sync)]) -> Value {
    db.query_one(sql, args).await.unwrap().get(0)
}
async fn rev(db: &Client) -> i64 {
    db.query_one(
        "SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
        &[&TENANT, &PROJECT],
    )
    .await
    .unwrap()
    .get(0)
}
// Order row text before comparison. Keep JSONB with out-of-range numerics outside Serde.
async fn image(db: &Client) -> Vec<String> {
    let tables = [
        "projects",
        "work_runtime",
        "executions",
        "execution_receipts",
        "resource_reservations",
        "outbox",
        "completion_receipts",
        "events",
        "ops_audit_records",
        "delivery_sync_requests",
        "delivery_sync_intents",
        "delivery_notifications",
        "delivery_inbox",
        "delivery_facts",
        "delivery_fact_heads",
        "delivery_inspections",
        "claims",
        "sessions",
    ];
    let q = tables
        .iter()
        .map(|t| format!("SELECT '{t} ' || to_jsonb(r)::text AS value FROM awr_team.{t} r"))
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    db.query(&(q + " ORDER BY 1"), &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}
async fn unchanged(db: &Client, before: &[String]) {
    let now = image(db).await;
    let changed = before
        .iter()
        .chain(&now)
        .filter(|s| !before.contains(s) || !now.contains(s))
        .map(|s| s.split(' ').next().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(
        changed.is_empty() && before == now,
        "changed tables {changed:?}"
    );
}
async fn unit_counts(db: &Client) -> Value {
    scalar(db,"SELECT jsonb_build_array((SELECT count(*) FROM awr_team.delivery_inbox),(SELECT count(*) FROM awr_team.delivery_facts),(SELECT count(*) FROM awr_team.delivery_notifications),(SELECT count(*) FROM awr_team.delivery_sync_intents))",&[]).await
}
async fn submit(f: &Fixture, r: &IngestDeliveryFacts) -> Res {
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, r.clone())
        .await
}
async fn lookup(f: &Fixture, r: &IngestDeliveryFacts) -> Res {
    let mut q = query("delivery.neutral.outcome");
    q.work_id = Some("a".into());
    q.request_id = Some(r.request_id.clone());
    let v = f.reads.query(TENANT, PROJECT, WORKER, q).await?;
    assert_eq!(v["data"]["outcome"], "committed");
    Ok(v["data"]["receipt"].clone())
}
async fn fresh(f: &Fixture, r: &IngestDeliveryFacts) -> Res {
    let mut n = r.clone();
    n.request_id = uid();
    submit(f, &n).await
}
async fn observation(f: &Fixture, refname: &str) -> (IngestDeliveryFacts, Value) {
    let reserve = ReserveDeliveryInspection {
        connector_version: f.request.connector_version.clone(),
        candidate_digest: f.request.candidate_digest.clone(),
        connector_id: f.request.connector_id.clone(),
        read_set: f.set.clone(),
        request_id: uid(),
        lease_seconds: 150,
    };
    let ticket = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, reserve)
        .await
        .unwrap();
    let r = IngestDeliveryFacts {
        request_id: uid(),
        event_id: refname.into(),
        connector_id: f.request.connector_id.clone(),
        inspection_id: txt(&ticket["data"]["inspection_id"]).into(),
        read_set: f.set.clone(),
        records: vec![DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record: f.observation(refname, IntegrationOutcome::Applied),
        }],
    };
    let before = rev(&f.admin).await;
    let v = submit(f, &r).await.unwrap();
    assert_eq!(rev(&f.admin).await, before + 1);
    assert_eq!(v["data"]["event_replayed"], false);
    assert_eq!(v["data"]["observation_receipt"]["event_id"], refname);
    assert_eq!(
        v["data"]["observation_receipt"]["generation"],
        ticket["data"]["generation"]
    );
    (r, v)
}
async fn original_pair(f: &Fixture, r: &IngestDeliveryFacts, v: &Value) {
    let snap = image(&f.admin).await;
    assert_eq!(lookup(f, r).await.unwrap(), *v);
    let mut exact = v.clone();
    exact["replayed"] = json!(true);
    assert_eq!(submit(f, r).await.unwrap(), exact);
    unchanged(&f.admin, &snap).await;
}
async fn reuse(f: &Fixture, r: &IngestDeliveryFacts, v: &Value) {
    let counts = unit_counts(&f.admin).await;
    let n = rev(&f.admin).await;
    let receipt = fresh(f, r).await.unwrap();
    assert_eq!(receipt["data"]["event_replayed"], true);
    assert_eq!(
        receipt["data"]["observation_receipt"],
        v["data"]["observation_receipt"]
    );
    assert_eq!(counts, unit_counts(&f.admin).await);
    assert_eq!(rev(&f.admin).await, n + 1);
    let mut alias = r.clone();
    alias.request_id = txt(&receipt["request_id"]).into();
    original_pair(f, &alias, &receipt).await;
}
async fn three(f: &Fixture, r: &IngestDeliveryFacts, tag: &str) -> [String; 3] {
    let snap = image(&f.admin).await;
    let n = rev(&f.admin).await;
    let counts = unit_counts(&f.admin).await;
    let a = lookup(f, r).await;
    let b = submit(f, r).await;
    unchanged(&f.admin, &snap).await;
    let c = fresh(f, r).await;
    let diff = rev(&f.admin).await - n;
    if c.is_ok() {
        assert_eq!(c.as_ref().unwrap()["data"]["event_replayed"], true);
        assert_eq!(diff, 1)
    } else {
        unchanged(&f.admin, &snap).await
    }
    assert_eq!(unit_counts(&f.admin).await, counts);
    let v = [label(&a), label(&b), label(&c)];
    println!("INGEST {tag} lookup/exact/event={v:?} revision_delta={diff} physical_batch_delta=0");
    v
}
fn deny_all(v: [String; 3]) {
    assert_eq!(
        v,
        ["SourceDivergence", "SourceDivergence", "SourceDivergence"]
    )
}
fn number(v: &Value) -> i64 {
    txt(v).parse().unwrap()
}
async fn journal(f: &Fixture, v: &Value, data: &Value) {
    edit(&f.admin,"UPDATE awr_team.delivery_sync_requests SET result_json=jsonb_set(result_json,'{data}',$2) WHERE request_id=$1",&[&txt(&v["request_id"]),data]).await;
}
async fn event(f: &Fixture, v: &Value, data: &Value) {
    edit(
        &f.admin,
        "UPDATE awr_team.events SET payload_json=$2 WHERE project_revision=$1 AND event_index=0",
        &[&number(&v["committed_project_revision"]), data],
    )
    .await;
}
async fn audit(f: &Fixture, v: &Value, data: &Value, legacy: bool) {
    let mut summary = redact_summary(data.clone());
    if !legacy {
        summary["committed_project_revision"] = v["committed_project_revision"].clone();
    }
    edit(&f.admin,"UPDATE awr_team.ops_audit_records SET summary_json=$2,digest=$3 WHERE request_id=$1 AND action='delivery.facts.ingest'",&[&txt(&v["request_id"]),&summary,&digest_of(data)]).await;
}
async fn inbox(f: &Fixture, v: &Value, obs: &Value) {
    edit(
        &f.admin,
        "UPDATE awr_team.delivery_inbox SET receipt_json=$2 WHERE id=$1",
        &[&txt(&v["data"]["observation_receipt"]["receipt_id"]), obs],
    )
    .await;
}
async fn consistent_payload(f: &Fixture, v: &Value, d: &Value) {
    journal(f, v, d).await;
    event(f, v, d).await;
    audit(f, v, d, false).await;
    inbox(f, v, &d["observation_receipt"]).await;
}

#[tokio::test]
async fn ingest_required_schema_even_with_four_matching_copies() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "schema").await;
    original_pair(&f, &r, &v).await;
    let fid = &v["data"]["observation_receipt"]["fact_ids"][0];
    for (k, bad) in [
        ("fact_ids", json!([fid, fid])),
        ("fact_ids", json!([])),
        ("fact_ids", json!([""])),
        ("generation", json!("01")),
        ("selection_version", json!("0")),
        ("generation", json!(1)),
        ("state", json!("pending")),
        ("recorded_at_unix_ms", json!(-5)),
        ("fact_source", json!("  ")),
        ("input_digest", json!("A".repeat(64))),
        ("candidate_digest", json!("d".repeat(63))),
        ("event_id", json!("bad\nkey")),
        ("inspection_id", Value::Null),
        ("notification_id", json!(42)),
        ("acceptance_ready", json!(true)),
        ("source_synchronized", json!(true)),
        ("source_snapshot_id", json!("")),
    ] {
        let mut d = v["data"].clone();
        d["observation_receipt"][k] = bad;
        consistent_payload(&f, &v, &d).await;
        deny_all(three(&f, &r, k).await);
    }
    for (k, bad) in [("event_replayed", json!("false")), ("unexpected", json!(1))] {
        let mut d = v["data"].clone();
        d[k] = bad;
        consistent_payload(&f, &v, &d).await;
        deny_all(three(&f, &r, k).await);
    }
    consistent_payload(&f, &v, &v["data"]).await;
    original_pair(&f, &r, &v).await;
    reuse(&f, &r, &v).await;
}

#[tokio::test]
async fn ingest_domain_limits_are_part_of_the_receipt_schema() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "domain").await;
    let mut missed = vec![];
    for (name, k, bad) in [
        (
            "unknown provenance",
            "fact_source",
            json!("imported_by_robot"),
        ),
        (
            "unrepresentable observation time",
            "recorded_at_unix_ms",
            json!(9007199254740992_i64),
        ),
        (
            "more than 32 facts",
            "fact_ids",
            json!((1..=33).map(|n| format!("fact-{n}")).collect::<Vec<_>>()),
        ),
    ] {
        let mut d = v["data"].clone();
        d["observation_receipt"][k] = bad;
        consistent_payload(&f, &v, &d).await;
        let statuses = three(&f, &r, name).await;
        if statuses[0] == "ok" {
            assert_eq!(lookup(&f, &r).await.unwrap()["data"], d)
        }
        if statuses[1] == "ok" {
            assert_eq!(submit(&f, &r).await.unwrap()["data"], d)
        }
        if statuses != ["SourceDivergence"; 3] {
            missed.push(name);
        }
    }
    consistent_payload(&f, &v, &v["data"]).await;
    original_pair(&f, &r, &v).await;
    reuse(&f, &r, &v).await;
    assert!(
        missed.is_empty(),
        "impossible ingest data returned as committed: {missed:?}"
    );
}

#[tokio::test]
async fn inbox_extensions_and_out_of_range_journal_compatibility() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "compat").await;
    let mut extra = v["data"]["observation_receipt"].clone();
    extra["local_debug"] = json!({"rank":1});
    inbox(&f, &v, &extra).await;
    original_pair(&f, &r, &v).await;
    assert_eq!(
        three(&f, &r, "inbox extension").await,
        ["ok", "ok", "SourceDivergence"]
    );
    inbox(&f, &v, &v["data"]["observation_receipt"]).await;
    edit(&f.admin,"UPDATE awr_team.delivery_sync_requests SET result_json=jsonb_set(result_json,'{data,observation_receipt,generation}','1e420'::jsonb) WHERE request_id=$1",&[&r.request_id]).await;
    assert_eq!(
        three(&f, &r, "unreadable generation").await,
        ["SourceDivergence", "SourceDivergence", "ok"]
    );
    reuse(&f, &r, &v).await;
    let mut bad = v["data"].clone();
    bad["observation_receipt"]["recorded_at_unix_ms"] = json!(0);
    event(&f, &v, &bad).await;
    deny_all(three(&f, &r, "unreadable journal plus invalid event").await);
    journal(&f, &v, &v["data"]).await;
    event(&f, &v, &v["data"]).await;
    original_pair(&f, &r, &v).await;
}

#[tokio::test]
async fn exact_selects_only_audit_supported_inbox_values() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "selected").await;
    let d = &v["data"];
    for legacy in [true, false] {
        for key in [
            "candidate_digest",
            "event_id",
            "notification_id",
            "input_digest",
        ] {
            let mut other = d.clone();
            other["observation_receipt"][key] = json!("9".repeat(64));
            for journal_wrong in [true, false] {
                journal(&f, &v, if journal_wrong { &other } else { d }).await;
                event(&f, &v, if journal_wrong { d } else { &other }).await;
                audit(&f, &v, d, legacy).await;
                assert_eq!(
                    three(
                        &f,
                        &r,
                        &format!("authentic {key} legacy={legacy} journal_wrong={journal_wrong}")
                    )
                    .await,
                    ["SourceDivergence", "ok", "SourceDivergence"]
                );
                assert_eq!(submit(&f, &r).await.unwrap()["data"], *d);
                audit(&f, &v, &other, legacy).await;
                deny_all(three(&f, &r, &format!("bad audit {key}")).await);
            }
        }
        journal(&f, &v, d).await;
        event(&f, &v, d).await;
        audit(&f, &v, d, legacy).await;
        original_pair(&f, &r, &v).await;
        reuse(&f, &r, &v).await;
    }
}

#[tokio::test]
async fn exact_replay_cannot_substitute_another_valid_inbox() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "shipment-a").await;
    let (other, b) = observation(&f, "shipment-b").await;
    original_pair(&f, &r, &v).await;
    original_pair(&f, &other, &b).await;
    let d = &b["data"];
    let a = &v["data"]["observation_receipt"];
    let z = &d["observation_receipt"];
    for k in ["receipt_id", "input_digest", "inspection_id", "event_id"] {
        assert_ne!(a[k], z[k]);
    }
    // Keep both requests, hashes, original inbox rows, inspections and fact sets unchanged.
    // Substitute a complete but unrelated response at A's revision, including its audit target.
    journal(&f, &v, d).await;
    event(&f, &v, d).await;
    audit(&f, &v, d, false).await;
    edit(
        &f.admin,
        "UPDATE awr_team.ops_audit_records SET target_id=$2 WHERE request_id=$1",
        &[&r.request_id, &txt(&z["receipt_id"])],
    )
    .await;
    let im = image(&f.admin).await;
    let out = submit(&f, &r).await;
    unchanged(&f.admin, &im).await;
    println!(
        "SUBSTITUTE submit=shipment-a returned={} replay={} result={} original_request_hash_unchanged=true revision_delta=0",
        out.as_ref()
            .map(|x| txt(&x["data"]["observation_receipt"]["event_id"]))
            .unwrap_or("-"),
        out.as_ref().is_ok_and(|x| x["replayed"] == true),
        label(&out)
    );
    if let Ok(x) = &out {
        assert_eq!(x["data"], *d);
        assert_eq!(x["request_id"], r.request_id);
    }
    journal(&f, &v, &v["data"]).await;
    event(&f, &v, &v["data"]).await;
    audit(&f, &v, &v["data"], false).await;
    edit(
        &f.admin,
        "UPDATE awr_team.ops_audit_records SET target_id=$2 WHERE request_id=$1",
        &[&r.request_id, &txt(&a["receipt_id"])],
    )
    .await;
    original_pair(&f, &r, &v).await;
    original_pair(&f, &other, &b).await;
    assert!(
        matches!(out, Err(PgError::SourceDivergence)),
        "the command identifies A, the result identifies B"
    );
}

async fn occupy(db: &Client, kind: &str, n: i64) {
    match kind {
  "audit"=>edit(db,"INSERT INTO awr_team.ops_audit_records(tenant_id,project_id,id,category,action,result,actor_id,client_id,target_kind,request_id,summary_json) VALUES($1,$2,'collision','delivery','delivery.pump.claim','committed','different','worker','delivery','occupied',jsonb_build_object('committed_project_revision',$3::text))",&[&TENANT,&PROJECT,&n.to_string()]).await,
  "journal"=>edit(db,"INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json) VALUES($1,$2,'different','worker','occupied',repeat('a',64),jsonb_build_object('committed_project_revision',$3::text))",&[&TENANT,&PROJECT,&n.to_string()]).await,
  "event"=>edit(db,"INSERT INTO awr_team.events(tenant_id,project_id,id,actor_id,event_type,project_revision,event_index,payload_json) VALUES ($1,$2,'collision','different','other.event',$3,12,'{}')",&[&TENANT,&PROJECT,&n]).await,
  "ceiling"=>edit(db,"UPDATE awr_team.projects SET project_revision=$1 WHERE id=$2 AND tenant_id=$3",&[&LIMIT,&PROJECT,&TENANT]).await,
  _=>unreachable!()
 }
}
async fn vacate(db: &Client, kind: &str, n: i64) {
    match kind {
        "audit" => {
            edit(
                db,
                "DELETE FROM awr_team.ops_audit_records WHERE id='collision'",
                &[],
            )
            .await
        }
        "event" => edit(db, "DELETE FROM awr_team.events WHERE id='collision'", &[]).await,
        "journal" => {
            edit(
                db,
                "DELETE FROM awr_team.delivery_sync_requests WHERE request_id='occupied'",
                &[],
            )
            .await
        }
        "ceiling" => {
            edit(
                db,
                "UPDATE awr_team.projects SET project_revision=$1 WHERE id=$2 AND tenant_id=$3",
                &[&n, &PROJECT, &TENANT],
            )
            .await
        }
        _ => unreachable!(),
    }
}
#[tokio::test]
async fn origin_audit_identity_digest_summary_and_revision() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "audit-reuse").await;
    for legacy in [false, true] {
        audit(&f, &v, &v["data"], legacy).await;
        original_pair(&f, &r, &v).await;
        reuse(&f, &r, &v).await;
        let saved = scalar(
            &f.admin,
            "SELECT to_jsonb(a) FROM awr_team.ops_audit_records a WHERE request_id=$1",
            &[&r.request_id],
        )
        .await;
        for expr in [
            "work_id='c'",
            "action='delivery.inspection.reserve'",
            "target_id='unknown-target'",
            "source_version='stale-snapshot'",
            "client_id='cli-other'",
            "actor_id='supervisor'",
            "digest=repeat('0',64)",
            "summary_json=summary_json-'observation_receipt'",
            "summary_json=summary_json || '{\"committed_project_revision\": 1}'::jsonb",
        ] {
            edit(
                &f.admin,
                &format!("UPDATE awr_team.ops_audit_records SET {expr} WHERE request_id=$1"),
                &[&r.request_id],
            )
            .await;
            deny_all(three(&f, &r, &format!("legacy={legacy} {expr}")).await);
            edit(&f.admin,"UPDATE awr_team.ops_audit_records SET (work_id,action,target_id,source_version,client_id,actor_id,digest,summary_json)=($2::jsonb->>'work_id',$2->>'action',$2->>'target_id',$2->>'source_version',$2->>'client_id',$2->>'actor_id',$2->>'digest',$2::jsonb->'summary_json') WHERE request_id=$1",&[&r.request_id,&saved]).await;
        }
        let n = number(&v["committed_project_revision"]);
        occupy(&f.admin, "audit", n).await;
        deny_all(three(&f, &r, "second delivery audit at original revision").await);
        vacate(&f.admin, "audit", n).await;
        original_pair(&f, &r, &v).await;
        reuse(&f, &r, &v).await;
    }
}
#[tokio::test]
async fn event_reuse_requires_a_unique_originating_journal_revision() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "double-booked").await;
    let n = number(&v["committed_project_revision"]);
    let mut failures = vec![];
    for legacy in [true, false] {
        audit(&f, &v, &v["data"], legacy).await;
        occupy(&f.admin, "journal", n).await;
        let result = three(&f, &r, &format!("duplicate journal legacy={legacy}")).await;
        if result != ["SourceDivergence"; 3] {
            failures.push(result)
        }
        vacate(&f.admin, "journal", n).await;
        original_pair(&f, &r, &v).await;
        reuse(&f, &r, &v).await;
    }
    assert!(
        failures.is_empty(),
        "ambiguous committed revision propagated: {failures:?}"
    );
}
#[tokio::test]
async fn event_reuse_binds_origin_snapshot_to_the_activation_interval() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "historical-source").await;
    let update = async |snapshot: String| {
        edit(&f.admin,"UPDATE awr_team.delivery_sync_requests SET result_json=jsonb_set(result_json,'{source_snapshot_id}',to_jsonb($2::text)) WHERE request_id=$1",&[&r.request_id,&snapshot]).await;
        edit(
            &f.admin,
            "UPDATE awr_team.ops_audit_records SET source_version=$2 WHERE request_id=$1",
            &[&r.request_id, &snapshot],
        )
        .await;
    };
    update("unregistered-snapshot".into()).await;
    let observed = three(&f, &r, "audit and journal agree on nonexistent snapshot").await;
    update(txt(&v["source_snapshot_id"]).into()).await;
    original_pair(&f, &r, &v).await;
    reuse(&f, &r, &v).await;
    deny_all(observed);
}
#[tokio::test]
async fn generation_written_by_reservation_must_be_replayable() {
    let f = setup_integration().await;
    edit(
        &f.admin,
        "UPDATE awr_team.delivery_connectors SET inspection_generation=$1 WHERE id=$2",
        &[&(LIMIT - 1), &f.request.connector_id],
    )
    .await;
    let (r, v) = observation(&f, "last-18-digit").await;
    assert_eq!(
        number(&v["data"]["observation_receipt"]["generation"]),
        LIMIT
    );
    original_pair(&f, &r, &v).await;
    reuse(&f, &r, &v).await;
    let (r, v) = observation(&f, "next-generation").await;
    let n = number(&v["data"]["observation_receipt"]["generation"]);
    assert_eq!(n, LIMIT + 1);
    println!("GENERATION clean reserve+ingest succeeded at {n} without edits to any receipt");
    assert_eq!(
        three(&f, &r, "first 19-digit generation").await,
        ["ok"; 3],
        "newly committed receipt cannot be recovered"
    );
}
#[tokio::test]
async fn event_reuse_and_exact_disagree_only_where_compatibility_allows_it() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "column-binding").await;
    let obs = &v["data"]["observation_receipt"];
    for k in [
        "generation",
        "recorded_at_unix_ms",
        "source_snapshot_id",
        "notification_id",
        "fact_source",
        "selection_version",
    ] {
        let mut wrong = obs.clone();
        wrong[k] = if k == "recorded_at_unix_ms" {
            json!(7)
        } else {
            json!("77777")
        };
        inbox(&f, &v, &wrong).await;
        assert_eq!(
            three(&f, &r, &format!("only inbox {k}")).await,
            ["ok", "SourceDivergence", "SourceDivergence"]
        );
    }
    inbox(&f, &v, obs).await;
    edit(
        &f.admin,
        "UPDATE awr_team.delivery_inbox SET input_digest=repeat('7',64) WHERE event_id=$1",
        &[&r.event_id],
    )
    .await;
    assert_eq!(
        three(&f, &r, "inbox column mismatch").await,
        ["ok", "SourceDivergence", "IdempotencyConflict"]
    );
    edit(
        &f.admin,
        "UPDATE awr_team.delivery_inbox SET input_digest=$2 WHERE event_id=$1",
        &[&r.event_id, &txt(&obs["input_digest"])],
    )
    .await;
    original_pair(&f, &r, &v).await;
    reuse(&f, &r, &v).await;
}

// A sequence counts attempted writes even after transaction rollback.
async fn meter(db: &Client) -> i64 {
    db.query_one(
        "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM public.r32_count",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}
async fn pump(
    f: &Fixture,
    c: &ClaimDeliverySyncIntent,
    l: Option<&DeliverySyncLease>,
    kind: &str,
) -> Res {
    match (l, kind) {
        (None, _) => f
            .store
            .claim_sync_intent(TENANT, PROJECT, WORKER, c.clone())
            .await
            .map(|v| json!(v.unwrap().fence())),
        (Some(t), "refresh") => {
            f.store
                .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, t)
                .await
        }
        (Some(t), _) => {
            f.store
                .defer_sync_intent(TENANT, PROJECT, WORKER, t, "source_failed", 91)
                .await
        }
    }
}
async fn no_write(
    f: &Fixture,
    c: &ClaimDeliverySyncIntent,
    l: Option<&DeliverySyncLease>,
    k: &str,
    why: &str,
    err: &str,
) {
    let db = &f.admin;
    let snap = image(db).await;
    let start = meter(db).await;
    let result = pump(f, c, l, k).await;
    let hits = meter(db).await - start;
    println!(
        "QUEUE {k} {} {why} result={} writes={hits}",
        if l.is_some() { "finish" } else { "claim" },
        label(&result)
    );
    assert_eq!(label(&result), err);
    assert_eq!(hits, 0);
    unchanged(db, &snap).await;
}
#[tokio::test]
async fn queue_claim_refresh_defer_preflight_and_derived_key_precedence() {
    let x = SourceFixture::new(false).await;
    x.finalize(&uid()).await;
    let f = &x.f;
    let db = &f.admin;
    db.batch_execute("CREATE SEQUENCE public.r32_count; GRANT USAGE ON SEQUENCE public.r32_count TO awr_app;
 CREATE FUNCTION public.r32_touch() RETURNS trigger AS $$ BEGIN PERFORM nextval('public.r32_count'); RETURN NEW; END $$ LANGUAGE plpgsql;
 CREATE TRIGGER q32 BEFORE INSERT OR UPDATE ON awr_team.delivery_sync_intents FOR EACH ROW EXECUTE FUNCTION public.r32_touch();
 CREATE TRIGGER n32 BEFORE INSERT OR UPDATE ON awr_team.delivery_notifications FOR EACH ROW EXECUTE FUNCTION public.r32_touch();").await.unwrap();
    for k in ["refresh", "source"] {
        let rows = x.queue().await;
        let entry = rows["intents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == k)
            .unwrap();
        let c = ClaimDeliverySyncIntent {
            intent_id: txt(&entry["intent_id"]).to_owned(),
            expected_fence: txt(&entry["fence"]).into(),
            request_id: uid(),
            worker_id: "pump32".into(),
            lease_seconds: 150,
            read_set: serde_json::from_value(entry["read_set"].clone()).unwrap(),
        };
        let mut lease = None;
        for stage in 0..2 {
            let baseline = rev(db).await;
            for err in ["ceiling", "audit", "event", "journal"] {
                occupy(db, err, baseline + 1).await;
                no_write(
                    f,
                    &c,
                    lease.as_ref(),
                    k,
                    err,
                    if err == "ceiling" {
                        "PreconditionsChanged"
                    } else {
                        "SourceDivergence"
                    },
                )
                .await;
                vacate(db, err, baseline).await;
            }
            if stage == 0 {
                let before = meter(db).await;
                let t = f
                    .store
                    .claim_sync_intent(TENANT, PROJECT, WORKER, c.clone())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(meter(db).await > before);
                assert_eq!(rev(db).await, baseline + 1);
                let saved = image(db).await;
                let start = meter(db).await;
                assert_eq!(pump(f, &c, None, k).await.unwrap(), json!(t.fence()));
                assert_eq!(meter(db).await, start);
                unchanged(db, &saved).await;
                let mut changed = c.clone();
                changed.worker_id = "other-worker".into();
                no_write(
                    f,
                    &changed,
                    None,
                    k,
                    "same key changed worker",
                    "IdempotencyConflict",
                )
                .await;
                lease = Some(t);
                continue;
            }
            let t = lease.as_ref().unwrap();
            let key = format!(
                "pump-{}-{}-{}",
                t.intent_id(),
                t.fence(),
                if k == "refresh" { "ack" } else { "defer" }
            );
            let body = if k == "refresh" {
                json!([
                    key,
                    c.read_set,
                    c.worker_id,
                    t.fence().parse::<i64>().unwrap()
                ])
            } else {
                json!([key,{"intent_id":t.intent_id(),"state":"blocked","failure_code":"source_failed","retry_seconds":91,"fence":t.fence(),"acceptance_ready":false}])
            };
            let h = awr_team::request_hash(&body).unwrap();
            for (hash, err) in [
                ("5".repeat(64), "IdempotencyConflict"),
                (h.clone(), "SourceDivergence"),
            ] {
                edit(db,"INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json) SELECT tenant_id,project_id,actor_id,client_id,$2,$3,'{}' FROM awr_team.delivery_sync_requests WHERE request_id=$1",&[&c.request_id,&key,&hash]).await;
                no_write(f, &c, Some(t), k, "occupied key", err).await;
                occupy(db, "event", baseline + 1).await;
                no_write(f, &c, Some(t), k, "occupied key and slot", err).await;
                vacate(db, "event", baseline).await;
                edit(
                    db,
                    "DELETE FROM awr_team.delivery_sync_requests WHERE request_id=$1",
                    &[&key],
                )
                .await;
            }
            let start = meter(db).await;
            let done = pump(f, &c, Some(t), k).await.unwrap();
            assert_eq!(done["request_id"], key);
            assert_eq!(rev(db).await, baseline + 1);
            assert_eq!(meter(db).await - start, if k == "refresh" { 2 } else { 1 });
            assert_eq!(scalar(db,"SELECT to_jsonb(request_hash) FROM awr_team.delivery_sync_requests WHERE request_id=$1",&[&key]).await,json!(h));
        }
    }
}

// Execution probes use the same session, lease and contract as the reviewed package.
// Cursor.version is the next receipt slot. The receipt in the row consumed an earlier slot.
#[derive(Clone)]
struct Cursor {
    run: String,
    tip: Option<String>,
    version: i64,
}
impl Cursor {
    fn from(v: &Value) -> Self {
        Self {
            run: txt(&v["execution_id"]).into(),
            tip: v["receipt_id"].as_str().map(str::to_owned),
            version: number(&v["execution_version"]),
        }
    }
    fn id(&self) -> &str {
        self.tip.as_deref().unwrap()
    }
    async fn saved(&self, f: &Fixture) -> Value {
        scalar(
            &f.admin,
            "SELECT payload_json FROM awr_team.execution_receipts WHERE execution_id=$1 AND id=$2",
            &[&self.run, &self.id()],
        )
        .await
    }
    async fn put(&self, f: &Fixture, v: &Value) {
        let digest = awr_team::request_hash(v).unwrap();
        edit(&f.admin,"UPDATE awr_team.execution_receipts SET digest=$3,payload_json=$4 WHERE execution_id=$1 AND id=$2",&[&self.run,&self.id(),&digest,v]).await;
    }
    async fn at(&self, f: &Fixture, n: i64) -> Self {
        edit(
            &f.admin,
            "UPDATE awr_team.executions SET execution_version=$1 WHERE id=$2",
            &[&n, &self.run],
        )
        .await;
        Self {
            version: n,
            ..self.clone()
        }
    }
    async fn state(&self, f: &Fixture) -> Value {
        scalar(&f.admin,"SELECT jsonb_build_array(e.state,e.execution_version,w.recovery_blocked,
   (SELECT count(*) FROM awr_team.execution_receipts h WHERE h.execution_id=e.id),
   (SELECT count(*) FROM awr_team.resource_reservations s WHERE s.execution_id=e.id AND s.state<>'released'),
   (SELECT count(*) FROM awr_team.completion_receipts))
   FROM awr_team.executions e JOIN awr_team.work_runtime w USING (tenant_id,project_id,work_id,scope_id) WHERE e.id=$1",&[&self.run]).await
    }
    async fn shift(&self, f: &Fixture, delta: i64) {
        let mut row = self.saved(f).await;
        row["execution_version"] = json!((number(&row["execution_version"]) + delta).to_string());
        self.put(f, &row).await
    }
    async fn cancelled(&self, f: &Fixture, value: bool) {
        edit(
            &f.admin,
            "UPDATE awr_team.executions SET cancel_requested=$1 WHERE id=$2",
            &[&value, &self.run],
        )
        .await
    }
}
async fn workspace() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    x.f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
 UPDATE awr_team.project_memberships SET business_roles=NULL,role='admin' WHERE actor_id='supervisor';
 UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE client_id='cli-supervisor'").await.unwrap();
    x
}
async fn caller_root(f: &Fixture) -> Cursor {
    let row=f.admin.query_one("SELECT x.execution_id,x.id,e.execution_version FROM awr_team.evidence d JOIN awr_team.execution_receipts x ON d.execution_id=x.execution_id JOIN awr_team.executions e ON e.id=d.execution_id WHERE d.id=$1 AND x.receipt_kind='caller_asserted'",&[&txt(&f.evidence["evidence_id"])]).await.unwrap();
    Cursor {
        run: row.get(0),
        tip: Some(row.get(1)),
        version: row.get(2),
    }
}
async fn invoke(f: &Fixture, op: &str, c: Option<&Cursor>, mut args: Value) -> Res {
    let operator = op == "execution.reconcile";
    let token = if operator { SUPERVISOR } else { A };
    let now = prepare(&f.reads, token, "a").await;
    args["session_id"] = json!(if operator {
        "session-supervisor"
    } else {
        "session-a"
    });
    args["expected_session_version"] = json!("1");
    if let Some(p) = c {
        args["execution_id"] = json!(p.run);
        args["expected_execution_version"] = json!(p.version.to_string());
    }
    if operator || matches!(op, "execution.start" | "execution.prepare") {
        args["expected_work_version"] = now["data"]["runtime"]["work_version"].clone();
    }
    let receipt = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, token, command(&now, &uid(), op, args))
        .await?;
    Ok(receipt["receipt"]["data"].clone())
}
fn held_claim(f: &Fixture) -> Value {
    json!({"expected_lease_version":f.selection.lease_version,"claim_id":f.selection.claim_id,"expected_fence":f.selection.fence})
}
async fn plan(f: &Fixture) -> Res {
    let mut a = held_claim(f);
    a["declared_scope"] = json!(["src/api"]);
    a["input_digest"] = json!(INPUT);
    invoke(f, "execution.prepare", None, a).await
}
async fn launch(f: &Fixture, c: &Cursor) -> Res {
    let mut a = held_claim(f);
    a["execution_mode"] = json!("reference_write_v1");
    a["expected_input_digest"] = json!(INPUT);
    invoke(f, "execution.start", Some(c), a).await
}
async fn live(f: &Fixture) -> Cursor {
    runner::trust(&f.admin).await;
    let p = Cursor::from(&plan(f).await.unwrap());
    let r = launch(f, &p).await.unwrap();
    assert_eq!(r["state"], "running");
    Cursor::from(&r)
}
async fn note(f: &Fixture, c: &Cursor) -> Cursor {
    let v=invoke(f,"execution.report",Some(c),json!({"observed_paths":["src/api/result.json"],"note":"Waiting for the worker to close the package.","outcome":"unknown"})).await.unwrap();
    assert_eq!(v["state"], "unknown");
    Cursor::from(&v)
}
fn facts(f: &Fixture, stopped: bool) -> Value {
    json!({"outcome":"succeeded","executor_stopped":stopped,"observed_paths":["src/api/result.json"],"note":"Compared the package bytes with the recorded artifact.","environment_digest":"c".repeat(64),"input_digest":INPUT,"output_digest":f.evidence["artifact_digest"]})
}
async fn resolve(f: &Fixture, c: &Cursor, stopped: bool, clear: bool) -> Res {
    invoke(
        f,
        "execution.reconcile",
        Some(c),
        json!({"reviewed_receipt_id":c.tip,"facts":facts(f,stopped),"clear_recovery_block":clear}),
    )
    .await
}
async fn attest(f: &Fixture, c: &Cursor, stopped: bool) -> Res {
    invoke(
        f,
        "execution.attest",
        Some(c),
        json!({"reviewed_receipt_id":c.tip,"facts":facts(f,stopped)}),
    )
    .await
}
fn refused(r: &Res) -> bool {
    matches!(
        r,
        Err(PgError::PreconditionsChanged
            | PgError::RecoveryBlocked
            | PgError::EvidenceInvalid
            | PgError::SourceDivergence)
    )
}
async fn settled(f: &Fixture, c: &Cursor) -> Cursor {
    let end = resolve(f, c, true, true).await.unwrap();
    let p = Cursor::from(&end);
    assert_eq!(p.version, c.version + 1);
    assert_eq!(end["effects_settled"], true);
    assert_eq!(end["recovery_blocked"], false);
    let state = p.state(f).await;
    assert_eq!(state[0], "succeeded");
    assert_eq!(state[2], false);
    assert_eq!(state[4], 0);
    p
}
async fn deny_both(f: &Fixture, c: &Cursor, name: &str) {
    let before = image(&f.admin).await;
    let a = resolve(f, c, true, true).await;
    unchanged(&f.admin, &before).await;
    let b = attest(f, c, true).await;
    println!(
        "RETAINED {name} reconcile={} attest={}",
        label(&a),
        label(&b)
    );
    assert!(refused(&a) && refused(&b));
    unchanged(&f.admin, &before).await;
}
// Stage an actual new contract once. Reuse the approved proposal across refusals, then repair.
struct Publish(SourceStore, String, awr_team::SourceActivationPlan);
impl Publish {
    async fn stage(x: &SourceFixture) -> Self {
        let f = &x.f;
        invoke(f, "claim.release", None, held_claim(f))
            .await
            .unwrap();
        let file = x.root.0.join("ledger.yaml");
        let old = std::fs::read_to_string(&file).unwrap();
        let new = old.replace("paths: [src/api]", "paths: [src/api, src/review-notes]");
        assert_ne!(old, new);
        std::fs::write(file, new).unwrap();
        let source = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(f.config.clone());
        let (draft, _) = store
            .ingest_publish_candidate(IngestRequest {
                project_id: PROJECT.into(),
                actor_id: "supervisor".into(),
                tenant_id: TENANT.into(),
                files: source
                    .files
                    .into_iter()
                    .map(|entry| SourceFile {
                        path: entry.path,
                        bytes: entry.bytes,
                    })
                    .collect(),
                parser_version: source.parser_version,
            })
            .await
            .unwrap();
        store
            .approve(
                TENANT,
                PROJECT,
                &draft.proposal_id,
                "integrator",
                &draft.manifest_digest,
            )
            .await
            .unwrap();
        Self(
            store,
            draft.proposal_id,
            awr_team::SourceActivationPlan {
                approved_candidate_digest: draft.manifest_digest.clone(),
                candidate_digest: draft.manifest_digest,
                expected_authority_epoch: draft.base_epoch,
                parser_version: draft.parser_version,
            },
        )
    }
    async fn activate(&self, f: &Fixture) -> Res {
        let before = image(&f.admin).await;
        let r = self
            .0
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.1, &self.2)
            .await
            .map(|p| json!(p.snapshot_id));
        if r.is_err() {
            unchanged(&f.admin, &before).await
        } else {
            assert_ne!(before, image(&f.admin).await)
        }
        r
    }
    async fn blocked(&self, f: &Fixture, tag: &str) {
        let r = self.activate(f).await;
        println!("ACTIVATE {tag} {}", label(&r));
        assert!(
            matches!(r, Err(PgError::RecoveryBlocked)),
            "{tag} {}",
            label(&r)
        )
    }
}
async fn finalize(x: &SourceFixture) -> Res {
    let before = image(&x.f.admin).await;
    let v = x.try_finalize(&uid()).await;
    if let Ok(ref reply) = v {
        assert_eq!(reply["receipt"]["data"]["task_complete"], true);
    } else {
        unchanged(&x.f.admin, &before).await
    }
    v
}
fn variations(body: &Value, changes: &[(&str, Value)]) -> Vec<(String, Value)> {
    changes
        .iter()
        .map(|(key, bad)| {
            let mut p = body.clone();
            p[*key] = bad.clone();
            assert_ne!(&p, body, "{key}");
            (key.to_string(), p)
        })
        .collect()
}
fn bad_operator(p: &Value) -> Vec<(String, Value)> {
    variations(
        p,
        &[
            ("coordinator_epoch", json!("other-epoch")),
            (
                "previous_epoch_recovery",
                json!({"execution_epoch":p["execution_coordinator_epoch"],"review_reference":"prior shift","executor_stopped":true}),
            ),
            (
                "recovery_review_basis",
                json!("authorized_operator_assertion"),
            ),
            ("grant_version", json!("00")),
            ("grant_version", json!(1)),
            ("admission_attestation_grant_version", json!("500")),
            ("execution_coordinator_epoch", json!("unrelated")),
            ("actor_kind", json!("agent")),
            ("execution_session_id", json!("other")),
        ],
    )
}
async fn verify_matrix(x: &SourceFixture, tip: &Cursor, cases: &[(String, Value)]) {
    let f = &x.f;
    let good = tip.saved(f).await;
    for (field, p) in cases {
        tip.put(f, p).await;
        deny_both(f, tip, field).await;
    }
    tip.put(f, &good).await;
    settled(f, tip).await;
    let successor = Publish::stage(x).await;
    for (field, p) in cases {
        tip.put(f, p).await;
        successor.blocked(f, field).await;
    }
    tip.put(f, &good).await;
    successor.activate(f).await.unwrap();
}
#[tokio::test]
async fn retained_operator_and_attestation_admission_match_across_consumers() {
    for trusted in [false, true] {
        let x = workspace().await;
        let f = &x.f;
        let running = live(f).await;
        let h = if trusted {
            attest(f, &running, false).await
        } else {
            resolve(f, &running, false, false).await
        }
        .unwrap();
        let tip = Cursor::from(&h);
        let p = tip.saved(f).await;
        let mut bad = bad_operator(&p);
        if trusted {
            assert_eq!(p["grant_version"], p["admission_attestation_grant_version"]);
            bad.extend(variations(
                &p,
                &[
                    ("grant_version", json!("9999")),
                    ("admission_attestation_grant_version", Value::Null),
                ],
            ));
        }
        assert!(p["admission_attestation_grant_version"].is_string());
        verify_matrix(&x, &tip, &bad).await;
    }
}
#[tokio::test]
async fn trusted_scope_is_bidirectional_on_a_reachable_and_detached_parent() {
    for outside in [false, true] {
        let x = workspace().await;
        let f = &x.f;
        let r = live(f).await;
        let mut body = facts(f, false);
        if outside {
            body["observed_paths"] = json!(["other/unowned.txt"]);
        }
        let t = Cursor::from(
            &invoke(f, "execution.attest", Some(&r), json!({"facts":body}))
                .await
                .unwrap(),
        );
        let ok = t.saved(f).await;
        assert_eq!(ok["scope_violation"], outside);
        let mut wrong = ok.clone();
        wrong["scope_violation"] = json!(!outside);
        t.put(f, &wrong).await;
        deny_both(f, &t, "trusted scope inverted").await;
        t.put(f, &ok).await;
        let child = Cursor::from(
            &invoke(
                f,
                "execution.attest",
                Some(&t),
                json!({"facts":facts(f,false)}),
            )
            .await
            .unwrap(),
        );
        let linked = child.saved(f).await;
        let mut legacy = linked.clone();
        assert!(
            legacy
                .as_object_mut()
                .unwrap()
                .remove("previous_receipt_id")
                .is_some()
        );
        settled(f, &child).await;
        let change = Publish::stage(&x).await;
        t.put(f, &wrong).await;
        change.blocked(f, "connected scope mismatch").await;
        child.put(f, &legacy).await;
        change.blocked(f, "detached scope mismatch").await;
        t.put(f, &ok).await;
        change.activate(f).await.unwrap();
    }
}
#[tokio::test]
async fn previous_epoch_review_round_trip_and_retained_shape() {
    let x = workspace().await;
    let f = &x.f;
    let r = live(f).await;
    let t = Cursor::from(&attest(f, &r, false).await.unwrap());
    let old = t.saved(f).await["coordinator_epoch"].clone();
    edit(
        &f.admin,
        "UPDATE awr_team.projects SET coordinator_epoch='r32-renewal' WHERE id=$1 AND tenant_id=$2",
        &[&PROJECT, &TENANT],
    )
    .await;
    let args = |c: &Cursor| json!({"reviewed_receipt_id":c.tip,"clear_recovery_block":true,"facts":facts(f,true),"previous_epoch_recovery":{"execution_epoch":old,"executor_stopped":true,"review_reference":"operator handoff 217"}});
    assert!(matches!(
        resolve(f, &t, true, true).await,
        Err(PgError::EpochChanged)
    ));
    let end = Cursor::from(
        &invoke(f, "execution.reconcile", Some(&t), args(&t))
            .await
            .unwrap(),
    );
    let original = end.saved(f).await;
    assert_eq!(
        original["recovery_review_basis"],
        "authorized_operator_assertion"
    );
    assert_eq!(original["coordinator_epoch"], "r32-renewal");
    let mut cases = variations(
        &original,
        &[
            ("recovery_review_basis", Value::Null),
            ("previous_epoch_recovery", Value::Null),
        ],
    );
    for (key, bad) in [
        ("execution_epoch", json!("not-the-admission")),
        ("executor_stopped", json!(false)),
        ("review_reference", json!("line\nbreak")),
        ("unrecorded", json!(true)),
    ] {
        let mut p = original.clone();
        p["previous_epoch_recovery"][key] = bad;
        cases.push((key.into(), p));
    }
    for (key, p) in &cases {
        end.put(f, p).await;
        let before = image(&f.admin).await;
        let r = invoke(f, "execution.reconcile", Some(&end), args(&end)).await;
        println!("PRIOR_EPOCH {key} result={}", label(&r));
        assert!(refused(&r));
        unchanged(&f.admin, &before).await;
    }
    end.put(f, &original).await;
    invoke(f, "execution.reconcile", Some(&end), args(&end))
        .await
        .unwrap();
    // Return to the grant epoch of the fixture's active claim to exercise normal claim release.
    edit(
        &f.admin,
        "UPDATE awr_team.projects SET coordinator_epoch=$2 WHERE id=$1 AND tenant_id=$3",
        &[&PROJECT, &txt(&old), &TENANT],
    )
    .await;
    let change = Publish::stage(&x).await;
    for (key, p) in cases {
        end.put(f, &p).await;
        change.blocked(f, &key).await;
    }
    end.put(f, &original).await;
    change.activate(f).await.unwrap();
}

#[tokio::test]
async fn caller_identity_scope_status_and_baseline_are_checked_on_both_links() {
    let x = workspace().await;
    let f = &x.f;
    let run = live(f).await;
    let first = note(f, &run).await;
    let second = note(f, &first).await;
    let mut changes = vec![];
    for link in [&first, &second] {
        let ok = link.saved(f).await;
        let faults = variations(
            &ok,
            &[
                ("session_id", json!("session-supervisor")),
                ("client_id", json!("cli-supervisor")),
                ("ownership_version", json!("01")),
                ("workstream_id", json!("00000000000000000000000002")),
                ("contract_hash", json!("7".repeat(64))),
                ("coordinator_epoch", json!("obsolete")),
                ("scope_violation", json!("no")),
                ("observed_paths", json!(["outside/receipt.json"])),
                ("observed_paths", json!(["src/api/../tmp"])),
                ("terminal_reported", json!(true)),
                ("artifact_verified", json!(true)),
                ("effects_settled", json!(true)),
                ("outcome", json!("succeeded")),
                ("baseline_transition", json!({})),
                (
                    "baseline_transition_provenance",
                    json!({"origin":"caller_asserted","purpose":"provenance_only"}),
                ),
                ("note", json!(" ")),
            ],
        );
        for (tag, v) in &faults {
            link.put(f, v).await;
            let im = image(&f.admin).await;
            let attempted = resolve(f, &second, true, true).await;
            assert!(refused(&attempted), "{tag} {}", label(&attempted));
            unchanged(&f.admin, &im).await;
        }
        link.put(f, &ok).await;
        edit(
            &f.admin,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id='supervisor' WHERE id=$1",
            &[&link.id()],
        )
        .await;
        let im = image(&f.admin).await;
        assert!(refused(&resolve(f, &second, true, true).await));
        unchanged(&f.admin, &im).await;
        edit(
            &f.admin,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id='agent' WHERE id=$1",
            &[&link.id()],
        )
        .await;
        changes.push((link, ok, faults));
    }
    settled(f, &second).await;
    let change = Publish::stage(&x).await;
    for (link, ok, faults) in changes {
        for (tag, p) in faults {
            link.put(f, &p).await;
            change.blocked(f, &tag).await;
        }
        link.put(f, &ok).await;
    }
    change.activate(f).await.unwrap();
}

#[tokio::test]
async fn damaged_caller_history_cannot_authorize_controlled_clearance() {
    for field in [
        "baseline_transition",
        "client_id",
        "observed_paths",
        "terminal_reported",
        "artifact_verified",
        "previous_receipt_id",
    ] {
        let x = workspace().await;
        let f = &x.f;
        let r = live(f).await;
        let a = note(f, &r).await;
        let b = note(f, &a).await;
        let link = if field == "previous_receipt_id" || field == "observed_paths" {
            &b
        } else {
            &a
        };
        let ok = link.saved(f).await;
        let mut p = ok.clone();
        p[field] = match field {
            "baseline_transition" => json!({"kind":"unrecognized"}),
            "client_id" => json!("other-client"),
            "observed_paths" => json!(["outside/scope"]),
            "previous_receipt_id" => json!(a.id()),
            _ => json!(true),
        };
        link.put(f, &p).await;
        let snap = image(&f.admin).await;
        assert!(refused(&resolve(f, &b, true, true).await));
        unchanged(&f.admin, &snap).await;
        let stopped = attest(f, &b, true).await;
        let after = b.state(f).await;
        println!(
            "CONTROLLED damage={field} attest={} after={after}",
            label(&stopped)
        );
        let last = if let Ok(ref v) = stopped {
            assert_eq!(v["controlled_recovery_cleared"], false);
            assert_eq!(after[2], true);
            assert_eq!(v["effects_settled"], true);
            let cursor = Cursor::from(v);
            assert!(refused(&resolve(f, &cursor, true, true).await));
            cursor
        } else {
            assert!(refused(&stopped));
            unchanged(&f.admin, &snap).await;
            b.clone()
        };
        link.put(f, &ok).await;
        settled(f, &last).await;
    }
}
#[tokio::test]
async fn caller_workspace_and_resource_claims_must_survive_reconciliation() {
    let mut accepted = vec![];
    for fault in [
        "no_external_effects",
        "expected_fence",
        "execution_id",
        "input_digest",
        "settlement_scope",
        "session_version",
        "missing_settlement_flag",
    ] {
        let x = workspace().await;
        let f = &x.f;
        f.integrate().await;
        let root = caller_root(f).await;
        let ok = root.saved(f).await;
        assert_eq!(ok["effects_settled"], true);
        let wait = Cursor::from(&resolve(f, &root, false, false).await.unwrap());
        let mut body = ok.clone();
        match fault {
            "no_external_effects" => body["workspace_settlement"][fault] = json!(false),
            "expected_fence" => body["workspace_settlement"][fault] = json!("9999"),
            "execution_id" => body[fault] = json!("different-run"),
            "input_digest" => body[fault] = json!("f".repeat(64)),
            "settlement_scope" => body[fault] = json!("other_workspace"),
            "session_version" => body[fault] = json!("9999"),
            _ => {
                body.as_object_mut().unwrap().remove("effects_settled");
            }
        }
        assert_ne!(ok, body);
        root.put(f, &body).await;
        let before = wait.state(f).await;
        let snap = image(&f.admin).await;
        let res = resolve(f, &wait, true, true).await;
        let after = wait.state(f).await;
        println!(
            "WORKSPACE {fault} before={before} reconcile={} after={after}",
            label(&res)
        );
        if res.is_ok() {
            assert_eq!(after[0], "succeeded");
            assert_eq!(after[2], false);
            assert_eq!(after[3], 3);
            let done = finalize(&x).await;
            println!("WORKSPACE {fault} finalization={}", label(&done));
            assert!(matches!(done, Err(PgError::EvidenceInvalid)));
            accepted.push(fault);
        } else {
            assert!(refused(&res));
            unchanged(&f.admin, &snap).await;
            root.put(f, &ok).await;
            settled(f, &wait).await;
        }
        root.put(f, &ok).await;
        finalize(&x).await.unwrap();
    }
    assert!(
        accepted.is_empty(),
        "cleared despite unusable caller settlement: {accepted:?}"
    );
}
#[tokio::test]
async fn unsettled_caller_cannot_smuggle_a_workspace_settlement_shape() {
    let mut accepted = vec![];
    for key in [
        "workspace_settlement",
        "resource_proof",
        "admission_lease_version",
    ] {
        let x = workspace().await;
        let f = &x.f;
        let r = live(f).await;
        let a = note(f, &r).await;
        let b = note(f, &a).await;
        let ok = b.saved(f).await;
        let mut p = ok.clone();
        p[key] = match key {
            "workspace_settlement" => json!({"executor_stopped":true}),
            "resource_proof" => json!([]),
            _ => json!("1"),
        };
        b.put(f, &p).await;
        let before = b.state(f).await;
        let res = resolve(f, &b, true, true).await;
        println!(
            "DECLARATION {key} before={before} reconcile={} after={}",
            label(&res),
            b.state(f).await
        );
        if res.is_ok() {
            assert_eq!(b.state(f).await[2], false);
            accepted.push(key);
        } else {
            assert!(refused(&res));
            b.put(f, &ok).await;
            settled(f, &b).await;
        }
        let change = Publish::stage(&x).await;
        b.put(f, &p).await;
        change.blocked(f, key).await;
        b.put(f, &ok).await;
        change.activate(f).await.unwrap();
    }
    assert!(
        accepted.is_empty(),
        "operator consumed caller shapes blocked by activation: {accepted:?}"
    );
}
#[tokio::test]
async fn finalization_rejects_invalid_reconcile_epoch_and_grant_metadata() {
    let mut failures = vec![];
    for (depth, field, bad) in [
        ("tip", "grant_version", json!("0")),
        ("parent", "grant_version", json!(false)),
        ("parent", "admission_attestation_grant_version", json!("5")),
        (
            "tip",
            "recovery_review_basis",
            json!("authorized_operator_assertion"),
        ),
        (
            "parent",
            "previous_epoch_recovery",
            json!({"execution_epoch":"x","executor_stopped":false,"review_reference":"wrong epoch"}),
        ),
        ("tip", "coordinator_epoch", json!("elsewhere")),
    ] {
        let x = workspace().await;
        let f = &x.f;
        f.integrate().await;
        let root = caller_root(f).await;
        let parent = Cursor::from(&resolve(f, &root, false, false).await.unwrap());
        let tip = settled(f, &parent).await;
        let changed = if depth == "tip" { &tip } else { &parent };
        let ok = changed.saved(f).await;
        let mut p = ok.clone();
        p[field] = bad;
        assert_ne!(p, ok);
        changed.put(f, &p).await;
        let before = tip.state(f).await;
        let im = image(&f.admin).await;
        let refused_review = resolve(f, &tip, true, true).await;
        assert!(refused(&refused_review));
        unchanged(&f.admin, &im).await;
        let outcome = finalize(&x).await;
        let after = tip.state(f).await;
        println!(
            "FINALIZE {depth}.{field} reconcile={} before={before} finalize={} after={after}",
            label(&refused_review),
            label(&outcome)
        );
        if outcome.is_ok() {
            assert_eq!(after[5], 1);
            let work = scalar(
                &f.admin,
                "SELECT to_jsonb(state) FROM awr_team.work_runtime WHERE work_id='a'",
                &[],
            )
            .await;
            assert_eq!(work, "completed");
            failures.push((depth, field));
        } else {
            assert!(matches!(outcome, Err(PgError::EvidenceInvalid)));
            changed.put(f, &ok).await;
            finalize(&x).await.unwrap();
        }
    }
    assert!(
        failures.is_empty(),
        "task completed using rejected operator history: {failures:?}"
    );
}

#[tokio::test]
async fn legacy_breaks_preserve_only_unsettled_noncaller_ancestors() {
    for source in ["attest", "root", "followup", "settled"] {
        let x = workspace().await;
        let f = &x.f;
        let r = live(f).await;
        let p = match source {
            "attest" => Cursor::from(&attest(f, &r, false).await.unwrap()),
            "root" => note(f, &r).await,
            "followup" => note(f, &note(f, &r).await).await,
            _ => {
                let c = settled(f, &r).await;
                Cursor::from(&resolve(f, &c, false, false).await.unwrap())
            }
        };
        let tip = Cursor::from(
            &invoke(
                f,
                "execution.attest",
                Some(&p),
                json!({"facts":facts(f,false)}),
            )
            .await
            .unwrap(),
        );
        let linked = tip.saved(f).await;
        let mut broken = linked.clone();
        assert_eq!(
            broken
                .as_object_mut()
                .unwrap()
                .remove("previous_receipt_id"),
            Some(json!(p.id()))
        );
        tip.put(f, &broken).await;
        if source != "attest" {
            deny_both(f, &tip, source).await;
            tip.put(f, &linked).await;
        }
        settled(f, &tip).await;
        let change = Publish::stage(&x).await;
        if source != "attest" {
            tip.put(f, &broken).await;
            change.blocked(f, source).await;
            tip.put(f, &linked).await;
        }
        change.activate(f).await.unwrap();
    }
}

#[tokio::test]
async fn v76_dual_roots_are_preserved_and_never_merged_for_activation() {
    let x = workspace().await;
    let f = &x.f;
    let r = live(f).await;
    let a = note(f, &r).await;
    let b = note(f, &a).await;
    let mut v = b.saved(f).await;
    assert_eq!(
        v.as_object_mut().unwrap().remove("reviewed_receipt_id"),
        Some(json!(a.id()))
    );
    b.put(f, &v).await;
    edit(
        &f.admin,
        "UPDATE awr_team.execution_receipts SET receipt_kind='caller_asserted' WHERE id=$1",
        &[&b.id()],
    )
    .await;
    f.admin.batch_execute("BEGIN; ALTER TABLE awr_team.execution_receipts DROP CONSTRAINT execution_receipts_receipt_kind_check;
 ALTER TABLE awr_team.execution_receipts ADD CONSTRAINT execution_receipts_receipt_kind_check CHECK(receipt_kind IN ('reconcile','trusted_executor','caller_asserted'));
 UPDATE awr_team.schema_state SET version=76 WHERE component='awr_team';COMMIT").await.unwrap();
    let receipts = "SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.execution_receipts r WHERE execution_id=$1";
    let old = scalar(&f.admin, receipts, &[&b.run]).await;
    assert_eq!(old.as_array().unwrap().len(), 2);
    migrate(&f.admin).await.unwrap();
    Bootstrap::grant_app(&f.admin, "awr_app").await.unwrap();
    assert_eq!(old, scalar(&f.admin, receipts, &[&b.run]).await);
    assert_eq!(
        scalar(
            &f.admin,
            "SELECT to_jsonb(version) FROM awr_team.schema_state WHERE component='awr_team'",
            &[]
        )
        .await,
        77
    );
    let res = attest(f, &b, true).await.unwrap();
    assert_eq!(res["controlled_recovery_cleared"], false);
    assert_eq!(res["recovery_blocked"], true);
    settled(f, &Cursor::from(&res)).await;
    let change = Publish::stage(&x).await;
    change
        .blocked(f, "v76 duplicate roots after operator settlement")
        .await;
}

#[tokio::test]
async fn pending_and_retained_edges_require_cancellation_before_any_settlement() {
    for reached_settlement in [false, true] {
        let x = workspace().await;
        let f = &x.f;
        let r = live(f).await;
        let head = Cursor::from(&resolve(f, &r, reached_settlement, false).await.unwrap());
        let mid = Cursor::from(&resolve(f, &head, false, false).await.unwrap());
        let gap = mid.at(f, mid.version + 1).await;
        deny_both(f, &gap, "pending gap, cancellation absent").await;
        gap.cancelled(f, true).await;
        if reached_settlement {
            deny_both(f, &gap, "pending gap after earlier settlement").await;
            mid.at(f, mid.version).await;
            mid.cancelled(f, false).await;
        }
        let parent = if reached_settlement { &mid } else { &gap };
        let child = Cursor::from(&resolve(f, parent, false, false).await.unwrap());
        if !reached_settlement {
            child.cancelled(f, false).await;
            deny_both(f, &child, "retained gap, cancellation removed").await;
            child.cancelled(f, true).await;
            settled(f, &child).await;
        } else {
            child.shift(f, 1).await;
            let active = child.at(f, child.version + 1).await;
            for flag in [false, true] {
                active.cancelled(f, flag).await;
                deny_both(f, &active, "retained gap above settlement").await;
            }
            child.shift(f, -1).await;
            child.at(f, child.version).await;
            child.cancelled(f, false).await;
            settled(f, &child).await;
        }
        let change = Publish::stage(&x).await;
        if !reached_settlement {
            child.cancelled(f, false).await;
            change.blocked(f, "missing cancellation").await;
            child.cancelled(f, true).await;
        }
        change.activate(f).await.unwrap();
    }
}
#[tokio::test]
async fn actual_cancel_between_receipts_allows_a_trusted_review_skip() {
    let x = workspace().await;
    let f = &x.f;
    let r = live(f).await;
    let parent = Cursor::from(&attest(f, &r, false).await.unwrap());
    let c = invoke(f, "execution.cancel", Some(&parent), json!({}))
        .await
        .unwrap();
    assert_eq!(c["stop_confirmed"], false);
    let mut live_cursor = Cursor::from(&c);
    live_cursor.tip = parent.tip.clone();
    let child = Cursor::from(&attest(f, &live_cursor, false).await.unwrap());
    let mut selected = child.clone();
    selected.tip = parent.tip.clone();
    let end = Cursor::from(&attest(f, &selected, true).await.unwrap());
    let p = end.saved(f).await;
    assert_eq!(p["previous_receipt_id"], child.id());
    assert_eq!(p["reviewed_receipt_id"], parent.id());
    settled(f, &end).await;
    Publish::stage(&x).await.activate(f).await.unwrap();
}
#[tokio::test]
async fn settled_caller_gap_is_refused_even_at_the_last_two_slots() {
    for slot in [LIMIT - 1, LIMIT] {
        let x = workspace().await;
        let f = &x.f;
        let root = caller_root(f).await;
        let mut p = root.saved(f).await;
        assert_eq!(p["effects_settled"], true);
        let current = root.at(f, slot).await;
        for cancel in [false, true] {
            current.cancelled(f, cancel).await;
            let before = image(&f.admin).await;
            let bad = resolve(f, &current, slot == LIMIT, slot == LIMIT).await;
            println!(
                "CEILING_GAP slot={slot} cancel={cancel} result={}",
                label(&bad)
            );
            assert!(refused(&bad));
            unchanged(&f.admin, &before).await;
        }
        current.cancelled(f, false).await;
        p["execution_version"] = json!((slot - 1).to_string());
        root.put(f, &p).await;
        let final_step = if slot == LIMIT - 1 {
            let wait = Cursor::from(&resolve(f, &current, false, false).await.unwrap());
            assert_eq!(wait.version, LIMIT);
            let before = image(&f.admin).await;
            assert!(refused(&resolve(f, &wait, false, false).await));
            unchanged(&f.admin, &before).await;
            wait
        } else {
            current
        };
        let end = settled(f, &final_step).await;
        assert_eq!(end.version, LIMIT + 1);
        assert_eq!(number(&end.saved(f).await["execution_version"]), LIMIT);
    }
}
#[tokio::test]
async fn observation_cannot_follow_a_hidden_settlement() {
    let x = workspace().await;
    let f = &x.f;
    let r = live(f).await;
    let a = Cursor::from(&attest(f, &r, false).await.unwrap());
    let b = Cursor::from(&resolve(f, &a, false, false).await.unwrap());
    let c = note(f, &b).await;
    let clean = a.saved(f).await;
    let mut stopped = clean.clone();
    stopped["executor_stopped"] = json!(true);
    stopped["effects_settled"] = json!(true);
    a.put(f, &stopped).await;
    deny_both(f, &c, "caller observation over settled trusted grandparent").await;
    a.put(f, &clean).await;
    settled(f, &c).await;
    let change = Publish::stage(&x).await;
    a.put(f, &stopped).await;
    change
        .blocked(f, "observation after settled ancestor")
        .await;
    a.put(f, &clean).await;
    change.activate(f).await.unwrap();
}
#[tokio::test]
async fn post_settlement_intermediate_cannot_replace_the_original_effect() {
    let x = workspace().await;
    let f = &x.f;
    let r = live(f).await;
    let end = settled(f, &r).await;
    let mid = Cursor::from(&resolve(f, &end, false, false).await.unwrap());
    let ok = mid.saved(f).await;
    let mut mismatch = ok.clone();
    mismatch["environment_digest"] = json!("e".repeat(64));
    mid.put(f, &mismatch).await;
    let prior = mid.state(f).await;
    let review = resolve(f, &mid, true, true).await;
    println!(
        "IMMUTABLE intervening environment disagrees before={prior} reconcile={} after={}",
        label(&review),
        mid.state(f).await
    );
    if review.is_err() {
        assert!(refused(&review));
        mid.put(f, &ok).await;
        settled(f, &mid).await;
    }
    let change = Publish::stage(&x).await;
    mid.put(f, &mismatch).await;
    change
        .blocked(f, "conflicting review between settlements")
        .await;
    mid.put(f, &ok).await;
    change.activate(f).await.unwrap();
    assert!(
        refused(&review),
        "recovery cleared an effect history that contradicts its settled ancestor"
    );
}

#[tokio::test]
async fn live_grants_must_not_write_irrecoverable_operator_or_trusted_history() {
    let mut lost = vec![];
    for system in [false, true] {
        let x = workspace().await;
        let f = &x.f;
        runner::trust(&f.admin).await;
        let client = if system { "cli-a" } else { "cli-supervisor" };
        edit(&f.admin,"UPDATE awr_team.workstream_grants SET grant_version=$1 WHERE workstream_id=$2 AND client_id=$3",&[&(LIMIT+1),&f.set.workstream_id.to_string(),&client]).await;
        let p = Cursor::from(&plan(f).await.unwrap());
        let r = Cursor::from(&launch(f, &p).await.unwrap());
        let attempt = if system {
            attest(f, &r, false).await
        } else {
            resolve(f, &r, false, false).await
        };
        if let Ok(row) = &attempt {
            let tip = Cursor::from(row);
            let retained = tip.saved(f).await;
            assert_eq!(number(&retained["grant_version"]), LIMIT + 1);
            let snapshot = image(&f.admin).await;
            let op = resolve(f, &tip, true, true).await;
            if op.is_err() {
                unchanged(&f.admin, &snapshot).await;
            }
            let att = if op.is_err() {
                attest(f, &tip, true).await
            } else {
                Ok(Value::Null)
            };
            println!(
                "GRANT system={system} admitted={} stored={} operator={} attester={} after={}",
                retained["admission_attestation_grant_version"],
                retained["grant_version"],
                label(&op),
                label(&att),
                tip.state(f).await
            );
            if refused(&op) && refused(&att) {
                unchanged(&f.admin, &snapshot).await;
                lost.push(client);
            }
        } else {
            assert!(refused(&attempt));
        }
    }
    assert!(
        lost.is_empty(),
        "newly written grant versions rejected by both consumers: {lost:?}"
    );
}

async fn sibling(f: &Fixture, c: &Cursor, kind: &str, n: i64) -> Cursor {
    let run = uid();
    let mut patch = json!({"id":run,"state":kind,"execution_version":n,"effect_key":run,"cancel_requested":false});
    if kind == "prepared" {
        for k in [
            "admission_mode",
            "admission_lease_version",
            "attestation_grant_version",
        ] {
            patch[k] = Value::Null;
        }
    }
    edit(&f.admin,"INSERT INTO awr_team.executions SELECT (jsonb_populate_record(e,$2)).* FROM awr_team.executions e WHERE id=$1",&[&c.run,&patch]).await;
    Cursor {
        run,
        version: n,
        tip: None,
    }
}
async fn wipe_spare_slots(f: &Fixture) {
    let c = caller_root(f).await;
    let mut v = c.saved(f).await;
    v["execution_version"] = json!(LIMIT.to_string());
    c.put(f, &v).await;
    c.at(f, LIMIT + 1).await;
}
async fn assert_slot_held(f: &Fixture, c: &Cursor, operator: bool, clear: bool) {
    let before = image(&f.admin).await;
    let r = if operator {
        resolve(f, c, true, clear).await
    } else {
        attest(f, c, true).await
    };
    assert!(
        matches!(r, Err(PgError::PreconditionsChanged)),
        "operator={operator} clear={clear} {}",
        label(&r)
    );
    unchanged(&f.admin, &before).await;
}
#[tokio::test]
async fn ceiling_distinguishes_live_from_synchronously_cancellable_siblings() {
    for kind in ["prepared", "running", "unknown"] {
        let x = workspace().await;
        let f = &x.f;
        wipe_spare_slots(f).await;
        let c = live(f).await.at(f, LIMIT).await;
        let other = sibling(f, &c, kind, LIMIT).await;
        if kind == "prepared" {
            assert_slot_held(f, &c, true, true).await;
            assert_slot_held(f, &c, false, false).await;
            let cancel = invoke(f, "execution.cancel", Some(&other), json!({}))
                .await
                .unwrap();
            assert_eq!(cancel["stop_confirmed"], true);
            assert_eq!(settled(f, &c).await.version, LIMIT + 1);
        } else {
            let partial = resolve(f, &c, true, true).await.unwrap();
            assert_eq!(partial["unresolved_work_effects"], true);
            assert_eq!(partial["recovery_blocked"], true);
            assert_eq!(Cursor::from(&partial).version, LIMIT + 1);
            assert_slot_held(f, &other, true, false).await;
            assert_eq!(settled(f, &other).await.version, LIMIT + 1);
            assert_eq!(c.state(f).await[2], false);
        }
        println!(
            "CEILING sibling={kind} final={} other={}",
            c.state(f).await,
            other.state(f).await
        );
        Publish::stage(&x).await.activate(f).await.unwrap();
    }
}
#[tokio::test]
async fn exposed_prepared_is_not_an_operator_clearance_slot() {
    let mut misses = vec![];
    for exposure in ["outbox", "receipt"] {
        let x = workspace().await;
        let f = &x.f;
        wipe_spare_slots(f).await;
        let c = live(f).await.at(f, LIMIT).await;
        let mut other = sibling(f, &c, "prepared", LIMIT).await;
        if exposure == "outbox" {
            edit(&f.admin,"INSERT INTO awr_team.outbox(tenant_id,project_id,id,aggregate_id,state,payload_json) VALUES($1,$2,$3,$4,'delivered','{}')",&[&TENANT,&PROJECT,&uid(),&other.run]).await;
        } else {
            let receipt = uid();
            let p = json!({"note":"The previous caller is still checking the file.","outcome":"unknown","client_id":"cli-a","session_id":"session-a","workstream_id":f.set.workstream_id,"ownership_version":f.set.ownership_version,"coordinator_epoch":f.set.coordinator_epoch,"contract_hash":f.set.contract_hash,"observed_paths":["src/api/result.json"],"scope_violation":false,"execution_version":(LIMIT-1).to_string()});
            edit(&f.admin,"INSERT INTO awr_team.execution_receipts(tenant_id,project_id,id,execution_id,reporter_actor_id,receipt_kind,digest,payload_json) VALUES($1,$2,$3,$4,'agent','caller_asserted',$5,$6)",&[&TENANT,&PROJECT,&receipt,&other.run,&awr_team::request_hash(&p).unwrap(),&p]).await;
            other.tip = Some(receipt);
        }
        let prior = c.state(f).await;
        let snap = image(&f.admin).await;
        let partial = resolve(f, &c, true, true).await;
        if let Ok(v) = partial {
            assert_eq!(v["recovery_blocked"], true);
            assert_eq!(v["unresolved_work_effects"], true);
            let spent = Cursor::from(&v);
            assert_eq!(spent.version, LIMIT + 1);
            let persisted = image(&f.admin).await;
            let op = resolve(f, &other, true, true).await;
            let stop = invoke(f, "execution.cancel", Some(&other), json!({})).await;
            let start = launch(f, &other).await;
            let repeat = resolve(f, &spent, true, true).await;
            let next = plan(f).await;
            println!(
                "EXPOSED {exposure} before={prior} settled={} sibling={} sibling_review={} cancel={} start={} repeat={} prepare={}",
                c.state(f).await,
                other.state(f).await,
                label(&op),
                label(&stop),
                label(&start),
                label(&repeat),
                label(&next)
            );
            assert!(
                refused(&op)
                    && refused(&stop)
                    && start.is_err()
                    && repeat.is_err()
                    && matches!(next, Err(PgError::RecoveryBlocked))
            );
            unchanged(&f.admin, &persisted).await;
            misses.push(exposure);
        } else {
            assert!(refused(&partial));
            unchanged(&f.admin, &snap).await;
        }
    }
    assert!(
        misses.is_empty(),
        "spent the last slot on the strength of an ineligible prepared sibling: {misses:?}"
    );
}

async fn reattribute(f: &mut Fixture, c: &Cursor) -> Res {
    let plan = ExecutionAttributionPlan {
        protocol_version: 1,
        tenant_id: TENANT.to_owned(),
        project_id: PROJECT.to_owned(),
        attributions: vec![ExecutionAttributionEntry {
            execution_id: c.run.clone(),
            executor_client_id: "cli-a".into(),
        }],
    };
    let preview = OperatorExecutionAttribution::preview(&mut f.admin, &plan).await?;
    OperatorExecutionAttribution::apply(
        &mut f.admin,
        &plan,
        &uid(),
        txt(&preview["state_digest"]),
        txt(&preview["plan_digest"]),
    )
    .await
}
#[tokio::test]
async fn legacy_sibling_requires_space_for_attribution_and_review() {
    for n in [LIMIT - 2, LIMIT - 1, LIMIT] {
        let mut x = workspace().await;
        let f = &mut x.f;
        wipe_spare_slots(f).await;
        let c = live(f).await.at(f, LIMIT).await;
        let mut old = sibling(f, &c, "unknown", n).await;
        edit(&f.admin,"UPDATE awr_team.executions SET executor_client_id=NULL,ownership_version=NULL,workstream_id=NULL WHERE id=$1",&[&old.run]).await;
        if n == LIMIT {
            assert_slot_held(f, &c, true, true).await;
            assert_slot_held(f, &c, false, false).await;
            let before = image(&f.admin).await;
            let result = reattribute(f, &old).await;
            assert!(result.is_err());
            unchanged(&f.admin, &before).await;
            println!(
                "LEGACY {n} unrepresentable attribution={} other_slot_preserved=true",
                label(&result)
            );
        } else {
            let partial = resolve(f, &c, true, true).await.unwrap();
            assert_eq!(partial["recovery_blocked"], true);
            assert_eq!(partial["unresolved_work_effects"], true);
            reattribute(f, &old).await.unwrap();
            let state = old.state(f).await;
            assert_eq!(state[1], n + 1);
            old.version += 1;
            let final_slot = settled(f, &old).await;
            assert_eq!(final_slot.version, n + 2);
            println!(
                "LEGACY {n} attribution and reconciliation succeeded final={}",
                old.state(f).await
            );
        }
    }
}
#[tokio::test]
async fn unbound_reservations_require_one_more_operator_slot() {
    for state in ["reserved", "unknown"] {
        let x = workspace().await;
        let f = &x.f;
        wipe_spare_slots(f).await;
        let c = live(f).await.at(f, LIMIT).await;
        edit(&f.admin,"INSERT INTO awr_team.resource_reservations(tenant_id,project_id,id,work_id,resource_kind,canonical_key,state) VALUES($1,$2,'unbound','a','named','qa-manual-check',$3)",&[&TENANT,&PROJECT,&state]).await;
        assert_slot_held(f, &c, true, true).await;
        assert_slot_held(f, &c, false, false).await;
        let c = c.at(f, LIMIT - 1).await;
        let partial = resolve(f, &c, true, true).await.unwrap();
        assert_eq!(partial["recovery_blocked"], true);
        assert_eq!(partial["unresolved_work_effects"], true);
        let terminal = Cursor::from(&partial);
        assert_slot_held(f, &terminal, true, true).await;
        let remained=scalar(&f.admin,"SELECT jsonb_build_array(execution_id,state) FROM awr_team.resource_reservations WHERE id='unbound'",&[]).await;
        assert_eq!(remained, json!([null, state]));
        edit(&f.admin,"DELETE FROM awr_team.resource_reservations WHERE id='unbound' AND execution_id IS NULL",&[]).await;
        assert_slot_held(f, &terminal, true, false).await;
        assert_eq!(settled(f, &terminal).await.version, LIMIT + 1);
    }
}
#[tokio::test]
async fn mandatory_block_not_displaced_by_another_eligible_sibling() {
    let x = workspace().await;
    let f = &x.f;
    let r = live(f).await.at(f, LIMIT - 1).await;
    let h = Cursor::from(&resolve(f, &r, false, false).await.unwrap());
    assert_eq!(h.version, LIMIT);
    let sibling = sibling(f, &h, "running", LIMIT).await;
    assert_slot_held(f, &h, true, false).await;
    assert_slot_held(f, &h, false, false).await;
    let part = resolve(f, &h, true, true).await.unwrap();
    assert_eq!(part["recovery_blocked"], true);
    assert_eq!(part["unresolved_work_effects"], true);
    assert_slot_held(f, &sibling, true, false).await;
    settled(f, &sibling).await;
}
#[tokio::test]
async fn controlled_clear_needs_exclusive_effects_at_limit() {
    for interference in ["none", "execution", "reservation"] {
        let x = workspace().await;
        let f = &x.f;
        let c = live(f).await.at(f, LIMIT - 2).await;
        let first = note(f, &c).await;
        let tip = note(f, &first).await;
        assert_eq!(tip.version, LIMIT);
        if interference == "execution" {
            let sibling = sibling(f, &tip, "running", LIMIT - 1).await;
            assert_slot_held(f, &tip, false, false).await;
            let v = resolve(f, &sibling, true, true).await.unwrap();
            assert_eq!(v["recovery_blocked"], true);
            assert_eq!(tip.state(f).await[4], 1);
            settled(f, &tip).await;
            continue;
        }
        if interference == "reservation" {
            edit(&f.admin,"INSERT INTO awr_team.resource_reservations(tenant_id,project_id,id,work_id,resource_kind,canonical_key,state) VALUES($1,$2,'interference','a','named','bundle','unknown')",&[&TENANT,&PROJECT]).await;
            assert_slot_held(f, &tip, false, false).await;
            edit(
                &f.admin,
                "DELETE FROM awr_team.resource_reservations WHERE id='interference'",
                &[],
            )
            .await;
        }
        let t = attest(f, &tip, true).await.unwrap();
        assert_eq!(t["controlled_recovery_cleared"], true);
        assert_eq!(t["recovery_blocked"], false);
        assert_eq!(t["execution_version"], (LIMIT + 1).to_string());
        assert_eq!(tip.state(f).await[4], 0);
        Publish::stage(&x).await.activate(f).await.unwrap();
    }
}
#[tokio::test]
async fn unconfirmed_attestation_reserves_two_future_slots() {
    for n in [LIMIT - 2, LIMIT - 1, LIMIT] {
        let x = workspace().await;
        let f = &x.f;
        let current = live(f).await.at(f, n).await;
        let before = image(&f.admin).await;
        let wait = attest(f, &current, false).await;
        if n > LIMIT - 2 {
            assert!(refused(&wait));
            unchanged(&f.admin, &before).await;
            let result = attest(f, &current, true).await.unwrap();
            assert_eq!(result["recovery_blocked"], false);
            assert_eq!(Cursor::from(&result).version, n + 1);
        } else {
            let stopped = attest(f, &Cursor::from(&wait.unwrap()), true)
                .await
                .unwrap();
            let tip = Cursor::from(&stopped);
            assert_eq!(stopped["recovery_blocked"], true);
            assert_eq!(tip.version, LIMIT);
            assert_slot_held(f, &tip, true, false).await;
            assert_eq!(settled(f, &tip).await.version, LIMIT + 1);
        }
    }
}

#[tokio::test]
async fn selection_counter_round_trips_through_ingest_and_outcome() {
    let f = setup_integration().await;
    edit(
        &f.admin,
        "UPDATE awr_team.delivery_selections SET selection_version=$1 WHERE work_id='a'",
        &[&(LIMIT - 1)],
    )
    .await;
    for expected in [LIMIT, LIMIT + 1] {
        let mut candidate = f.selection.clone();
        candidate.request_id = uid();
        candidate.expected_selected_digest = Some(candidate.candidate.binding.digest().unwrap());
        let commit = f
            .store
            .select_candidate(TENANT, PROJECT, A, candidate)
            .await
            .unwrap();
        assert_eq!(number(&commit["data"]["selection_version"]), expected);
        let (r, v) = observation(&f, &format!("selection-{expected}")).await;
        assert_eq!(
            number(&v["data"]["observation_receipt"]["selection_version"]),
            expected
        );
        println!(
            "SELECTION stored={expected} legitimate candidate reselection, reserve and ingest"
        );
        assert_eq!(
            three(&f, &r, "selection counter").await,
            ["ok"; 3],
            "committed observation cannot be replayed"
        );
    }
}
#[tokio::test]
async fn superseded_observations_stay_historical_on_all_replays() {
    let f = setup_integration().await;
    let ticket = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                connector_id: f.request.connector_id.clone(),
                connector_version: f.request.connector_version.clone(),
                request_id: uid(),
                candidate_digest: f.request.candidate_digest.clone(),
                read_set: f.set.clone(),
                lease_seconds: 120,
            },
        )
        .await
        .unwrap();
    let (mut cmd, latest) = observation(&f, "fresh-inspection").await;
    cmd.inspection_id = txt(&ticket["data"]["inspection_id"]).into();
    cmd.request_id = uid();
    cmd.event_id = "delayed-inspection".into();
    let old = submit(&f, &cmd).await.unwrap();
    assert_eq!(old["data"]["observation_receipt"]["state"], "superseded");
    assert_eq!(latest["data"]["observation_receipt"]["state"], "applied");
    original_pair(&f, &cmd, &old).await;
    reuse(&f, &cmd, &old).await;
}
#[tokio::test]
async fn completed_package_requires_contiguous_receipts_and_paired_baseline_provenance() {
    let x = workspace().await;
    let f = &x.f;
    f.integrate().await;
    let root = caller_root(f).await;
    let first = Cursor::from(&resolve(f, &root, false, false).await.unwrap());
    let end = settled(f, &first).await;
    let saved = root.saved(f).await;
    let mut bad = saved.clone();
    bad["baseline_transition_provenance"] =
        json!({"origin":"caller_asserted","purpose":"provenance_only"});
    root.put(f, &bad).await;
    for case in ["unpaired baseline", "gap after settled root"] {
        if case.starts_with("gap") {
            root.put(f, &saved).await;
            first.shift(f, 1).await;
            end.shift(f, 1).await;
            end.at(f, end.version + 1).await;
            end.cancelled(f, true).await;
        }
        let current = if case.starts_with("gap") {
            Cursor {
                version: end.version + 1,
                ..end.clone()
            }
        } else {
            end.clone()
        };
        let im = image(&f.admin).await;
        let op = resolve(f, &current, true, true).await;
        assert!(refused(&op));
        unchanged(&f.admin, &im).await;
        let result = finalize(&x).await;
        println!(
            "COMPLETION {case} reconcile={} finalize={}",
            label(&op),
            label(&result)
        );
        assert!(matches!(result, Err(PgError::EvidenceInvalid)));
    }
    first.shift(f, -1).await;
    end.shift(f, -1).await;
    end.at(f, end.version).await;
    end.cancelled(f, false).await;
    finalize(&x).await.unwrap();
}
#[tokio::test]
async fn controlled_report_with_a_valid_baseline_then_a_mismatched_descriptor() {
    let x = workspace().await;
    let f = &x.f;
    let c = live(f).await;
    let revision = |n: &str| json!({"resource":"local-repository:package-history","format":"git_sha1","value":n.repeat(40)});
    let statement = json!({"kind":"caller_asserted_git_baseline_v1","operation":"fast_forward_only",
 "workspace_before_revision":revision("1"),"imported_revision":revision("2"),"workspace_after_revision":revision("2"),"contribution_paths":["src/api/result.json"]});
    let res=invoke(f,"execution.report",Some(&c),json!({"outcome":"unknown","note":"Awaiting filesystem confirmation.","observed_paths":["src/api/result.json"],"baseline_transition":statement})).await.unwrap();
    let h = Cursor::from(&res);
    let original = h.saved(f).await;
    assert_eq!(original["baseline_transition"], statement);
    assert_eq!(
        original["baseline_transition_provenance"]["purpose"],
        "provenance_only"
    );
    let mut changed = original.clone();
    changed["baseline_transition_provenance"]["purpose"] = json!("approval");
    h.put(f, &changed).await;
    let prior = image(&f.admin).await;
    assert!(refused(&resolve(f, &h, true, true).await));
    unchanged(&f.admin, &prior).await;
    h.put(f, &original).await;
    let end = attest(f, &h, true).await.unwrap();
    assert_eq!(end["controlled_recovery_cleared"], true);
    let change = Publish::stage(&x).await;
    h.put(f, &changed).await;
    change.blocked(f, "false baseline descriptor").await;
    h.put(f, &original).await;
    change.activate(f).await.unwrap();
}

// Exercise the same originating evidence check through the business completion path.
#[tokio::test]
async fn confirmation_fact_with_contradictory_origin_must_not_complete_work() {
    let mut leaks = vec![];
    for condition in [
        "duplicate journal",
        "nonexistent source",
        "wrong audit digest",
    ] {
        let x = workspace().await;
        let f = &x.f;
        let id = f.integrate().await;
        let origin=scalar(&f.admin,"SELECT j.result_json FROM awr_team.delivery_integration_intents t
   JOIN awr_team.delivery_facts a ON t.confirmation_fact_id=a.id
   JOIN awr_team.delivery_sync_requests j ON j.result_json#>>'{data,observation_receipt,receipt_id}'=a.inbox_id
   WHERE t.id=$1 AND j.result_json#>>'{data,event_replayed}'='false'",&[&id]).await;
        let k = txt(&origin["request_id"]);
        let n = number(&origin["committed_project_revision"]);
        let mut q = query("delivery.neutral.outcome");
        q.request_id = Some(k.into());
        q.work_id = Some("a".into());
        let pre = f
            .reads
            .query(TENANT, PROJECT, WORKER, q.clone())
            .await
            .unwrap();
        assert_eq!(pre["data"]["receipt"], origin);
        match condition {
            "duplicate journal" => occupy(&f.admin, "journal", n).await,
            "nonexistent source" => {
                edit(&f.admin,"UPDATE awr_team.delivery_sync_requests SET result_json=jsonb_set(result_json,'{source_snapshot_id}','\"not-an-activation\"') WHERE request_id=$1",&[&k]).await;
                edit(&f.admin,"UPDATE awr_team.ops_audit_records SET source_version='not-an-activation' WHERE request_id=$1",&[&k]).await;
            }
            _ => edit(
                &f.admin,
                "UPDATE awr_team.ops_audit_records SET digest=repeat('3',64) WHERE request_id=$1",
                &[&k],
            )
            .await,
        }
        let lookup = f.reads.query(TENANT, PROJECT, WORKER, q).await;
        assert!(matches!(lookup, Err(PgError::SourceDivergence)));
        let count = "SELECT jsonb_build_array(state,(SELECT count(*) FROM awr_team.completion_receipts)) FROM awr_team.work_runtime WHERE work_id='a'";
        let before = scalar(&f.admin, count, &[]).await;
        let outcome = finalize(&x).await;
        let after = scalar(&f.admin, count, &[]).await;
        println!(
            "ORIGIN_COMPLETION {condition} lookup={} before={before} finalize={} after={after}",
            label(&lookup),
            label(&outcome)
        );
        if outcome.is_ok() {
            assert_eq!(after, json!(["completed", 1]));
            leaks.push(condition);
        } else {
            assert_eq!(before, after);
            if condition == "duplicate journal" {
                vacate(&f.admin, "journal", n).await;
            }
            edit(
                &f.admin,
                "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1",
                &[&k, &origin],
            )
            .await;
            edit(&f.admin,"UPDATE awr_team.ops_audit_records SET digest=$2,source_version=$3 WHERE request_id=$1",&[&k,&digest_of(&origin["data"]),&txt(&origin["source_snapshot_id"])]).await;
            finalize(&x).await.unwrap();
        }
    }
    assert!(
        leaks.is_empty(),
        "integration received credit despite contradictory original receipt: {leaks:?}"
    );
}

#[tokio::test]
async fn derived_steps_detect_orphan_audits_and_do_not_consume_foreign_retry_keys() {
    let x = SourceFixture::new(false).await;
    x.finalize(&uid()).await;
    let f = &x.f;
    for kind in ["source", "refresh"] {
        let claim_id = uid();
        let l = x.take(&claim_id, kind).await;
        let step = if kind == "source" { "defer" } else { "ack" };
        let key = format!("pump-{}-{}-{step}", l.intent_id(), l.fence());
        let finish = async || {
            if kind == "source" {
                f.store
                    .defer_sync_intent(TENANT, PROJECT, WORKER, &l, "preconditions_changed", 25)
                    .await
            } else {
                f.store
                    .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, &l)
                    .await
            }
        };
        edit(&f.admin,"INSERT INTO awr_team.ops_audit_records(tenant_id,project_id,id,category,action,result,actor_id,client_id,target_kind,request_id,summary_json)
   SELECT tenant_id,project_id,'orphan','delivery',action,result,actor_id,client_id,target_kind,$2,'{}' FROM awr_team.ops_audit_records WHERE request_id=$1",&[&claim_id,&key]).await;
        let before = image(&f.admin).await;
        let denied = finish().await;
        assert!(matches!(denied, Err(PgError::SourceDivergence)));
        unchanged(&f.admin, &before).await;
        edit(
            &f.admin,
            "DELETE FROM awr_team.ops_audit_records WHERE id='orphan'",
            &[],
        )
        .await;
        edit(&f.admin,"INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json) VALUES($1,$2,'other-actor','other-client',$3,repeat('5',64),'{}')",&[&TENANT,&PROJECT,&key]).await;
        let n = rev(&f.admin).await;
        let result = finish().await.unwrap();
        assert_eq!(result["request_id"], key);
        assert_eq!(rev(&f.admin).await, n + 1);
        assert_eq!(scalar(&f.admin,"SELECT to_jsonb(count(*)) FROM awr_team.delivery_sync_requests WHERE request_id=$1",&[&key]).await,2);
    }
}

// The committed revision is a coordinate in the project's history. Move the
// journal, event and current audit together, leaving the actual cursor in place.
#[tokio::test]
async fn event_reuse_cannot_reference_a_future_project_revision() {
    let f = setup_integration().await;
    let (r, v) = observation(&f, "future-origin").await;
    let n = number(&v["committed_project_revision"]);
    let future = n + 500;
    let relocate = async |from: i64, to: i64, legacy: bool| {
        let mut row = v.clone();
        row["committed_project_revision"] = json!(to.to_string());
        edit(
            &f.admin,
            "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1",
            &[&r.request_id, &row],
        )
        .await;
        edit(&f.admin, "UPDATE awr_team.events SET project_revision=$2 WHERE project_revision=$1 AND event_index=0",
             &[&from, &to]).await;
        audit(&f, &row, &v["data"], legacy).await;
    };
    let mut lost = vec![];
    for legacy in [false, true] {
        original_pair(&f, &r, &v).await;
        relocate(n, future, legacy).await;
        assert!(rev(&f.admin).await < future);
        let states = three(&f, &r, &format!("future origin legacy={legacy}")).await;
        assert!(rev(&f.admin).await < future);
        if states != ["SourceDivergence"; 3] {
            lost.push(states);
        }
        relocate(future, n, legacy).await;
        original_pair(&f, &r, &v).await;
        reuse(&f, &r, &v).await;
    }
    assert!(
        lost.is_empty(),
        "a new event replay was committed before its claimed origin: {lost:?}"
    );
}

// An explicit settled declaration and its workspace proof are still present.
// Absence of the single boolean cannot turn this into a cancellable legacy run.
#[tokio::test]
async fn lost_flag_cannot_reopen_a_gap_above_a_workspace_settlement() {
    let x = workspace().await;
    let f = &x.f;
    f.integrate().await;
    let root = caller_root(f).await;
    let saved = root.saved(f).await;
    let mut incomplete = saved.clone();
    assert!(incomplete["workspace_settlement"].is_object());
    assert_eq!(
        incomplete
            .as_object_mut()
            .unwrap()
            .remove("effects_settled"),
        Some(json!(true))
    );
    let gap = root.at(f, root.version + 1).await;
    gap.cancelled(f, true).await;
    let intact = image(&f.admin).await;
    let blocked = resolve(f, &gap, true, true).await;
    assert!(refused(&blocked));
    unchanged(&f.admin, &intact).await;
    root.put(f, &incomplete).await;
    let prior = gap.state(f).await;
    let baseline = image(&f.admin).await;
    let attempt = resolve(f, &gap, true, true).await;
    println!(
        "HIDDEN_FLAG intact={} removed={} before={prior} after={}",
        label(&blocked),
        label(&attempt),
        gap.state(f).await
    );
    if attempt.is_ok() {
        assert!(matches!(finalize(&x).await, Err(PgError::EvidenceInvalid)));
        root.put(f, &saved).await;
        // Even with the original root restored the newly committed gap survives.
        assert!(matches!(finalize(&x).await, Err(PgError::EvidenceInvalid)));
    } else {
        unchanged(&f.admin, &baseline).await;
        root.put(f, &saved).await;
        root.at(f, root.version).await;
        root.cancelled(f, false).await;
        settled(f, &root).await;
        finalize(&x).await.unwrap();
    }
    assert!(
        refused(&attempt),
        "implicit legacy interpretation created a post-settlement gap"
    );
}
