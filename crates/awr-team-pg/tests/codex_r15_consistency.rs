// Round 15. Each transition uses a fresh PostgreSQL schema. The projection client
// runs with read-only transactions. Use the rerun script, which mounts this test
// beside the package's public fixture modules for the duration of one invocation.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/delivery_acceptance.rs"]
mod package;

use awr_team::{
    CompletionStage, WorkContract,
    delivery::{DeliveryEnvelope, IntegrationOutcome, VerificationOutcome as Outcome},
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER};
use package::SourceFixture;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::MutexGuard;
use tokio_postgres::{Client, Config};

fn label<T>(r: &PgResult<T>) -> String {
    r.as_ref()
        .map(|_| String::from("OK"))
        .unwrap_or_else(|e| format!("{e:?}"))
}
async fn scan(cfg: &Config) -> Value {
    let mut ro = cfg.clone();
    ro.options("-c default_transaction_read_only=on");
    let projection = DeliveryReleaseStore::from_config(ro)
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    assert_eq!(
        projection.goal_closable,
        projection.missing_required_stages.is_empty()
    );
    json!(projection)
}
fn summary(p: &Value) -> String {
    format!(
        "implemented={} verified={} approved={} merged={} closable={}",
        p["implemented"]["status"],
        p["verified"]["status"],
        p["approved"]["status"],
        p["merged"]["status"],
        p["goal_closable"]
    )
}
async fn count(db: &Client) -> i64 {
    db.query_one(
        "SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}
async fn single(db: &Client, sql: &str) {
    assert_eq!(db.execute(sql, &[]).await.unwrap(), 1, "{sql}");
}
async fn invoke(
    api: &WorkstreamReadStore,
    who: &str,
    session: &str,
    id: &str,
    op: &str,
    mut args: Value,
) -> PgResult<Value> {
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    let ctx = api.query(TENANT, PROJECT, who, q).await?;
    args["session_id"] = json!(session);
    args["expected_session_version"] = json!("1");
    api.commands()
        .execute(TENANT, PROJECT, who, command(&ctx, id, op, args))
        .await
        .map(|v| v["receipt"]["data"].clone())
}
async fn close(f: &Fixture, id: &str) -> PgResult<Value> {
    invoke(
        &f.reads,
        SUPERVISOR,
        "session-supervisor",
        id,
        "work.complete",
        json!({"evidence_id":f.request.evidence_id,"context_complete":true}),
    )
    .await
}
// Obtain the real command header before the persistence fault. The fault changes
// neither the project revision nor session versions. Keep a read refusal distinct
// from the outcome of submitting a command already prepared at that revision.
async fn finish_at(f: &Fixture, ctx: &Value, key: &str) -> PgResult<Value> {
    f.reads.commands().execute(TENANT, PROJECT, SUPERVISOR,
        command(ctx,key,"delivery.finalize",json!({"session_id":"session-supervisor","expected_session_version":"1","evidence_id":f.request.evidence_id,"context_complete":true}))).await
}
async fn ready() -> SourceFixture {
    let s = SourceFixture::new(false).await;
    s.f.integrate().await;
    let p = scan(&s.f.config).await;
    assert_eq!(p["goal_closable"], true);
    assert_eq!(p["merged"]["status"], "satisfied");
    assert_eq!(count(&s.f.admin).await, 0);
    s
}
async fn live_check(db: &Client) -> String {
    let row = db
        .query_one(
            "SELECT current_setting('server_version'),inet_server_port(),current_database()",
            &[],
        )
        .await
        .unwrap();
    format!(
        "pg={} port={} db={}",
        row.get::<_, String>(0),
        row.get::<_, i32>(1),
        row.get::<_, String>(2)
    )
}

#[tokio::test]
async fn confirmed_inspection_cannot_start_before_dispatch() {
    let s = ready().await;
    let f = &s.f;
    let row=f.admin.query_one("UPDATE awr_team.delivery_inspections x SET created_at=d.dispatched_at-interval '1 microsecond' FROM awr_team.delivery_integration_intents d JOIN awr_team.delivery_facts a ON a.id=d.confirmation_fact_id JOIN awr_team.delivery_inbox i ON i.id=a.inbox_id WHERE i.inspection_id=x.id AND d.state='confirmed' AND d.confirmation_current AND x.created_at>=d.dispatched_at AND i.recorded_at>=d.dispatched_at RETURNING x.created_at>=d.dispatched_at,i.recorded_at>=d.dispatched_at",&[]).await.unwrap();
    assert!(!row.get::<_, bool>(0) && row.get::<_, bool>(1));
    let p = scan(&f.config).await;
    let r = s.try_finalize("prior-inspection").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 TIME {} inspection>=dispatch=false inbox>=dispatch=true {} finalize={} receipts={n}",
        live_check(&f.admin).await,
        summary(&p),
        label(&r)
    );
    assert!(p["merged"]["status"] != "satisfied" && r.is_err() && n == 0);
}

#[tokio::test]
async fn confirmation_remembers_original_connector_version() {
    let s = ready().await;
    let f = &s.f;
    let pair:Value=f.admin.query_one("UPDATE awr_team.delivery_inspections x SET connector_version=x.connector_version+1 FROM awr_team.delivery_integration_intents d JOIN awr_team.delivery_facts a ON a.id=d.confirmation_fact_id JOIN awr_team.delivery_inbox i ON i.id=a.inbox_id WHERE i.inspection_id=x.id AND d.state='confirmed' AND d.confirmation_current AND d.request_json#>>'{prepare,connector_version}'=x.connector_version::text RETURNING json_build_array(d.request_json#>>'{prepare,connector_version}',x.connector_version::text)",&[]).await.unwrap().get(0);
    let p = scan(&f.config).await;
    let r = close(f, "wrong-inspection-version").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 VERSION [intent,inspection]={pair} {} complete={} receipts={n}",
        summary(&p),
        label(&r)
    );
    assert!(p["merged"]["status"] != "satisfied" && r.is_err() && n == 0);
}

#[tokio::test]
async fn intent_read_set_agrees_with_selection_and_completion() {
    let s = ready().await;
    let f = &s.f;
    let mut bad = vec![];
    for field in ["work_id", "workstream_id"] {
        let original:Value=f.admin.query_one("SELECT request_json FROM awr_team.delivery_integration_intents WHERE state='confirmed'",&[]).await.unwrap().get(0);
        let mut changed = original.clone();
        let old = &original["prepare"]["read_set"][field];
        assert!(old.is_string());
        changed["prepare"]["read_set"][field] = if field == "work_id" {
            json!("c")
        } else {
            json!(awr_core::Id::from(2))
        };
        assert_ne!(&changed["prepare"]["read_set"][field], old);
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_integration_intents SET request_json=$1 WHERE state='confirmed'",&[&changed]).await.unwrap(),1);
        let p = scan(&f.config).await;
        let r = s.try_finalize(&format!("binding-{field}")).await;
        let n = count(&f.admin).await;
        eprintln!(
            "R15 READSET field={field} original={old} drift={} {} finalize={} receipts={n}",
            changed["prepare"]["read_set"][field],
            summary(&p),
            label(&r)
        );
        if p["merged"]["status"] == "satisfied" || r.is_ok() || n != 0 {
            bad.push(field);
        }
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_integration_intents SET request_json=$1 WHERE state='confirmed'",&[&original]).await.unwrap(),1);
    }
    let restored = s.try_finalize("restored-intent").await;
    assert!(restored.is_ok());
    eprintln!(
        "R15 READSET restored=true finalize={} receipts={}",
        label(&restored),
        count(&f.admin).await
    );
    assert!(bad.is_empty(), "mismatched read-set fields {bad:?}");
}

#[tokio::test]
async fn moving_intent_to_other_work_cannot_create_external_merge() {
    let s = ready().await;
    let f = &s.f;
    single(&f.admin,"UPDATE awr_team.delivery_integration_intents SET confirmation_current=false WHERE state='confirmed'").await;
    let before = scan(&f.config).await;
    assert_ne!(before["merged"]["status"], "satisfied");
    single(&f.admin,"UPDATE awr_team.delivery_integration_intents SET work_id='c' WHERE state='confirmed' AND work_id='a'").await;
    let linked:bool=f.admin.query_one("SELECT f.id=d.confirmation_fact_id AND d.id=f.envelope_json#>>'{record,data,request_id}' FROM awr_team.delivery_integration_intents d JOIN awr_team.delivery_facts f ON d.confirmation_fact_id=f.id WHERE d.work_id='c'",&[]).await.unwrap().get(0);
    assert!(linked);
    let p = scan(&f.config).await;
    let r = s.try_finalize("moved-intent").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 HEAD current=false linked_by_fact_and_request={linked} intent_work=a->c before={} {} finalize={} receipts={n}",
        before["merged"]["status"],
        summary(&p),
        label(&r)
    );
    assert!(p["merged"]["status"] != "satisfied" && r.is_err() && n == 0);
}

#[tokio::test]
async fn exact_dispatch_boundary_remains_eligible() {
    let s = ready().await;
    let f = &s.f;
    single(&f.admin,"UPDATE awr_team.delivery_inbox i SET recorded_at=d.dispatched_at FROM awr_team.delivery_integration_intents d JOIN awr_team.delivery_facts a ON a.id=d.confirmation_fact_id WHERE i.id=a.inbox_id").await;
    single(&f.admin,"UPDATE awr_team.delivery_inspections x SET created_at=i.recorded_at FROM awr_team.delivery_inbox i WHERE x.id=i.inspection_id AND i.event_id LIKE 'integrated-%'").await;
    let p = scan(&f.config).await;
    let r = s.try_finalize("equal-dispatch").await;
    eprintln!(
        "R15 EQUALITY inspection=inbox=dispatch {} finalize={} receipts={}",
        summary(&p),
        label(&r),
        count(&f.admin).await
    );
    assert!(p["goal_closable"] == true && r.is_ok() && count(&f.admin).await == 1);
}

// A current verification head has two independent bindings: its immutable slot and
// inspection, and the copy in the envelope. Change one field of the latter only.
async fn latest_head(outcome: Outcome, field: &str) {
    let s = ready().await;
    let f = &s.f;
    let id = f.check("subsequent-check", outcome).await;
    let base = scan(&f.config).await;
    let prior = close(f, "before-change").await;
    assert!(base["goal_closable"] == false && prior.is_err() && count(&f.admin).await == 0);
    let header = prepare(&f.reads, SUPERVISOR, "a").await;
    let original:Value=f.admin.query_one("SELECT f.envelope_json FROM awr_team.delivery_facts f JOIN awr_team.delivery_fact_heads h ON h.fact_id=f.id JOIN awr_team.delivery_inbox i ON i.id=f.inbox_id JOIN awr_team.delivery_inspections x ON x.id=i.inspection_id JOIN awr_team.delivery_selections s ON s.binding_digest=x.binding_digest AND s.selection_version=x.selection_version WHERE f.id=$1 AND h.slot=f.slot AND i.state='applied' AND f.envelope_json#>>'{record,data,check}'='report'",&[&id]).await.unwrap().get(0);
    let mut changed = original.clone();
    match field {
        "target" => changed["record"]["data"]["binding"]["target"]["reference"] = json!("moved"),
        "protocol" => changed["protocol_version"] = json!(77),
        "source" => {
            changed["record"]["data"]["provenance"]
                .as_object_mut()
                .unwrap()
                .remove("source");
        }
        "run" => changed["record"]["data"]["run_id"] = json!(""),
        _ => unreachable!(),
    }
    assert_ne!(original, changed);
    let valid = serde_json::from_value::<DeliveryEnvelope>(changed.clone())
        .is_ok_and(|e| e.validate().is_ok());
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET envelope_json=$1 WHERE id=$2",
                &[&changed, &id]
            )
            .await
            .unwrap(),
        1
    );
    let p = scan(&f.config).await;
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    let read = f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await;
    let result = finish_at(f, &header, "after-change").await;
    let n = count(&f.admin).await;
    let mut recovery = "not-needed".to_string();
    if result.is_err() {
        f.check("real-rerun", Outcome::Passed).await;
        recovery = label(&s.try_finalize("after-real-pass").await);
    }
    eprintln!(
        "R15 VERIFY head={} field={field} envelope_valid={valid} current_inspection=true work_prepare={} before={}/{} after={} finalize={} receipts_before_rerun={n} fresh_pass={recovery}",
        original["record"]["data"]["outcome"],
        label(&read),
        base["verified"]["status"],
        label(&prior),
        summary(&p),
        label(&result)
    );
    assert!(p["goal_closable"] == false && result.is_err() && n == 0 && recovery == "OK");
}
#[tokio::test]
async fn fails_when_binding_copy_diverges() {
    latest_head(Outcome::Failed, "target").await;
}
#[tokio::test]
async fn fails_when_negative_source_is_missing() {
    latest_head(Outcome::Failed, "source").await;
}
#[tokio::test]
async fn still_pending_after_protocol_drift() {
    latest_head(Outcome::Running, "protocol").await;
}
#[tokio::test]
async fn unknown_check_without_run_is_not_green() {
    latest_head(Outcome::Unknown, "run").await;
}
#[tokio::test]
async fn failed_check_with_invalid_run_recovers_only_by_new_pass() {
    latest_head(Outcome::Failed, "run").await;
}

#[tokio::test]
async fn oversized_latest_red_and_unrelated_snapshot() {
    for successor in [false, true] {
        let s = ready().await;
        let f = &s.f;
        let id = f.check("oversize-red", Outcome::Failed).await;
        if successor {
            s.publish_successor(Some("c")).await;
        }
        let ctx = prepare(&f.reads, SUPERVISOR, "a").await;
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,provenance,recorded_at_unix_ms}','1e400'::jsonb) WHERE id=$1",&[&id]).await.unwrap(),1);
        let p = scan(&f.config).await;
        let r = finish_at(f, &ctx, "red-report").await;
        let n = count(&f.admin).await;
        eprintln!(
            "R15 RED400 successor={successor} {} finalize={} receipts={n}",
            summary(&p),
            label(&r)
        );
        assert!((successor || p["verified"]["status"] == "failed") && r.is_err() && n == 0);
    }
}

#[tokio::test]
async fn oversized_observation_at_original_confirmation() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("original", Outcome::Passed).await;
    let req = f.prepared().await;
    let id = req["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let fact = f
        .ingest_record("observed", f.observation(id, IntegrationOutcome::Applied))
        .await;
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,provenance,recorded_at_unix_ms}','1e400'::jsonb) WHERE id=$1",&[&fact]).await.unwrap(),1);
    let request = f.confirm_request("confirm-with-bad-clock", id, &fact);
    let store = DeliverySyncStore::from_config(f.config.clone());
    let result = tokio::spawn(async move {
        store
            .confirm_integration(TENANT, PROJECT, WORKER, request)
            .await
    })
    .await;
    let state: String = f
        .admin
        .query_one(
            "SELECT state FROM awr_team.delivery_integration_intents WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    let p = scan(&f.config).await;
    eprintln!(
        "R15 CONFIRM400 join_panic={} typed_refusal={} state={state} merged={} receipts={}",
        result.as_ref().is_err_and(|e| e.is_panic()),
        matches!(&result, Ok(Err(_))),
        p["merged"]["status"],
        count(&f.admin).await
    );
    assert!(
        matches!(result, Ok(Err(_)))
            && state == "dispatched"
            && p["merged"]["status"] != "satisfied"
    );
}

// Reconcile only through real commands, naming the receipt returned by execution.inspect.
async fn operator(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
 UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor';
 UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE client_id='cli-supervisor'").await.unwrap();
}
async fn inspect(f: &Fixture) -> Value {
    let mut query = query("execution.inspect");
    query.work_id = Some("a".into());
    query.execution_id = Some(
        f.admin
            .query_one("SELECT id FROM awr_team.executions WHERE work_id='a'", &[])
            .await
            .unwrap()
            .get(0),
    );
    f.reads
        .query(TENANT, PROJECT, SUPERVISOR, query)
        .await
        .unwrap()["data"]
        .clone()
}
async fn review_effects(f: &Fixture, key: &str, stopped: bool, outcome: &str) -> Value {
    let current = inspect(f).await;
    let ctx = prepare(&f.reads, SUPERVISOR, "a").await;
    let mut facts:Value=f.admin.query_one("SELECT json_build_object('input_digest',input_digest,'output_digest',result_digest,'environment_digest',environment_digest,'observed_paths',observed_paths_json) FROM awr_team.executions WHERE work_id='a'",&[]).await.unwrap().get(0);
    facts["note"] = json!("Compared the package and checked if its writer has exited.");
    facts["executor_stopped"] = json!(stopped);
    facts["outcome"] = json!(outcome);
    let cmd = command(
        &ctx,
        key,
        "execution.reconcile",
        json!({"session_id":"session-supervisor","expected_session_version":"1","execution_id":current["execution_id"],"expected_execution_version":current["execution_version"],"expected_work_version":ctx["data"]["runtime"]["work_version"],"reviewed_receipt_id":current["latest_receipt"]["receipt_id"],"clear_recovery_block":stopped,"facts":facts}),
    );
    let receipt = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, SUPERVISOR, cmd)
        .await
        .unwrap();
    receipt["receipt"]["data"].clone()
}
async fn change_receipt(f: &Fixture, kind: &str, change: impl FnOnce(&mut Value)) {
    let row=f.admin.query_one("SELECT id,payload_json,digest FROM awr_team.execution_receipts WHERE receipt_kind=$1 ORDER BY (payload_json->>'execution_version')::bigint DESC LIMIT 1",&[&kind]).await.unwrap();
    let mut payload: Value = row.get(1);
    let old: String = row.get(2);
    assert_eq!(awr_team::request_hash(&payload).unwrap(), old);
    change(&mut payload);
    let new = awr_team::request_hash(&payload).unwrap();
    assert_ne!(old, new);
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
                &[&payload, &new, &row.get::<_, String>(0)]
            )
            .await
            .unwrap(),
        1
    );
}
#[tokio::test]
async fn valid_recovery_including_intermediate_unknown_outcome() {
    let s = ready().await;
    let f = &s.f;
    operator(f).await;
    let a = review_effects(f, "not-stopped", false, "succeeded").await;
    assert_eq!(a["state"], "unknown");
    let b = review_effects(f, "uncertain", false, "unknown").await;
    assert_eq!(b["recovery_blocked"], true);
    let interim = s.try_finalize("unfinished").await;
    assert!(interim.is_err());
    let c = review_effects(f, "finished", true, "succeeded").await;
    assert_eq!(c["recovery_blocked"], false);
    assert_eq!(c["state"], "succeeded");
    let p = scan(&f.config).await;
    let r = s.try_finalize("now-stopped").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 UNCERTAIN commands_only=true outcomes=succeeded/unknown/succeeded states={}/{}/{} interim={} final_blocked={} {} finalize={} receipts={n}",
        a["state"],
        b["state"],
        c["state"],
        label(&interim),
        c["recovery_blocked"],
        summary(&p),
        label(&r)
    );
    assert!(p["goal_closable"] == true && r.is_ok() && n == 1);
}
#[tokio::test]
async fn uncertain_then_stopped_retains_original_workspace_binding() {
    let s = ready().await;
    let f = &s.f;
    operator(f).await;
    change_receipt(f, "caller_asserted", |v| {
        assert_eq!(
            v["workspace_settlement"]["workspace_id"],
            v["settlement_policy"]["workspace_id"]
        );
        v["workspace_settlement"]["workspace_id"] = json!("different-workspace");
    })
    .await;
    let a = s.try_finalize("invalid-workspace").await;
    assert!(a.is_err());
    let direct = review_effects(f, "direct", true, "succeeded").await;
    assert_eq!(direct["effects_settled"], true);
    let b = s.try_finalize("still-invalid").await;
    assert!(b.is_err() && count(&f.admin).await == 0);
    let unknown = review_effects(f, "in-progress", false, "succeeded").await;
    assert_eq!(unknown["recovery_blocked"], true);
    let midway = s.try_finalize("during-recovery").await;
    assert!(midway.is_err());
    let end = review_effects(f, "task-exited", true, "succeeded").await;
    assert_eq!(end["effects_settled"], true);
    let ws: bool = f
        .admin
        .query_one(
            "SELECT workspace_effects_settled FROM awr_team.executions WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let p = scan(&f.config).await;
    let r = s.try_finalize("rechecked").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 ROOT same_mismatched_workspace=true hash_valid=true before={} direct={} while_unknown={} stopped={} workspace_flag={ws} {} finalize={} receipts={n}",
        label(&a),
        label(&b),
        label(&midway),
        end["state"],
        summary(&p),
        label(&r)
    );
    assert!(p["approved"]["status"] != "satisfied" && r.is_err() && n == 0);
}
#[tokio::test]
async fn malformed_stop_is_not_absence() {
    let s = ready().await;
    let f = &s.f;
    operator(f).await;
    review_effects(f, "stopped", true, "succeeded").await;
    change_receipt(f, "reconcile", |v| {
        assert_eq!(v["executor_stopped"], true);
        v["executor_stopped"] = json!("false");
    })
    .await;
    let p = scan(&f.config).await;
    let r = close(f, "malformed-stop").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 STOP explicit_string=false effects_settled=true hash_valid=true {} complete={} receipts={n}",
        summary(&p),
        label(&r)
    );
    assert!(p["approved"]["status"] != "satisfied" && r.is_err() && n == 0);
}
#[tokio::test]
async fn numeric_receipt_order_through_two_digits_with_equal_clocks() {
    let s = ready().await;
    let f = &s.f;
    operator(f).await;
    let mut last = Value::Null;
    for i in 0..12 {
        last = review_effects(f, &format!("audit-{i}"), true, "succeeded").await;
        f.admin
            .execute(
                "UPDATE awr_team.execution_receipts SET created_at='2041-10-01 00:00+00'",
                &[],
            )
            .await
            .unwrap();
        let now = inspect(f).await;
        assert_eq!(now["latest_receipt"]["receipt_id"], last["receipt_id"]);
    }
    let p = scan(&f.config).await;
    let r = close(f, "numeric-order").await;
    eprintln!(
        "R15 ORDER same_clock=13 version={} {} complete={} receipts={}",
        last["execution_version"],
        summary(&p),
        label(&r),
        count(&f.admin).await
    );
    assert!(r.is_ok() && p["goal_closable"] == true);
}

// Activate an actual changed contract and compare the identical retry with only
// the receipt timestamps restored. The transaction is rolled back on refusal.
#[tokio::test]
async fn activation_and_inspection_use_the_same_latest_receipt() {
    let s = ready().await;
    let f = &s.f;
    operator(f).await;
    let latest = review_effects(f, "new-review", true, "succeeded").await;
    single(&f.admin,"UPDATE awr_team.execution_receipts SET created_at=clock_timestamp()+interval '1 hour' WHERE receipt_kind='caller_asserted'").await;
    let current = inspect(f).await;
    assert_eq!(
        current["latest_receipt"]["receipt_id"],
        latest["receipt_id"]
    );
    let p = scan(&f.config).await;
    assert_eq!(p["goal_closable"], true);
    invoke(&f.reads,A,"session-a","end-claim","claim.release",json!({"claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version})).await.unwrap();
    let ledger = s.root.0.join("ledger.yaml");
    let old = std::fs::read_to_string(&ledger).unwrap();
    let new = old.replace("paths: [src/api]", "paths: [src/api, more]");
    assert_ne!(new, old);
    std::fs::write(&ledger, new).unwrap();
    let snapshot = awr_source::prepare_publish_from_server_directory(
        &s.root.0,
        "ledger.yaml",
        PROJECT,
        &Default::default(),
    )
    .unwrap();
    let source = SourceStore::from_config(f.config.clone());
    let (candidate, _) = source
        .ingest_publish_candidate(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "supervisor".into(),
            parser_version: snapshot.parser_version,
            files: snapshot
                .files
                .into_iter()
                .map(|f| SourceFile {
                    path: f.path,
                    bytes: f.bytes,
                })
                .collect(),
        })
        .await
        .unwrap();
    source
        .approve(
            TENANT,
            PROJECT,
            &candidate.proposal_id,
            "integrator",
            &candidate.manifest_digest,
        )
        .await
        .unwrap();
    let plan = awr_team::SourceActivationPlan {
        candidate_digest: candidate.manifest_digest.clone(),
        parser_version: candidate.parser_version,
        expected_authority_epoch: candidate.base_epoch,
        approved_candidate_digest: candidate.manifest_digest,
    };
    let activate = || {
        source.activate_workstreams(TENANT, PROJECT, "supervisor", &candidate.proposal_id, &plan)
    };
    let first = activate().await;
    let control = if first.is_err() {
        single(&f.admin,"UPDATE awr_team.execution_receipts SET created_at=clock_timestamp()-interval '1 hour' WHERE receipt_kind='caller_asserted'").await;
        label(&activate().await)
    } else {
        "not-needed".into()
    };
    eprintln!(
        "R15 ACTIVATION inspect_latest={} clock_latest=caller_asserted closable={} activate={} same_plan_after_clock_repair={control}",
        current["latest_receipt"]["receipt_kind"],
        p["goal_closable"],
        label(&first)
    );
    assert!(first.is_ok());
}

#[tokio::test]
async fn claim_epoch_cannot_hide_current_failed_check() {
    let s = ready().await;
    let f = &s.f;
    f.check("failed-current", Outcome::Failed).await;
    let before = scan(&f.config).await;
    let denied = s.try_finalize("before-epoch").await;
    assert!(denied.is_err() && before["verified"]["status"] == "failed");
    let ctx = prepare(&f.reads, SUPERVISOR, "a").await;
    single(&f.admin,"UPDATE awr_team.claims c SET coordinator_epoch='older-epoch' FROM awr_team.delivery_selections s WHERE c.id=s.claim_id AND s.work_id='a' AND c.coordinator_epoch='epoch-a'").await;
    let p = scan(&f.config).await;
    let r = finish_at(f, &ctx, "after-epoch").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 CLAIM before=failed/{} only_claim_epoch_changed=true no_rerun=true {} finalize={} receipts={n}",
        label(&denied),
        summary(&p),
        label(&r)
    );
    assert!(r.is_err() && n == 0);
}

#[tokio::test]
async fn same_batch_rewritten_proof_beyond_sixteen() {
    use awr_team::delivery::DeliveryRecord;
    let f = integration_fixture::setup_content_integration().await;
    let req = f.prepared().await;
    let id = req["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    // Public ingestion generates random ULIDs for siblings in a batch. Reserve a
    // new inspection until SQL ordering places the one matching proof past 16.
    let mut picked = None;
    for i in 0..32 {
        let mut records = f.rewritten_records(id);
        let actual = records.pop().unwrap();
        let DeliveryRecord::IntegrationContentProof(template) = actual.clone() else {
            unreachable!()
        };
        for j in 0..27 {
            let mut other = template.clone();
            other.observation_reference = format!("fixture://different/{j}");
            records.push(DeliveryRecord::IntegrationContentProof(other));
        }
        records.push(actual);
        let ids = f.ingest_records(&format!("bulk-proof-{i}"), records).await;
        let rank: i64=f.admin.query_one("SELECT count(*) FROM awr_team.delivery_facts WHERE inbox_id=(SELECT inbox_id FROM awr_team.delivery_facts WHERE id=$1) AND envelope_json#>>'{record,kind}'='integration_content_proof' AND id<=$1",&[&ids.last().unwrap()]).await.unwrap().get(0);
        if rank > 16 {
            picked = Some((rank, ids[0].clone()));
            break;
        }
    }
    let (rank, obs) = picked.expect("fixture did not reach the SQL order boundary");
    let accepted = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("full-batch", id, &obs),
        )
        .await;
    assert!(accepted.is_ok(), "{}", label(&accepted));
    let current:bool=f.admin.query_one("SELECT state='confirmed' AND confirmation_current FROM awr_team.delivery_integration_intents WHERE id=$1",&[&id]).await.unwrap().get(0);
    assert!(current);
    let p = scan(&f.config).await;
    let r = close(&f, "late-proof").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 PROOF commands_only=true batch_size=29 matching_rank={rank}/28 confirm=OK confirmation_current={current} {} complete={} receipts={n}",
        summary(&p),
        label(&r)
    );
    assert!(p["merged"]["status"] == "satisfied" && r.is_ok() && n == 1);
}

#[tokio::test]
async fn ninth_current_intent_stays_visible() {
    let s = ready().await;
    let f = &s.f;
    let rows=f.admin.execute("INSERT INTO awr_team.delivery_integration_intents(tenant_id,project_id,id,work_id,connector_id,request_json,eligibility_json,eligibility_digest,issuer_credential_id,issuer_secret_hash,issuer_authority_binding,state,dispatched_at,confirmation_fact_id,confirmation_current,created_at)
 SELECT tenant_id,project_id,'historical-'||g,work_id,connector_id,jsonb_set(request_json,'{prepare,selection_version}',to_jsonb((100+g)::text)),eligibility_json,eligibility_digest,issuer_credential_id,issuer_secret_hash,issuer_authority_binding,state,dispatched_at,confirmation_fact_id,false,created_at+g*interval '1 minute' FROM awr_team.delivery_integration_intents CROSS JOIN generate_series(1,8) AS g WHERE state='confirmed' AND confirmation_current",&[]).await.unwrap();
    assert_eq!(rows, 8);
    let p = scan(&f.config).await;
    let r = s.try_finalize("history-window").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 WINDOW history=8 valid_current_rank=9 {} finalize={} receipts={n}",
        summary(&p),
        label(&r)
    );
    assert!(p["merged"]["status"] == "satisfied" && r.is_ok() && n == 1);
}

// Independent work without a repository, for parity across the two review APIs.
const DOC: &[u8] = b"Quarterly cash reconciliation; all transfers matched.";
fn digest() -> String {
    format!("{:x}", Sha256::digest(DOC))
}
struct Book {
    _lock: MutexGuard<'static, ()>,
    db: Client,
    api: WorkstreamReadStore,
    cfg: Config,
    legacy: ReviewStore,
    hash: String,
}
impl Book {
    async fn new(policy: &str, stages: Vec<CompletionStage>) -> Self {
        let (lock, db, name, api) = setup().await;
        let cfg = common::with_app_role(&common::test_config(), &name);
        enable_writes(&db).await;
        let ctx = prepare(&api, A, "a").await;
        let mut c: WorkContract =
            serde_json::from_value(ctx["data"]["published_contract"].clone()).unwrap();
        c.completion_policy = policy.into();
        c.required_completion_stages = stages;
        c.verification_requirements = vec!["report".into()];
        let hash = c.hash().unwrap();
        assert_eq!(db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a' AND scope_id='main'",&[&json!(c),&hash]).await.unwrap(),1);
        db.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES('reader-tenant','calculator','system','Cash summary','active');
   INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES('reader-tenant','reader-project','calculator','admin');
   UPDATE awr_team.project_memberships SET role='developer',independent_review=true,membership_version=membership_version+1 WHERE actor_id='reviewer';
   UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a';
   UPDATE awr_team.workstream_modes SET enabled=false WHERE tenant_id='reader-tenant'").await.unwrap();
        db.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) VALUES($1,'integration-reviewer','reviewer','cli-reviewer',$2)",&[&TENANT,&workstream_credential_hash(REVIEWER).unwrap()]).await.unwrap();
        let stream = ctx["workstream_id"].as_str().unwrap();
        db.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write) VALUES($1,$2,'reviewer','cli-reviewer',$3,1,true,true)",&[&TENANT,&PROJECT,&stream]).await.unwrap();
        db.execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version) VALUES($1,$2,'session-r15','main','a','reviewer','cli-reviewer','books','active',$3,1)",&[&TENANT,&PROJECT,&stream]).await.unwrap();
        Self {
            _lock: lock,
            db,
            api,
            legacy: ReviewStore::from_config(cfg.clone()),
            cfg,
            hash,
        }
    }
    async fn main_run(&self) {
        self.db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,scope_id,contract_hash,executor_actor_id,input_digest,result_digest,state,coordinator_epoch,fence) VALUES($1,$2,'prepare-books','a','main',$3,'calculator',$4,$5,'succeeded','epoch-a',1)",&[&TENANT,&PROJECT,&self.hash,&INPUT,&digest()]).await.unwrap();
    }
    async fn evidence(&self, note: &str, run: bool, pass: bool) -> String {
        let payload = json!({"check":"report","passed":pass,"note":note,"output_digest":digest()});
        self.legacy
            .record_evidence(
                TENANT,
                PROJECT,
                "calculator",
                "a",
                &self.hash,
                None,
                &payload,
                Some(DOC),
                Some(INPUT),
                false,
                run.then_some("prepare-books"),
            )
            .await
            .unwrap()
            .id
    }
    async fn stream(&self, yes: bool) {
        assert_eq!(self.db.execute("UPDATE awr_team.workstream_modes SET enabled=$1 WHERE tenant_id=$2 AND project_id=$3",&[&yes,&TENANT,&PROJECT]).await.unwrap(),1);
    }
    async fn open(&self, e: &str, ws: bool) -> PgResult<String> {
        if ws {
            invoke(
                &self.api,
                A,
                "session-a",
                "open-cash",
                "review.open",
                json!({"evidence_id":e}),
            )
            .await
            .map(|v| v["round_id"].as_str().unwrap().to_owned())
        } else {
            self.legacy
                .open_review(TENANT, PROJECT, "agent", "a", e)
                .await
                .map(|r| r.id)
        }
    }
    async fn approve(&self, id: &str, ws: bool) -> PgResult<()> {
        if ws {
            invoke(&self.api,REVIEWER,"session-r15","approve-cash","review.decide",json!({"decision":"approve","round_id":id,"reason":"Reconciled ledger against bank statements."})).await.map(drop)
        } else {
            self.legacy
                .decide_review(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    id,
                    "approve",
                    "Balances match.",
                )
                .await
                .map(drop)
        }
    }
    async fn complete(&self, e: &str, ws: bool, key: &str) -> PgResult<()> {
        if ws {
            invoke(
                &self.api,
                A,
                "session-a",
                key,
                "work.complete",
                json!({"evidence_id":e,"context_complete":true}),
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
    async fn audited() -> (Self, String, String) {
        let b = Self::new("independent_review", accounting()).await;
        b.main_run().await;
        let id = b.evidence("checked", true, true).await;
        let round = b.open(&id, false).await.unwrap();
        b.approve(&round, false).await.unwrap();
        assert_eq!(scan(&b.cfg).await["goal_closable"], true);
        (b, id, round)
    }
}
fn accounting() -> Vec<CompletionStage> {
    use CompletionStage::*;
    vec![Implemented, Verified, Approved]
}

#[tokio::test]
async fn ambiguous_author_before_workstream_open_is_not_an_independent_review() {
    let mut problems = vec![];
    for ws in [false, true] {
        let b = Book::new("independent_review", accounting()).await;
        b.main_run().await;
        let e = b.evidence("closed books", true, true).await;
        b.stream(ws).await;
        let staged = if ws {
            Some(prepare(&b.api, A, "a").await)
        } else {
            None
        };
        b.db.batch_execute("INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES('reader-tenant','reader-project','reviewer','Reviewer','active'),('reader-tenant','reader-project','manager','Manager','active') ON CONFLICT DO NOTHING;
   INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,agent_id,person_id,status) VALUES('reader-tenant','reader-project','b1','agent','reviewer','active'),('reader-tenant','reader-project','b2','agent','manager','active')").await.unwrap();
        let opened = if let Some(ctx) = staged {
            b.api.commands().execute(TENANT, PROJECT, A, command(&ctx,"ambiguous-open","review.open",json!({"evidence_id":e,"session_id":"session-a","expected_session_version":"1"}))).await.map(|v|v["receipt"]["data"]["round_id"].as_str().unwrap().to_string())
        } else {
            b.open(&e, false).await
        };
        let mut vote = String::from("no-round");
        let mut pin = Value::Null;
        if let Ok(id) = &opened {
            vote = label(&b.approve(id, ws).await);
            pin=b.db.query_one("SELECT json_build_array(r.author_person_id,d.reviewer_person_id,d.independence_kind) FROM awr_team.review_rounds r LEFT JOIN awr_team.review_decisions d ON d.review_round_id=r.id WHERE r.id=$1",&[&id]).await.unwrap().get(0);
        }
        let p = scan(&b.cfg).await;
        let end = b.complete(&e, ws, "ambiguous").await;
        let n = count(&b.db).await;
        eprintln!(
            "R15 AUTHOR workstream={ws} pre_open_bindings=[manager,reviewer] open={} vote={vote} [author_pin,reviewer,kind]={pin} {} completion_path={} receipts={n}",
            label(&opened),
            summary(&p),
            label(&end)
        );
        if vote == "OK" || p["goal_closable"] == true || end.is_ok() || n > 0 {
            problems.push(ws);
        }
    }
    assert!(
        problems.is_empty(),
        "conflicting bindings received credit: {problems:?}"
    );
}

#[tokio::test]
async fn unreadable_replacement_cannot_displace_approved_round() {
    let mut problems = vec![];
    for ws in [true, false] {
        let (b, old, round) = Book::audited().await;
        let other = b.evidence("amended", true, true).await;
        assert_eq!(b.db.execute("UPDATE awr_team.artifacts a SET content=decode(repeat('21',byte_length::integer),'hex') FROM awr_team.evidence e WHERE e.artifact_id=a.id AND e.id=$1",&[&other]).await.unwrap(),1);
        b.stream(ws).await;
        let prior = scan(&b.cfg).await;
        assert_eq!(prior["goal_closable"], true);
        let opened = b.open(&other, ws).await;
        let vote = if let Ok(id) = &opened {
            label(&b.approve(id, ws).await)
        } else {
            "no-round".into()
        };
        let state: String =
            b.db.query_one(
                "SELECT state FROM awr_team.review_rounds WHERE id=$1",
                &[&round],
            )
            .await
            .unwrap()
            .get(0);
        let p = scan(&b.cfg).await;
        let r = b.complete(&old, ws, "previous-approval").await;
        let n = count(&b.db).await;
        eprintln!(
            "R15 REPLACE workstream={ws} before_closable=true replacement_bytes_mismatch=true open={} vote={vote} old_round={state} {} complete_previous={} receipts={n}",
            label(&opened),
            summary(&p),
            label(&r)
        );
        if state != "approved" || r.is_err() || n != 1 {
            problems.push(ws);
        }
    }
    assert!(
        problems.is_empty(),
        "lost live round for workstream={problems:?}"
    );
}

#[tokio::test]
async fn unapprovable_selected_round_preserves_live_approval() {
    let s = ready().await;
    let f = &s.f;
    let ev=invoke(&f.reads,A,"session-a","supplement","evidence.submit",json!({"artifact_text":integration_fixture::CONTENT,"dirty_tree":false,"input_digest":INPUT,"payload":{"check":"report","passed":true,"output_digest":f.selection.candidate.manifest.entries[0].sha256,"delivery_candidate_digest":f.request.candidate_digest,"note":"Supplementary copy"}})).await.unwrap();
    let prior = scan(&f.config).await;
    assert_eq!(prior["goal_closable"], true);
    let open = invoke(
        &f.reads,
        A,
        "session-a",
        "open-supplement",
        "review.open",
        json!({"evidence_id":ev["evidence_id"]}),
    )
    .await;
    let vote = if let Ok(v) = &open {
        label(&invoke(&f.reads,REVIEWER,"session-reviewer","vote-supplement","review.decide",json!({"round_id":v["round_id"],"decision":"approve","reason":"Supplementary copy agrees with the report."})).await)
    } else {
        "no-round".into()
    };
    let state: String = f
        .admin
        .query_one(
            "SELECT state FROM awr_team.review_rounds WHERE id=$1",
            &[&f.request.review_round_id],
        )
        .await
        .unwrap()
        .get(0);
    let p = scan(&f.config).await;
    let r = s.try_finalize("finalize-original").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 NULL-OPEN commands_only=true before_closable=true replacement_execution=null open={} vote={vote} original_round={state} {} finalize_original={} receipts={n}",
        label(&open),
        summary(&p),
        label(&r)
    );
    assert!(state == "approved" && r.is_ok() && n == 1);
}

#[tokio::test]
async fn governance_drift_blocks_both_and_is_read_only() {
    for ws in [true, false] {
        let (b, e, _round) = Book::audited().await;
        b.stream(ws).await;
        let query = "SELECT json_build_array((SELECT count(*) FROM awr_team.events),(SELECT count(*) FROM awr_team.persons),(SELECT count(*) FROM awr_team.review_decisions),(SELECT count(*) FROM awr_team.completion_receipts))";
        single(&b.db,"UPDATE awr_team.review_rounds SET governance_binding=repeat('b',64) WHERE state='approved'").await;
        let prev: Value = b.db.query_one(query, &[]).await.unwrap().get(0);
        let p = scan(&b.cfg).await;
        assert_eq!(p, scan(&b.cfg).await);
        let after: Value = b.db.query_one(query, &[]).await.unwrap().get(0);
        assert_eq!(prev, after);
        let res = b.complete(&e, ws, "wrong-binding").await;
        assert!(res.is_err() && count(&b.db).await == 0 && p["goal_closable"] == false);
        single(
            &b.db,
            "UPDATE awr_team.review_rounds SET governance_binding=NULL WHERE state='approved'",
        )
        .await;
        let r = b.complete(&e, ws, "restored").await;
        eprintln!(
            "R15 GOVERNANCE workstream={ws} read_only_twice=true counts_unchanged={prev} drift={} restored={} receipts={}",
            label(&res),
            label(&r),
            count(&b.db).await
        );
        assert!(r.is_ok() && count(&b.db).await == 1);
    }
}

#[tokio::test]
async fn release_rollback_and_reissue_use_effective_flag() {
    let b = Book::new(
        "ordinary_confirm",
        vec![CompletionStage::ReleasedOrDelivered],
    )
    .await;
    let store = DeliveryReleaseStore::from_config(b.cfg.clone());
    let mut req = RecordReleaseRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        completion_receipt_id: None,
        target_environment: "archive".into(),
        recipient: None,
        release_version: "jan".into(),
        artifact_digest: digest(),
        delivery_receipt_ref: "fixture://book/jan".into(),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: ReleaseTrustLevel::AdapterObservation,
        automatically_verified: true,
        recorded_by_actor_id: "agent".into(),
        reason: None,
    };
    let old = store.record_release(&req).await.unwrap();
    req.release_version = "feb".into();
    req.delivery_receipt_ref = "fixture://book/feb".into();
    req.post_release_check_status = PostReleaseCheckStatus::Failed;
    let newer = store.record_release(&req).await.unwrap();
    let p = scan(&b.cfg).await;
    assert_eq!(
        p["released_or_delivered"]["current_effective_release_id"],
        newer.release_id
    );
    assert_eq!(p["goal_closable"], false);
    let mut rollback = RecordRollbackRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        rollback_of_release_id: old.release_id,
        restored_release_version: "jan".into(),
        restored_artifact_digest: digest(),
        delivery_receipt_ref: "fixture://book/restore".into(),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: ReleaseTrustLevel::AdapterObservation,
        automatically_verified: true,
        recorded_by_actor_id: "agent".into(),
        reason: "Reissue with the reconciled ledger.".into(),
    };
    assert!(store.record_rollback(&rollback).await.is_err());
    rollback.rollback_of_release_id = newer.release_id;
    let restored = store.record_rollback(&rollback).await.unwrap();
    let q = scan(&b.cfg).await;
    assert_eq!(
        q["released_or_delivered"]["current_effective_release_id"],
        restored.release_id
    );
    assert_eq!(q["released_or_delivered"]["status"], "rolled_back");
    single(&b.db,"UPDATE awr_team.delivery_releases SET is_current_effective=false WHERE is_current_effective").await;
    let empty = scan(&b.cfg).await;
    assert!(empty["released_or_delivered"]["current_effective_release_id"].is_null());
    assert_eq!(empty["goal_closable"], false);
    req.release_version = "mar".into();
    req.delivery_receipt_ref = "fixture://book/mar".into();
    req.post_release_check_status = PostReleaseCheckStatus::Passed;
    let reissue = store.record_release(&req).await.unwrap();
    let r = scan(&b.cfg).await;
    assert_eq!(
        r["released_or_delivered"]["current_effective_release_id"],
        reissue.release_id
    );
    let h = &r["released_or_delivered"]["history"];
    eprintln!(
        "R15 RELEASE immutable_history=true failed={} rollback={} no_effective={} reissue={} history={}",
        p["released_or_delivered"]["status"],
        q["released_or_delivered"]["status"],
        empty["released_or_delivered"]["status"],
        r["released_or_delivered"]["status"],
        h.as_array().unwrap().len()
    );
    assert!(r["goal_closable"] == true && h.as_array().unwrap().len() == 4);
}
#[tokio::test]
async fn event_fallback_preserves_known_epoch_when_newer_duplicate_empty() {
    let mut bad = vec![];
    for ws in [true, false] {
        let b = Book::new("ordinary_confirm", vec![CompletionStage::Verified]).await;
        let id = b.evidence("event based", false, true).await;
        single(&b.db,"UPDATE awr_team.events SET payload_json=jsonb_set(payload_json,'{coordinator_epoch}',to_jsonb('prior'::text)) WHERE event_type='evidence.recorded' AND work_id='a'").await;
        b.stream(ws).await;
        let rejected = b.complete(&id, ws, "prior-event").await;
        assert!(rejected.is_err() && count(&b.db).await == 0);
        single(&b.db,"INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json) SELECT tenant_id,project_id,'dup-blank',project_revision,event_index+50,event_type,actor_id,work_id,jsonb_set(payload_json,'{coordinator_epoch}',to_jsonb(''::text)) FROM awr_team.events WHERE event_type='evidence.recorded' AND work_id='a'").await;
        let p = scan(&b.cfg).await;
        let r = b.complete(&id, ws, "duplicate-event").await;
        let n = count(&b.db).await;
        eprintln!(
            "R15 EVENT workstream={ws} execution=null event_epochs=[prior,empty] original={} {} complete={} receipts={n}",
            label(&rejected),
            summary(&p),
            label(&r)
        );
        if r.is_ok() || n != 0 || p["goal_closable"] == true {
            bad.push(ws);
        }
    }
    assert!(bad.is_empty(), "lost prior epoch for {bad:?}");
}

#[tokio::test]
async fn both_digest_columns_drift_on_intact_negative_and_fresh_rerun() {
    for ws in [false, true] {
        let (b, e, _) = Book::audited().await;
        let failure = b
            .legacy
            .record_evidence(
                TENANT,
                PROJECT,
                "calculator",
                "a",
                &b.hash,
                None,
                &json!({"failed_checks":[{"name":"report"}]}),
                Some(DOC),
                Some(INPUT),
                false,
                None,
            )
            .await
            .unwrap();
        assert_eq!(scan(&b.cfg).await["verified"]["status"], "failed");
        assert_eq!(b.db.execute("UPDATE awr_team.evidence SET output_digest=NULL, execution_result_digest=repeat('3',64) WHERE id=$1",&[&failure.id]).await.unwrap(),1);
        b.stream(ws).await;
        let p = scan(&b.cfg).await;
        let r = b.complete(&e, ws, "columns").await;
        assert!(r.is_err() && p["verified"]["status"] == "failed" && count(&b.db).await == 0);
        b.stream(false).await;
        b.evidence("fresh pass", true, true).await;
        b.stream(ws).await;
        let latest = scan(&b.cfg).await;
        let a = b.complete(&e, ws, "actual-repair").await;
        eprintln!(
            "R15 ATTACH workstream={ws} both_columns_changed=true failed_checks_object=true {} complete={} fresh_rerun={} after={} receipts={}",
            summary(&p),
            label(&r),
            latest["verified"]["status"],
            label(&a),
            count(&b.db).await
        );
        assert!(latest["goal_closable"] == true && a.is_ok());
    }
}

#[tokio::test]
async fn different_work_and_no_execution_artifacts() {
    let b = Book::new("ordinary_confirm", vec![CompletionStage::Implemented]).await;
    let evidence = b.evidence("copied", false, true).await;
    assert_eq!(scan(&b.cfg).await["implemented"]["status"], "satisfied");
    b.db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,scope_id,contract_hash,executor_actor_id,input_digest,result_digest,state,coordinator_epoch,fence) SELECT tenant_id,project_id,'other-book',work_id,scope_id,contract_hash,'calculator',$1,$2,'succeeded','epoch-a',1 FROM awr_team.work_contracts WHERE work_id='c'",&[&INPUT,&digest()]).await.unwrap();
    assert_eq!(
        b.db.execute(
            "UPDATE awr_team.evidence SET execution_id='other-book' WHERE id=$1",
            &[&evidence]
        )
        .await
        .unwrap(),
        1
    );
    let foreign = scan(&b.cfg).await;
    b.evidence("separate independent artifact", false, true)
        .await;
    let clean = scan(&b.cfg).await;
    eprintln!(
        "R15 SCOPE no_execution=satisfied foreign_work={} clean_artifact={}",
        foreign["implemented"]["status"], clean["implemented"]["status"]
    );
    assert!(
        foreign["goal_closable"] == false
            && clean["goal_closable"] == true
            && clean["implemented"]["execution_id"].is_null()
    );
}

#[tokio::test]
async fn neutral_inspection_of_latest_large_number_is_total() {
    let s = ready().await;
    let f = &s.f;
    let id = f.check("large-head", Outcome::Failed).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,provenance,recorded_at_unix_ms}','1e400'::jsonb) WHERE id=$1",&[&id]).await.unwrap(),1);
    let p = scan(&f.config).await;
    let store = DeliverySyncStore::from_config(f.config.clone());
    let result = tokio::spawn(async move { store.inspect(TENANT, PROJECT, A, "a").await }).await;
    let mut q = query("work.snapshot");
    q.work_id = Some("a".into());
    let api = WorkstreamReadStore::from_config(f.config.clone());
    let snap = tokio::spawn(async move { api.query(TENANT, PROJECT, A, q).await }).await;
    eprintln!(
        "R15 INSPECT400 current_failed_head=true verified={} neutral_panic={} snapshot_panic={} receipts={}",
        p["verified"]["status"],
        result.is_err(),
        snap.is_err(),
        count(&f.admin).await
    );
    assert!(result.is_ok() && snap.is_ok() && p["verified"]["status"] == "failed");
}

#[tokio::test]
async fn unsupported_positive_protocol_not_presented_as_current_pass() {
    let s = ready().await;
    let f = &s.f;
    f.check("preceding-failure", Outcome::Failed).await;
    let green = f.check("unsupported-pass", Outcome::Passed).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{protocol_version}','99'::jsonb) WHERE id=$1",&[&green]).await.unwrap(),1);
    let p = scan(&f.config).await;
    let read = f.store.inspect(TENANT, PROJECT, A, "a").await;
    let mut current = false;
    if let Ok(view) = &read {
        let facts = view["data"]["facts"]
            .as_array()
            .or_else(|| view["facts"].as_array())
            .expect("neutral facts");
        current = facts.iter().any(|v| {
            v["fact_id"] == green && v["current"] == true && v["observation"]["outcome"] == "passed"
        });
    }
    let result = s.try_finalize("validate-version").await;
    eprintln!(
        "R15 READ_PROTOCOL invalid_pass_after_red=true neutral={} shown_as_current_pass={current} {} finalize={} receipts={}",
        label(&read),
        summary(&p),
        label(&result),
        count(&f.admin).await
    );
    assert!(!current && p["verified"]["status"] == "failed" && result.is_err());
}

#[tokio::test]
async fn historical_manual_opt_in_is_not_an_active_release_policy() {
    let b = Book::new(
        "ordinary_confirm",
        vec![CompletionStage::ReleasedOrDelivered],
    )
    .await;
    let store = DeliveryReleaseStore::from_config(b.cfg.clone());
    let req = RecordReleaseRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        completion_receipt_id: None,
        target_environment: "archive".into(),
        recipient: None,
        release_version: "quarter".into(),
        artifact_digest: digest(),
        delivery_receipt_ref: "fixture://book/period".into(),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: ReleaseTrustLevel::OperatorRecorded,
        automatically_verified: false,
        recorded_by_actor_id: "agent".into(),
        reason: Some("Statement delivered in person.".into()),
    };
    assert!(matches!(
        store.record_release(&req).await,
        Err(PgError::Forbidden)
    ));
    let mut c: WorkContract = serde_json::from_value(
        b.db.query_one(
            "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0),
    )
    .unwrap();
    c.manual_attestation_policy = Some(awr_team::ManualAttestationPolicy {
        allow_operator_recorded_release: true,
        ..Default::default()
    });
    assert_eq!(b.db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(c),&c.hash().unwrap()]).await.unwrap(),1);
    single(&b.db,"UPDATE awr_team.projects SET active_snapshot_id=NULL WHERE tenant_id='reader-tenant' AND active_snapshot_id IS NOT NULL").await;
    let active:i64=b.db.query_one("SELECT count(*) FROM awr_team.projects p JOIN awr_team.work_contracts c ON c.snapshot_id=p.active_snapshot_id AND c.project_id=p.id AND c.tenant_id=p.tenant_id WHERE c.work_id='a'",&[]).await.unwrap().get(0);
    assert_eq!(active, 0);
    let r = store.record_release(&req).await;
    let n:i64=b.db.query_one("SELECT count(*) FROM awr_team.delivery_releases WHERE is_current_effective AND trust_level='operator_recorded'",&[]).await.unwrap().get(0);
    let p = scan(&b.cfg).await;
    eprintln!(
        "R15 RELEASE_POLICY live_contracts={active} historical_opt_in=true record={} effective_rows={n} released={} closable={}",
        label(&r),
        p["released_or_delivered"]["status"],
        p["goal_closable"]
    );
    assert!(r.is_err() && n == 0 && p["goal_closable"] == false);
}

#[tokio::test]
async fn changed_contract_body_does_not_inherit_an_old_approval() {
    let (b, e, _) = Book::audited().await;
    let mut c: WorkContract = serde_json::from_value(
        b.db.query_one(
            "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0),
    )
    .unwrap();
    assert_eq!(b.hash, c.hash().unwrap());
    c.verification_requirements.push("inventory".into());
    assert_ne!(b.hash, c.hash().unwrap());
    assert_eq!(b.db.execute("UPDATE awr_team.work_contracts SET contract_json=$1 WHERE work_id='a' AND contract_hash=$2",&[&json!(c),&b.hash]).await.unwrap(),1);
    let p = scan(&b.cfg).await;
    let r = b.complete(&e, false, "with-inconsistent-body").await;
    let n = count(&b.db).await;
    eprintln!(
        "R15 CONTRACT_HASH recomputed_differs=true new_required_check=inventory {} legacy_complete={} receipts={n}",
        summary(&p),
        label(&r)
    );
    assert!(r.is_err() && n == 0);
}

#[tokio::test]
async fn superseded_inbox_is_not_a_current_passing_recovery() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("check-failed", Outcome::Failed).await;
    let pass = f.check("check-passed", Outcome::Passed).await;
    assert_eq!(scan(&f.config).await["verified"]["status"], "satisfied");
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox i SET state='superseded' FROM awr_team.delivery_facts f WHERE f.id=$1 AND f.inbox_id=i.id AND i.state='applied'",&[&pass]).await.unwrap(),1);
    let p = scan(&f.config).await;
    let r = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    let n: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "R15 SUPERSEDED failed_then_superseded_pass=true {} prepare={} intents={n}",
        summary(&p),
        label(&r)
    );
    assert!(r.is_err() && p["verified"]["status"] == "failed" && n == 0);
}

#[tokio::test]
async fn stale_and_valid_selected_evidence_after_unrelated_activation() {
    for simulated in [false, true] {
        let s = SourceFixture::new(simulated).await;
        let f = &s.f;
        f.integrate().await;
        f.check("old-failure", Outcome::Failed).await;
        f.check("valid-recovery", Outcome::Passed).await;
        s.publish_successor(Some("c")).await;
        let during = scan(&f.config).await;
        let r = s.try_finalize("after-other").await;
        let after = scan(&f.config).await;
        let n = count(&f.admin).await;
        eprintln!(
            "R15 CONTINUITY simulated={simulated} inflight_merged={} finalize={} post_merged={} post_verified={} receipts={n}",
            during["merged"]["status"],
            label(&r),
            after["merged"]["status"],
            after["verified"]["status"]
        );
        assert!(
            during["merged"]["status"] != "satisfied"
                && r.is_ok()
                && after["verified"]["status"] == "satisfied"
                && after["merged"]["status"] == "satisfied"
                && n == 1
        );
    }
}

#[tokio::test]
async fn one_matching_proof_is_required_at_replay_too() {
    use awr_team::delivery::DeliveryRecord;
    let f = integration_fixture::setup_content_integration().await;
    let req = f.prepared().await;
    let id = req["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let mut records = f.rewritten_records(id);
    let DeliveryRecord::IntegrationContentProof(mut other) = records[1].clone() else {
        unreachable!()
    };
    other.observation_reference = "fixture://different/proof".into();
    records.push(DeliveryRecord::IntegrationContentProof(other));
    let ids = f.ingest_records("proof-reference", records).await;
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("two-proofs", id, &ids[0]),
        )
        .await
        .unwrap();
    let before = scan(&f.config).await;
    assert_eq!(before["merged"]["status"], "satisfied");
    let ctx = prepare(&f.reads, SUPERVISOR, "a").await;
    let sql = "UPDATE awr_team.delivery_facts x SET envelope_json=jsonb_set(x.envelope_json,'{record,data,observation_reference}',y.envelope_json#>'{record,data,observation_reference}') FROM awr_team.delivery_facts y WHERE x.id=$1 AND y.id=$2 AND x.inbox_id=y.inbox_id AND x.envelope_json#>>'{record,data,observation_reference}'='fixture://different/proof' AND x.envelope_json IS DISTINCT FROM y.envelope_json RETURNING x.envelope_json=y.envelope_json";
    let duplicate: bool = f
        .admin
        .query_one(sql, &[&ids[2], &ids[1]])
        .await
        .unwrap()
        .get(0);
    assert!(duplicate);
    let p = scan(&f.config).await;
    let r = finish_at(&f, &ctx, "proof-ambiguity").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 TWIN original_matching=1 now_matching=2 exact_duplicate={duplicate} before={} {} finalize={} receipts={n}",
        before["merged"]["status"],
        summary(&p),
        label(&r)
    );
    assert!(p["merged"]["status"] != "satisfied" && r.is_err() && n == 0);
}

#[tokio::test]
async fn rechecking_unknown_stops_only_until_the_successful_terminal_report() {
    let s = ready().await;
    let f = &s.f;
    operator(f).await;
    let u = review_effects(f, "unsettled-control", false, "succeeded").await;
    let u2 = review_effects(f, "unsettled-control-repeat", false, "succeeded").await;
    let deny = s.try_finalize("protected-control").await;
    let settled = review_effects(f, "resolved-control", true, "succeeded").await;
    let p = scan(&f.config).await;
    let end = s.try_finalize("accepted-control").await;
    let n = count(&f.admin).await;
    eprintln!(
        "R15 RECOVERY_CONTROL commands_only=true outcomes=succeeded/succeeded/succeeded states={}/{}/{} interim={} final_blocked={} {} finalize={} receipts={n}",
        u["state"],
        u2["state"],
        settled["state"],
        label(&deny),
        settled["recovery_blocked"],
        summary(&p),
        label(&end)
    );
    assert!(deny.is_err() && end.is_ok() && n == 1);
}

#[tokio::test]
async fn workstream_checks_contract_body_against_approval_digest() {
    let (b, e, _) = Book::audited().await;
    b.stream(true).await;
    let header = prepare(&b.api, A, "a").await;
    assert_eq!(header["data"]["contract_hash"], b.hash);
    let mut c: WorkContract =
        serde_json::from_value(header["data"]["published_contract"].clone()).unwrap();
    assert_eq!(c.hash().unwrap(), b.hash);
    c.verification_requirements.push("inventory".into());
    assert_ne!(c.hash().unwrap(), b.hash);
    assert_eq!(b.db.execute("UPDATE awr_team.work_contracts SET contract_json=$1 WHERE work_id='a' AND contract_hash=$2",&[&json!(c),&b.hash]).await.unwrap(),1);
    let p = scan(&b.cfg).await;
    let r=b.api.commands().execute(TENANT,PROJECT,A,command(&header,"live-contract-ws","work.complete",json!({"evidence_id":e,"context_complete":true,"session_id":"session-a","expected_session_version":"1"}))).await;
    let n = count(&b.db).await;
    eprintln!(
        "R15 CONTRACT_WS recomputed_differs=true new_required_check=inventory {} workstream_complete={} receipts={n}",
        summary(&p),
        label(&r)
    );
    assert!(r.is_err() && n == 0);
}

#[tokio::test]
async fn current_success_needs_its_applied_observation() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    let pass = f.check("check-only", Outcome::Passed).await;
    assert_eq!(scan(&f.config).await["verified"]["status"], "satisfied");
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox i SET state='superseded' FROM awr_team.delivery_facts f WHERE f.id=$1 AND f.inbox_id=i.id AND i.state='applied'",&[&pass]).await.unwrap(),1);
    let p = scan(&f.config).await;
    let r = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    let n: i64 = f
        .admin
        .query_one(
            "SELECT COUNT(*) FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "R15 SOLE_HEAD only_connector_pass_superseded=true {} prepare={} intents={n}",
        summary(&p),
        label(&r)
    );
    assert!(r.is_err() && n == 0);
}
