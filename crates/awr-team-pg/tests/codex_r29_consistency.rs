//! Round 29. Integration tests, to be installed temporarily beside the supplied fixtures.
//! Every durable operation uses the store. SQL changes model retained history in a
//! loopback test database only. Negative assertions describe the required behavior.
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
use awr_team::SourceActivationPlan;
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{Fixture, INPUT, SUPERVISOR, WORKER};
use serde_json::{Value, json};
use tokio_postgres::{Client, types::ToSql};

fn fresh() -> String {
    format!("r29-{}", awr_core::Id::new())
}
fn s(v: &Value) -> &str {
    v.as_str().expect("string")
}
fn status<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(err) => format!("{err:?}"),
    }
}
type Params<'a> = &'a [&'a (dyn ToSql + Sync)];
async fn change(c: &Client, sql: &str, args: Params<'_>) {
    assert_eq!(c.execute(sql, args).await.unwrap(), 1, "{sql}");
}
async fn val(c: &Client, sql: &str, args: Params<'_>) -> Value {
    c.query_one(sql, args).await.unwrap().get(0)
}

// Compare durable state before and after a refusal or historical read.
async fn footprint(c: &Client) -> Value {
    val(c,r#"SELECT jsonb_build_object(
      'rev',project_revision, 'snapshot',active_snapshot_id,
      'work',(SELECT jsonb_agg(jsonb_build_array(work_id,state,recovery_blocked,work_version) ORDER BY work_id) FROM awr_team.work_runtime),
      'attempts',(SELECT jsonb_agg(jsonb_build_array(id,state,execution_version,result_digest,terminal_reported,cancel_requested,workspace_effects_settled) ORDER BY id) FROM awr_team.executions),
      'resources',(SELECT jsonb_agg(jsonb_build_array(execution_id,state) ORDER BY execution_id,state) FROM awr_team.resource_reservations),
      'receipts',(SELECT jsonb_agg(jsonb_build_array(id,digest) ORDER BY id) FROM awr_team.execution_receipts),
      'complete',(SELECT count(*) FROM awr_team.completion_receipts),
      'deliveries',(SELECT count(*) FROM awr_team.delivery_sync_requests),
      'inspections',(SELECT count(*) FROM awr_team.delivery_inspections),
      'events',(SELECT count(*) FROM awr_team.events),
      'audit',(SELECT count(*) FROM awr_team.ops_audit_records WHERE category='delivery'))
      FROM awr_team.projects WHERE id=$1 AND tenant_id=$2"#,&[&PROJECT,&TENANT]).await
}
async fn receipt(c: &Client, id: &str) -> Value {
    val(
        c,
        "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
        &[&id],
    )
    .await
}
async fn replace_receipt(c: &Client, id: &str, payload: &Value) {
    let digest = awr_team::request_hash(payload).unwrap();
    change(
        c,
        "UPDATE awr_team.execution_receipts SET digest=$2,payload_json=$3 WHERE id=$1",
        &[&id, &digest, payload],
    )
    .await;
}
async fn ledger(c: &Client, run: &str) -> Value {
    val(c,r#"SELECT jsonb_build_object('state',e.state,'ev',e.execution_version,'block',w.recovery_blocked,
      'resources',(SELECT jsonb_agg(state ORDER BY state) FROM awr_team.resource_reservations WHERE execution_id=e.id),
      'history',(SELECT jsonb_agg(jsonb_build_array(receipt_kind,payload_json->'execution_version',payload_json->'effects_settled') ORDER BY created_at,id)
             FROM awr_team.execution_receipts WHERE execution_id=e.id))
      FROM awr_team.executions e JOIN awr_team.work_runtime w USING(tenant_id,project_id,work_id) WHERE w.scope_id='main' AND e.id=$1"#,&[&run]).await
}

async fn command_for(r: &WorkstreamReadStore, op: &str, mut args: Value) -> PgResult<Value> {
    let (actor, session) = if op == "execution.reconcile" {
        (SUPERVISOR, "session-supervisor")
    } else {
        (A, "session-a")
    };
    let ctx = prepare(r, actor, "a").await;
    args["session_id"] = json!(session);
    args["expected_session_version"] = json!("1");
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "execution.reconcile"
    ) {
        args["expected_work_version"] = ctx["data"]["runtime"]["work_version"].clone();
    }
    let cmd = command(&ctx, &fresh(), op, args);
    let result = r.commands().execute(TENANT, PROJECT, actor, cmd).await?;
    Ok(result["receipt"]["data"].clone())
}
fn on(run: &Value, mut args: Value) -> Value {
    args["execution_id"] = run["execution_id"].clone();
    args["expected_execution_version"] = run["execution_version"].clone();
    args
}
fn id(step: &Value) -> &str {
    s(&step["receipt_id"])
}
fn run_id(step: &Value) -> &str {
    s(&step["execution_id"])
}
fn facts(f: &Fixture, stopped: Option<bool>) -> Value {
    let mut v = json!({"input_digest":INPUT,"environment_digest":"c".repeat(64),
        "observed_paths":["src/api/result.json"],"outcome":"succeeded",
        "note":"Compared the generated file with the approved package.",
        "output_digest":f.selection.candidate.manifest.entries[0].sha256});
    if let Some(b) = stopped {
        v["executor_stopped"] = json!(b);
    }
    v
}
fn lease(f: &Fixture) -> Value {
    json!({"claim_id":f.selection.claim_id,"expected_lease_version":f.selection.lease_version,"expected_fence":f.selection.fence})
}
async fn lab() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    x.f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
      UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE client_id='cli-supervisor';
      UPDATE awr_team.project_memberships SET business_roles=NULL,role='admin' WHERE actor_id='supervisor'").await.unwrap();
    x
}
async fn root(f: &Fixture) -> Value {
    val(&f.admin,"SELECT jsonb_build_object('receipt_id',r.id,'execution_id',e.id,'execution_version',e.execution_version::text)
        FROM awr_team.executions e JOIN awr_team.execution_receipts r ON r.execution_id=e.id
        WHERE r.receipt_kind='caller_asserted' AND e.work_id='a'",&[]).await
}
async fn start_system(f: &Fixture) -> Value {
    runner::trust(&f.admin).await;
    let mut p = lease(f);
    p["input_digest"] = json!(INPUT);
    p["declared_scope"] = json!(["src/api"]);
    let e = command_for(&f.reads, "execution.prepare", p).await.unwrap();
    let mut start = on(&e, lease(f));
    start["execution_mode"] = json!("reference_write_v1");
    start["expected_input_digest"] = json!(INPUT);
    let result = command_for(&f.reads, "execution.start", start)
        .await
        .unwrap();
    assert_eq!(result["result_authority"], "trusted_executor");
    assert_eq!(result["execution_version"], "2");
    result
}
async fn operator(
    f: &Fixture,
    run: &Value,
    seen: &Value,
    data: Value,
    clear: bool,
) -> PgResult<Value> {
    command_for(
        &f.reads,
        "execution.reconcile",
        on(
            run,
            json!({"facts":data,
        "reviewed_receipt_id":seen,"clear_recovery_block":clear}),
        ),
    )
    .await
}
async fn review(f: &Fixture, run: &Value, stop: bool) -> Value {
    operator(f, run, &run["receipt_id"], facts(f, Some(stop)), stop)
        .await
        .unwrap()
}
async fn attest(f: &Fixture, run: &Value, seen: Option<&str>, stop: bool) -> PgResult<Value> {
    let mut data = json!({"facts":facts(f,Some(stop))});
    if let Some(r) = seen {
        data["reviewed_receipt_id"] = json!(r);
    }
    command_for(&f.reads, "execution.attest", on(run, data)).await
}
async fn cancel(f: &Fixture, run: &Value) -> Value {
    let mut result = command_for(&f.reads, "execution.cancel", on(run, json!({})))
        .await
        .unwrap();
    assert_eq!(result["stop_confirmed"], false);
    result["receipt_id"] = run["receipt_id"].clone();
    result
}

// Stage a real change to the affected work. Retain the same approved proposal
// across refusals, so a successful control rules out stale unrelated guards.
struct Update(SourceStore, String, SourceActivationPlan);
impl Update {
    async fn staged(x: &SourceFixture) -> Self {
        command_for(&x.f.reads, "claim.release", lease(&x.f))
            .await
            .unwrap();
        let path = x.root.0.join("ledger.yaml");
        let src = std::fs::read_to_string(&path).unwrap();
        let next = src.replace("paths: [src/api]", "paths: [src/api, src/receipts]");
        assert_ne!(src, next);
        std::fs::write(path, next).unwrap();
        let bundle = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let request = IngestRequest {
            tenant_id: TENANT.to_owned(),
            project_id: PROJECT.to_owned(),
            actor_id: "supervisor".to_owned(),
            parser_version: bundle.parser_version,
            files: bundle
                .files
                .into_iter()
                .map(|item| SourceFile {
                    bytes: item.bytes,
                    path: item.path,
                })
                .collect(),
        };
        let service = SourceStore::from_config(x.f.config.clone());
        let (candidate, _) = service.ingest_publish_candidate(request).await.unwrap();
        let digest = candidate.manifest_digest;
        service
            .approve(
                TENANT,
                PROJECT,
                &candidate.proposal_id,
                "integrator",
                &digest,
            )
            .await
            .unwrap();
        Self(
            service,
            candidate.proposal_id,
            SourceActivationPlan {
                parser_version: candidate.parser_version,
                expected_authority_epoch: candidate.base_epoch,
                approved_candidate_digest: digest.clone(),
                candidate_digest: digest,
            },
        )
    }
    async fn activate(&self, c: &Client, label: &str) -> PgResult<()> {
        let b = footprint(c).await;
        let out = self
            .0
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.1, &self.2)
            .await;
        let a = footprint(c).await;
        println!(
            "{label} activation={} revision {} -> {}, snapshot changed={}",
            status(&out),
            b["rev"],
            a["rev"],
            b["snapshot"] != a["snapshot"]
        );
        if out.is_ok() {
            assert_ne!(a["snapshot"], b["snapshot"])
        } else {
            assert_eq!(a, b)
        }
        out.map(|_| ())
    }
    async fn deny_field(&self, c: &Client, target: &Value, key: &str, value: Value) {
        let old = receipt(c, id(target)).await;
        let mut bad = old.clone();
        bad[key] = value;
        assert_ne!(bad, old);
        replace_receipt(c, id(target), &bad).await;
        let out = self
            .activate(
                c,
                &format!("v{} {key}={}", old["execution_version"], bad[key]),
            )
            .await;
        replace_receipt(c, id(target), &old).await;
        assert!(matches!(out, Err(PgError::RecoveryBlocked)));
    }
}
async fn finish(x: &SourceFixture, ok: bool) {
    let c = &x.f.admin;
    let before = footprint(c).await;
    let result = x.try_finalize(&fresh()).await;
    let after = footprint(c).await;
    println!(
        "finalize={} completed {} -> {}, revision {} -> {}",
        status(&result),
        before["complete"],
        after["complete"],
        before["rev"],
        after["rev"]
    );
    if ok {
        assert_eq!(result.unwrap()["receipt"]["data"]["task_complete"], true);
        assert_eq!(after["complete"], 1);
    } else {
        assert!(matches!(result, Err(PgError::EvidenceInvalid)));
        assert_eq!(before, after);
    }
}

#[tokio::test]
async fn ordinary_stop_matrix_and_repeated_confirmations() {
    let x = lab().await;
    let f = &x.f;
    let original = root(f).await;
    let mut run = original.clone();
    let initial = receipt(&f.admin, id(&run)).await;
    for stop in [Some(false), None, Some(true), Some(false), Some(true)] {
        let before = footprint(&f.admin).await;
        let mut invalid = facts(f, stop);
        invalid["executor_stopped"] = json!("true");
        let invalid = operator(f, &run, &run["receipt_id"], invalid, true).await;
        assert!(invalid.is_err());
        assert_eq!(footprint(&f.admin).await, before);
        run = operator(f, &run, &run["receipt_id"], facts(f, stop), true)
            .await
            .unwrap();
        let pending = stop == Some(false);
        let actual = ledger(&f.admin, run_id(&run)).await;
        println!(
            "operator stop={stop:?} invalid={} stored={actual}",
            status(&invalid)
        );
        assert_eq!(run["effects_settled"], !pending);
        assert_eq!(actual["block"], pending);
        assert_eq!(
            actual["state"],
            if pending { "unknown" } else { "succeeded" }
        );
        assert_eq!(run["work_completed"], false);
        let saved = receipt(&f.admin, id(&run)).await;
        assert_eq!(
            saved.get("executor_stopped").map(|v| v.as_bool().unwrap()),
            stop
        );
    }
    assert_eq!(initial, receipt(&f.admin, id(&original)).await);
    f.integrate().await;
    finish(&x, true).await;
}

#[tokio::test]
async fn controlled_stop_matrix_inspection_and_reservations() {
    for stop in [Some(false), None, Some(true)] {
        let (_guard, c, _, r) = setup().await;
        runner::trust(&c).await;
        let req = runner::request(&r, runner::writes()).await;
        let input = req.plan.digest().unwrap();
        let admitted = r
            .commands()
            .execute(TENANT, PROJECT, A, req.command)
            .await
            .unwrap();
        let run = &admitted["receipt"]["data"];
        let report = command_for(
            &r,
            "execution.report",
            on(
                run,
                json!({
            "outcome":"unknown","note":"Waiting for the output writer to close.",
            "observed_paths":["src/api/result.txt"]}),
            ),
        )
        .await
        .unwrap();
        let mut inspect = query("execution.inspect");
        inspect.work_id = Some("a".into());
        inspect.execution_id = Some(run_id(&report).to_owned());
        let preview = r.query(TENANT, PROJECT, A, inspect).await.unwrap();
        assert_eq!(preview["data"]["controlled_confirmation_available"], true);
        let mut data = json!({"input_digest":input,"environment_digest":"d".repeat(64),
           "outcome":"succeeded","output_digest":"e".repeat(64),"observed_paths":["src/api/result.txt"],
           "note":"Checked output writer and workspace."});
        if let Some(b) = stop {
            data["executor_stopped"] = json!(b);
        }
        let before = ledger(&c, run_id(&report)).await;
        let args = on(
            &report,
            json!({"facts":data,"reviewed_receipt_id":id(&report)}),
        );
        let result = command_for(&r, "execution.attest", args).await.unwrap();
        let after = ledger(&c, run_id(&report)).await;
        println!(
            "controlled stop={stop:?} before={before} after={after}, cleared={}",
            result["controlled_recovery_cleared"]
        );
        assert_eq!(result["effects_settled"], stop != Some(false));
        assert_eq!(result["controlled_recovery_cleared"], stop == Some(true));
        assert_eq!(after["block"], stop != Some(true));
        if stop == Some(false) {
            assert_eq!(after["resources"], before["resources"]);
            assert_eq!(result["resources_released"], 0);
            assert_eq!(after["state"], "unknown");
        } else {
            assert_eq!(after["state"], "succeeded");
        }
    }
}

#[tokio::test]
async fn ordinary_attestation_and_reconciliation_hold_live_resources_until_stopped() {
    let x = lab().await;
    let f = &x.f;
    let run = start_system(f).await;
    let snapshot = |v: &Value| {
        v["resources"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or_default()
    };
    let base = ledger(&f.admin, run_id(&run)).await;
    let step = attest(f, &run, None, false).await.unwrap();
    let blocked = ledger(&f.admin, run_id(&run)).await;
    let again = operator(f, &step, &step["receipt_id"], facts(f, Some(false)), true)
        .await
        .unwrap();
    let blocked_again = ledger(&f.admin, run_id(&run)).await;
    let t = command_for(
        &f.reads,
        "execution.attest",
        on(&again, json!({"facts":facts(f,None)})),
    )
    .await
    .unwrap();
    let done = review(f, &t, true).await;
    let closed = ledger(&f.admin, run_id(&run)).await;
    println!("live stop controls {base} -> {blocked} -> {blocked_again} -> {closed}");
    assert_eq!(step["resources_released"], 0);
    assert_eq!(again["resources_released"], 0);
    assert_eq!(blocked["resources"], blocked_again["resources"]);
    assert_eq!(snapshot(&base), snapshot(&closed));
    assert_eq!(base["resources"], json!(["reserved"]));
    assert_eq!(blocked["resources"], json!(["unknown"]));
    assert_eq!(closed["resources"], json!(["released"]));
    assert_eq!(blocked_again["block"], true);
    assert_eq!(t["state"], "succeeded");
    assert_eq!(t["recovery_blocked"], true);
    assert_eq!(t["controlled_recovery_cleared"], false);
    assert_eq!(done["recovery_blocked"], false);
    Update::staged(&x)
        .await
        .activate(&f.admin, "omitted ordinary stop")
        .await
        .unwrap();
}

#[tokio::test]
async fn local_historical_reference_is_not_the_predecessor() {
    let x = lab().await;
    let f = &x.f;
    let foreign = root(f).await;
    let begin = start_system(f).await;
    let first = review(f, &begin, false).await;
    let second = attest(f, &first, None, false).await.unwrap();
    let c = &f.admin;
    let base = footprint(c).await;
    for other in [id(&foreign), "no-receipt-here"] {
        let r = attest(f, &second, Some(other), false).await;
        println!("unrelated reference -> {}", status(&r));
        assert!(matches!(r, Err(PgError::PreconditionsChanged)));
        assert_eq!(footprint(c).await, base);
    }
    let stale = operator(f, &second, &first["receipt_id"], facts(f, Some(true)), true).await;
    assert!(matches!(stale, Err(PgError::PreconditionsChanged)));
    assert_eq!(footprint(c).await, base);
    let old = receipt(c, id(&first)).await;
    for v in [json!("1"), json!("02"), json!("4"), json!("9"), Value::Null] {
        let mut bad = old.clone();
        bad["execution_version"] = v;
        replace_receipt(c, id(&first), &bad).await;
        let before = footprint(c).await;
        let check = attest(f, &second, Some(id(&first)), false).await;
        println!(
            "attest reviewed version {} -> {}",
            bad["execution_version"],
            status(&check)
        );
        assert!(matches!(check, Err(PgError::PreconditionsChanged)));
        assert_eq!(footprint(c).await, before);
    }
    replace_receipt(c, id(&first), &old).await;
    let third = attest(f, &second, Some(id(&first)), false).await.unwrap();
    let p = receipt(c, id(&third)).await;
    assert_eq!(p["previous_receipt_id"], id(&second));
    assert_eq!(p["reviewed_receipt_id"], id(&first));
    let gap = cancel(f, &third).await;
    let last = review(f, &gap, true).await;
    assert_eq!(last["recovery_blocked"], false);
    let update = Update::staged(&x).await;
    update
        .deny_field(c, &last, "reviewed_receipt_id", json!(id(&second)))
        .await;
    update
        .deny_field(c, &third, "previous_receipt_id", json!(id(&first)))
        .await;
    update
        .deny_field(c, &third, "reviewed_receipt_id", json!(id(&foreign)))
        .await;
    update
        .deny_field(c, &third, "reviewed_receipt_id", json!(id(&last)))
        .await;
    update
        .deny_field(c, &second, "previous_receipt_id", json!(id(&third)))
        .await;
    update
        .deny_field(c, &first, "execution_version", json!("1"))
        .await;
    update
        .activate(c, "one real cancel, intact dual links")
        .await
        .unwrap();
}

#[tokio::test]
async fn every_settled_row_binds_both_recovery_commands() {
    let x = lab().await;
    let f = &x.f;
    let run = start_system(f).await;
    let one = attest(f, &run, None, true).await.unwrap();
    let two = review(f, &one, true).await;
    let three = review(f, &two, true).await;
    let open = review(f, &three, false).await;
    let c = &f.admin;
    for target in [&one, &two, &three] {
        let pristine = receipt(c, id(target)).await;
        for (k, w) in [
            ("outcome", json!("cancelled")),
            ("output_digest", json!("3".repeat(64))),
            ("environment_digest", json!("4".repeat(64))),
            ("observed_paths", json!(["src/api/elsewhere"])),
        ] {
            let mut changed = pristine.clone();
            changed[k] = w;
            replace_receipt(c, id(target), &changed).await;
            let b = footprint(c).await;
            let a = attest(f, &open, Some(id(&open)), true).await;
            let r = operator(f, &open, &open["receipt_id"], facts(f, Some(true)), true).await;
            let mut unknown = facts(f, Some(false));
            unknown["outcome"] = json!("unknown");
            let u = operator(f, &open, &open["receipt_id"], unknown, false).await;
            println!(
                "settled v{} {k}, attest={} reconcile={} unknown={}",
                pristine["execution_version"],
                status(&a),
                status(&r),
                status(&u)
            );
            for answer in [a, r, u] {
                assert!(matches!(answer, Err(PgError::PreconditionsChanged)));
            }
            assert_eq!(b, footprint(c).await);
        }
        replace_receipt(c, id(target), &pristine).await;
    }
    let done = review(f, &open, true).await;
    assert_eq!(done["recovery_blocked"], false);
    let update = Update::staged(&x).await;
    update.deny_field(c, &two, "outcome", json!("failed")).await;
    update
        .activate(c, "all prior settlements agree")
        .await
        .unwrap();
}

// Damage the *current* unsettled receipt after a real stopped=false report.
// If clearance succeeds, follow it through the business consumer, then undo
// only the damage and repeat the very same consumer check.
async fn clearance_probe(field: &str, value: Value, completion: bool) {
    let x = lab().await;
    let f = &x.f;
    let c = &f.admin;
    if completion {
        f.integrate().await;
    }
    let first = root(f).await;
    let pending = review(f, &first, false).await;
    let old = receipt(c, id(&pending)).await;
    let mut damaged = old.clone();
    damaged[field] = value;
    assert_ne!(old, damaged);
    replace_receipt(c, id(&pending), &damaged).await;
    let before = footprint(c).await;
    let snapshot = ledger(c, run_id(&first)).await;
    let attempt = operator(
        f,
        &pending,
        &pending["receipt_id"],
        facts(f, Some(true)),
        true,
    )
    .await;
    let actual = ledger(c, run_id(&first)).await;
    println!(
        "retained {field}={} before={snapshot} reconcile={} after={actual}",
        damaged[field],
        status(&attempt)
    );
    if attempt.is_err() {
        assert_eq!(before, footprint(c).await);
        replace_receipt(c, id(&pending), &old).await;
        let control = review(f, &pending, true).await;
        assert_eq!(control["recovery_blocked"], false);
        return;
    }
    let closed = attempt.unwrap();
    assert_eq!(closed["effects_settled"], true);
    assert_eq!(closed["recovery_blocked"], false);
    assert_eq!(actual["block"], false);
    if completion {
        finish(&x, false).await;
        replace_receipt(c, id(&pending), &old).await;
        finish(&x, true).await;
    } else {
        let up = Update::staged(&x).await;
        assert!(matches!(
            up.activate(c, "after reported clearance").await,
            Err(PgError::RecoveryBlocked)
        ));
        replace_receipt(c, id(&pending), &old).await;
        up.activate(c, "same clearance, repaired predecessor")
            .await
            .unwrap();
    }
    panic!("operator cleared work using an invalid {field} on the reviewed receipt");
}
#[tokio::test]
async fn lowered_version_that_changes_the_latest_id_is_rejected() {
    clearance_probe("execution_version", json!("1"), false).await;
}
#[tokio::test]
async fn reconcile_must_not_clear_over_a_missing_review_edge() {
    clearance_probe("reviewed_receipt_id", json!("missing-review"), false).await;
}
#[tokio::test]
async fn cleared_history_must_be_usable_at_completion() {
    clearance_probe("previous_receipt_id", json!("not-an-operator-link"), true).await;
}

#[tokio::test]
async fn attest_must_check_the_json_type_of_the_reviewed_version() {
    let x = lab().await;
    let f = &x.f;
    let c = &f.admin;
    let start = start_system(f).await;
    let first = review(f, &start, false).await;
    let old = receipt(c, id(&first)).await;
    assert_eq!(old["execution_version"], "2");
    let mut numeric = old.clone();
    numeric["execution_version"] = json!(2);
    replace_receipt(c, id(&first), &numeric).await;
    let before = footprint(c).await;
    let submitted = attest(f, &first, Some(id(&first)), true).await;
    println!(
        "review of JSON number 2 -> {} {}",
        status(&submitted),
        ledger(c, run_id(&start)).await
    );
    if submitted.is_err() {
        assert_eq!(before, footprint(c).await);
        replace_receipt(c, id(&first), &old).await;
        attest(f, &first, Some(id(&first)), true).await.unwrap();
        return;
    }
    let cleared = review(f, &submitted.unwrap(), true).await;
    println!("after operator review {}", ledger(c, run_id(&start)).await);
    assert_eq!(cleared["recovery_blocked"], false);
    let up = Update::staged(&x).await;
    assert!(matches!(
        up.activate(c, "reviewed JSON number").await,
        Err(PgError::RecoveryBlocked)
    ));
    replace_receipt(c, id(&first), &old).await;
    up.activate(c, "reviewed canonical string").await.unwrap();
    panic!("attestation admitted a numeric execution_version which activation cannot consume");
}

#[tokio::test]
async fn direct_and_reconciled_completion_check_both_edges_and_versions() {
    for reviewed in [false, true] {
        let x = lab().await;
        let f = &x.f;
        let c = &f.admin;
        let first = root(f).await;
        let mut rows = vec![first.clone()];
        if reviewed {
            let a = review(f, &first, false).await;
            let b = review(f, &a, true).await;
            rows.extend([a, b]);
        }
        f.integrate().await;
        for row in &rows {
            let old = receipt(c, id(row)).await;
            for (k, w) in [
                ("previous_receipt_id", json!(id(&first))),
                ("reviewed_receipt_id", json!(id(row))),
                ("execution_version", json!("1")),
            ] {
                let mut v = old.clone();
                v[k] = w;
                assert_ne!(v, old);
                println!(
                    "completion reviewed={reviewed} v{} {k}",
                    old["execution_version"]
                );
                replace_receipt(c, id(row), &v).await;
                finish(&x, false).await;
            }
            replace_receipt(c, id(row), &old).await;
        }
        finish(&x, true).await;
    }
}

#[tokio::test]
async fn activation_and_completion_reject_a_gap_after_a_settled_ancestor() {
    for completion in [true, false] {
        let x = lab().await;
        let f = &x.f;
        let c = &f.admin;
        let primary = root(f).await;
        let a = review(f, &primary, false).await;
        let b = review(f, &a, false).await;
        let tip = review(f, &b, true).await;
        if completion {
            f.integrate().await;
        }
        let update = if completion {
            None
        } else {
            Some(Update::staged(&x).await)
        };
        let old = receipt(c, id(&tip)).await;
        let mut bad = old.clone();
        bad["execution_version"] = tip["execution_version"].clone();
        let sql = "UPDATE awr_team.executions SET execution_version=execution_version+$1,cancel_requested=$2 WHERE id=$3";
        change(c, sql, &[&1_i64, &true, &run_id(&tip)]).await;
        replace_receipt(c, id(&tip), &bad).await;
        if let Some(u) = &update {
            assert!(matches!(
                u.activate(c, "gap after settlement").await,
                Err(PgError::RecoveryBlocked)
            ));
        } else {
            finish(&x, false).await;
        }
        change(c, sql, &[&-1_i64, &false, &run_id(&tip)]).await;
        replace_receipt(c, id(&tip), &old).await;
        if let Some(u) = &update {
            u.activate(c, "restored contiguous versions").await.unwrap();
        } else {
            finish(&x, true).await;
        }
    }
}

#[tokio::test]
async fn legacy_break_with_a_valid_cross_segment_review() {
    let x = lab().await;
    let f = &x.f;
    let c = &f.admin;
    let run = start_system(f).await;
    let a = review(f, &run, false).await;
    let b = attest(f, &a, Some(id(&a)), false).await.unwrap();
    let after_cancel = cancel(f, &b).await;
    let d = review(f, &after_cancel, false).await;
    let e = attest(f, &d, None, false).await.unwrap();
    let legacy = attest(f, &e, None, false).await.unwrap();
    let top = attest(f, &legacy, Some(id(&b)), true).await.unwrap();
    let end = review(f, &top, true).await;
    assert_eq!(end["recovery_blocked"], false);
    let mut cut = receipt(c, id(&legacy)).await;
    assert_eq!(
        cut.as_object_mut().unwrap().remove("previous_receipt_id"),
        Some(json!(id(&e)))
    );
    replace_receipt(c, id(&legacy), &cut).await;
    let up = Update::staged(&x).await;
    for (target, k, w) in [
        (&a, "execution_version", json!("1")),
        (&a, "reviewed_receipt_id", json!(id(&b))),
        (&b, "execution_version", json!("2")),
        (&b, "reviewed_receipt_id", json!(id(&b))),
        (&b, "reviewed_receipt_id", json!(id(&top))),
        (&b, "previous_receipt_id", json!(id(&d))),
        (&d, "previous_receipt_id", json!(id(&b))),
        (&d, "reviewed_receipt_id", Value::Null),
        (&d, "reviewed_receipt_id", json!(id(&a))),
        (&e, "previous_receipt_id", json!(id(&b))),
        (&e, "reviewed_receipt_id", json!("missing")),
        (&e, "previous_receipt_id", json!(id(&e))),
        (&top, "reviewed_receipt_id", json!(id(&end))),
        (&top, "previous_receipt_id", json!(id(&d))),
    ] {
        up.deny_field(c, target, k, w).await;
    }
    up.activate(c, "valid earlier review across one legacy break")
        .await
        .unwrap();
}

// When a trusted receipt has no separate predecessor, its only review link
// serves as its predecessor on the connected walk. Check the same stored edge
// on the other side of a legacy break, with and without a real cancellation.
async fn lone_trusted_link(disconnected: bool, with_cancel: bool) {
    let x = lab().await;
    let f = &x.f;
    let c = &f.admin;
    let begin = start_system(f).await;
    let a = review(f, &begin, false).await;
    let b = attest(f, &a, None, false).await.unwrap();
    let current = if with_cancel {
        cancel(f, &b).await
    } else {
        b.clone()
    };
    let d = attest(f, &current, Some(id(&b)), false).await.unwrap();
    let top = attest(f, &d, None, true).await.unwrap();
    let end = review(f, &top, true).await;
    assert_eq!(end["recovery_blocked"], false);
    let mut last = receipt(c, id(&top)).await;
    if disconnected {
        assert_eq!(
            last.as_object_mut().unwrap().remove("previous_receipt_id"),
            Some(json!(id(&d)))
        );
        replace_receipt(c, id(&top), &last).await;
    }
    let old = receipt(c, id(&d)).await;
    assert!(old["previous_receipt_id"].is_null());
    assert_eq!(old["reviewed_receipt_id"], id(&b));
    let mut bad = old.clone();
    bad["reviewed_receipt_id"] = json!(id(&a));
    replace_receipt(c, id(&d), &bad).await;
    let up = Update::staged(&x).await;
    println!(
        "legacy break={disconnected} cancel={with_cancel} history={} sole link v{} skips v3",
        ledger(c, run_id(&begin)).await,
        bad["execution_version"]
    );
    let result = up
        .activate(c, "trusted sole link skips retained receipt")
        .await;
    if matches!(result, Err(PgError::RecoveryBlocked)) {
        replace_receipt(c, id(&d), &old).await;
        up.activate(c, "restored nearest receipt").await.unwrap();
    }
    assert!(
        matches!(result, Err(PgError::RecoveryBlocked)),
        "trusted sole link skipped an actual receipt"
    );
}
#[tokio::test]
async fn connected_sole_review_cannot_jump_a_receipt() {
    for cancel in [false, true] {
        lone_trusted_link(false, cancel).await;
    }
}
#[tokio::test]
async fn unvisited_sole_review_cannot_jump_a_receipt() {
    lone_trusted_link(true, false).await;
}
#[tokio::test]
async fn unvisited_sole_review_cannot_jump_a_receipt_after_cancel() {
    lone_trusted_link(true, true).await;
}

// Delivery checks. Separate the stored at-commit object from the optional
// current inspection lease that the write API adds on a replay.
async fn outcome(f: &Fixture, principal: &str, key: &str) -> PgResult<Value> {
    let mut q = query("delivery.neutral.outcome");
    q.request_id = Some(key.to_owned());
    q.work_id = Some("a".to_owned());
    let v = f.reads.query(TENANT, PROJECT, principal, q).await?;
    assert_eq!(v["data"]["execution_authorized"], false);
    Ok(v["data"].clone())
}
async fn stored(c: &Client, key: &str) -> Value {
    val(
        c,
        "SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id=$1",
        &[&key],
    )
    .await
}
async fn save(c: &Client, key: &str, v: &Value) {
    change(
        c,
        "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1",
        &[&key, v],
    )
    .await
}
async fn audit(c: &Client, key: &str) -> Value {
    val(c,"SELECT to_jsonb(o) FROM awr_team.ops_audit_records o WHERE category='delivery' AND request_id=$1",&[&key]).await
}
async fn save_audit(c: &Client, key: &str, summary: &Value) {
    change(c,"UPDATE awr_team.ops_audit_records SET summary_json=$2 WHERE category='delivery' AND request_id=$1",&[&key,summary]).await
}
async fn event(c: &Client, v: &Value, body: &Value) {
    change(
        c,
        "UPDATE awr_team.events SET payload_json=$1 WHERE project_revision=$2 AND event_index=0",
        &[body, &rev(v)],
    )
    .await
}
fn rev(v: &Value) -> i64 {
    s(&v["committed_project_revision"]).parse().unwrap()
}
fn assert_replay(original: &Value, outcome: Value, mut replay: Value) {
    assert_eq!(outcome["outcome"], "committed");
    assert_eq!(&outcome["receipt"], original);
    assert_eq!(replay["replayed"], true);
    replay.as_object_mut().unwrap().remove("inspection_lease");
    replay["replayed"] = json!(false);
    assert_eq!(&replay, original);
}
fn both_denied(a: &PgResult<Value>, b: &PgResult<Value>) -> bool {
    matches!(a, Err(PgError::SourceDivergence)) && matches!(b, Err(PgError::SourceDivergence))
}
fn ticket(f: &Fixture, key: &str, seconds: i32) -> ReserveDeliveryInspection {
    ReserveDeliveryInspection {
        request_id: key.into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: seconds,
    }
}
async fn reserve(f: &Fixture, t: &ReserveDeliveryInspection) -> PgResult<Value> {
    f.store
        .reserve_inspection(TENANT, PROJECT, WORKER, t.clone())
        .await
}
async fn pair(
    f: &Fixture,
    t: &ReserveDeliveryInspection,
    label: &str,
) -> (PgResult<Value>, PgResult<Value>) {
    let before = footprint(&f.admin).await;
    let a = outcome(f, WORKER, &t.request_id).await;
    let b = reserve(f, t).await;
    println!(
        "{label} key={} outcome={} replay={} read gen={:?} replay gen={:?}",
        t.request_id,
        status(&a),
        status(&b),
        a.as_ref().ok().map(|v| &v["receipt"]["data"]["generation"]),
        b.as_ref().ok().map(|v| &v["data"]["generation"])
    );
    assert_eq!(footprint(&f.admin).await, before);
    (a, b)
}
async fn intact(f: &Fixture, t: &ReserveDeliveryInspection, v: &Value) {
    let (a, b) = pair(f, t, "intact").await;
    assert_replay(v, a.unwrap(), b.unwrap());
}
async fn select_pair(f: &Fixture, label: &str) -> (PgResult<Value>, PgResult<Value>) {
    let before = footprint(&f.admin).await;
    let a = outcome(f, A, &f.selection.request_id).await;
    let b = f
        .store
        .select_candidate(TENANT, PROJECT, A, f.selection.clone())
        .await;
    println!(
        "{label} selection outcome={} replay={}",
        status(&a),
        status(&b)
    );
    assert_eq!(footprint(&f.admin).await, before);
    (a, b)
}

#[tokio::test]
async fn old_writer_delivery_audit_survives_reader_upgrade() {
    // The supplied patch's preimage wrote the same data digest and data-only
    // summary. Preserve every other column and both the request and event.
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let key = &f.selection.request_id;
    let v = stored(c, key).await;
    let old = audit(c, key).await;
    let mut prior = old["summary_json"].clone();
    assert_eq!(
        prior
            .as_object_mut()
            .unwrap()
            .remove("committed_project_revision"),
        Some(v["committed_project_revision"].clone())
    );
    assert_eq!(prior, v["data"]);
    let (a, b) = select_pair(f, "new writer").await;
    assert_replay(&v, a.unwrap(), b.unwrap());
    save_audit(c, key, &prior).await;
    assert_eq!(audit(c, key).await["digest"], old["digest"]);
    let (read, replay) = select_pair(f, "pre-patch summary with original digest").await;
    save_audit(c, key, &old["summary_json"]).await;
    let (a, b) = select_pair(f, "restored").await;
    assert_replay(&v, a.unwrap(), b.unwrap());
    assert_replay(
        &v,
        read.expect("unexpired old-format receipt must remain readable"),
        replay.unwrap(),
    );
}

#[tokio::test]
async fn neutral_and_workstream_request_namespaces_do_not_poison_each_other() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let key = &f.request.request_id;
    f.integrate().await;
    let original = stored(&f.admin, key).await;
    let read = || outcome(f, SUPERVISOR, key);
    let retry = || {
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
    };
    assert_replay(&original, read().await.unwrap(), retry().await.unwrap());
    // No SQL writes. Two normal API operations share one client retry key.
    let completion = x.try_finalize(key).await;
    let rows=val(&f.admin,"SELECT jsonb_agg(action ORDER BY action) FROM awr_team.ops_audit_records
        WHERE category='delivery' AND request_id=$1 AND actor_id='supervisor' AND client_id='cli-supervisor'",&[key]).await;
    assert_eq!(stored(&f.admin, key).await, original);
    let a = read().await;
    let b = retry().await;
    println!(
        "key={key} finalize={} audit actions={rows}, historical outcome={} exact retry={}",
        status(&completion),
        status(&a),
        status(&b)
    );
    if completion.is_ok() {
        assert_eq!(
            completion.unwrap()["receipt"]["data"]["task_complete"],
            true
        );
    } else {
        assert!(matches!(completion, Err(PgError::IdempotencyConflict)));
    }
    assert_replay(
        &original,
        a.expect("finalization cannot invalidate a committed neutral receipt"),
        b.unwrap(),
    );
}

#[tokio::test]
async fn distinct_workstream_key_preserves_neutral_history() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    f.integrate().await;
    let key = &f.request.request_id;
    let original = stored(&f.admin, key).await;
    finish(&x, true).await;
    let a = outcome(f, SUPERVISOR, key).await;
    let b = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    println!(
        "independent retry keys: after completion outcome={} replay={}",
        status(&a),
        status(&b)
    );
    assert_replay(&original, a.unwrap(), b.unwrap());
}

#[tokio::test]
async fn missing_unexpired_journal_must_not_reserve_twice() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let key = "inspection:lost:29";
    let t = ticket(&f, key, 218);
    let first = reserve(&f, &t).await.unwrap();
    let original = stored(c, key).await;
    intact(&f, &t, &original).await;
    let saved_audit = audit(c, key).await;
    assert_eq!(
        saved_audit["summary_json"]["committed_project_revision"],
        original["committed_project_revision"]
    );
    change(c,"DELETE FROM awr_team.delivery_sync_requests WHERE request_id=$1 AND expires_at>clock_timestamp()",&[&key]).await;
    let missing = outcome(&f, WORKER, key).await;
    let before = footprint(c).await;
    let retry = reserve(&f, &t).await;
    let after = footprint(c).await;
    let now = outcome(&f, WORKER, key).await;
    let audits = val(
        c,
        "SELECT jsonb_agg(summary_json->'committed_project_revision' ORDER BY created_at)
           FROM awr_team.ops_audit_records WHERE request_id=$1 AND category='delivery'",
        &[&key],
    )
    .await;
    println!(
        "first gen={}, outcome without journal={:?}, retry={} replayed={:?} gen={:?} inspections {} -> {}, rev {} -> {}, audit revisions={audits}, outcome after retry={}",
        first["data"]["generation"],
        missing.as_ref().ok().map(|r| &r["outcome"]),
        status(&retry),
        retry.as_ref().ok().map(|v| &v["replayed"]),
        retry.as_ref().ok().map(|v| &v["data"]["generation"]),
        before["inspections"],
        after["inspections"],
        before["rev"],
        after["rev"],
        status(&now)
    );
    if let Ok(r) = &retry {
        assert_ne!(r["data"]["inspection_id"], first["data"]["inspection_id"]);
    }
    assert_eq!(
        before["inspections"], after["inspections"],
        "retry of one committed key created a second reservation"
    );
    assert_eq!(before["rev"], after["rev"]);
}

#[tokio::test]
async fn duplicate_revisions_swapped_missing_and_reassigned_audits_are_refused() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let a = ticket(&f, "batch:a:1", 91);
    let b = ticket(&f, "batch:b:2", 193);
    reserve(&f, &a).await.unwrap();
    reserve(&f, &b).await.unwrap();
    let ak = &a.request_id;
    let bk = &b.request_id;
    let one = stored(c, ak).await;
    let two = stored(c, bk).await;
    assert_ne!(rev(&one), rev(&two));
    let au = audit(c, ak).await;
    let bu = audit(c, bk).await;
    intact(&f, &a, &one).await;
    intact(&f, &b, &two).await;
    let mut same = one.clone();
    same["request_id"] = json!(bk);
    save(c, bk, &same).await;
    for t in [&a, &b] {
        let (read, retry) = pair(&f, t, "one revision claimed twice").await;
        assert!(both_denied(&read, &retry));
    }
    save(c, bk, &two).await;
    let swap = "UPDATE awr_team.ops_audit_records SET request_id=CASE request_id WHEN $1 THEN $2 ELSE $1 END WHERE request_id IN ($1,$2)";
    assert_eq!(c.execute(swap, &[ak, bk]).await.unwrap(), 2);
    for t in [&a, &b] {
        let (read, retry) = pair(&f, t, "audit keys exchanged").await;
        assert!(both_denied(&read, &retry));
    }
    assert_eq!(c.execute(swap, &[ak, bk]).await.unwrap(), 2);
    change(
        c,
        "UPDATE awr_team.ops_audit_records SET request_id=$1 WHERE request_id=$2",
        &[ak, bk],
    )
    .await;
    for t in [&a, &b] {
        let (read, retry) = pair(&f, t, "two audits on A and none on B").await;
        assert!(both_denied(&read, &retry));
    }
    change(
        c,
        "UPDATE awr_team.ops_audit_records SET request_id=$1 WHERE id=$2",
        &[bk, &s(&bu["id"])],
    )
    .await;
    let mut bad = au["summary_json"].clone();
    for v in [
        json!(rev(&one)),
        json!(format!("0{}", rev(&one))),
        json!("0"),
        Value::Null,
    ] {
        bad["committed_project_revision"] = v;
        save_audit(c, ak, &bad).await;
        let (r, p) = pair(&f, &a, "noncanonical audit revision").await;
        assert!(both_denied(&r, &p));
    }
    save_audit(c, ak, &au["summary_json"]).await;
    change(
        c,
        "DELETE FROM awr_team.ops_audit_records WHERE request_id=$1",
        &[ak],
    )
    .await;
    let (read, retry) = pair(&f, &a, "deleted audit").await;
    assert!(both_denied(&read, &retry));
    change(c,"INSERT INTO awr_team.ops_audit_records SELECT (jsonb_populate_record(NULL::awr_team.ops_audit_records,$1)).*",&[&au]).await;
    intact(&f, &a, &one).await;
    intact(&f, &b, &two).await;
}

#[tokio::test]
async fn swapped_reservations_cannot_override_the_audit_payload() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let a = ticket(&f, "reservation:short", 35);
    let b = ticket(&f, "reservation:long", 280);
    reserve(&f, &a).await.unwrap();
    reserve(&f, &b).await.unwrap();
    let ka = &a.request_id;
    let kb = &b.request_id;
    let one = stored(c, ka).await;
    let two = stored(c, kb).await;
    let aa = audit(c, ka).await;
    let ab = audit(c, kb).await;
    assert_ne!(one["data"]["inspection_id"], two["data"]["inspection_id"]);
    assert_ne!(aa["digest"], ab["digest"]);
    let mut crossed_a = two.clone();
    let mut crossed_b = one.clone();
    crossed_a["request_id"] = json!(ka);
    crossed_b["request_id"] = json!(kb);
    save(c, ka, &crossed_a).await;
    save(c, kb, &crossed_b).await;
    let (a1, a2) = pair(&f, &a, "crossed results, intact audits").await;
    assert!(both_denied(&a1, &a2));
    // Reassign the revision pointers, but keep both audited identities,
    // original data digests, request hashes and event rows unchanged.
    let mut sa = aa["summary_json"].clone();
    let mut sb = ab["summary_json"].clone();
    sa["committed_project_revision"] = two["committed_project_revision"].clone();
    sb["committed_project_revision"] = one["committed_project_revision"].clone();
    save_audit(c, ka, &sa).await;
    save_audit(c, kb, &sb).await;
    let (ra, pa) = pair(&f, &a, "crossed pointers").await;
    let (rb, pb) = pair(&f, &b, "crossed pointers").await;
    for (check, exact, record, other) in [(&ra, &pa, &aa, &two), (&rb, &pb, &ab, &one)] {
        if let (Ok(o), Ok(p)) = (check, exact) {
            assert_eq!(o["receipt"]["data"], other["data"]);
            assert_eq!(p["data"], other["data"]);
            assert_ne!(
                record["summary_json"]["inspection_id"],
                p["data"]["inspection_id"]
            );
            println!(
                "audited gen={} recovered gen={}, recovered other inspection=true",
                record["summary_json"]["generation"], p["data"]["generation"]
            );
        }
    }
    save(c, ka, &one).await;
    save(c, kb, &two).await;
    save_audit(c, ka, &aa["summary_json"]).await;
    save_audit(c, kb, &ab["summary_json"]).await;
    intact(&f, &a, &one).await;
    intact(&f, &b, &two).await;
    assert!(
        both_denied(&ra, &pa) && both_denied(&rb, &pb),
        "returned the other request's reservation despite contradictory audit"
    );
}

#[tokio::test]
async fn orphaned_audit_cannot_share_a_live_request_revision() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let a = ticket(&f, "old:request", 39);
    let b = ticket(&f, "new:request", 147);
    reserve(&f, &a).await.unwrap();
    reserve(&f, &b).await.unwrap();
    let va = stored(c, &a.request_id).await;
    let vb = stored(c, &b.request_id).await;
    let row = val(
        c,
        "DELETE FROM awr_team.delivery_sync_requests d WHERE request_id=$1 RETURNING to_jsonb(d)",
        &[&b.request_id],
    )
    .await;
    let mut switched = vb.clone();
    switched["request_id"] = json!(a.request_id);
    save(c, &a.request_id, &switched).await;
    let original = audit(c, &a.request_id).await;
    let mut updated = original["summary_json"].clone();
    updated["committed_project_revision"] = vb["committed_project_revision"].clone();
    save_audit(c, &a.request_id, &updated).await;
    let total = val(
        c,
        "SELECT to_jsonb(count(*)) FROM awr_team.ops_audit_records
        WHERE category='delivery' AND summary_json->>'committed_project_revision'=$1",
        &[&s(&vb["committed_project_revision"])],
    )
    .await;
    assert_eq!(total, 2);
    let (read, retry) = pair(&f, &a, "two audits claim B revision, B journal missing").await;
    if let Ok(r) = &read {
        assert_eq!(r["receipt"]["data"], vb["data"]);
    }
    save(c, &a.request_id, &va).await;
    save_audit(c, &a.request_id, &original["summary_json"]).await;
    change(c,"INSERT INTO awr_team.delivery_sync_requests SELECT (jsonb_populate_record(NULL::awr_team.delivery_sync_requests,$1)).*",&[&row]).await;
    intact(&f, &a, &va).await;
    intact(&f, &b, &vb).await;
    assert!(
        both_denied(&read, &retry),
        "a surviving audit still identifies the displaced request"
    );
}

#[tokio::test]
async fn at_commit_state_must_match_event_and_audit() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let key = &f.selection.request_id;
    let original = stored(c, key).await;
    let a = audit(c, key).await;
    let e = val(
        c,
        "SELECT payload_json FROM awr_team.events WHERE project_revision=$1 AND event_index=0",
        &[&rev(&original)],
    )
    .await;
    assert_eq!(e, original["data"]);
    assert_eq!(a["summary_json"]["state"], "selected");
    let mut violations = Vec::new();
    for (keyname, w) in [
        ("state", json!("confirmed")),
        ("candidate_id", json!("different-candidate")),
        ("candidate_version", json!("913")),
    ] {
        let mut other = original.clone();
        other["data"][keyname] = w;
        save(c, key, &other).await;
        let (read, retry) = select_pair(&f, keyname).await;
        if let (Ok(r), Ok(p)) = (&read, &retry) {
            assert_eq!(r["receipt"]["data"], other["data"]);
            assert_eq!(p["data"], other["data"]);
            println!(
                "{keyname}: event={} audit={} stored and returned={}",
                e[keyname], a["summary_json"][keyname], p["data"][keyname]
            );
        }
        if !both_denied(&read, &retry) {
            violations.push(keyname);
        }
    }
    save(c, key, &original).await;
    let (r, p) = select_pair(&f, "control").await;
    assert_replay(&original, r.unwrap(), p.unwrap());
    assert!(
        violations.is_empty(),
        "contradictory selection data accepted: {violations:?}"
    );
}

#[tokio::test]
async fn commit_header_never_reports_unearned_delivery_state() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let key = &f.selection.request_id;
    let original = stored(c, key).await;
    let mut accepted = Vec::new();
    for (k, w) in [
        ("state_basis", json!("at_read")),
        ("source_synchronized", json!(true)),
        ("acceptance_ready", json!(true)),
    ] {
        let mut v = original.clone();
        v[k] = w;
        assert_ne!(v, original);
        save(c, key, &v).await;
        let (r, p) = select_pair(&f, k).await;
        if let (Ok(read), Ok(retry)) = (&r, &p) {
            println!(
                "field={k} baseline={} outer_basis={} outcome receipt={} exact={}",
                original[k], read["state_basis"], read["receipt"][k], retry[k]
            );
            if read["receipt"][k] != original[k] || retry[k] != original[k] {
                accepted.push(k);
            }
        } else {
            assert!(both_denied(&r, &p));
        }
    }
    save(c, key, &original).await;
    let (r, p) = select_pair(&f, "intact").await;
    assert_replay(&original, r.unwrap(), p.unwrap());
    assert!(
        accepted.is_empty(),
        "selection replay reported unsupported state {accepted:?}"
    );
}

#[tokio::test]
async fn typed_fields_survive_delimiters_and_reject_boundary_shifts() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let t = ConfigureDeliveryRouteTemplate {
        request_id: "matrix:route:7".into(),
        read_set: f.set.clone(),
        template_id: "reports:2:eu::west".into(),
        expected_template_version: "0".into(),
        source_connector_id: "git".into(),
        source_connector_version: "1".into(),
        enabled: true,
    };
    let operation = || {
        f.store
            .configure_route_template(TENANT, PROJECT, WORKER, t.clone())
    };
    let original = operation().await.unwrap();
    let key = &t.request_id;
    let read = || outcome(&f, WORKER, key);
    assert_replay(&original, read().await.unwrap(), operation().await.unwrap());
    let base = footprint(c).await;
    for (tid, ver) in [
        (json!("reports"), json!("2:eu::west:1")),
        (json!("reports:2:eu:"), json!("west:1")),
        (json!(t.template_id), json!(1)),
        (json!("  "), json!("1")),
    ] {
        let mut other = original.clone();
        other["data"]["template_id"] = tid;
        other["data"]["template_version"] = ver;
        if let Some(v) = other["data"]["template_version"].as_str()
            && v.contains(':')
        {
            assert_eq!(
                format!("{}:{v}", s(&other["data"]["template_id"])),
                format!("{}:1", t.template_id)
            );
        }
        for side in ["event", "request"] {
            if side == "event" {
                event(c, &original, &other["data"]).await;
            } else {
                save(c, key, &other).await;
            }
            let r = read().await;
            let p = operation().await;
            println!(
                "template {side} {:?} / {:?} -> {} and {}",
                other["data"]["template_id"],
                other["data"]["template_version"],
                status(&r),
                status(&p)
            );
            assert!(both_denied(&r, &p));
            event(c, &original, &original["data"]).await;
            save(c, key, &original).await;
        }
    }
    assert_eq!(base, footprint(c).await);
    assert_replay(&original, read().await.unwrap(), operation().await.unwrap());
}

#[tokio::test]
async fn dispatch_and_confirmation_compare_components_in_both_directions() {
    let f = integration_fixture::setup_integration().await;
    let c = &f.admin;
    let pre = f.prepared().await;
    let iid = s(&pre["integration_id"]);
    let lease = f.leased(iid).await;
    let dispatch = f.dispatch_request("place:29", iid, s(&lease["lease_id"]));
    let send = || {
        f.store
            .dispatch_integration(TENANT, PROJECT, WORKER, dispatch.clone())
    };
    send().await.unwrap();
    let key = "place:29";
    let saved = stored(c, key).await;
    let mut left = saved.clone();
    let mut right = saved["data"].clone();
    left["data"]["integration_id"] = json!("north:west");
    left["data"]["lease_id"] = json!("desk");
    right["integration_id"] = json!("north");
    right["lease_id"] = json!("west:desk");
    save(c, key, &left).await;
    event(c, &saved, &right).await;
    let r = outcome(&f, WORKER, key).await;
    let p = send().await;
    println!(
        "dispatch ambiguous triple outcome={} replay={}",
        status(&r),
        status(&p)
    );
    assert!(
        matches!(r, Err(PgError::SourceDivergence)) && matches!(p, Err(PgError::SourceDivergence))
    );
    save(c, key, &saved).await;
    event(c, &saved, &saved["data"]).await;
    let replay = send().await.unwrap();
    assert_eq!(outcome(&f, WORKER, key).await.unwrap()["receipt"], saved);
    assert!(replay.permit.is_none());
    let fact = f
        .ingest_record(
            "positive:29",
            f.observation(iid, awr_team::delivery::IntegrationOutcome::Applied),
        )
        .await;
    let req = f.confirm_request("ack:29", iid, &fact);
    let confirm = || {
        f.store
            .confirm_integration(TENANT, PROJECT, WORKER, req.clone())
    };
    confirm().await.unwrap();
    let original = stored(c, "ack:29").await;
    let mut a = original.clone();
    let mut b = original["data"].clone();
    a["data"]["integration_id"] = json!("ledger");
    a["data"]["fact_id"] = json!("one:two");
    b["integration_id"] = json!("ledger:one");
    b["fact_id"] = json!("two");
    save(c, "ack:29", &a).await;
    event(c, &original, &b).await;
    let r = outcome(&f, WORKER, "ack:29").await;
    let p = confirm().await;
    println!(
        "confirm ambiguous pair outcome={} replay={}",
        status(&r),
        status(&p)
    );
    assert!(both_denied(&r, &p));
    save(c, "ack:29", &original).await;
    event(c, &original, &original["data"]).await;
    assert_replay(
        &original,
        outcome(&f, WORKER, "ack:29").await.unwrap(),
        confirm().await.unwrap(),
    );
}

async fn reselect(f: &Fixture, key: &str) -> (SelectDeliveryCandidate, Value) {
    let mut t = f.selection.clone();
    t.request_id = key.into();
    t.read_set = integration_fixture::set(&prepare(&f.reads, A, "a").await);
    t.expected_selected_digest = Some(f.request.candidate_digest.clone());
    let saved = f
        .store
        .select_candidate(TENANT, PROJECT, A, t.clone())
        .await
        .unwrap();
    (t, saved)
}
async fn move_snapshot(c: &Client, receipt: &Value, to: &str) {
    let key = s(&receipt["request_id"]);
    let mut replacement = receipt.clone();
    replacement["source_snapshot_id"] = json!(to);
    save(c, key, &replacement).await;
    change(c,"UPDATE awr_team.ops_audit_records SET source_version=$2 WHERE request_id=$1 AND category='delivery'",&[&key,&to]).await;
}
async fn activation_revision(c: &Client, snapshot: &str) -> i64 {
    c.query_one("SELECT project_revision FROM awr_team.events WHERE event_type='source.activated' AND payload_json->>'snapshot_id'=$1",&[&snapshot]).await.unwrap().get(0)
}

#[tokio::test]
async fn three_activation_intervals_and_unactivated_owned_snapshot() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let first = stored(c, &f.selection.request_id).await;
    let first_snap = s(&first["source_snapshot_id"]);
    let middle = x.activate_successor(Some("c")).await;
    let (middle_req, second) = reselect(f, "selection:second").await;
    let latest = x.activate_successor(None).await;
    let (latest_req, third) = reselect(f, "selection:third").await;
    let ids = [first_snap, &middle.snapshot_id, &latest.snapshot_id];
    let mut previous = 0;
    for (v, snap) in [(&first, ids[0]), (&second, ids[1]), (&third, ids[2])] {
        assert_eq!(v["source_snapshot_id"], snap);
        let activation = activation_revision(c, snap).await;
        println!(
            "source activated r{activation}, following selection r{}",
            rev(v)
        );
        assert!(previous < activation && activation < rev(v));
        previous = rev(v);
    }
    // Exercise ownership alone versus activation. This proposal is approved,
    // never active. Supply the same historical ownership under its actual ID.
    let proposal = Update::staged(&x).await;
    let future:String=c.query_one("SELECT candidate_snapshot_id FROM awr_team.source_proposals WHERE id=$1 AND state='approved'",&[&proposal.1]).await.unwrap().get(0);
    for table in [
        "work_contracts",
        "workstream_catalogs",
        "workstream_snapshot_ownership",
    ] {
        let sql=format!("INSERT INTO awr_team.{table} SELECT (jsonb_populate_record(NULL::awr_team.{table},to_jsonb(t)||jsonb_build_object('snapshot_id',$2::text))).*
                 FROM awr_team.{table} t WHERE snapshot_id=$1 ON CONFLICT DO NOTHING");
        c.execute(&sql, &[&ids[2], &future]).await.unwrap();
    }
    let proof=val(c,"SELECT jsonb_build_array(
         (SELECT count(*) FROM awr_team.events WHERE event_type='source.activated' AND payload_json->>'snapshot_id'=$1),
         (SELECT count(*) FROM awr_team.workstream_snapshot_ownership WHERE snapshot_id=$1 AND work_id='a'))",&[&future]).await;
    assert_eq!(proof, json!([0, 1]));
    let base = footprint(c).await;
    for (original, request) in [
        (&first, &f.selection),
        (&second, &middle_req),
        (&third, &latest_req),
    ] {
        let key = &request.request_id;
        let actual = s(&original["source_snapshot_id"]);
        let read = || outcome(f, A, key);
        let replay = || {
            f.store
                .select_candidate(TENANT, PROJECT, A, request.clone())
        };
        assert_eq!(read().await.unwrap()["receipt"], *original);
        if actual == ids[2] {
            assert_replay(original, read().await.unwrap(), replay().await.unwrap());
        } else {
            assert!(matches!(replay().await, Err(PgError::PreconditionsChanged)));
        }
        for (index, wrong) in [ids[0], ids[1], ids[2], future.as_str()]
            .into_iter()
            .enumerate()
        {
            if wrong == actual {
                continue;
            }
            move_snapshot(c, original, wrong).await;
            let r = read().await;
            let p = replay().await;
            println!(
                "selection r{} receipt+audit moved to snapshot #{index} (3=unactivated): outcome={} retry={}",
                rev(original),
                status(&r),
                status(&p)
            );
            assert!(matches!(r, Err(PgError::SourceDivergence)));
            if actual == ids[2] {
                assert!(matches!(p, Err(PgError::SourceDivergence)));
            } else {
                assert!(matches!(p, Err(PgError::PreconditionsChanged)));
            }
            move_snapshot(c, original, actual).await;
        }
        assert_eq!(read().await.unwrap()["receipt"], *original);
    }
    assert_eq!(footprint(c).await, base);
}

#[tokio::test]
async fn missing_middle_activation_must_not_reassign_a_historical_commit() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let a = &f.set.source_snapshot_id;
    let b = x.activate_successor(Some("c")).await;
    let (req, original) = reselect(f, "middle:commit").await;
    let d = x.activate_successor(None).await;
    let b_rev = activation_revision(c, &b.snapshot_id).await;
    let d_rev = activation_revision(c, &d.snapshot_id).await;
    assert!(b_rev < rev(&original) && rev(&original) < d_rev);
    let read = || outcome(f, A, &req.request_id);
    assert_eq!(read().await.unwrap()["receipt"], original);
    move_snapshot(c, &original, a).await;
    assert!(matches!(read().await, Err(PgError::SourceDivergence)));
    let lost=val(c,"DELETE FROM awr_team.events e WHERE event_type='source.activated' AND project_revision=$1 RETURNING to_jsonb(e)",&[&b_rev]).await;
    let successor=val(c,"SELECT payload_json FROM awr_team.events WHERE event_type='source.activated' AND project_revision=$1",&[&d_rev]).await;
    assert_eq!(successor["previous_snapshot_id"], b.snapshot_id);
    let wrong = read().await;
    println!(
        "missing activation r{b_rev}, delivery r{}, next activation r{d_rev} retains B as predecessor, lookup={} reports A={}",
        rev(&original),
        status(&wrong),
        wrong
            .as_ref()
            .is_ok_and(|w| w["receipt"]["source_snapshot_id"] == *a)
    );
    change(
        c,
        "INSERT INTO awr_team.events SELECT (jsonb_populate_record(NULL::awr_team.events,$1)).*",
        &[&lost],
    )
    .await;
    assert!(matches!(read().await, Err(PgError::SourceDivergence)));
    move_snapshot(c, &original, &b.snapshot_id).await;
    assert_eq!(read().await.unwrap()["receipt"], original);
    assert!(
        matches!(wrong, Err(PgError::SourceDivergence)),
        "a missing activation hid a conflicting successor boundary"
    );
}

#[tokio::test]
async fn contradictory_first_and_last_activation_boundaries() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let original = stored(c, &f.selection.request_id).await;
    let r = rev(&original);
    let cur = s(&original["source_snapshot_id"]);
    let a = activation_revision(c, cur).await;
    let old = val(
        c,
        "SELECT payload_json FROM awr_team.events WHERE project_revision=$1 AND event_index=0",
        &[&a],
    )
    .await;
    let historical = s(&old["previous_snapshot_id"]);
    let other=val(c,"SELECT jsonb_build_object('active',active_snapshot_id,'has_ownership',
         EXISTS(SELECT 1 FROM awr_team.workstream_snapshot_ownership WHERE snapshot_id=$1 AND work_id='a'))
         FROM awr_team.projects WHERE id=$2 AND tenant_id=$3",&[&historical,&PROJECT,&TENANT]).await;
    assert_eq!(other["active"], cur);
    assert_eq!(other["has_ownership"], true);
    move_snapshot(c, &original, historical).await;
    let (ro, po) = select_pair(f, "old snapshot with intact event").await;
    assert!(both_denied(&ro, &po));
    let sql = "UPDATE awr_team.events SET payload_json=$2 WHERE project_revision=$1 AND event_type='source.activated'";
    let mut bad = old.clone();
    bad["snapshot_id"] = json!(historical);
    change(c, sql, &[&a, &bad]).await;
    let (read, retry) = select_pair(f, "last activation contradicts active snapshot").await;
    println!(
        "r{a} activation names old snapshot; r{r} outcome returned old={} current project is still original",
        read.as_ref()
            .is_ok_and(|w| w["receipt"]["source_snapshot_id"] == historical)
    );
    change(c, sql, &[&a, &old]).await;
    move_snapshot(c, &original, cur).await;
    let (o, p) = select_pair(f, "restore active interval").await;
    assert_replay(&original, o.unwrap(), p.unwrap());
    assert!(
        both_denied(&read, &retry),
        "outcome accepted a different snapshot from the open interval's active project"
    );
}

#[tokio::test]
async fn bootstrap_interval_uses_successors_previous_snapshot() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let original = stored(c, &f.selection.request_id).await;
    let next = x.activate_successor(None).await;
    let next_rev = activation_revision(c, &next.snapshot_id).await;
    let sql =
        "UPDATE awr_team.events SET event_type=$1 WHERE event_type=$2 AND project_revision<$3";
    let n = c
        .execute(
            sql,
            &[&"fixture.prehistory", &"source.activated", &rev(&original)],
        )
        .await
        .unwrap();
    assert!(n >= 1);
    let read = || outcome(f, A, &f.selection.request_id);
    assert_eq!(read().await.unwrap()["receipt"], original);
    let payload = val(
        c,
        "SELECT payload_json FROM awr_team.events WHERE project_revision=$1 AND event_index=0",
        &[&next_rev],
    )
    .await;
    assert_eq!(
        payload["previous_snapshot_id"],
        original["source_snapshot_id"]
    );
    for v in [Value::Null, json!(next.snapshot_id), json!(123)] {
        let mut bad = payload.clone();
        bad["previous_snapshot_id"] = v;
        change(c,"UPDATE awr_team.events SET payload_json=$1 WHERE project_revision=$2 AND event_index=0",&[&bad,&next_rev]).await;
        assert!(matches!(read().await, Err(PgError::SourceDivergence)));
    }
    change(
        c,
        "UPDATE awr_team.events SET payload_json=$1 WHERE project_revision=$2 AND event_index=0",
        &[&payload, &next_rev],
    )
    .await;
    assert_eq!(read().await.unwrap()["receipt"], original);
    assert_eq!(
        c.execute(
            sql,
            &[&"source.activated", &"fixture.prehistory", &rev(&original)]
        )
        .await
        .unwrap(),
        n
    );
    assert_eq!(read().await.unwrap()["receipt"], original);
    println!(
        "prehistory fallback checked with {n} prior events hidden, valid and three invalid successor fields"
    );
}

#[tokio::test]
async fn reconcile_checks_the_only_receipt_even_when_its_id_is_latest() {
    let mut admitted = vec![];
    for v in ["1", "3", "4"] {
        let x = lab().await;
        let f = &x.f;
        let c = &f.admin;
        let start = start_system(f).await;
        let open = review(f, &start, false).await;
        let old = receipt(c, id(&open)).await;
        assert_eq!(old["execution_version"], "2");
        assert_eq!(open["execution_version"], "3");
        let mut bad = old.clone();
        bad["execution_version"] = json!(v);
        replace_receipt(c, id(&open), &bad).await;
        let before = ledger(c, run_id(&start)).await;
        let out = operator(f, &open, &open["receipt_id"], facts(f, Some(true)), true).await;
        let after = ledger(c, run_id(&start)).await;
        println!(
            "only receipt v{v}, current run v3: before={before} reconcile={} after={after}",
            status(&out)
        );
        if out.is_ok() {
            assert_eq!(before["resources"], json!(["unknown"]));
            assert_eq!(after["resources"], json!(["released"]));
            assert_eq!(after["block"], false);
            let up = Update::staged(&x).await;
            assert!(matches!(
                up.activate(c, "after invalid version admitted").await,
                Err(PgError::RecoveryBlocked)
            ));
            replace_receipt(c, id(&open), &old).await;
            up.activate(c, "restore receipt v2 only").await.unwrap();
            admitted.push(v);
        } else {
            assert_eq!(after, before);
            replace_receipt(c, id(&open), &old).await;
            assert_eq!(review(f, &open, true).await["state"], "succeeded");
        }
    }
    assert!(
        admitted.is_empty(),
        "resources released over invalid reviewed versions {admitted:?}"
    );
}

#[tokio::test]
async fn activation_rejects_version_one_even_when_tip_and_counter_match() {
    let x = lab().await;
    let f = &x.f;
    let c = &f.admin;
    let start = start_system(f).await;
    let tip = attest(f, &start, None, true).await.unwrap();
    let up = Update::staged(&x).await;
    let old = receipt(c, id(&tip)).await;
    let mut bad = old.clone();
    bad["execution_version"] = json!("1");
    let sql = "UPDATE awr_team.executions SET execution_version=$1 WHERE id=$2";
    change(c, sql, &[&2_i64, &run_id(&tip)]).await;
    replace_receipt(c, id(&tip), &bad).await;
    assert!(matches!(
        up.activate(c, "tip v1 + DB v2").await,
        Err(PgError::RecoveryBlocked)
    ));
    change(c, sql, &[&3_i64, &run_id(&tip)]).await;
    replace_receipt(c, id(&tip), &old).await;
    up.activate(c, "tip v2 + DB v3").await.unwrap();
}

#[tokio::test]
async fn route_reuse_preserves_delimiters_in_two_real_identifiers() {
    let f = integration_fixture::setup_unmapped_integration().await;
    let p = prepare(&f.reads, WORKER, "c").await;
    let mut source = integration_fixture::set(&p);
    source.work_id = "c".into();
    let connector = ConfigureDeliveryConnector {
        request_id: "archive::origin".into(),
        read_set: source.clone(),
        expected_connector_version: "0".into(),
        mapping: DeliveryConnectorMapping {
            connector_id: "origin:feed".into(),
            provider: "reference".into(),
            enabled: true,
            resource: integration_fixture::RESOURCE.into(),
            principal_actor_id: "integrator".into(),
            principal_client_id: "cli-worker".into(),
            source_locator: None,
            fact_source: awr_team::delivery::FactSource::AdapterObservation,
        },
    };
    f.store
        .configure_connector(TENANT, PROJECT, WORKER, connector)
        .await
        .unwrap();
    for name in ["warehouse:daily", "warehouse:daily:1:zone"] {
        let t = ConfigureDeliveryRouteTemplate {
            request_id: fresh(),
            read_set: source.clone(),
            template_id: name.into(),
            expected_template_version: "0".into(),
            source_connector_id: "origin:feed".into(),
            source_connector_version: "1".into(),
            enabled: true,
        };
        f.store
            .configure_route_template(TENANT, PROJECT, WORKER, t)
            .await
            .unwrap();
    }
    let assignment = ReuseDeliveryRouteTemplate {
        read_set: f.set.clone(),
        request_id: "reuse:29".into(),
        source_connector_version: "1".into(),
        template_id: "warehouse:daily:1:zone".into(),
        template_version: "1".into(),
        connector_id: "region:eu".into(),
    };
    let replay = || {
        f.store
            .reuse_route_template(TENANT, PROJECT, SUPERVISOR, assignment.clone())
    };
    let read = || outcome(&f, SUPERVISOR, "reuse:29");
    let saved = replay().await.unwrap();
    let c = &f.admin;
    let mut shifted = saved.clone();
    shifted["data"]["template_id"] = json!("warehouse:daily");
    shifted["data"]["connector_id"] = json!("zone:1:region:eu");
    let flatten = |v: &Value| {
        ["template_id", "template_version", "connector_id"]
            .map(|k| s(&v["data"][k]))
            .join(":")
    };
    assert_eq!(flatten(&saved), flatten(&shifted));
    assert_ne!(saved, shifted);
    let before = footprint(c).await;
    for side in ["result", "event"] {
        if side == "event" {
            event(c, &saved, &shifted["data"]).await;
        } else {
            save(c, "reuse:29", &shifted).await;
        }
        let a = read().await;
        let b = replay().await;
        println!(
            "route reuse {side} tuple shifted: outcome={} retry={}",
            status(&a),
            status(&b)
        );
        assert!(both_denied(&a, &b));
        event(c, &saved, &saved["data"]).await;
        save(c, "reuse:29", &saved).await;
    }
    assert_replay(&saved, read().await.unwrap(), replay().await.unwrap());
    assert_eq!(footprint(c).await, before);
}

#[tokio::test]
async fn timeline_without_activation_events_uses_current_source_only() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let first = stored(c, &f.selection.request_id).await;
    let active = s(&first["source_snapshot_id"]);
    let old:String=c.query_one("SELECT payload_json->>'previous_snapshot_id' FROM awr_team.events WHERE event_type='source.activated' AND payload_json->>'snapshot_id'=$1",&[&active]).await.unwrap().get(0);
    let n=c.execute("UPDATE awr_team.events SET event_type='fixture.unavailable' WHERE event_type='source.activated'",&[]).await.unwrap();
    assert!(n >= 2);
    let (a, b) = select_pair(f, "current snapshot with empty timeline").await;
    assert_replay(&first, a.unwrap(), b.unwrap());
    move_snapshot(c, &first, &old).await;
    let (a, b) = select_pair(f, "prior owned snapshot with empty timeline").await;
    assert!(both_denied(&a, &b));
    move_snapshot(c, &first, active).await;
    assert_eq!(n,c.execute("UPDATE awr_team.events SET event_type='source.activated' WHERE event_type='fixture.unavailable'",&[]).await.unwrap());
    let (a, b) = select_pair(f, "restored timeline").await;
    assert_replay(&first, a.unwrap(), b.unwrap());
}
