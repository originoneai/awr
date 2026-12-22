//! Round 31. Solely for the repository's isolated pg-tests fixture.
//! All business operations use the real stores. Admin SQL seeds one boundary or
//! retained-state discrepancy at a time and observes the result independently.
#![cfg(feature = "pg-tests")]
#![allow(clippy::await_holding_lock)]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/delivery_publication.rs"]
mod publication;
#[path = "fixtures/scoped_runner.rs"]
mod runner;
use acceptance::SourceFixture;
use awr_team::delivery::{
    DELIVERY_PROTOCOL, DELIVERY_PROTOCOL_VERSION, DeliveryEnvelope, FactSource, IntegrationOutcome,
};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{Fixture, INPUT, SUPERVISOR, WORKER, setup_integration};
use serde_json::{Value, json};
use std::path::Path;
use tokio_postgres::{Client, types::ToSql};
type Answer = PgResult<Value>;
type Params<'a> = &'a [&'a (dyn ToSql + Sync)];
const MAX: i64 = 999_999_999_999_999_999;
fn id() -> String {
    format!("qa31-{}", awr_core::Id::new())
}
fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}
fn status<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn one(db: &Client, q: &str, p: Params<'_>) {
    assert_eq!(db.execute(q, p).await.unwrap(), 1, "{q}")
}
async fn data(db: &Client, q: &str, p: Params<'_>) -> Value {
    db.query_one(q, p).await.unwrap().get(0)
}
async fn revision(db: &Client) -> i64 {
    db.query_one(
        "SELECT project_revision FROM awr_team.projects WHERE id=$1 AND tenant_id=$2",
        &[&PROJECT, &TENANT],
    )
    .await
    .unwrap()
    .get(0)
}
async fn set_rev(db: &Client, n: i64) {
    one(
        db,
        "UPDATE awr_team.projects SET project_revision=$1 WHERE tenant_id=$2 AND id=$3",
        &[&n, &TENANT, &PROJECT],
    )
    .await
}
// Capture complete row contents, not just cardinalities. Exclude diagnostic denials.
async fn snapshot(db: &Client) -> Value {
    let sql:String=db.query_one(r#"SELECT 'SELECT jsonb_object_agg(n,h) FROM ('||string_agg(
 format('SELECT %L n, (SELECT md5(coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t))::text,'''')) FROM awr_team.%I t) h',tablename,tablename),' UNION ALL ')||') d'
 FROM pg_tables WHERE schemaname='awr_team' AND (tablename LIKE 'delivery_%' OR tablename IN
 ('projects','events','ops_audit_records','work_runtime','executions','execution_receipts','completion_receipts','resource_reservations','outbox','claims','sessions','evidence'))"#,&[]).await.unwrap().get(0);
    data(db, &sql, &[]).await
}
async fn same(db: &Client, old: &Value) {
    let new = snapshot(db).await;
    let changed: Vec<_> = old
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| old[*k] != new[*k])
        .collect();
    assert!(
        changed.is_empty(),
        "unexpected durable changes in {changed:?}"
    );
}
fn image(path: Option<&Path>) -> Option<(Vec<u8>, std::time::SystemTime)> {
    path.map(|p| {
        (
            std::fs::read(p).unwrap(),
            p.metadata().unwrap().modified().unwrap(),
        )
    })
}
async fn seed(db: &Client, case: &str, prior: i64) {
    let n = prior + 1;
    match case{
 "max"=>set_rev(db,MAX).await,
 "audit"=>one(db,"INSERT INTO awr_team.ops_audit_records(tenant_id,project_id,id,category,action,result,actor_id,client_id,target_kind,request_id,summary_json)
 VALUES($1,$2,'r31-orphan','delivery','delivery.inspection.reserve','committed','absent-actor','other-cli','delivery','other-id',jsonb_build_object('committed_project_revision',$3::text))",&[&TENANT,&PROJECT,&n.to_string()]).await,
 "request"=>one(db,"INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json)
 VALUES($1,$2,'absent-actor','other-cli','r31-orphan',repeat('b',64),jsonb_build_object('committed_project_revision',$3::text))",&[&TENANT,&PROJECT,&n.to_string()]).await,
 "event0"|"event7"=>one(db,"INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,payload_json) VALUES($1,$2,'r31-orphan',$3,$4,'other.change','another','{}')",&[&TENANT,&PROJECT,&n,&(if case=="event7"{7i32}else{0})]).await,_=>unreachable!()}
}
async fn restore(db: &Client, case: &str, prior: i64) {
    match case {
        "max" => set_rev(db, prior).await,
        "audit" => {
            one(
                db,
                "DELETE FROM awr_team.ops_audit_records WHERE id='r31-orphan'",
                &[],
            )
            .await
        }
        "request" => {
            one(
                db,
                "DELETE FROM awr_team.delivery_sync_requests WHERE request_id='r31-orphan'",
                &[],
            )
            .await
        }
        _ => one(db, "DELETE FROM awr_team.events WHERE id='r31-orphan'", &[]).await,
    }
}
// In addition to checking restored bytes and committed rows, count row writes
// even if their transaction rolls back. The sequence lives in this test schema.
async fn watch_mutations(db: &Client) {
    db.batch_execute(r#"
      DO $watch$ DECLARE rel text; BEGIN
        IF to_regclass('awr_team.r31_dml_attempts') IS NOT NULL THEN RETURN; END IF;
        CREATE SEQUENCE awr_team.r31_dml_attempts;
        GRANT USAGE ON SEQUENCE awr_team.r31_dml_attempts TO awr_app;
        CREATE FUNCTION awr_team.r31_touch() RETURNS trigger LANGUAGE plpgsql AS $body$
        BEGIN
          PERFORM nextval('awr_team.r31_dml_attempts');
          IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
          RETURN NEW;
        END
        $body$;
        FOR rel IN SELECT tablename FROM pg_tables WHERE schemaname='awr_team'
          AND (tablename LIKE 'delivery_%' OR tablename IN ('projects','events','ops_audit_records'))
        LOOP
          EXECUTE format('CREATE TRIGGER r31_attempt BEFORE INSERT OR UPDATE OR DELETE ON awr_team.%I
            FOR EACH ROW EXECUTE FUNCTION awr_team.r31_touch()',rel);
        END LOOP;
      END $watch$;"#).await.unwrap();
}
async fn attempts(db: &Client) -> i64 {
    db.query_one(
        "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM awr_team.r31_dml_attempts",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}
// The identical valid operation must commit exactly once when the obstruction is removed.
macro_rules! slots {
    ($db:expr,$name:expr,$path:expr,$op:expr) => {{
        let db = $db;
        let file: Option<&Path> = $path;
        watch_mutations(db).await;
        let n = revision(db).await;
        let clean = snapshot(db).await;
        for which in ["max", "audit", "request", "event0", "event7"] {
            seed(db, which, n).await;
            let old = snapshot(db).await;
            let bytes = image(file);
            let mark = attempts(db).await;
            let refused = $op.await;
            assert!(
                if which == "max" {
                    matches!(refused, Err(PgError::PreconditionsChanged))
                } else {
                    matches!(refused, Err(PgError::SourceDivergence))
                },
                "{} {} {}",
                $name,
                which,
                status(&refused)
            );
            same(db, &old).await;
            assert_eq!(image(file), bytes, "{} {which}", $name);
            assert_eq!(
                attempts(db).await,
                mark,
                "{} {which} attempted DML before refusal",
                $name
            );
            restore(db, which, n).await;
            same(db, &clean).await;
        }
        let mark = attempts(db).await;
        let ok = $op.await.unwrap();
        assert!(
            attempts(db).await > mark,
            "{} missing witness on clean control",
            $name
        );
        assert_eq!(revision(db).await, n + 1, "{} control", $name);
        println!(
            "SLOTS {} max/audit/request/event0/event7 unchanged, zero row writes, clean commit +1",
            $name
        );
        ok
    }};
}
fn ticket(f: &Fixture) -> ReserveDeliveryInspection {
    ReserveDeliveryInspection {
        read_set: f.set.clone(),
        connector_id: f.request.connector_id.clone(),
        connector_version: f.request.connector_version.clone(),
        candidate_digest: f.request.candidate_digest.clone(),
        request_id: id(),
        lease_seconds: 180,
    }
}
fn request(f: &Fixture, t: &Value) -> IngestDeliveryFacts {
    IngestDeliveryFacts {
        read_set: f.set.clone(),
        request_id: id(),
        inspection_id: s(&t["data"]["inspection_id"]).into(),
        connector_id: f.request.connector_id.clone(),
        event_id: id(),
        records: vec![DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record: f.observation("batch-31", IntegrationOutcome::Applied),
        }],
    }
}
async fn ingest(f: &Fixture, r: &IngestDeliveryFacts) -> Answer {
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, r.clone())
        .await
}
async fn lookup(f: &Fixture, k: &str) -> Answer {
    let mut q = query("delivery.neutral.outcome");
    q.request_id = Some(k.into());
    q.work_id = Some("a".into());
    Ok(f.reads.query(TENANT, PROJECT, WORKER, q).await?["data"]["receipt"].clone())
}
#[tokio::test]
async fn publication_bytes_and_journal_preflight() {
    let f = publication::setup_publisher().await;
    let db = &f.admin;
    let store = &f.store;
    let path = f.root.join("ledger.yaml");
    let req = f.request(&id()).await;
    let p = slots!(
        db,
        "source.prepare",
        Some(&path),
        store.prepare_source_publication(TENANT, PROJECT, A, req.clone())
    );
    let renew = RenewDeliveryPublicationLease {
        step: f.step(&p["data"], &id()),
        lease_seconds: 180,
    };
    let current = slots!(
        db,
        "source.renew",
        Some(&path),
        store.renew_source_publication(TENANT, PROJECT, A, renew.clone())
    );
    let write = f.step(&current["data"], &id());
    let plan = f.after_bytes(&current["data"]).await;
    assert_ne!(f.bytes(), plan);
    // A legacy audit alone owns the retry key, even without a revision in the summary.
    one(db,"INSERT INTO awr_team.ops_audit_records(tenant_id,project_id,id,category,action,result,actor_id,client_id,target_kind,request_id)
 VALUES($1,$2,'r31-key','delivery','delivery.source.confirm','committed','agent','cli-a','delivery',$3)",&[&TENANT,&PROJECT,&write.request_id]).await;
    let orig = image(Some(&path));
    let before = snapshot(db).await;
    assert!(matches!(
        store
            .write_source_publication(TENANT, PROJECT, A, write.clone())
            .await,
        Err(PgError::SourceDivergence)
    ));
    same(db, &before).await;
    assert_eq!(orig, image(Some(&path)));
    one(
        db,
        "DELETE FROM awr_team.ops_audit_records WHERE id='r31-key'",
        &[],
    )
    .await;
    let applied = slots!(
        db,
        "source.write",
        Some(&path),
        store.write_source_publication(TENANT, PROJECT, A, write.clone())
    );
    assert_eq!(f.bytes(), plan);
    assert_eq!(applied["data"]["phase"], "source_written");
    let confirm = f.step(&current["data"], &id());
    let done = slots!(
        db,
        "source.confirm",
        Some(&path),
        store.confirm_source_publication(TENANT, PROJECT, A, confirm.clone())
    );
    assert_eq!(done["data"]["phase"], "confirmed");
    // Historical replay takes precedence over the availability of the next slot.
    let rev = revision(db).await;
    seed(db, "event7", rev).await;
    let stable = snapshot(db).await;
    let again = store
        .write_source_publication(TENANT, PROJECT, A, write)
        .await
        .unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["data"], applied["data"]);
    same(db, &stable).await;
    assert_eq!(f.bytes(), plan);
}
#[tokio::test]
async fn abandon_pending_publication_and_last_available_revision() {
    println!(
        "ISOLATION pid={} db={}",
        std::process::id(),
        common::gate_db_name().await
    );
    let f = publication::setup_publisher().await;
    let db = &f.admin;
    let path = f.root.join("ledger.yaml");
    let before = f.bytes();
    let p = f.prepare(&id()).await;
    let cancel = f.step(&p, &id());
    let abandoned = slots!(
        db,
        "source.abandon",
        Some(&path),
        f.store
            .abandon_source_publication(TENANT, PROJECT, A, cancel.clone())
    );
    assert_eq!(abandoned["data"]["source_bytes_written"], false);
    assert_eq!(f.bytes(), before);
    set_rev(db, MAX - 1).await;
    let req = f.request(&id()).await;
    let last = f
        .store
        .prepare_source_publication(TENANT, PROJECT, A, req.clone())
        .await
        .unwrap();
    assert_eq!(revision(db).await, MAX);
    let prior = snapshot(db).await;
    let write = f.step(&last["data"], &id());
    assert!(matches!(
        f.store
            .write_source_publication(TENANT, PROJECT, A, write)
            .await,
        Err(PgError::PreconditionsChanged)
    ));
    assert_eq!(
        f.store
            .prepare_source_publication(TENANT, PROJECT, A, req)
            .await
            .unwrap()["replayed"],
        true
    );
    same(db, &prior).await;
    assert_eq!(f.bytes(), before);
}
#[tokio::test]
async fn inspection_generation_ingest_and_existing_request_are_atomic() {
    let f = setup_integration().await;
    let db = &f.admin;
    let t = ticket(&f);
    let store = &f.store;
    let reserved = slots!(
        db,
        "inspection.reserve",
        None,
        store.reserve_inspection(TENANT, PROJECT, WORKER, t.clone())
    );
    let mut other = t.clone();
    other.lease_seconds -= 1;
    let before = snapshot(db).await;
    assert!(matches!(
        store
            .reserve_inspection(TENANT, PROJECT, WORKER, other)
            .await,
        Err(PgError::IdempotencyConflict)
    ));
    let replay = store
        .reserve_inspection(TENANT, PROJECT, WORKER, t)
        .await
        .unwrap();
    assert_eq!(replay["data"], reserved["data"]);
    same(db, &before).await;
    let r = request(&f, &reserved);
    let first = slots!(db, "facts.ingest", None, ingest(&f, &r));
    let mut alias = r;
    alias.request_id = id();
    let next = slots!(db, "facts.ingest.event", None, ingest(&f, &alias));
    assert_eq!(next["data"]["event_replayed"], true);
    assert_eq!(
        next["data"]["observation_receipt"],
        first["data"]["observation_receipt"]
    );
}
#[tokio::test]
async fn integration_preparation_through_confirmation_resists_occupied_slots() {
    let f = setup_integration().await;
    let store = &f.store;
    let db = &f.admin;
    let prep = slots!(
        db,
        "integration.prepare",
        None,
        store.prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
    );
    let intent = s(&prep["data"]["integration_id"]);
    let claim = f.lease_request(&id(), intent);
    let lease = slots!(
        db,
        "integration.lease",
        None,
        store.lease_integration(TENANT, PROJECT, WORKER, claim.clone())
    );
    let send = f.dispatch_request(&id(), intent, s(&lease["data"]["lease_id"]));
    let first = slots!(
        db,
        "integration.dispatch",
        None,
        store.dispatch_integration(TENANT, PROJECT, WORKER, send.clone())
    );
    assert!(first.permit.is_some());
    let old = snapshot(db).await;
    assert!(
        store
            .dispatch_integration(TENANT, PROJECT, WORKER, send)
            .await
            .unwrap()
            .permit
            .is_none()
    );
    same(db, &old).await;
    let check = ticket(&f);
    slots!(
        db,
        "integration.inspection.reserve",
        None,
        store.reserve_integration_inspection(TENANT, PROJECT, WORKER, intent, check.clone())
    );
    let fact = f
        .ingest_record(&id(), f.observation(intent, IntegrationOutcome::Applied))
        .await;
    let c = f.confirm_request(&id(), intent, &fact);
    slots!(
        db,
        "integration.confirm",
        None,
        store.confirm_integration(TENANT, PROJECT, WORKER, c.clone())
    );
    assert_eq!(f.guards().await, 0);
}
#[tokio::test]
async fn prepared_rejection_retains_target_guard_until_commit() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let r = RejectPreparedDeliveryIntegration {
        request_id: id(),
        integration_id: s(&p["integration_id"]).into(),
        read_set: f.set.clone(),
        reason: "The reviewed package needs a new build.".into(),
    };
    assert_eq!(f.guards().await, 1);
    slots!(
        &f.admin,
        "integration.reject",
        None,
        f.store
            .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, r.clone())
    );
    assert_eq!(f.guards().await, 0);
}
#[tokio::test]
async fn connector_route_update_and_reuse_commit_once() {
    let (_guard, admin, name, reads) = fixture::setup_with_assigned_tasks().await;
    fixture::enable_writes(&admin).await;
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a';
 INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES('reader-tenant','publisher31','system','Package worker','active')").await.unwrap();
    let store =
        DeliverySyncStore::from_config(common::with_app_role(&common::test_config(), &name));
    let set = publication::set(&prepare(&reads, A, "a").await);
    let mut c = ConfigureDeliveryConnector {
        request_id: id(),
        read_set: set.clone(),
        expected_connector_version: "0".into(),
        mapping: DeliveryConnectorMapping {
            connector_id: "source31".into(),
            resource: "fixture://qa/packages".into(),
            provider: "reference".into(),
            principal_actor_id: "publisher31".into(),
            principal_client_id: "publication-client".into(),
            fact_source: FactSource::AdapterObservation,
            enabled: true,
            source_locator: None,
        },
    };
    store
        .configure_connector(TENANT, PROJECT, A, c.clone())
        .await
        .unwrap();
    c.request_id = id();
    c.expected_connector_version = "1".into();
    c.mapping.resource = "fixture://qa/revised".into();
    slots!(
        &admin,
        "connector.configure",
        None,
        store.configure_connector(TENANT, PROJECT, A, c.clone())
    );
    let mut cfg = ConfigureDeliveryRouteTemplate {
        request_id: id(),
        read_set: set,
        template_id: "release31".into(),
        source_connector_id: "source31".into(),
        source_connector_version: "2".into(),
        expected_template_version: "0".into(),
        enabled: true,
    };
    slots!(
        &admin,
        "route.configure",
        None,
        store.configure_route_template(TENANT, PROJECT, A, cfg.clone())
    );
    cfg.request_id = id();
    cfg.expected_template_version = "1".into();
    slots!(
        &admin,
        "route.update",
        None,
        store.configure_route_template(TENANT, PROJECT, A, cfg.clone())
    );
    admin.batch_execute("UPDATE awr_team.project_memberships SET business_roles='[\"supervisor\"]',assignment_grant=true WHERE actor_id='agent';UPDATE awr_team.workstream_grants SET can_manage=false WHERE client_id='cli-a'").await.unwrap();
    let reuse = ReuseDeliveryRouteTemplate {
        request_id: id(),
        read_set: publication::set(&prepare(&reads, A, "aa-assigned").await),
        template_id: cfg.template_id,
        template_version: "2".into(),
        source_connector_version: "2".into(),
        connector_id: "assigned31".into(),
    };
    slots!(
        &admin,
        "route.reuse",
        None,
        store.reuse_route_template(TENANT, PROJECT, A, reuse.clone())
    );
}

#[tokio::test]
async fn pump_claim_prepare_write_confirm_guard_physical_source() {
    let x = SourceFixture::new(false).await;
    x.finalize(&id()).await;
    let f = &x.f;
    let db = &f.admin;
    let store = &f.store;
    let path = x.root.0.join("ledger.yaml");
    let q = x.queue().await;
    let row = q["intents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["kind"] == "source")
        .unwrap();
    let claim = ClaimDeliverySyncIntent {
        request_id: id(),
        read_set: serde_json::from_value(row["read_set"].clone()).unwrap(),
        intent_id: s(&row["intent_id"]).into(),
        worker_id: "synchronizer31".into(),
        expected_fence: s(&row["fence"]).into(),
        lease_seconds: 180,
    };
    let lease = slots!(
        db,
        "pump.claim",
        Some(&path),
        store.claim_sync_intent(TENANT, PROJECT, WORKER, claim.clone())
    )
    .unwrap();
    let _ = slots!(
        db,
        "pump.prepare",
        Some(&path),
        store.prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 180)
    );
    let original = std::fs::read(&path).unwrap();
    let w = slots!(
        db,
        "pump.write",
        Some(&path),
        store.write_sync_source(TENANT, PROJECT, WORKER, &lease)
    );
    assert_eq!(w["data"]["phase"], "source_written");
    assert_ne!(std::fs::read(&path).unwrap(), original);
    let c = slots!(
        db,
        "pump.confirm",
        Some(&path),
        store.confirm_sync_source(TENANT, PROJECT, WORKER, &lease)
    );
    assert_eq!(c["data"]["phase"], "confirmed");
}
async fn pump_finish(f: &Fixture, l: &DeliverySyncLease, refresh: bool) -> Answer {
    if refresh {
        f.store
            .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, l)
            .await
    } else {
        f.store
            .defer_sync_intent(TENANT, PROJECT, WORKER, l, "source_unavailable", 30)
            .await
    }
}
async fn counter(db: &Client) -> i64 {
    db.query_one(
        "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM public.r31_writes",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}
#[tokio::test]
async fn pump_refresh_and_defer_preflight_precedes_any_queue_update() {
    let x = SourceFixture::new(false).await;
    x.finalize(&id()).await;
    let f = &x.f;
    let db = &f.admin;
    // Test-only nontransactional witness distinguishes early refusal from UPDATE + ROLLBACK.
    db.batch_execute("CREATE SEQUENCE public.r31_writes;
 GRANT USAGE ON SEQUENCE public.r31_writes TO awr_app;
 CREATE FUNCTION public.r31_mark() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM nextval('public.r31_writes'); RETURN NEW; END $$;
 CREATE TRIGGER r31_dml BEFORE UPDATE ON awr_team.delivery_notifications FOR EACH ROW EXECUTE FUNCTION public.r31_mark();
 CREATE TRIGGER r31_dml BEFORE UPDATE ON awr_team.delivery_sync_intents FOR EACH ROW EXECUTE FUNCTION public.r31_mark();").await.unwrap();
    let mut late = vec![];
    for (kind, refresh) in [("refresh", true), ("source", false)] {
        let l = x.take(&id(), kind).await;
        let prior = revision(db).await;
        for case in ["max", "audit", "request", "event0", "event7"] {
            seed(db, case, prior).await;
            let b = snapshot(db).await;
            let start = counter(db).await;
            let denied = pump_finish(f, &l, refresh).await;
            assert!(
                matches!(
                    denied,
                    Err(PgError::SourceDivergence | PgError::PreconditionsChanged)
                ),
                "{}",
                status(&denied)
            );
            same(db, &b).await;
            let hits = counter(db).await - start;
            println!(
                "PUMP {kind} {case} rejected={} updates={hits} durable_delta=0",
                status(&denied)
            );
            if hits != 0 {
                late.push((kind, case, hits));
            }
            restore(db, case, prior).await;
        }
        let b = counter(db).await;
        pump_finish(f, &l, refresh).await.unwrap();
        assert_eq!(counter(db).await - b, if refresh { 2 } else { 1 });
        assert_eq!(revision(db).await, prior + 1);
    }
    assert!(
        late.is_empty(),
        "queue mutations preceded rejection: {late:?}"
    );
}
#[tokio::test]
async fn pump_journal_without_audit_is_a_known_conflict() {
    let x = SourceFixture::new(false).await;
    x.finalize(&id()).await;
    let f = &x.f;
    let db = &f.admin;
    let mut missed = vec![];
    for (kind, step) in [("refresh", "ack"), ("source", "defer")] {
        let l = x.take(&id(), kind).await;
        let k = format!("pump-{}-{}-{step}", l.intent_id(), l.fence());
        one(db,"INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json) VALUES($1,$2,'integrator','cli-worker',$3,repeat('b',64),'{}')",&[&TENANT,&PROJECT,&k]).await;
        let before = snapshot(db).await;
        let r = pump_finish(f, &l, kind == "refresh").await;
        same(db, &before).await;
        let kind_of_error = match r {
            Err(PgError::SourceDivergence | PgError::IdempotencyConflict) => "conflict",
            Err(PgError::Db(e))
                if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) =>
            {
                let detail = e.as_db_error().unwrap();
                assert_eq!(detail.table(), Some("delivery_sync_requests"));
                println!(
                    "POSTGRES state=23505 table=delivery_sync_requests constraint={:?}",
                    detail.constraint()
                );
                "database unique violation"
            }
            Err(e) => panic!("unexpected pump error {e:?}"),
            Ok(_) => "committed",
        };
        println!("PUMP_KEY {kind} {kind_of_error} durable_delta=0");
        if kind_of_error != "conflict" {
            missed.push(kind);
        }
        one(
            db,
            "DELETE FROM awr_team.delivery_sync_requests WHERE request_id=$1",
            &[&k],
        )
        .await;
        pump_finish(f, &l, kind == "refresh").await.unwrap();
    }
    assert!(
        missed.is_empty(),
        "retained retry key reached request insertion: {missed:?}"
    );
}

async fn batch(f: &Fixture) -> (IngestDeliveryFacts, Value) {
    let inspection = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, ticket(f))
        .await
        .unwrap();
    let req = request(f, &inspection);
    let receipt = ingest(f, &req).await.unwrap();
    assert_eq!(lookup(f, &req.request_id).await.unwrap(), receipt);
    assert_eq!(
        receipt["data"]["observation_receipt"],
        data(
            &f.admin,
            "SELECT receipt_json FROM awr_team.delivery_inbox WHERE event_id=$1",
            &[&req.event_id]
        )
        .await
    );
    (req, receipt)
}
// Write independent copies. The authoritative inbox and original command stay unchanged.
async fn copies(f: &Fixture, orig: &Value, j: &Value, e: &Value, a: &Value, d: &str) {
    let db = &f.admin;
    let key = s(&orig["request_id"]);
    let rev = s(&orig["committed_project_revision"])
        .parse::<i64>()
        .unwrap();
    let mut journal = orig.clone();
    journal["data"] = j.clone();
    one(
        db,
        "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1",
        &[&key, &journal],
    )
    .await;
    one(
        db,
        "UPDATE awr_team.events SET payload_json=$2 WHERE project_revision=$1 AND event_index=0",
        &[&rev, e],
    )
    .await;
    one(db,"UPDATE awr_team.ops_audit_records SET summary_json=$2,digest=$3 WHERE request_id=$1 AND action='delivery.facts.ingest'",&[&key,a,&d]).await;
}
fn summary(orig: &Value, v: &Value, legacy: bool) -> Value {
    let mut out = redact_summary(v.clone());
    if !legacy {
        out["committed_project_revision"] = orig["committed_project_revision"].clone();
    }
    out
}
async fn read_pair(f: &Fixture, r: &IngestDeliveryFacts) -> (Answer, Answer) {
    let b = snapshot(&f.admin).await;
    let a = lookup(f, &r.request_id).await;
    let retry = ingest(f, r).await;
    same(&f.admin, &b).await;
    (a, retry)
}
fn divergent(r: &Answer) -> bool {
    matches!(r, Err(PgError::SourceDivergence))
}
async fn good_pair(f: &Fixture, r: &IngestDeliveryFacts, o: &Value) {
    let (l, t) = read_pair(f, r).await;
    assert_eq!(l.unwrap(), *o);
    let mut again = o.clone();
    again["replayed"] = json!(true);
    assert_eq!(t.unwrap(), again);
}
fn altered(v: &Value, k: &str, bad: Option<Value>) -> Value {
    let mut a = v.clone();
    let obj = a.as_object_mut().unwrap();
    if let Some(b) = bad {
        obj.insert(k.into(), b);
    } else {
        obj.remove(k);
    }
    assert_ne!(a, *v);
    a
}
#[tokio::test]
async fn exact_and_lookup_preserve_canonical_observation_and_legacy_summaries() {
    let f = setup_integration().await;
    let (mut r, mut o) = batch(&f).await;
    for replayed in [false, true] {
        if replayed {
            r.request_id = id();
            o = ingest(&f, &r).await.unwrap();
        }
        let d = &o["data"];
        assert_eq!(d["event_replayed"], replayed);
        let hash = digest_of(d);
        let mut trials = 0;
        for legacy in [false, true] {
            let audit = summary(&o, d, legacy);
            copies(&f, &o, d, d, &audit, &hash).await;
            good_pair(&f, &r, &o).await;
            for field in [
                "event_id",
                "input_digest",
                "candidate_digest",
                "notification_id",
            ] {
                for wrong in [
                    None,
                    Some(Value::Null),
                    Some(json!(42)),
                    Some(json!(true)),
                    Some(json!(["v"])),
                    Some(json!({"v":1})),
                    Some(json!(" ")),
                    Some(json!("9".repeat(64))),
                ] {
                    let mut other = d.clone();
                    other["observation_receipt"] = altered(&d["observation_receipt"], field, wrong);
                    let text = other["observation_receipt"][field]
                        .as_str()
                        .is_some_and(|v| !v.trim().is_empty());
                    for side in ["journal", "event", "audit"] {
                        let bad_a = summary(&o, &other, legacy);
                        copies(
                            &f,
                            &o,
                            if side == "journal" { &other } else { d },
                            if side == "event" { &other } else { d },
                            if side == "audit" { &bad_a } else { &audit },
                            &hash,
                        )
                        .await;
                        let (l, t) = read_pair(&f, &r).await;
                        assert!(divergent(&l), "{field}/{side}: {}", status(&l));
                        if side != "audit" && text {
                            let canonical = t.unwrap();
                            assert_eq!(canonical["data"], *d);
                            assert_eq!(canonical["replayed"], true);
                        } else {
                            assert!(divergent(&t), "{field}/{side}: {}", status(&t));
                        }
                        trials += 1;
                    }
                }
            }
            // Cross the digest and summary so no complete source is vouched for.
            let mut bad = d.clone();
            bad["observation_receipt"]["event_id"] = json!("wrong-event");
            for (chosen, hashed) in [(&bad, d), (d, &bad)] {
                copies(
                    &f,
                    &o,
                    d,
                    &bad,
                    &summary(&o, chosen, legacy),
                    &digest_of(hashed),
                )
                .await;
                let (l, t) = read_pair(&f, &r).await;
                assert!(divergent(&l) && divergent(&t));
                trials += 1;
            }
            for (at, key, v) in [
                ("data", "additional", json!(0)),
                ("data", "event_replayed", json!("false")),
                ("observation", "other", json!(1)),
                ("observation", "source_synchronized", json!(true)),
                ("observation", "acceptance_ready", json!(null)),
                ("observation", "receipt_id", json!(5)),
                ("observation", "fact_ids", json!("1")),
                ("observation", "generation", json!(1)),
            ] {
                let mut bad = d.clone();
                if at == "data" {
                    bad[key] = v;
                } else {
                    bad["observation_receipt"][key] = v;
                }
                for side in 0..3 {
                    let a = if side == 2 {
                        summary(&o, &bad, legacy)
                    } else {
                        audit.clone()
                    };
                    copies(
                        &f,
                        &o,
                        if side == 0 { &bad } else { d },
                        if side == 1 { &bad } else { d },
                        &a,
                        &hash,
                    )
                    .await;
                    let (l, t) = read_pair(&f, &r).await;
                    assert!(divergent(&l) && divergent(&t), "{at}/{key}/{side}");
                    trials += 1;
                }
            }
            copies(&f, &o, d, d, &audit, &hash).await;
            good_pair(&f, &r, &o).await;
        }
        println!(
            "CANONICAL event_replayed={replayed} faults={trials} both audit formats, controls ok"
        );
    }
}
#[tokio::test]
async fn exact_replay_must_bind_audit_selected_value_to_original_input() {
    let f = setup_integration().await;
    let (r, o) = batch(&f).await;
    let d = &o["data"];
    let mut unsafe_returns = vec![];
    for field in [
        "event_id",
        "input_digest",
        "candidate_digest",
        "notification_id",
    ] {
        let mut wrong = d.clone();
        wrong["observation_receipt"][field] = json!("7".repeat(64));
        for side in ["journal", "event"] {
            copies(
                &f,
                &o,
                if side == "journal" { &wrong } else { d },
                if side == "event" { &wrong } else { d },
                &summary(&o, &wrong, false),
                &digest_of(&wrong),
            )
            .await;
            let (l, t) = read_pair(&f, &r).await;
            assert!(divergent(&l));
            let mut alias = r.clone();
            alias.request_id = id();
            let old = snapshot(&f.admin).await;
            let fresh = ingest(&f, &alias).await;
            assert!(divergent(&fresh));
            same(&f.admin, &old).await;
            let mismatch = t.as_ref().is_ok_and(|v| v["data"] != *d);
            println!(
                "BIND {field} changed={side}+audit exact={} different_from_inbox={mismatch} lookup={} new_key={}",
                status(&t),
                status(&l),
                status(&fresh)
            );
            if mismatch {
                assert_eq!(t.unwrap()["data"], wrong);
                unsafe_returns.push((field, side));
            }
        }
    }
    copies(&f, &o, d, d, &summary(&o, d, false), &digest_of(d)).await;
    good_pair(&f, &r, &o).await;
    assert!(
        unsafe_returns.is_empty(),
        "exact replay contradicted the unchanged inbox: {unsafe_returns:?}"
    );
}
#[tokio::test]
async fn event_reuse_requires_consistent_original_audit() {
    let f = setup_integration().await;
    let (r, o) = batch(&f).await;
    let d = &o["data"];
    let mut conflicts = vec![];
    let facts = || async {
        data(&f.admin,"SELECT jsonb_build_array((SELECT count(*) FROM awr_team.delivery_inbox),(SELECT count(*) FROM awr_team.delivery_facts),(SELECT count(*) FROM awr_team.delivery_notifications))",&[]).await
    };
    for fault in ["digest", "summary", "legacy-summary", "revision"] {
        let mut a = summary(&o, d, fault == "legacy-summary");
        let mut hash = digest_of(d);
        match fault {
            "digest" => hash = "f".repeat(64),
            "revision" => a["committed_project_revision"] = json!(1),
            _ => a["observation_receipt"]["event_id"] = json!("withdrawn"),
        }
        copies(&f, &o, d, d, &a, &hash).await;
        let (l, t) = read_pair(&f, &r).await;
        assert!(divergent(&l) && divergent(&t));
        let mut n = r.clone();
        n.request_id = id();
        let prior = revision(&f.admin).await;
        let counts = facts().await;
        let before = snapshot(&f.admin).await;
        let result = ingest(&f, &n).await;
        let delta = revision(&f.admin).await - prior;
        println!(
            "EVENT_AUDIT {fault} lookup=SourceDivergence exact=SourceDivergence new_key={} revision_delta={delta}",
            status(&result)
        );
        if let Ok(v) = result {
            assert_eq!(delta, 1);
            assert_eq!(v["data"]["event_replayed"], true);
            assert_eq!(facts().await, counts);
            good_pair(&f, &n, &v).await;
            conflicts.push(fault);
        } else {
            assert!(divergent(&result));
            same(&f.admin, &before).await;
        }
    }
    copies(&f, &o, d, d, d, &digest_of(d)).await;
    good_pair(&f, &r, &o).await;
    let mut alias = r.clone();
    alias.request_id = id();
    assert_eq!(
        ingest(&f, &alias).await.unwrap()["data"]["event_replayed"],
        true
    );
    assert!(
        conflicts.is_empty(),
        "accepted event despite invalid originating audit: {conflicts:?}"
    );
}

#[tokio::test]
async fn ingest_agreement_alone_does_not_validate_the_receipt_schema() {
    let f = setup_integration().await;
    let (r, o) = batch(&f).await;
    let d = &o["data"];
    let mut invalid = vec![];
    for (name, key, bad) in [
        ("numeric event", "event_id", json!(12)),
        ("null input", "input_digest", Value::Null),
        ("bool generation", "generation", json!(false)),
        ("text fact ids", "fact_ids", json!("none")),
        ("empty inspection id", "inspection_id", json!("")),
        ("stale time", "recorded_at_unix_ms", json!(0)),
        ("false claim of acceptance", "acceptance_ready", json!(true)),
        ("unknown observation field", "extra", json!(19)),
        ("unknown data field", "data", json!(42)),
    ] {
        let mut wrong = d.clone();
        if key == "data" {
            wrong["other"] = bad;
        } else {
            wrong["observation_receipt"][key] = bad;
        }
        copies(
            &f,
            &o,
            &wrong,
            &wrong,
            &summary(&o, &wrong, false),
            &digest_of(&wrong),
        )
        .await;
        let (l, t) = read_pair(&f, &r).await;
        let mut n = r.clone();
        n.request_id = id();
        let before = snapshot(&f.admin).await;
        let rev = revision(&f.admin).await;
        let fresh = ingest(&f, &n).await;
        let delta = revision(&f.admin).await - rev;
        if let Ok(v) = &fresh {
            assert_eq!(v["data"]["observation_receipt"], d["observation_receipt"]);
            assert_eq!(v["data"]["event_replayed"], true);
            assert_eq!(delta, 1);
        } else {
            assert!(divergent(&fresh));
            same(&f.admin, &before).await;
        }
        println!(
            "SHAPE {name} outcome={} exact={} event={} event_revision_delta={delta}",
            status(&l),
            status(&t),
            status(&fresh)
        );
        // Unknown fields are recorded separately from invalid required fields.
        if key != "extra" && key != "data" && (l.is_ok() || t.is_ok()) {
            if let Ok(v) = l {
                assert_eq!(v["data"], wrong);
            }
            if let Ok(v) = t {
                assert_eq!(v["data"], wrong);
            }
            invalid.push(name);
        }
    }
    copies(&f, &o, d, d, &summary(&o, d, false), &digest_of(d)).await;
    good_pair(&f, &r, &o).await;
    assert!(
        invalid.is_empty(),
        "returned malformed required fields: {invalid:?}"
    );
}

// Commands start from the current read set. Only execution identity and the
// expected execution version follow the prior response.
async fn lab() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    x.f.admin.batch_execute("UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor';
 UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
 UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE client_id='cli-supervisor'").await.unwrap();
    x
}
async fn action(f: &Fixture, op: &str, run: &Value, mut input: Value) -> Answer {
    let (token, sid) = if op == "execution.reconcile" {
        (SUPERVISOR, "session-supervisor")
    } else {
        (A, "session-a")
    };
    let p = prepare(&f.reads, token, "a").await;
    input["session_id"] = json!(sid);
    input["expected_session_version"] = json!("1");
    if let Some(exec) = run.get("execution_id") {
        input["execution_id"] = exec.clone();
        input["expected_execution_version"] = run["execution_version"].clone();
    }
    if matches!(
        op,
        "execution.reconcile" | "execution.prepare" | "execution.start"
    ) {
        input["expected_work_version"] = p["data"]["runtime"]["work_version"].clone();
    }
    let r = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, token, command(&p, &id(), op, input))
        .await?;
    Ok(r["receipt"]["data"].clone())
}
fn lease(f: &Fixture) -> Value {
    json!({"claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version})
}
async fn plan(f: &Fixture, trust: bool) -> Value {
    if trust {
        runner::trust(&f.admin).await;
    }
    let mut args = lease(f);
    args["input_digest"] = json!(INPUT);
    args["declared_scope"] = json!(["src/api"]);
    action(f, "execution.prepare", &Value::Null, args)
        .await
        .unwrap()
}
async fn start(f: &Fixture, p: &Value, trust: bool) -> Answer {
    let mut args = lease(f);
    args["execution_mode"] = json!(if trust {
        "reference_write_v1"
    } else {
        "caller_managed"
    });
    if trust {
        args["expected_input_digest"] = json!(INPUT);
    }
    action(f, "execution.start", p, args).await
}
async fn running(f: &Fixture, trust: bool) -> Value {
    let p = plan(f, trust).await;
    let r = start(f, &p, trust).await.unwrap();
    assert_eq!(r["state"], "running");
    r
}
async fn cancel(f: &Fixture, r: &Value) -> Answer {
    action(f, "execution.cancel", r, json!({})).await
}
async fn report(f: &Fixture, r: &Value, settle: bool) -> Answer {
    let mut msg = json!({"outcome":"unknown","note":"The process still has a pending file handle.","observed_paths":["src/api/result.json"]});
    if settle {
        msg["outcome"] = json!("succeeded");
        msg["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
        let mut proof = lease(f);
        proof["workspace_id"] = json!("synthetic-workspace-a");
        proof["input_digest"] = json!(INPUT);
        proof["environment_digest"] = json!("c".repeat(64));
        proof["executor_stopped"] = json!(true);
        proof["no_external_effects"] = json!(true);
        msg["workspace_settlement"] = proof;
    }
    action(f, "execution.report", r, msg).await
}
fn facts(f: &Fixture, stop: Option<bool>) -> Value {
    let mut body = json!({"input_digest":INPUT,"environment_digest":"c".repeat(64),"output_digest":f.selection.candidate.manifest.entries[0].sha256,
 "observed_paths":["src/api/result.json"],"outcome":"succeeded","note":"Compared the resulting file with the submitted package."});
    if let Some(stopped) = stop {
        body["executor_stopped"] = json!(stopped);
    }
    body
}
async fn review(f: &Fixture, r: &Value, stop: bool, clear: bool) -> Answer {
    action(f,"execution.reconcile",r,json!({"facts":facts(f,Some(stop)),"reviewed_receipt_id":r["receipt_id"],"clear_recovery_block":clear})).await
}
async fn attest(f: &Fixture, r: &Value, tip: &Value, stop: Option<bool>) -> Answer {
    action(
        f,
        "execution.attest",
        r,
        json!({"facts":facts(f,stop),"reviewed_receipt_id":tip["receipt_id"]}),
    )
    .await
}
async fn root(f: &Fixture) -> Value {
    data(&f.admin,"SELECT jsonb_build_object('execution_id',e.id,'execution_version',e.execution_version::text,'receipt_id',h.id)
 FROM awr_team.executions e JOIN awr_team.execution_receipts h ON h.execution_id=e.id JOIN awr_team.evidence p ON p.execution_id=e.id WHERE p.id=$1 AND h.receipt_kind='caller_asserted'",&[&s(&f.evidence["evidence_id"])]).await
}
async fn payload(f: &Fixture, r: &Value) -> Value {
    data(
        &f.admin,
        "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
        &[&s(&r["receipt_id"])],
    )
    .await
}
async fn replace(f: &Fixture, r: &Value, body: &Value) {
    let hash = awr_team::request_hash(body).unwrap();
    one(
        &f.admin,
        "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
        &[body, &hash, &s(&r["receipt_id"])],
    )
    .await
}
async fn move_version(f: &Fixture, r: &Value, n: i64) -> Value {
    one(
        &f.admin,
        "UPDATE awr_team.executions SET execution_version=$1 WHERE id=$2",
        &[&n, &s(&r["execution_id"])],
    )
    .await;
    let mut out = r.clone();
    out["execution_version"] = json!(n.to_string());
    out
}
async fn disposition(f: &Fixture, r: &Value) -> Value {
    data(&f.admin,"SELECT jsonb_build_array(e.state,e.execution_version,w.recovery_blocked,e.cancel_requested,
 (SELECT count(*) FROM awr_team.execution_receipts h WHERE h.execution_id=e.id),
 (SELECT count(*) FROM awr_team.resource_reservations v WHERE v.execution_id=e.id AND v.state IN ('reserved','unknown')))
 FROM awr_team.executions e JOIN awr_team.work_runtime w USING(tenant_id,project_id,work_id,scope_id) WHERE e.id=$1",&[&s(&r["execution_id"])]).await
}
async fn finished(f: &Fixture, r: &Value) {
    let actual = disposition(f, r).await;
    assert_eq!(actual[0], "succeeded");
    assert_eq!(
        actual[1],
        s(&r["execution_version"]).parse::<i64>().unwrap()
    );
    assert_eq!(actual[2], false);
    assert_eq!(actual[5], 0);
    assert_eq!(r["effects_settled"], true);
}
struct Change {
    store: SourceStore,
    key: String,
    request: awr_team::SourceActivationPlan,
}
impl Change {
    async fn stage(x: &SourceFixture) -> Self {
        let f = &x.f;
        action(f, "claim.release", &Value::Null, lease(f))
            .await
            .unwrap();
        let file = x.root.0.join("ledger.yaml");
        let original = std::fs::read_to_string(&file).unwrap();
        let next = original.replace("paths: [src/api]", "paths: [src/api, src/reports]");
        assert_ne!(original, next);
        std::fs::write(&file, next).unwrap();
        let pkg = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(f.config.clone());
        let input = IngestRequest {
            actor_id: "supervisor".into(),
            project_id: PROJECT.into(),
            tenant_id: TENANT.into(),
            parser_version: pkg.parser_version,
            files: pkg
                .files
                .into_iter()
                .map(|p| SourceFile {
                    bytes: p.bytes,
                    path: p.path,
                })
                .collect(),
        };
        let (draft, _) = store.ingest_publish_candidate(input).await.unwrap();
        let key = draft.proposal_id;
        store
            .approve(TENANT, PROJECT, &key, "integrator", &draft.manifest_digest)
            .await
            .unwrap();
        let request = awr_team::SourceActivationPlan {
            parser_version: draft.parser_version,
            expected_authority_epoch: draft.base_epoch,
            approved_candidate_digest: draft.manifest_digest.clone(),
            candidate_digest: draft.manifest_digest,
        };
        Self {
            store,
            key,
            request,
        }
    }
    async fn apply(&self, db: &Client) -> Answer {
        let old = snapshot(db).await;
        let r = self
            .store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.key, &self.request)
            .await;
        if r.is_err() {
            same(db, &old).await;
        } else {
            assert_ne!(snapshot(db).await["projects"], old["projects"]);
        }
        r.map(|x| json!(x.snapshot_id))
    }
}
async fn finish(x: &SourceFixture) -> Answer {
    let db = &x.f.admin;
    let before = snapshot(db).await;
    let r = x.try_finalize(&id()).await;
    if let Ok(ref v) = r {
        assert_eq!(v["receipt"]["data"]["task_complete"], true);
        assert_ne!(
            snapshot(db).await["completion_receipts"],
            before["completion_receipts"]
        );
    } else {
        same(db, &before).await;
    }
    r
}
fn held(r: &Answer) -> bool {
    matches!(
        r,
        Err(PgError::SourceDivergence
            | PgError::PreconditionsChanged
            | PgError::RecoveryBlocked
            | PgError::EvidenceInvalid)
    )
}
async fn writers_reject(f: &Fixture, tip: &Value, tag: &str) {
    let before = snapshot(&f.admin).await;
    let a = attest(f, tip, tip, Some(true)).await;
    assert!(held(&a), "{tag} attest {}", status(&a));
    same(&f.admin, &before).await;
    let b = review(f, tip, true, true).await;
    assert!(held(&b), "{tag} reconcile {}", status(&b));
    same(&f.admin, &before).await;
}
fn bad_recovery_fields() -> Vec<(&'static str, Value)> {
    vec![
        ("effects_settled", json!("false")),
        ("effects_settled", json!(true)),
        ("outcome", json!("done")),
        ("executor_stopped", Value::Null),
        ("executor_stopped", json!(true)),
        ("executor_stopped", json!("false")),
        ("scope_violation", json!(0)),
        ("observed_paths", json!(["src/api2/summary"])),
        ("observed_paths", json!(["src/api/../report"])),
        ("observed_paths", json!([42])),
        ("observed_paths", json!(vec!["src/api/x"; 129])),
        ("execution_session_id", json!("session-supervisor")),
        ("client_id", json!("wrong-client")),
        ("session_id", json!("missing-session")),
        ("actor_kind", json!("agent")),
        ("input_digest", json!("a0".repeat(32))),
        ("environment_digest", json!(17)),
        ("output_digest", Value::Null),
        ("execution_coordinator_epoch", json!("unknown-epoch")),
        ("contract_hash", json!("0".repeat(64))),
        ("ownership_version", json!("01")),
        ("workstream_id", json!("missing-workstream")),
        ("note", json!(" ")),
        ("execution_version", json!(2)),
    ]
}
#[tokio::test]
async fn retained_facts_must_pass_both_writers_and_activation() {
    let x = lab().await;
    let f = &x.f;
    let db = &f.admin;
    let run = running(f, true).await;
    let a = attest(f, &run, &run, Some(false)).await.unwrap();
    let b = review(f, &a, false, false).await.unwrap();
    let mut count = 0;
    for row in [&a, &b] {
        let clean = payload(f, row).await;
        for (k, v) in bad_recovery_fields() {
            replace(f, row, &altered(&clean, k, Some(v))).await;
            writers_reject(f, &b, k).await;
            count += 1;
        }
        replace(f, row, &clean).await;
        let who = if row == &a { "agent" } else { "supervisor" };
        one(
            db,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id='integrator' WHERE id=$1",
            &[&s(&row["receipt_id"])],
        )
        .await;
        writers_reject(f, &b, "reporter").await;
        one(
            db,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id=$2 WHERE id=$1",
            &[&s(&row["receipt_id"]), &who],
        )
        .await;
    }
    let end = review(f, &b, true, true).await.unwrap();
    finished(f, &end).await;
    let change = Change::stage(&x).await;
    let mut seen = 0;
    for row in [&a, &b] {
        let clean = payload(f, row).await;
        for (k, v) in bad_recovery_fields() {
            replace(f, row, &altered(&clean, k, Some(v))).await;
            let denial = change.apply(db).await;
            assert!(
                matches!(denial, Err(PgError::RecoveryBlocked)),
                "activation {k} {}",
                status(&denial)
            );
            seen += 1;
        }
        replace(f, row, &clean).await;
    }
    change.apply(db).await.unwrap();
    println!(
        "RECOVERY invalid_rows={count} denials_per_row=2 activation_denials={seen} restored=ok"
    );
}
#[tokio::test]
async fn caller_completion_rechecks_operator_identity_and_effects() {
    let x = lab().await;
    let f = &x.f;
    f.integrate().await;
    let base = root(f).await;
    let hold = review(f, &base, false, false).await.unwrap();
    let end = review(f, &hold, true, true).await.unwrap();
    let mut count = 0;
    for r in [&hold, &end] {
        let original = payload(f, r).await;
        for (k, v) in bad_recovery_fields().into_iter().chain([
            ("coordinator_epoch", json!("stray")),
            ("reviewed_receipt_id", Value::Null),
        ]) {
            if original[k] == v {
                continue;
            }
            replace(f, r, &altered(&original, k, Some(v))).await;
            let check = finish(&x).await;
            assert!(
                matches!(check, Err(PgError::EvidenceInvalid)),
                "completion {k} {}",
                status(&check)
            );
            count += 1;
        }
        replace(f, r, &original).await;
    }
    finish(&x).await.unwrap();
    println!("COMPLETION rejected={count} restored=ok");
}

// Controls for every supported outcome. The writer computes the scope flag,
// and only the operator can settle an out-of-scope failure or cancellation.
#[tokio::test]
async fn stop_scope_and_outcome_matrix_uses_admitted_paths() {
    for (trusted, outcome, stop, outside, expected) in [
        (true, "unknown", None, false, false),
        (true, "succeeded", Some(false), false, false),
        (true, "succeeded", None, false, true),
        (true, "failed", Some(true), true, false),
        (true, "succeeded", Some(true), true, false),
        (false, "unknown", Some(true), false, false),
        (false, "failed", Some(true), true, true),
        (false, "cancelled", None, true, true),
        (false, "succeeded", Some(false), false, false),
        (false, "succeeded", None, false, true),
    ] {
        let x = lab().await;
        let f = &x.f;
        let run = running(f, true).await;
        let mut b = facts(f, stop);
        b["outcome"] = json!(outcome);
        if outside {
            b["observed_paths"] = json!(["src/api-old/report"]);
        } else {
            b["observed_paths"] = json!(["SRC/API/data"]);
        }
        if outcome != "succeeded" {
            b["output_digest"] = Value::Null;
        }
        let mut args = json!({"facts":b});
        if !trusted {
            args["clear_recovery_block"] = json!(expected);
        }
        let operation = if trusted {
            "execution.attest"
        } else {
            "execution.reconcile"
        };
        let result = action(f, operation, &run, args).await.unwrap();
        assert_eq!(result["scope_violation"], outside);
        assert_eq!(result["effects_settled"], expected);
        let row = payload(f, &result).await;
        assert_eq!(
            row.get("executor_stopped").map(|v| v.as_bool().unwrap()),
            stop
        );
        assert_eq!(result["recovery_blocked"], !expected);
        let state = disposition(f, &result).await;
        assert_eq!(state[0], if expected { outcome } else { "unknown" });
        assert_eq!(state[5] == 0, expected);
        if !expected {
            let done = review(f, &result, true, true).await.unwrap();
            finished(f, &done).await;
        }
        println!(
            "FORMULA {operation} outcome={outcome} stop={stop:?} outside={outside} settled={expected}"
        );
    }
    let x = lab().await;
    let f = &x.f;
    let r = running(f, true).await;
    let old = snapshot(&f.admin).await;
    let mut b = facts(f, Some(true));
    b["observed_paths"] = json!(["src/another/data"]);
    assert!(matches!(
        action(
            f,
            "execution.reconcile",
            &r,
            json!({"facts":b,"clear_recovery_block":true})
        )
        .await,
        Err(PgError::ScopeExceeded)
    ));
    same(&f.admin, &old).await;
}
#[tokio::test]
async fn operator_must_belong_to_the_same_work_and_recorded_client() {
    let x = lab().await;
    let f = &x.f;
    let db = &f.admin;
    let run = running(f, true).await;
    let wait = review(f, &run, false, false).await.unwrap();
    let old = payload(f, &wait).await;
    one(db,"INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
 SELECT tenant_id,project_id,'other-session','main','c',actor_id,client_id,'different-conversation','active',workstream_id,ownership_version FROM awr_team.sessions WHERE id='session-supervisor'",&[]).await;
    let different = altered(&old, "session_id", Some(json!("other-session")));
    replace(f, &wait, &different).await;
    writers_reject(f, &wait, "different work").await;
    replace(f, &wait, &old).await;
    let final_row = review(f, &wait, true, true).await.unwrap();
    finished(f, &final_row).await;
    let change = Change::stage(&x).await;
    replace(f, &wait, &different).await;
    assert!(matches!(
        change.apply(db).await,
        Err(PgError::RecoveryBlocked)
    ));
    replace(f, &wait, &old).await;
    change.apply(db).await.unwrap();
}
#[tokio::test]
async fn operator_reporting_epoch_must_match_or_carry_a_previous_epoch_review() {
    let x = lab().await;
    let f = &x.f;
    f.integrate().await;
    let r = root(f).await;
    let pending = review(f, &r, false, false).await.unwrap();
    let clean = payload(f, &pending).await;
    assert!(clean["previous_epoch_recovery"].is_null());
    let before = disposition(f, &pending).await;
    assert_eq!(before[2], true);
    replace(
        f,
        &pending,
        &altered(&clean, "coordinator_epoch", Some(json!("unrelated-epoch"))),
    )
    .await;
    let snapshot_before = snapshot(&f.admin).await;
    let attempt = review(f, &pending, true, true).await;
    let after = disposition(f, &pending).await;
    println!(
        "OPERATOR_EPOCH before={before} clear={} after={after}",
        status(&attempt)
    );
    if let Ok(v) = &attempt {
        finished(f, v).await;
        let finalize = finish(&x).await;
        println!("OPERATOR_EPOCH finalize={}", status(&finalize));
        assert!(matches!(finalize, Err(PgError::EvidenceInvalid)));
    } else {
        assert!(held(&attempt));
        same(&f.admin, &snapshot_before).await;
    }
    replace(f, &pending, &clean).await;
    if attempt.is_err() {
        review(f, &pending, true, true).await.unwrap();
    }
    finish(&x).await.unwrap();
    println!("OPERATOR_EPOCH restored finalize=ok");
    assert!(
        attempt.is_err(),
        "an unreviewed epoch mismatch cleared a block on unusable history"
    );
}
#[tokio::test]
async fn trusted_history_requires_admission_grant_and_epoch_consistency() {
    let mut accepted = vec![];
    for (field, wrong) in [
        ("coordinator_epoch", json!("other-generation")),
        ("admission_attestation_grant_version", json!("99999")),
        ("grant_version", json!(false)),
        (
            "previous_epoch_recovery",
            json!({"execution_epoch":"x","executor_stopped":true,"review_reference":"other"}),
        ),
        (
            "recovery_review_basis",
            json!("authorized_operator_assertion"),
        ),
    ] {
        let x = lab().await;
        let f = &x.f;
        let run = running(f, true).await;
        let h = attest(f, &run, &run, Some(false)).await.unwrap();
        let original = payload(f, &h).await;
        assert_eq!(
            original["coordinator_epoch"],
            original["execution_coordinator_epoch"]
        );
        assert_eq!(
            original["grant_version"],
            original["admission_attestation_grant_version"]
        );
        assert!(original["grant_version"].is_string());
        let bad = altered(&original, field, Some(wrong));
        replace(f, &h, &bad).await;
        let before = disposition(f, &h).await;
        let old = snapshot(&f.admin).await;
        let r = review(f, &h, true, true).await;
        let after = disposition(f, &h).await;
        if r.is_err() {
            assert!(held(&r));
            same(&f.admin, &old).await;
            replace(f, &h, &original).await;
            review(f, &h, true, true).await.unwrap();
        } else {
            finished(f, r.as_ref().unwrap()).await;
        }
        let change = Change::stage(&x).await;
        replace(f, &h, &bad).await;
        let activation = change.apply(&f.admin).await;
        println!(
            "TRUST {field} before={before} reconcile={} after={after} activation={}",
            status(&r),
            status(&activation)
        );
        if activation.is_err() {
            assert!(held(&activation));
            replace(f, &h, &original).await;
            change.apply(&f.admin).await.unwrap();
        }
        if r.is_ok() || activation.is_ok() {
            accepted.push(field);
        }
    }
    assert!(
        accepted.is_empty(),
        "impossible attestation attribution consumed: {accepted:?}"
    );
}
#[tokio::test]
async fn current_grant_and_previous_epoch_admission_still_gate_live_recovery() {
    let x = lab().await;
    let f = &x.f;
    let r = running(f, true).await;
    let wait = attest(f, &r, &r, Some(false)).await.unwrap();
    let row = payload(f, &wait).await;
    one(&f.admin,"UPDATE awr_team.workstream_grants SET grant_version=grant_version+1 WHERE client_id='cli-a' AND workstream_id=$1",&[&f.set.workstream_id.to_string()]).await;
    let before = snapshot(&f.admin).await;
    assert!(matches!(
        attest(f, &wait, &wait, Some(true)).await,
        Err(PgError::Forbidden)
    ));
    same(&f.admin, &before).await;
    let mut args = json!({"facts":facts(f,Some(true)),"clear_recovery_block":true,"reviewed_receipt_id":wait["receipt_id"],
 "previous_epoch_recovery":{"execution_epoch":row["coordinator_epoch"],"executor_stopped":true,"review_reference":"Recorded maintenance stop."}});
    assert!(matches!(
        action(f, "execution.reconcile", &wait, args.clone()).await,
        Err(PgError::PreconditionsChanged)
    ));
    same(&f.admin, &before).await;
    one(
        &f.admin,
        "UPDATE awr_team.projects SET coordinator_epoch='restored-31' WHERE id=$1 AND tenant_id=$2",
        &[&PROJECT, &TENANT],
    )
    .await;
    let prior = snapshot(&f.admin).await;
    assert!(matches!(
        review(f, &wait, true, true).await,
        Err(PgError::EpochChanged)
    ));
    same(&f.admin, &prior).await;
    args["previous_epoch_recovery"]["execution_epoch"] = json!("wrong");
    assert!(matches!(
        action(f, "execution.reconcile", &wait, args.clone()).await,
        Err(PgError::EpochChanged)
    ));
    same(&f.admin, &prior).await;
    args["previous_epoch_recovery"]["execution_epoch"] = row["coordinator_epoch"].clone();
    let end = action(f, "execution.reconcile", &wait, args).await.unwrap();
    finished(f, &end).await;
    let stored = payload(f, &end).await;
    assert_eq!(stored["coordinator_epoch"], "restored-31");
    assert_eq!(
        stored["execution_coordinator_epoch"],
        row["coordinator_epoch"]
    );
    assert_eq!(
        stored["recovery_review_basis"],
        "authorized_operator_assertion"
    );
}

#[tokio::test]
async fn declared_contract_and_parallel_claim_narrow_retained_observations() {
    let x = lab().await;
    let f = &x.f;
    let db = &f.admin;
    let run = running(f, true).await;
    let p = attest(f, &run, &run, Some(false)).await.unwrap();
    let clean = payload(f, &p).await;
    // One selector at a time. The others still allow the recorded path.
    let scope = "UPDATE awr_team.executions SET declared_scope_json=$1 WHERE id=$2";
    one(
        db,
        scope,
        &[&json!(["src/api/internal"]), &s(&run["execution_id"])],
    )
    .await;
    writers_reject(f, &p, "narrower admitted subtree").await;
    one(db, scope, &[&json!(["src"]), &s(&run["execution_id"])]).await;
    replace(
        f,
        &p,
        &altered(&clean, "observed_paths", Some(json!(["src/billing/rate"]))),
    )
    .await;
    writers_reject(f, &p, "contract boundary inside wider declaration").await;
    replace(f, &p, &clean).await;
    one(db, scope, &[&json!(["src/api"]), &s(&run["execution_id"])]).await;
    let n = revision(db).await;
    let extra = json!({"claim_id":f.selection.claim_id,"parallel_intent":{"channel_id":"qa31","declared_scope":["src/api/internal"]}});
    one(db,"INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json,workstream_id) VALUES($1,$2,'scope31',$3,21,'claim.acquired','agent','a',$4,$5)",&[&TENANT,&PROJECT,&n,&extra,&f.set.workstream_id.to_string()]).await;
    writers_reject(f, &p, "claim narrows allowed scope").await;
    one(db, "DELETE FROM awr_team.events WHERE id='scope31'", &[]).await;
    let done = review(f, &p, true, true).await.unwrap();
    finished(f, &done).await;
    Change::stage(&x).await.apply(db).await.unwrap();
}
// The receipt version names the version consumed by the command.
async fn shift(f: &Fixture, r: &Value, delta: i64) {
    let mut v = payload(f, r).await;
    let n = s(&v["execution_version"]).parse::<i64>().unwrap();
    v["execution_version"] = json!((n + delta).to_string());
    replace(f, r, &v).await;
}
async fn change_cancel(f: &Fixture, r: &Value, flag: bool) {
    one(
        &f.admin,
        "UPDATE awr_team.executions SET cancel_requested=$1 WHERE id=$2",
        &[&flag, &s(&r["execution_id"])],
    )
    .await
}
#[tokio::test]
async fn legal_cancellation_gap_and_connected_review_skip_remain_recoverable() {
    let x = lab().await;
    let f = &x.f;
    let run = running(f, true).await;
    let a = attest(f, &run, &run, Some(false)).await.unwrap();
    let mut skip = cancel(f, &a).await.unwrap();
    assert_eq!(skip["stop_confirmed"], false);
    skip["receipt_id"] = a["receipt_id"].clone();
    let b = attest(f, &skip, &a, Some(false)).await.unwrap();
    change_cancel(f, &b, false).await;
    writers_reject(f, &b, "trusted gap without cancellation").await;
    change_cancel(f, &b, true).await;
    let c = attest(f, &b, &a, Some(true)).await.unwrap();
    let h = payload(f, &c).await;
    assert_eq!(h["previous_receipt_id"], b["receipt_id"]);
    assert_eq!(h["reviewed_receipt_id"], a["receipt_id"]);
    let end = review(f, &c, true, true).await.unwrap();
    finished(f, &end).await;
    let change = Change::stage(&x).await;
    change_cancel(f, &c, false).await;
    assert!(matches!(
        change.apply(&f.admin).await,
        Err(PgError::RecoveryBlocked)
    ));
    change_cancel(f, &c, true).await;
    change.apply(&f.admin).await.unwrap();
}
#[tokio::test]
async fn reconciliation_edges_and_pending_tip_must_not_introduce_illegal_gaps() {
    let mut leaks = vec![];
    for mode in [
        "operator-edge",
        "pending-tip",
        "settled-parent",
        "settled-ancestor",
        "legacy-operator-edge",
    ] {
        let x = lab().await;
        let f = &x.f;
        let run = running(f, true).await;
        let has_settled = matches!(mode, "settled-parent" | "settled-ancestor");
        let first = review(f, &run, has_settled, false).await.unwrap();
        let parent = if mode == "settled-ancestor" {
            review(f, &first, false, false).await.unwrap()
        } else {
            first
        };
        let second = review(f, &parent, false, false).await.unwrap();
        let mut tip = second.clone();
        let mut touched = vec![];
        if mode == "legacy-operator-edge" {
            tip = attest(f, &second, &Value::Null, Some(false)).await.unwrap();
            let h = payload(f, &tip).await;
            replace(f, &tip, &altered(&h, "previous_receipt_id", None)).await;
            shift(f, &tip, 1).await;
            touched.push(tip.clone());
        }
        if mode != "pending-tip" {
            shift(f, &second, 1).await;
            touched.push(second.clone());
        }
        let n = s(&tip["execution_version"]).parse::<i64>().unwrap();
        let current = move_version(f, &tip, n + 1).await;
        change_cancel(f, &tip, has_settled).await;
        let before = disposition(f, &tip).await;
        let old = snapshot(&f.admin).await;
        let cleared = review(f, &current, true, true).await;
        let after = disposition(f, &tip).await;
        println!(
            "GAP {mode} before={before} operator={} after={after}",
            status(&cleared)
        );
        if let Ok(ref v) = cleared {
            finished(f, v).await;
            let change = Change::stage(&x).await;
            let refused = change.apply(&f.admin).await;
            println!(
                "GAP {mode} changed-contract activation={}",
                status(&refused)
            );
            assert!(matches!(refused, Err(PgError::RecoveryBlocked)));
            for h in &touched {
                shift(f, h, -1).await;
            }
            shift(f, v, -1).await;
            move_version(f, &tip, n + 1).await;
            change.apply(&f.admin).await.unwrap();
            println!("GAP {mode} contiguous control=ok");
            leaks.push(mode);
        } else {
            assert!(held(&cleared));
            same(&f.admin, &old).await;
            for h in &touched {
                shift(f, h, -1).await;
            }
            move_version(f, &tip, n).await;
            review(f, &tip, true, true).await.unwrap();
            Change::stage(&x).await.apply(&f.admin).await.unwrap();
        }
    }
    assert!(
        leaks.is_empty(),
        "operator cleared invalid version gaps: {leaks:?}"
    );
}
#[tokio::test]
async fn completion_cannot_consume_a_gap_above_a_settled_caller() {
    let x = lab().await;
    let f = &x.f;
    f.integrate().await;
    let base = root(f).await;
    let p = review(f, &base, false, false).await.unwrap();
    let n = s(&p["execution_version"]).parse::<i64>().unwrap();
    shift(f, &p, 1).await;
    change_cancel(f, &p, true).await;
    let gap = move_version(f, &p, n + 1).await;
    let before = snapshot(&f.admin).await;
    let cleared = review(f, &gap, true, true).await;
    if let Ok(v) = &cleared {
        finished(f, v).await;
        let finalization = finish(&x).await;
        println!("SETTLED_GAP clear=ok completion={}", status(&finalization));
        assert!(matches!(finalization, Err(PgError::EvidenceInvalid)));
        shift(f, v, -1).await;
    } else {
        assert!(held(&cleared));
        same(&f.admin, &before).await;
    }
    shift(f, &p, -1).await;
    move_version(f, &p, n + i64::from(cleared.is_ok())).await;
    if cleared.is_err() {
        review(f, &p, true, true).await.unwrap();
    }
    finish(&x).await.unwrap();
    println!("SETTLED_GAP restored completion=ok");
    assert!(
        cleared.is_err(),
        "a cancellation flag cannot justify a gap after settlement"
    );
}

#[tokio::test]
async fn legacy_break_can_only_leave_unsettled_noncaller_history() {
    let mut missed = vec![];
    for kind in [
        "trusted-only",
        "settled",
        "caller_observation",
        "caller_asserted",
    ] {
        let x = lab().await;
        let f = &x.f;
        let r = running(f, true).await;
        let ancestor = match kind {
            "trusted-only" => attest(f, &r, &r, Some(false)).await.unwrap(),
            "settled" => {
                let end = review(f, &r, true, false).await.unwrap();
                review(f, &end, false, false).await.unwrap()
            }
            _ => {
                let c = report(f, &r, false).await.unwrap();
                if kind == "caller_observation" {
                    report(f, &c, false).await.unwrap()
                } else {
                    c
                }
            }
        };
        let tip = attest(f, &ancestor, &Value::Null, Some(false))
            .await
            .unwrap();
        let body = payload(f, &tip).await;
        assert_eq!(body["previous_receipt_id"], ancestor["receipt_id"]);
        let cut = altered(&body, "previous_receipt_id", None);
        replace(f, &tip, &cut).await;
        let before = disposition(f, &tip).await;
        let old = snapshot(&f.admin).await;
        let outcome = review(f, &tip, true, true).await;
        let after = disposition(f, &tip).await;
        println!(
            "CUT {kind} before={before} reconcile={} after={after}",
            status(&outcome)
        );
        if kind == "trusted-only" {
            finished(f, &outcome.unwrap()).await;
            Change::stage(&x).await.apply(&f.admin).await.unwrap();
            continue;
        }
        if outcome.is_err() {
            assert!(held(&outcome));
            same(&f.admin, &old).await;
            writers_reject(f, &tip, "legacy break").await;
            replace(f, &tip, &body).await;
            review(f, &tip, true, true).await.unwrap();
        } else {
            missed.push(kind);
        }
        let change = Change::stage(&x).await;
        replace(f, &tip, &cut).await;
        let denied = change.apply(&f.admin).await;
        assert!(matches!(denied, Err(PgError::RecoveryBlocked)));
        replace(f, &tip, &body).await;
        change.apply(&f.admin).await.unwrap();
        println!("CUT {kind} activation=RecoveryBlocked connected control=ok");
    }
    assert!(
        missed.is_empty(),
        "cleared orphaned callers/settlements: {missed:?}"
    );
}
#[tokio::test]
async fn caller_records_used_for_clearance_must_be_attributed_and_consumable() {
    let mut missed = vec![];
    for (target, k, v) in [
        ("root", "client_id", json!("foreign-client")),
        ("followup", "coordinator_epoch", json!("stale")),
        ("followup", "observed_paths", json!(["outside/result"])),
        ("root", "session_id", json!("session-supervisor")),
        ("followup", "scope_violation", json!("false")),
        ("root", "effects_settled", json!("true")),
    ] {
        let x = lab().await;
        let f = &x.f;
        let run = running(f, true).await;
        let caller = report(f, &run, false).await.unwrap();
        let last = report(f, &caller, false).await.unwrap();
        let row = if target == "root" { &caller } else { &last };
        let body = payload(f, row).await;
        let bad = altered(&body, k, Some(v));
        replace(f, row, &bad).await;
        let b = disposition(f, &caller).await;
        let old = snapshot(&f.admin).await;
        let outcome = review(f, &last, true, true).await;
        let a = disposition(f, &caller).await;
        if let Ok(v) = &outcome {
            finished(f, v).await;
            missed.push((target, k));
        } else {
            assert!(held(&outcome));
            same(&f.admin, &old).await;
            replace(f, row, &body).await;
            review(f, &last, true, true).await.unwrap();
        }
        let change = Change::stage(&x).await;
        replace(f, row, &bad).await;
        let denied = change.apply(&f.admin).await;
        println!(
            "CALLER {target} {k} before={b} review={} after={a} activation={}",
            status(&outcome),
            status(&denied)
        );
        assert!(matches!(denied, Err(PgError::RecoveryBlocked)));
        replace(f, row, &body).await;
        change.apply(&f.admin).await.unwrap();
    }
    assert!(
        missed.is_empty(),
        "cleared inconsistent caller evidence: {missed:?}"
    );
}
#[tokio::test]
// The legacy settlement contract permits a trusted stop without clearing a
// damaged caller chain. Independently require the work barrier to stay up.
async fn inconsistent_caller_predecessors_must_disable_controlled_clearance() {
    for fault in ["digest", "previous", "gap"] {
        let x = lab().await;
        let f = &x.f;
        let db = &f.admin;
        let r = running(f, true).await;
        let first = report(f, &r, false).await.unwrap();
        let last = report(f, &first, false).await.unwrap();
        let row = if fault == "digest" { &first } else { &last };
        let clean = payload(f, row).await;
        let n = s(&last["execution_version"]).parse::<i64>().unwrap();
        let mut active = last.clone();
        match fault {
            "digest" => {
                one(
                    db,
                    "UPDATE awr_team.execution_receipts SET digest=repeat('0',64) WHERE id=$1",
                    &[&s(&first["receipt_id"])],
                )
                .await
            }
            "previous" => {
                replace(
                    f,
                    row,
                    &altered(
                        &clean,
                        "previous_receipt_id",
                        Some(first["receipt_id"].clone()),
                    ),
                )
                .await
            }
            _ => {
                shift(f, row, 1).await;
                active = move_version(f, &last, n + 1).await;
            }
        }
        let prior = snapshot(db).await;
        let denied = review(f, &active, true, true).await;
        assert!(held(&denied));
        same(db, &prior).await;
        let result = attest(f, &active, &active, Some(true)).await;
        println!(
            "CALLER_ATTEST {fault} operator={} attest={} state={}",
            status(&denied),
            status(&result),
            disposition(f, &last).await
        );
        if let Ok(v) = &result {
            assert_eq!(v["controlled_recovery_cleared"], false);
            let stale = review(f, v, true, true).await;
            assert!(held(&stale));
            assert_eq!(v["recovery_blocked"], true);
            assert_eq!(disposition(f, v).await[2], true);
        } else {
            assert!(held(&result));
            same(db, &prior).await;
        }
        replace(f, row, &clean).await;
        if result.is_ok() && fault == "gap" {
            shift(f, result.as_ref().unwrap(), -1).await;
        }
        let mut tip = result.as_ref().unwrap_or(&last).clone();
        tip = move_version(f, &tip, n + i64::from(result.is_ok())).await;
        let settled = review(f, &tip, true, true).await.unwrap();
        finished(f, &settled).await;
    }
}

fn at(r: &Value, n: i64) {
    assert_eq!(r["execution_version"], n.to_string());
}
async fn unchanged_failure(f: &Fixture, prior: &Value, r: &Answer, name: &str) {
    assert!(r.is_err(), "{name} unexpectedly committed");
    same(&f.admin, prior).await;
    println!("REFUSED {name} {} delta=0", status(r));
}
#[tokio::test]
async fn start_report_and_cancel_reserve_a_terminal_version() {
    for n in [MAX, MAX - 1, MAX - 2] {
        let x = lab().await;
        let f = &x.f;
        let plan = plan(f, false).await;
        let p = move_version(f, &plan, n).await;
        let before = snapshot(&f.admin).await;
        let admitted = start(f, &p, false).await;
        if n == MAX {
            unchanged_failure(f, &before, &admitted, "start MAX").await;
            let synchronous = cancel(f, &p).await.unwrap();
            assert_eq!(synchronous["stop_confirmed"], true);
            at(&synchronous, MAX + 1);
            continue;
        }
        let run = admitted.unwrap();
        at(&run, n + 1);
        let on_limit = if n == MAX - 2 {
            let cancelled = cancel(f, &run).await.unwrap();
            assert_eq!(cancelled["stop_confirmed"], false);
            assert_eq!(cancelled["state"], "running");
            cancelled
        } else {
            run
        };
        at(&on_limit, MAX);
        let before = snapshot(&f.admin).await;
        unchanged_failure(
            f,
            &before,
            &cancel(f, &on_limit).await,
            "cancel running MAX",
        )
        .await;
        unchanged_failure(
            f,
            &before,
            &report(f, &on_limit, false).await,
            "unsettled report MAX",
        )
        .await;
        let done = report(f, &on_limit, true).await.unwrap();
        at(&done, MAX + 1);
        finished(f, &done).await;
        at(&payload(f, &done).await, MAX);
        Change::stage(&x).await.apply(&f.admin).await.unwrap();
        println!("START prepared={n} terminal report MAX consumed, activation=ok");
    }
}
#[tokio::test]
async fn two_controlled_reports_leave_one_attestation_at_the_ceiling() {
    let x = lab().await;
    let f = &x.f;
    let start = running(f, true).await;
    let run = move_version(f, &start, MAX - 2).await;
    let a = report(f, &run, false).await.unwrap();
    at(&a, MAX - 1);
    let b = report(f, &a, false).await.unwrap();
    at(&b, MAX);
    assert_eq!(b["receipt_kind"], "caller_observation");
    let mut q = query("execution.inspect");
    q.work_id = Some("a".into());
    q.execution_id = Some(s(&run["execution_id"]).into());
    let preview = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(preview["data"]["controlled_confirmation_available"], true);
    let old = snapshot(&f.admin).await;
    unchanged_failure(
        f,
        &old,
        &attest(f, &b, &a, Some(true)).await,
        "stale controlled reference MAX",
    )
    .await;
    unchanged_failure(
        f,
        &old,
        &attest(f, &b, &b, None).await,
        "absent explicit stop MAX",
    )
    .await;
    unchanged_failure(
        f,
        &old,
        &attest(f, &b, &b, Some(false)).await,
        "running controlled executor MAX",
    )
    .await;
    unchanged_failure(
        f,
        &old,
        &review(f, &b, true, false).await,
        "operator retains block MAX",
    )
    .await;
    let done = attest(f, &b, &b, Some(true)).await.unwrap();
    assert_eq!(done["controlled_recovery_cleared"], true);
    at(&done, MAX + 1);
    assert_eq!(
        payload(f, &done).await["recovery_clear_basis"],
        "controlled_run_report_receipt"
    );
    finished(f, &done).await;
    Change::stage(&x).await.apply(&f.admin).await.unwrap();
}
#[tokio::test]
async fn unblocked_terminal_and_blocked_operator_paths_at_last_three_versions() {
    for n in [MAX, MAX - 1, MAX - 2] {
        let x = lab().await;
        let f = &x.f;
        let start = running(f, true).await;
        let r = move_version(f, &start, n).await;
        let old = snapshot(&f.admin).await;
        let a = attest(f, &r, &r, Some(false)).await;
        let end = match n {
            MAX => {
                unchanged_failure(f, &old, &a, "unsettled attestation MAX").await;
                unchanged_failure(
                    f,
                    &old,
                    &review(f, &r, false, false).await,
                    "unsettled operator MAX",
                )
                .await;
                let v = review(f, &r, true, false).await.unwrap();
                assert_eq!(v["recovery_clear_requested"], false);
                v
            }
            v if v == MAX - 1 => {
                unchanged_failure(f, &old, &a, "unsettled attestation MAX-1").await;
                let pending = review(f, &r, false, false).await.unwrap();
                at(&pending, MAX);
                let prior = snapshot(&f.admin).await;
                unchanged_failure(
                    f,
                    &prior,
                    &attest(f, &pending, &pending, Some(true)).await,
                    "uncontrolled settlement MAX",
                )
                .await;
                unchanged_failure(
                    f,
                    &prior,
                    &review(f, &pending, true, false).await,
                    "settled without clearance MAX",
                )
                .await;
                review(f, &pending, true, true).await.unwrap()
            }
            _ => {
                let pending = a.unwrap();
                at(&pending, MAX - 1);
                assert_eq!(pending["recovery_blocked"], true);
                let p = attest(f, &pending, &pending, Some(true)).await.unwrap();
                assert_eq!(p["recovery_blocked"], true);
                at(&p, MAX);
                let prior = snapshot(&f.admin).await;
                unchanged_failure(
                    f,
                    &prior,
                    &review(f, &p, true, false).await,
                    "mandatory operator clear MAX",
                )
                .await;
                review(f, &p, true, true).await.unwrap()
            }
        };
        at(&end, MAX + 1);
        at(&payload(f, &end).await, MAX);
        finished(f, &end).await;
        println!(
            "CEILING initial={n} last receipt=MAX state={}",
            disposition(f, &end).await
        );
        Change::stage(&x).await.apply(&f.admin).await.unwrap();
    }
}
#[tokio::test]
async fn final_operator_slot_after_two_nonclearing_reviews() {
    let x = lab().await;
    let f = &x.f;
    let initial = running(f, true).await;
    let r = move_version(f, &initial, MAX - 2).await;
    let h = review(f, &r, false, false).await.unwrap();
    let stopped = review(f, &h, true, false).await.unwrap();
    assert_eq!(stopped["state"], "succeeded");
    assert_eq!(stopped["recovery_blocked"], true);
    at(&stopped, MAX);
    let prior = snapshot(&f.admin).await;
    unchanged_failure(
        f,
        &prior,
        &review(f, &stopped, true, false).await,
        "no-clear on mandatory final slot",
    )
    .await;
    let terminal = review(f, &stopped, true, true).await.unwrap();
    at(&terminal, MAX + 1);
    finished(f, &terminal).await;
}
async fn sibling(f: &Fixture, r: &Value, state: &str, n: i64) -> Value {
    let key = id();
    // Model a retained sibling on the same work. Normal preparation blocks a second live run.
    let patch = json!({"id":key,"effect_key":key,"execution_version":n,"state":state});
    one(&f.admin,"INSERT INTO awr_team.executions SELECT (jsonb_populate_record(e,$2::jsonb)).* FROM awr_team.executions e WHERE e.id=$1",&[&s(&r["execution_id"]),&patch]).await;
    json!({"execution_id":key,"execution_version":n.to_string()})
}
#[tokio::test]
async fn final_slot_with_other_live_execution_is_clearable_by_that_execution() {
    let x = lab().await;
    let f = &x.f;
    let initial = running(f, true).await;
    let r = move_version(f, &initial, MAX).await;
    let other = sibling(f, &r, "running", MAX).await;
    let closed = review(f, &r, true, true).await.unwrap();
    assert_eq!(closed["effects_settled"], true);
    assert_eq!(closed["unresolved_work_effects"], true);
    assert_eq!(closed["recovery_blocked"], true);
    at(&closed, MAX + 1);
    let before = snapshot(&f.admin).await;
    unchanged_failure(
        f,
        &before,
        &review(f, &other, true, false).await,
        "remaining sibling cannot waste MAX",
    )
    .await;
    let next = review(f, &other, true, true).await.unwrap();
    at(&next, MAX + 1);
    finished(f, &next).await;
    assert_eq!(disposition(f, &closed).await[2], false);
    Change::stage(&x).await.apply(&f.admin).await.unwrap();
}

#[tokio::test]
async fn last_slot_must_not_strand_a_block_after_synchronous_sibling_cancel() {
    let mut stuck = vec![];
    for (n, op) in [(MAX - 1, "reconcile"), (MAX, "reconcile"), (MAX, "attest")] {
        let x = lab().await;
        let f = &x.f;
        let db = &f.admin;
        // No spare version on a previously completed, unrelated attempt.
        let earlier = root(f).await;
        let mut original = payload(f, &earlier).await;
        original["execution_version"] = json!(MAX.to_string());
        replace(f, &earlier, &original).await;
        move_version(f, &earlier, MAX + 1).await;
        let initial = running(f, true).await;
        let r = move_version(f, &initial, n).await;
        let p = sibling(f, &r, "prepared", 1).await;
        one(db,"UPDATE awr_team.executions SET admission_mode=NULL,attestation_grant_version=NULL,admission_lease_version=NULL WHERE id=$1",&[&s(&p["execution_id"])]).await;
        let before = snapshot(db).await;
        let attempt = if op == "reconcile" {
            review(f, &r, true, true).await
        } else {
            attest(f, &r, &r, Some(true)).await
        };
        if attempt.is_err() {
            same(db, &before).await;
            assert_eq!(n, MAX);
            cancel(f, &p).await.unwrap();
            let end = review(f, &r, true, true).await.unwrap();
            finished(f, &end).await;
            continue;
        }
        let partial = attempt.unwrap();
        assert_eq!(partial["unresolved_work_effects"], true);
        assert_eq!(partial["recovery_blocked"], true);
        let stopped = cancel(f, &p).await.unwrap();
        assert_eq!(stopped["stop_confirmed"], true);
        let after = disposition(f, &r).await;
        let open=data(db,"SELECT jsonb_build_array((SELECT count(*) FROM awr_team.executions WHERE work_id='a' AND state NOT IN ('succeeded','failed','cancelled')),(SELECT count(*) FROM awr_team.resource_reservations WHERE work_id='a' AND state IN ('reserved','unknown')))",&[]).await;
        assert_eq!(open, json!([0, 0]));
        let retry = review(f, &partial, true, true).await;
        println!(
            "REMAINING op={op} version={n} after_cancel={after} open={open} clear={}",
            status(&retry)
        );
        if n == MAX - 1 {
            finished(f, &retry.unwrap()).await;
            continue;
        }
        if retry.is_err() && after[2] == true {
            let mut b = facts(f, Some(true));
            b["outcome"] = json!("cancelled");
            b["output_digest"] = Value::Null;
            let cannot = action(
                f,
                "execution.reconcile",
                &stopped,
                json!({"facts":b,"clear_recovery_block":true}),
            )
            .await;
            let new_plan = action(f, "execution.prepare", &Value::Null, {
                let mut a = lease(f);
                a["declared_scope"] = json!(["src/api"]);
                a["input_digest"] = json!(INPUT);
                a
            })
            .await;
            println!(
                "REMAINING op={op} sibling_reconcile={} next_prepare={}",
                status(&cannot),
                status(&new_plan)
            );
            assert!(held(&cannot));
            assert!(matches!(new_plan, Err(PgError::RecoveryBlocked)));
            stuck.push(op);
        }
    }
    assert!(
        stuck.is_empty(),
        "last receipt consumed before the sibling cancelled, work left blocked: {stuck:?}"
    );
}
async fn quarantine(db: &mut Client) -> Answer {
    let p = OperatorQuarantine::preview(db, TENANT, PROJECT, "release").await?;
    OperatorQuarantine::apply(
        db,
        TENANT,
        PROJECT,
        &id(),
        s(&p["state_digest"]),
        s(&p["plan_digest"]),
        "release",
    )
    .await
}
async fn attribute(db: &mut Client, r: &Value) -> Answer {
    let plan = ExecutionAttributionPlan {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        protocol_version: 1,
        attributions: vec![ExecutionAttributionEntry {
            execution_id: s(&r["execution_id"]).into(),
            executor_client_id: "cli-a".into(),
        }],
    };
    let p = OperatorExecutionAttribution::preview(db, &plan).await?;
    OperatorExecutionAttribution::apply(
        db,
        &plan,
        &id(),
        s(&p["state_digest"]),
        s(&p["plan_digest"]),
    )
    .await
}
#[tokio::test]
async fn legacy_quarantine_and_direct_attribution_leave_representable_operator_review() {
    for (n, hold) in [
        (MAX, true),
        (MAX - 1, true),
        (MAX - 2, true),
        (MAX - 2, false),
    ] {
        let mut x = lab().await;
        let f = &mut x.f;
        let mut r = running(f, false).await;
        one(&f.admin,"UPDATE awr_team.executions SET execution_version=$1,workstream_id=NULL,ownership_version=NULL,executor_client_id=NULL WHERE id=$2",&[&n,&s(&r["execution_id"])]).await;
        let before = snapshot(&f.admin).await;
        if hold {
            let q = quarantine(&mut f.admin).await;
            println!("LEGACY initial={n} quarantine={}", status(&q));
            assert_eq!(q.is_ok(), n == MAX - 2);
            if q.is_err() {
                same(&f.admin, &before).await;
            } else {
                assert_eq!(disposition(f, &r).await[2], true);
            }
        }
        let a = attribute(&mut f.admin, &r).await;
        println!("LEGACY initial={n} attribute={}", status(&a));
        if n == MAX {
            assert!(a.is_err());
            same(&f.admin, &before).await;
            continue;
        }
        a.unwrap();
        let read = disposition(f, &r).await;
        let now = read[1].as_i64().unwrap();
        assert_eq!(now, n + 1 + i64::from(hold && n == MAX - 2));
        r["execution_version"] = json!(now.to_string());
        if now < MAX {
            r = review(f, &r, false, false).await.unwrap();
        }
        at(&r, MAX);
        let state = snapshot(&f.admin).await;
        unchanged_failure(
            f,
            &state,
            &review(f, &r, false, false).await,
            "legacy unresolved at MAX",
        )
        .await;
        let clean = review(f, &r, true, true).await.unwrap();
        finished(f, &clean).await;
        at(&clean, MAX + 1);
        at(&payload(f, &clean).await, MAX);
    }
}

#[tokio::test]
async fn candidate_reselection_and_preexisting_commit_keys() {
    let f = setup_integration().await;
    let mut req = f.selection.clone();
    req.request_id = id();
    req.expected_selected_digest = Some(req.candidate.binding.digest().unwrap());
    let result = slots!(
        &f.admin,
        "candidate.select",
        None,
        f.store.select_candidate(TENANT, PROJECT, A, req.clone())
    );
    assert_eq!(result["data"]["selection_version"], "2");
    let old = snapshot(&f.admin).await;
    let mut conflict = req.clone();
    conflict.expected_selected_digest = None;
    assert!(matches!(
        f.store.select_candidate(TENANT, PROJECT, A, conflict).await,
        Err(PgError::IdempotencyConflict)
    ));
    let retry = f
        .store
        .select_candidate(TENANT, PROJECT, A, req)
        .await
        .unwrap();
    assert_eq!(retry["data"], result["data"]);
    same(&f.admin, &old).await;
}
#[tokio::test]
async fn event_replay_does_not_extend_original_observation_from_inbox_only() {
    let f = setup_integration().await;
    let (r, o) = batch(&f).await;
    let original = &o["data"]["observation_receipt"];
    let mut changed = original.clone();
    changed["unrecorded_attribute"] = json!("at-retry");
    let update = "UPDATE awr_team.delivery_inbox SET receipt_json=$1 WHERE event_id=$2";
    one(&f.admin, update, &[&changed, &r.event_id]).await;
    good_pair(&f, &r, &o).await;
    let prior = snapshot(&f.admin).await;
    let n = revision(&f.admin).await;
    let mut alias = r.clone();
    alias.request_id = id();
    let reused = ingest(&f, &alias).await;
    let delta = revision(&f.admin).await - n;
    let differs = reused
        .as_ref()
        .is_ok_and(|v| &v["data"]["observation_receipt"] != original);
    println!(
        "INBOX_EXTENSION original_exact=ok lookup=ok new_key={} extension_copied={differs} revision_delta={delta}",
        status(&reused)
    );
    if let Ok(v) = &reused {
        assert_eq!(delta, 1);
        assert_eq!(v["data"]["event_replayed"], true);
        good_pair(&f, &alias, v).await;
    } else {
        assert!(divergent(&reused));
        same(&f.admin, &prior).await;
    }
    one(&f.admin, update, &[&original, &r.event_id]).await;
    alias.request_id = id();
    assert_eq!(
        &ingest(&f, &alias).await.unwrap()["data"]["observation_receipt"],
        original
    );
    assert!(
        !differs,
        "a retry copied an inbox-only field into a fresh immutable receipt"
    );
}
#[tokio::test]
async fn legacy_and_current_audit_survive_independent_malformed_rows() {
    let f = setup_integration().await;
    let (r, o) = batch(&f).await;
    let d = &o["data"];
    let foreign = data(
        &f.admin,
        "SELECT summary_json FROM awr_team.ops_audit_records WHERE request_id='configure'",
        &[],
    )
    .await;
    for value in [
        json!("00"),
        json!("out-of-range"),
        json!("8".repeat(42)),
        json!({"revision":1}),
        Value::Null,
    ] {
        let mut malformed = foreign.clone();
        malformed["committed_project_revision"] = value;
        one(
            &f.admin,
            "UPDATE awr_team.ops_audit_records SET summary_json=$1 WHERE request_id='configure'",
            &[&malformed],
        )
        .await;
        for legacy in [false, true] {
            copies(&f, &o, d, d, &summary(&o, d, legacy), &digest_of(d)).await;
            good_pair(&f, &r, &o).await;
            let prior = revision(&f.admin).await;
            let t = ticket(&f);
            f.store
                .reserve_inspection(TENANT, PROJECT, WORKER, t)
                .await
                .unwrap();
            assert_eq!(revision(&f.admin).await, prior + 1);
        }
    }
    one(
        &f.admin,
        "UPDATE awr_team.ops_audit_records SET summary_json=$1 WHERE request_id='configure'",
        &[&foreign],
    )
    .await;
}

#[tokio::test]
async fn caller_observation_after_a_settled_ancestor_cannot_be_cleared() {
    let x = lab().await;
    let f = &x.f;
    let r = running(f, true).await;
    let a = review(f, &r, false, false).await.unwrap();
    let b = review(f, &a, false, false).await.unwrap();
    let c = report(f, &b, false).await.unwrap();
    assert_eq!(c["receipt_kind"], "caller_observation");
    let original = payload(f, &a).await;
    let mut settled = original.clone();
    settled["effects_settled"] = json!(true);
    settled["executor_stopped"] = json!(true);
    replace(f, &a, &settled).await;
    let before = snapshot(&f.admin).await;
    let initial = disposition(f, &r).await;
    let result = review(f, &c, true, true).await;
    println!(
        "AFTER_SETTLED initial={initial} review={} final={}",
        status(&result),
        disposition(f, &r).await
    );
    if result.is_err() {
        assert!(held(&result));
        same(&f.admin, &before).await;
        replace(f, &a, &original).await;
        review(f, &c, true, true).await.unwrap();
    } else {
        finished(f, result.as_ref().unwrap()).await;
    }
    let change = Change::stage(&x).await;
    replace(f, &a, &settled).await;
    assert!(matches!(
        change.apply(&f.admin).await,
        Err(PgError::RecoveryBlocked)
    ));
    replace(f, &a, &original).await;
    change.apply(&f.admin).await.unwrap();
    println!("AFTER_SETTLED activation=RecoveryBlocked repaired=ok");
    assert!(
        result.is_err(),
        "an observation must not follow settlement even through an intervening review"
    );
}
#[tokio::test]
async fn trusted_settlement_cannot_append_to_a_disconnected_current_version() {
    let x = lab().await;
    let f = &x.f;
    let r = running(f, true).await;
    let first = attest(f, &r, &r, Some(false)).await.unwrap();
    let n = s(&first["execution_version"]).parse::<i64>().unwrap();
    let current = move_version(f, &first, n + 1).await;
    let old = snapshot(&f.admin).await;
    let prior = disposition(f, &current).await;
    let result = attest(f, &current, &current, Some(true)).await;
    println!(
        "TIP_GAP prior={prior} attestation={} after={}",
        status(&result),
        disposition(f, &current).await
    );
    if let Ok(end) = &result {
        assert_eq!(end["recovery_blocked"], true);
        let still = review(f, end, true, true).await;
        assert!(held(&still));
        println!("TIP_GAP subsequent operator={}", status(&still));
        shift(f, end, -1).await;
        let fixed = move_version(f, end, n + 1).await;
        review(f, &fixed, true, true).await.unwrap();
    } else {
        assert!(held(&result));
        same(&f.admin, &old).await;
        move_version(f, &first, n).await;
        review(f, &first, true, true).await.unwrap();
    }
    Change::stage(&x).await.apply(&f.admin).await.unwrap();
    assert!(
        result.is_err(),
        "wrote a nonadjacent trusted edge rejected by the next operator"
    );
}

// Each terminal path starts from its own admission. No historical receipts are
// shifted here. The terminal cursor can reach MAX+1, the consumed version cannot.
#[tokio::test]
async fn terminal_writers_and_cancellations_at_each_boundary() {
    for n in [MAX - 2, MAX - 1, MAX] {
        for terminal in [
            "prepared-cancel",
            "running-cancel",
            "report",
            "attest",
            "operator",
        ] {
            let x = lab().await;
            let f = &x.f;
            let trusted = matches!(terminal, "attest" | "operator");
            let prepared = plan(f, trusted).await;
            if terminal == "prepared-cancel" {
                let p = move_version(f, &prepared, n).await;
                let result = cancel(f, &p).await.unwrap();
                at(&result, n + 1);
                assert_eq!(result["stop_confirmed"], true);
                assert_eq!(
                    disposition(f, &p).await,
                    json!(["cancelled", n + 1, false, true, 0, 0])
                );
                println!("TERMINAL {terminal} from={n} synchronous=true receipts=0");
                continue;
            }
            let started = start(f, &prepared, trusted).await.unwrap();
            let mut r = move_version(f, &started, n).await;
            let mut consumed = n;
            if terminal == "running-cancel" {
                let prior = snapshot(&f.admin).await;
                let result = cancel(f, &r).await;
                if n == MAX {
                    unchanged_failure(f, &prior, &result, "running cancel ceiling").await;
                } else {
                    r = result.unwrap();
                    consumed += 1;
                    at(&r, consumed);
                    assert_eq!(r["stop_confirmed"], false);
                    assert_eq!(disposition(f, &r).await[0], "running");
                }
            }
            let out = match terminal {
                "operator" => review(f, &r, true, true).await,
                "attest" => attest(f, &r, &r, Some(true)).await,
                _ => report(f, &r, true).await,
            }
            .unwrap();
            at(&out, consumed + 1);
            at(&payload(f, &out).await, consumed);
            finished(f, &out).await;
            assert_eq!(disposition(f, &out).await[4], 1);
            println!("TERMINAL {terminal} from={n} receipt={consumed} settled=true blocked=false");
        }
    }
}

// A cancellation is a real version-consuming transition. Run one positive
// operator chain without rewriting any of its retained facts or versions.
#[tokio::test]
async fn operator_can_review_a_real_cancel_but_cannot_cancel_after_settlement() {
    let x = lab().await;
    let f = &x.f;
    let r = running(f, true).await;
    let pending = review(f, &r, false, false).await.unwrap();
    let mut interruption = cancel(f, &pending).await.unwrap();
    assert_eq!(interruption["stop_confirmed"], false);
    interruption["receipt_id"] = pending["receipt_id"].clone();
    let end = review(f, &interruption, true, true).await.unwrap();
    at(&payload(f, &end).await, 4);
    finished(f, &end).await;
    let revised = review(f, &end, false, false).await.unwrap();
    assert_eq!(revised["state"], "unknown");
    let before = snapshot(&f.admin).await;
    let no_cancel = cancel(f, &revised).await;
    assert!(matches!(no_cancel, Err(PgError::PreconditionsChanged)));
    let no_report = report(f, &revised, false).await;
    assert!(matches!(no_report, Err(PgError::PreconditionsChanged)));
    same(&f.admin, &before).await;
    finished(f, &review(f, &revised, true, true).await.unwrap()).await;
    Change::stage(&x).await.apply(&f.admin).await.unwrap();
    println!(
        "CANCEL legitimate operator edge 2->4 accepted, later cancellation and report refused"
    );
}

// Check the two qualifications separately. A successful response is required
// to preserve every field. An unsupported extension is allowed to fail closed.
#[tokio::test]
async fn legacy_exact_retry_and_new_event_key_with_selected_audit_value() {
    let f = setup_integration().await;
    let (r, o) = batch(&f).await;
    let d = &o["data"];
    let original = &d["observation_receipt"];
    let mut cases = 0;
    for legacy in [true, false] {
        let good = summary(&o, d, legacy);
        copies(&f, &o, d, d, &good, &digest_of(d)).await;
        good_pair(&f, &r, &o).await;
        let mut next = r.clone();
        next.request_id = id();
        let first = ingest(&f, &next).await.unwrap();
        assert_eq!(&first["data"]["observation_receipt"], original);
        assert_eq!(first["data"]["event_replayed"], true);
        good_pair(&f, &next, &first).await;
        for k in [
            "event_id",
            "notification_id",
            "input_digest",
            "candidate_digest",
        ] {
            let mut changed = d.clone();
            changed["observation_receipt"][k] = json!("6".repeat(64));
            for (journal, event) in [(d, &changed), (&changed, d)] {
                copies(&f, &o, journal, event, &good, &digest_of(d)).await;
                let (lookup, retry) = read_pair(&f, &r).await;
                assert!(divergent(&lookup));
                assert_eq!(retry.unwrap()["data"], *d);
                let mut another = r.clone();
                another.request_id = id();
                let before = snapshot(&f.admin).await;
                let alias = ingest(&f, &another).await;
                assert!(divergent(&alias), "{k}: {}", status(&alias));
                same(&f.admin, &before).await;
                cases += 1;
            }
        }
    }
    copies(&f, &o, d, d, &summary(&o, d, false), &digest_of(d)).await;
    good_pair(&f, &r, &o).await;
    println!(
        "PARITY exact with authentic audit, strict lookup and event replay, {cases} single-copy discrepancies"
    );
}

#[tokio::test]
async fn controlled_last_version_requires_exclusive_work_effects() {
    let x = lab().await;
    let f = &x.f;
    let r = running(f, true).await;
    let admitted = move_version(f, &r, MAX - 1).await;
    let pending = report(f, &admitted, false).await.unwrap();
    at(&pending, MAX);
    let other = sibling(f, &pending, "running", MAX - 1).await;
    let prior = snapshot(&f.admin).await;
    let denied = attest(f, &pending, &pending, Some(true)).await;
    unchanged_failure(
        f,
        &prior,
        &denied,
        "controlled clearance with other work at MAX",
    )
    .await;
    let partial = review(f, &other, true, true).await.unwrap();
    assert_eq!(partial["unresolved_work_effects"], true);
    assert_eq!(partial["recovery_blocked"], true);
    assert_eq!(disposition(f, &pending).await[5], 1);
    let clear = review(f, &pending, true, true).await.unwrap();
    at(&clear, MAX + 1);
    finished(f, &clear).await;
    assert_eq!(disposition(f, &other).await[2], false);
    println!(
        "EXCLUSIVE refused controlled release with live sibling, operator settled both without overflow"
    );
}

// Recheck an impossible out-of-scope flag on a retained in-scope observation.
// For a trusted executor this flag alone would explain why its explicit stop
// and terminal outcome did not settle. Keep the digest and stop formula valid.
#[tokio::test]
async fn trusted_violation_flag_and_admitted_observation_must_describe_same_effect() {
    let x = lab().await;
    let f = &x.f;
    let r = running(f, true).await;
    let mut b = facts(f, Some(true));
    b["observed_paths"] = json!(["outside/other.txt"]);
    let t = action(f, "execution.attest", &r, json!({"facts":b}))
        .await
        .unwrap();
    assert_eq!(t["scope_violation"], true);
    assert_eq!(t["effects_settled"], false);
    let authentic = payload(f, &t).await;
    let changed = altered(
        &authentic,
        "observed_paths",
        Some(json!(["src/api/result.json"])),
    );
    replace(f, &t, &changed).await;
    let prior = snapshot(&f.admin).await;
    let before = disposition(f, &t).await;
    let decision = review(f, &t, true, true).await;
    let after = disposition(f, &t).await;
    if let Ok(ref end) = decision {
        finished(f, end).await;
    } else {
        assert!(held(&decision));
        same(&f.admin, &prior).await;
        replace(f, &t, &authentic).await;
        review(f, &t, true, true).await.unwrap();
    }
    let proposal = Change::stage(&x).await;
    replace(f, &t, &changed).await;
    let activation = proposal.apply(&f.admin).await;
    println!(
        "FALSE_SCOPE before={before} reconcile={} after={after} activation={}",
        status(&decision),
        status(&activation)
    );
    if activation.is_err() {
        assert!(held(&activation));
        replace(f, &t, &authentic).await;
        proposal.apply(&f.admin).await.unwrap();
    }
    assert!(
        decision.is_err() && activation.is_err(),
        "violation flag contradicts the retained admitted path"
    );
}
