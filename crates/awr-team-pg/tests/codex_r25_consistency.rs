//! Independent checks of PostgreSQL receipts, transitions and derived delivery state.
//! Common modules provision isolated projects and typed network-free adapters.
#![cfg(feature = "pg-tests")]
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
use awr_team::{SourceActivationPlan, delivery::*, request_hash};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{
    CONTENT, Fixture, INPUT, SUPERVISOR, WORKER, setup_content_integration,
    setup_simulated_content_integration,
};
use serde_json::{Value, json};
use tokio_postgres::{Client, types::ToSql};

fn text(v: &Value) -> String {
    v.as_str().expect("expected string").to_owned()
}
fn outcome<T>(answer: &PgResult<T>) -> String {
    answer
        .as_ref()
        .err()
        .map_or_else(|| "ok".to_string(), |e| format!("{e:?}"))
}
async fn scalar(db: &Client, sql: &str, args: &[&(dyn ToSql + Sync)]) -> Value {
    db.query_one(sql, args).await.unwrap().get(0)
}
async fn one(db: &Client, sql: &str, args: &[&(dyn ToSql + Sync)]) {
    assert_eq!(
        db.execute(sql, args).await.unwrap(),
        1,
        "row count for {sql}"
    );
}
async fn effects(db: &Client) -> Value {
    scalar(db,"SELECT jsonb_build_array(project_revision,active_snapshot_id,
      (SELECT COUNT(*) FROM awr_team.events),
      (SELECT COUNT(*) FROM awr_team.delivery_facts),
      (SELECT COUNT(*) FROM awr_team.delivery_sync_requests),
      (SELECT COUNT(*) FROM awr_team.execution_receipts),
      (SELECT COUNT(*) FROM awr_team.completion_receipts),
      (SELECT jsonb_agg(jsonb_build_array(id,state) ORDER BY id) FROM awr_team.delivery_notifications))
      FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",&[&TENANT,&PROJECT]).await
}
async fn call(
    s: &WorkstreamReadStore,
    who: &str,
    key: &str,
    op: &str,
    mut body: Value,
) -> PgResult<Value> {
    let p = prepare(s, who, "a").await;
    body["session_id"] = json!(if who == A {
        "session-a"
    } else {
        "session-supervisor"
    });
    body["expected_session_version"] = json!("1");
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "execution.reconcile"
    ) {
        body["expected_work_version"] = p["data"]["runtime"]["work_version"].clone();
    }
    let result = s
        .commands()
        .execute(TENANT, PROJECT, who, command(&p, key, op, body))
        .await?;
    Ok(result["receipt"]["data"].clone())
}
fn lease(f: &Fixture) -> Value {
    let s = &f.selection;
    json!({"expected_lease_version":s.lease_version, "expected_fence":s.fence, "claim_id":s.claim_id})
}
fn result_digest(f: &Fixture) -> &str {
    &f.selection.candidate.manifest.entries[0].sha256
}
async fn start(f: &Fixture) -> Value {
    let mut body = lease(f);
    body["input_digest"] = json!(INPUT);
    body["declared_scope"] = json!(["src/api"]);
    let e = call(&f.reads, A, "additional-prepare", "execution.prepare", body)
        .await
        .unwrap();
    let mut body = lease(f);
    body["execution_mode"] = json!("caller_managed");
    body["execution_id"] = e["execution_id"].clone();
    body["expected_execution_version"] = e["execution_version"].clone();
    call(&f.reads, A, "additional-start", "execution.start", body)
        .await
        .unwrap()
}
async fn report(f: &Fixture, last: &Value, index: usize, success: bool) -> Value {
    let mut declaration = lease(f);
    for (k, v) in json!({"workspace_id":"synthetic-workspace-a","input_digest":INPUT,
        "environment_digest":"c".repeat(64),"executor_stopped":false,"no_external_effects":true})
    .as_object()
    .unwrap()
    {
        declaration[k] = v.clone();
    }
    let key = format!("status-{index}");
    let mut args = json!({"execution_id":last["execution_id"],"expected_execution_version":last["execution_version"],
        "outcome":if success {"succeeded"} else {"unknown"},"note":format!("Measured output at step {index}."),
        "observed_paths":["src/api/result.json"],"output_digest":result_digest(f)});
    if success || index % 2 == 1 {
        args["workspace_settlement"] = declaration;
    }
    let result = call(&f.reads, A, &key, "execution.report", args)
        .await
        .unwrap();
    assert_eq!(result["state"], "unknown");
    assert_eq!(result["effects_settled"], false);
    assert_eq!(
        result["receipt_kind"],
        if last["receipt_id"].is_null() {
            "caller_asserted"
        } else {
            "caller_observation"
        }
    );
    let r = scalar(
        &f.admin,
        "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
        &[&text(&result["receipt_id"])],
    )
    .await;
    assert_eq!(r["reviewed_receipt_id"], last["receipt_id"]);
    assert_eq!(r["note"], format!("Measured output at step {index}."));
    result
}
async fn operator(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.project_memberships SET role='admin', business_roles=NULL WHERE actor_id='supervisor';
      UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE actor_id='supervisor';
      UPDATE awr_team.actors SET kind='human' WHERE id='supervisor'").await.unwrap();
}
async fn reconcile(f: &Fixture, last: &Value, tag: &str, stopped: bool, success: bool) -> Value {
    let mut facts = json!({"input_digest":INPUT,"environment_digest":"c".repeat(64),"executor_stopped":stopped,
        "observed_paths":["src/api/result.json"],"note":"Checked workspace activity and output.",
        "outcome": if success {"succeeded"}else{"failed"}});
    if success {
        facts["output_digest"] = json!(result_digest(f));
    }
    let body = json!({"execution_id":last["execution_id"],"expected_execution_version":last["execution_version"],
        "reviewed_receipt_id":last["receipt_id"],"clear_recovery_block":stopped,"facts":facts});
    let done = call(&f.reads, SUPERVISOR, tag, "execution.reconcile", body)
        .await
        .unwrap();
    assert_eq!(done["effects_settled"], stopped);
    assert_eq!(done["recovery_blocked"], !stopped);
    done
}
async fn first_run(f: &Fixture) -> Value {
    scalar(&f.admin,"SELECT jsonb_build_object('receipt_id',r.id,'execution_id',e.id,'execution_version',e.execution_version::text)
      FROM awr_team.executions e JOIN awr_team.execution_receipts r ON r.execution_id=e.id WHERE e.work_id='a'",&[]).await
}
async fn payload(db: &Client, id: &str) -> Value {
    scalar(
        db,
        "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
        &[&id],
    )
    .await
}
async fn rewrite(db: &Client, id: &str, value: &Value) {
    let d = request_hash(value).unwrap();
    one(
        db,
        "UPDATE awr_team.execution_receipts SET payload_json=$2,digest=$3 WHERE id=$1",
        &[&id, value, &d],
    )
    .await;
}

struct Change {
    store: SourceStore,
    proposal: String,
    plan: SourceActivationPlan,
}
impl Change {
    async fn prepare(x: &SourceFixture) -> Self {
        let f = &x.f;
        call(&f.reads, A, "release-after-run", "claim.release", lease(f))
            .await
            .unwrap();
        let file = x.root.0.join("ledger.yaml");
        let old = std::fs::read_to_string(&file).unwrap();
        let updated = old.replace("[src/api]", "[src/api, src/package]");
        assert_ne!(old, updated);
        std::fs::write(file, updated).unwrap();
        let doc = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(f.config.clone());
        let draft = IngestRequest {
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
        let (c, _) = store.ingest_publish_candidate(draft).await.unwrap();
        store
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
            expected_authority_epoch: c.base_epoch,
            parser_version: c.parser_version,
            candidate_digest: c.manifest_digest.clone(),
            approved_candidate_digest: c.manifest_digest,
        };
        Self {
            store,
            proposal: c.proposal_id,
            plan,
        }
    }
    async fn apply(&self, db: &Client, case: &str) -> bool {
        let before = effects(db).await;
        let answer = self
            .store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.proposal, &self.plan)
            .await;
        let after = effects(db).await;
        println!(
            "case={case} activation={} snapshot_changed={}",
            outcome(&answer),
            before[1] != after[1]
        );
        if let Err(ref e) = answer {
            assert!(matches!(e, PgError::RecoveryBlocked), "{e:?}");
            assert_eq!(before, after);
        } else {
            assert_ne!(before[1], after[1]);
        }
        answer.is_ok()
    }
    async fn invalid(&self, db: &Client, receipt: &Value, name: &str, path: &str, new: Value) {
        let id = text(&receipt["receipt_id"]);
        let clean = payload(db, &id).await;
        let mut bad = clean.clone();
        if path[1..].contains('/') {
            *bad.pointer_mut(path).unwrap() = new;
        } else {
            bad[&path[1..]] = new;
        }
        assert_ne!(bad, clean);
        rewrite(db, &id, &bad).await;
        assert!(
            !self.apply(db, &format!("{name}{path}")).await,
            "unexpected acceptance of {name}{path}"
        );
        rewrite(db, &id, &clean).await;
    }
}
async fn schema(db: &Client) -> Value {
    scalar(db,"SELECT jsonb_build_object('version',version,'constraint',
      (SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid='awr_team.execution_receipts'::regclass AND conname='execution_receipts_receipt_kind_check'),
      'receipts',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.execution_receipts r))
      FROM awr_team.schema_state WHERE component='awr_team'",&[]).await
}
#[tokio::test]
async fn migration_rolls_back_ddl_and_marker_then_preserves_earlier_records() {
    let f = setup_content_integration().await;
    let db = &f.admin;
    let r = start(&f).await;
    let old = report(&f, &r, 0, false).await;
    restore_v76_constraint(db).await;
    let before = schema(db).await;
    assert_eq!(before["version"], 76);
    assert!(!text(&before["constraint"]).contains("caller_observation"));
    db.batch_execute(
        "ALTER TABLE awr_team.schema_state ADD CONSTRAINT test_ceiling CHECK (version<=76)",
    )
    .await
    .unwrap();
    let problem = migrate(db).await.unwrap_err();
    assert!(
        matches!(&problem,PgError::Db(e) if e.as_db_error().and_then(|d|d.constraint())==Some("test_ceiling"))
    );
    db.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(schema(db).await, before);
    db.batch_execute("ALTER TABLE awr_team.schema_state DROP CONSTRAINT test_ceiling")
        .await
        .unwrap();
    migrate(db).await.unwrap();
    let after = schema(db).await;
    assert_eq!(after["version"], 77);
    assert_eq!(after["receipts"], before["receipts"]);
    for kind in [
        "caller_observation",
        "caller_asserted",
        "trusted_executor",
        "reconcile",
    ] {
        assert!(text(&after["constraint"]).contains(kind));
    }
    migrate(db).await.unwrap();
    assert_eq!(after, schema(db).await);
    Bootstrap::grant_app(db, "awr_app").await.unwrap();
    let follow = report(&f, &old, 1, false).await;
    operator(&f).await;
    reconcile(&f, &follow, "upgrade-recovery", true, true).await;
    println!(
        "schema=76 rollback=unchanged retry=77 preserved={} repeated_migration=unchanged followup=linked",
        before["receipts"].as_array().unwrap().len()
    );
}
#[tokio::test]
async fn linked_observations_and_recovery_are_checked_at_every_depth() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let db = &f.admin;
    let mut v = start(f).await;
    let mut reports = vec![];
    for i in 0..5 {
        v = report(f, &v, i, i == 4).await;
        reports.push(v.clone());
    }
    operator(f).await;
    let mid = reconcile(f, &v, "waiting", false, true).await;
    let end = reconcile(f, &mid, "finished", true, true).await;
    let change = Change::prepare(&x).await;
    let counts=scalar(db,"SELECT jsonb_object_agg(receipt_kind,n) FROM (SELECT receipt_kind,count(*) n FROM awr_team.execution_receipts WHERE execution_id=$1 GROUP BY receipt_kind) s",&[&text(&v["execution_id"])]).await;
    println!("chain={counts}");
    assert_eq!(
        counts,
        json!({"caller_asserted":1,"caller_observation":4,"reconcile":2})
    );
    for (i, key, bad) in [
        (0, "/execution_version", json!("1")),
        (0, "/observed_paths", json!(["src//api"])),
        (
            1,
            "/workspace_settlement/expected_lease_version",
            json!("9876543"),
        ),
        (1, "/workspace_settlement/expected_fence", json!("01")),
        (1, "/workspace_settlement/claim_id", json!("other-claim")),
        (
            1,
            "/workspace_settlement/environment_digest",
            json!("A".repeat(64)),
        ),
        (1, "/terminal_reported", json!(true)),
        (1, "/effects_settled", json!(true)),
        (1, "/artifact_verified", json!(true)),
        (1, "/work_id", json!("c")),
        (1, "/execution_id", json!("other")),
        (1, "/reviewed_receipt_id", Value::Null),
        (2, "/observed_paths", json!(vec!["src/api/entry"; 129])),
        (2, "/output_digest", json!(false)),
        (2, "/output_digest", json!("B".repeat(64))),
        (2, "/reviewed_receipt_id", reports[0]["receipt_id"].clone()),
        (3, "/reviewed_receipt_id", reports[4]["receipt_id"].clone()),
        (4, "/workspace_settlement/executor_stopped", Value::Null),
        (4, "/terminal_reported", json!(false)),
    ] {
        change
            .invalid(db, &reports[i], &format!("caller-{i}"), key, bad)
            .await;
    }
    for (key, bad) in [
        ("/observed_paths", json!([true])),
        ("/executor_stopped", json!(true)),
        ("/scope_violation", json!(true)),
        ("/scope_violation", json!("false")),
        ("/output_digest", json!(13)),
        ("/environment_digest", json!("E".repeat(64))),
    ] {
        change.invalid(db, &mid, "pending", key, bad).await;
    }
    for kind in ["reconcile", "trusted_executor"] {
        one(
            db,
            "UPDATE awr_team.execution_receipts SET receipt_kind=$2 WHERE id=$1",
            &[&text(&end["receipt_id"]), &kind],
        )
        .await;
        for (key, bad) in [
            ("/scope_violation", json!(true)),
            ("/scope_violation", Value::Null),
            ("/executor_stopped", json!(false)),
            ("/executor_stopped", json!("true")),
        ] {
            change.invalid(db, &end, kind, key, bad).await;
        }
    }
    one(
        db,
        "UPDATE awr_team.execution_receipts SET receipt_kind='reconcile' WHERE id=$1",
        &[&text(&end["receipt_id"])],
    )
    .await;
    assert!(change.apply(db, "restored-linked-chain").await);
}
#[tokio::test]
async fn settled_root_and_intermediate_transitions_retain_resources_and_results() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let db = &f.admin;
    let root = first_run(f).await;
    operator(f).await;
    let prev = reconcile(f, &root, "confirm-one", true, true).await;
    reconcile(f, &prev, "confirm-two", true, true).await;
    let change = Change::prepare(&x).await;
    for (field, bad) in [
        ("/session_version", json!("900000")),
        (
            "/workspace_settlement/expected_lease_version",
            json!("900000"),
        ),
        ("/resource_proof/0/reservation_id", json!("unrelated")),
        ("/resource_proof/0/key", json!("src/other")),
        ("/observed_paths", json!(["src/api/other"])),
        ("/outcome", json!("cancelled")),
        ("/output_digest", json!("e".repeat(64))),
    ] {
        change.invalid(db, &root, "settled-root", field, bad).await;
    }
    for (field, bad) in [
        ("/environment_digest", json!("d".repeat(64))),
        ("/output_digest", json!("e".repeat(64))),
        ("/observed_paths", json!(["src/api/other"])),
        ("/outcome", json!("failed")),
        ("/executor_stopped", json!(false)),
    ] {
        change
            .invalid(db, &prev, "settled-parent", field, bad)
            .await;
    }
    assert!(change.apply(db, "settled-restored").await);
}
#[tokio::test]
async fn failed_terminal_distinguishes_missing_output_from_wrong_type_and_validates_paths() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let db = &f.admin;
    let e = start(f).await;
    let caller = report(f, &e, 0, false).await;
    operator(f).await;
    let end = reconcile(f, &caller, "end-failed", true, false).await;
    let change = Change::prepare(&x).await;
    let id = text(&end["receipt_id"]);
    let run = text(&e["execution_id"]);
    let mut clean = payload(db, &id).await;
    assert_eq!(clean["output_digest"], Value::Null);
    for bad in [json!({}), json!(0), json!([]), json!(false)] {
        change
            .invalid(db, &end, "failed-terminal", "/output_digest", bad)
            .await;
    }
    for paths in [
        json!(["../other"]),
        json!(["/absolute"]),
        json!(["src/api/."]),
        json!(vec!["src/api/part"; 129]),
        json!([null]),
        json!("src/api"),
    ] {
        one(
            db,
            "UPDATE awr_team.executions SET observed_paths_json=$2 WHERE id=$1",
            &[&run, &paths],
        )
        .await;
        change
            .invalid(db, &end, "matching-invalid-run", "/observed_paths", paths)
            .await;
    }
    let boundary = json!(
        (0..128)
            .map(|i| format!("src/api/part-{i}"))
            .collect::<Vec<_>>()
    );
    clean.as_object_mut().unwrap().remove("output_digest");
    clean["observed_paths"] = boundary.clone();
    one(
        db,
        "UPDATE awr_team.executions SET observed_paths_json=$2 WHERE id=$1",
        &[&run, &boundary],
    )
    .await;
    rewrite(db, &id, &clean).await;
    assert!(change.apply(db, "128-paths-no-output").await);
}

async fn controlled_case(orphan: bool) -> bool {
    let (_lock, db, _, s) = setup().await;
    runner::trust(&db).await;
    let req = runner::request(&s, runner::writes()).await;
    let digest = req.plan.digest().unwrap();
    let mut last = s
        .commands()
        .execute(TENANT, PROJECT, A, req.command)
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    for i in 0..3 {
        let args = json!({"execution_id":last["execution_id"],"expected_execution_version":last["execution_version"],
            "observed_paths":["src/api/result.txt"],"outcome":"unknown","note":format!("Runner check {i}")});
        let next = call(
            &s,
            A,
            &format!("runner-check-{i}"),
            "execution.report",
            args,
        )
        .await
        .unwrap();
        assert_eq!(
            next["receipt_kind"],
            if i == 0 {
                "caller_asserted"
            } else {
                "caller_observation"
            }
        );
        assert_eq!(
            payload(&db, &text(&next["receipt_id"])).await["reviewed_receipt_id"],
            last["receipt_id"]
        );
        last = next;
    }
    if orphan {
        let id = text(&last["receipt_id"]);
        let mut stored = payload(&db, &id).await;
        stored["reviewed_receipt_id"] = json!("missing-parent");
        rewrite(&db, &id, &stored).await;
    }
    let mut q = query("execution.inspect");
    q.work_id = Some("a".into());
    q.execution_id = Some(text(&last["execution_id"]));
    let info = s.query(TENANT, PROJECT, A, q).await.unwrap();
    let args = json!({"execution_id":last["execution_id"],"expected_execution_version":last["execution_version"],
        "reviewed_receipt_id":last["receipt_id"],"facts":{"executor_stopped":true,"outcome":"succeeded",
        "observed_paths":["src/api/result.txt"],"input_digest":digest,"output_digest":"d".repeat(64),
        "environment_digest":"e".repeat(64),"note":"Verified that the runner stopped."}});
    let answer = call(&s, A, "controlled-stop", "execution.attest", args).await;
    let state=scalar(&db,"SELECT jsonb_build_array(recovery_blocked,(SELECT count(*) FROM awr_team.resource_reservations WHERE state='released')) FROM awr_team.work_runtime WHERE work_id='a'",&[]).await;
    let cleared = answer
        .as_ref()
        .is_ok_and(|v| v["controlled_recovery_cleared"] == true)
        && state[0] == false;
    println!(
        "missing_parent={orphan} confirmation_available={} attest={} controlled_clear={cleared} blocked_and_released={state}",
        info["data"]["controlled_confirmation_available"],
        outcome(&answer)
    );
    if !orphan {
        assert_eq!(info["data"]["controlled_confirmation_available"], true);
        assert_eq!(state, json!([false, 1]));
    }
    cleared
}
#[tokio::test]
async fn controlled_recovery_links_multiple_observations() {
    assert!(controlled_case(false).await);
}
#[tokio::test]
async fn controlled_recovery_requires_a_connected_observation() {
    assert!(
        !controlled_case(true).await,
        "controlled recovery cleared a barrier with an unresolvable parent"
    );
}

async fn reviewed_run(followups: usize) -> PgResult<Value> {
    let mut x = SourceFixture::new(false).await;
    let f = &mut x.f;
    let mut last = start(f).await;
    for i in 0..=followups {
        last = report(f, &last, i, true).await;
    }
    operator(f).await;
    let end = reconcile(f, &last, "reviewed-effects", true, true).await;
    assert_eq!(end["state"], "succeeded");
    let new_evidence = call(
        &f.reads,
        A,
        "reviewed-output",
        "evidence.submit",
        json!({
        "artifact_text":CONTENT,"input_digest":INPUT,"execution_id":last["execution_id"],
        "dirty_tree":false,"payload":{"passed":true,"output_digest":result_digest(f),
        "delivery_candidate_digest":f.request.candidate_digest}}),
    )
    .await
    .unwrap();
    let round = call(
        &f.reads,
        A,
        "reviewed-round",
        "review.open",
        json!({"evidence_id":new_evidence["evidence_id"]}),
    )
    .await
    .unwrap();
    f.request.evidence_id = text(&new_evidence["evidence_id"]);
    f.request.review_round_id = text(&round["round_id"]);
    f.request.review_decision_id.clear();
    f.evidence = new_evidence;
    f.approve_source_review_with_key("reviewed-approved").await;
    f.check("reviewed-check", VerificationOutcome::Passed).await;
    let before_prepare = effects(&f.admin).await;
    let early = finish(f).await;
    println!(
        "followups={followups} finalize_before_integration={}",
        outcome(&early)
    );
    assert!(early.is_err());
    assert_eq!(effects(&f.admin).await, before_prepare);
    let prep = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    println!(
        "followups={followups} report=succeeded settled_by_operator=true review=approved integration_preparation={}",
        outcome(&prep)
    );
    let id = text(&prep?["data"]["integration_id"]);
    let l = f.leased(&id).await;
    assert!(
        f.dispatched(&id, &text(&l["lease_id"]))
            .await
            .permit
            .is_some()
    );
    let fact = f
        .ingest_record(
            "reviewed-integration",
            f.observation(&id, IntegrationOutcome::Applied),
        )
        .await;
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("reviewed-confirmed", &id, &fact),
        )
        .await
        .unwrap();
    let before = effects(&f.admin).await;
    let result = x.try_finalize("reviewed-completion").await;
    let after = effects(&x.f.admin).await;
    println!(
        "followups={followups} integration=confirmed finalize={} completions={}=>{}",
        outcome(&result),
        before[6],
        after[6]
    );
    if result.is_err() {
        assert_eq!(before, after);
    }
    result.map(|r| r["receipt"]["data"].clone())
}
#[tokio::test]
async fn agent_completion_after_a_single_unsettled_success() {
    assert_eq!(reviewed_run(0).await.unwrap()["task_complete"], true);
}
#[tokio::test]
async fn agent_completion_after_matching_success_observations() {
    let mut results = vec![];
    for n in [1, 3] {
        let res = reviewed_run(n).await;
        results.push((
            n,
            outcome(&res),
            res.is_ok_and(|r| r["task_complete"] == true),
        ));
    }
    assert!(
        results.iter().all(|r| r.2),
        "matched and approved observations should remain completable {results:?}"
    );
}

#[tokio::test]
async fn historical_multiple_unlinked_reports_remain_distinct_after_upgrade() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = start(f).await;
    let root = report(f, &run, 0, false).await;
    let follow = report(f, &root, 1, false).await;
    let id = text(&follow["receipt_id"]);
    // Model a second report stored by the older writer, without a parent column in the payload.
    let mut data = payload(&f.admin, &id).await;
    data.as_object_mut().unwrap().remove("reviewed_receipt_id");
    rewrite(&f.admin, &id, &data).await;
    one(
        &f.admin,
        "UPDATE awr_team.execution_receipts SET receipt_kind='caller_asserted' WHERE id=$1",
        &[&id],
    )
    .await;
    restore_v76_constraint(&f.admin).await;
    let earlier = schema(&f.admin).await;
    migrate(&f.admin).await.unwrap();
    assert_eq!(earlier["receipts"], schema(&f.admin).await["receipts"]);
    Bootstrap::grant_app(&f.admin, "awr_app").await.unwrap();
    operator(f).await;
    reconcile(f, &follow, "legacy-correction", true, true).await;
    let change = Change::prepare(&x).await;
    assert!(
        !change.apply(&f.admin, "schema-76-two-legacy-roots").await,
        "two unlinked caller roots cannot be treated as one"
    );
}
#[tokio::test]
async fn activation_checks_declared_session_counter_on_unsettled_followup() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let r = start(f).await;
    let p = report(f, &r, 0, false).await;
    let child = report(f, &p, 1, false).await;
    operator(f).await;
    reconcile(f, &child, "operator-settlement", true, true).await;
    let change = Change::prepare(&x).await;
    let retained = scalar(
        &f.admin,
        "SELECT to_jsonb(session_version) FROM awr_team.sessions WHERE id='session-a'",
        &[],
    )
    .await;
    println!("retained_session={retained} followup_declares=999999");
    change
        .invalid(
            &f.admin,
            &child,
            "unsettled",
            "/session_version",
            json!("999999"),
        )
        .await;
}
#[tokio::test]
async fn activation_cannot_skip_conflicting_settled_reconciliation() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let r = start(f).await;
    let p = report(f, &r, 0, false).await;
    operator(f).await;
    let mid = reconcile(f, &p, "observed-first", true, true).await;
    let end = reconcile(f, &mid, "observed-second", true, true).await;
    let change = Change::prepare(&x).await;
    let mid_id = text(&mid["receipt_id"]);
    let mut divergent = payload(&f.admin, &mid_id).await;
    divergent["outcome"] = json!("failed");
    rewrite(&f.admin, &mid_id, &divergent).await;
    assert!(!change.apply(&f.admin, "linked-conflicting-settled").await);
    let end_id = text(&end["receipt_id"]);
    let mut skipped = payload(&f.admin, &end_id).await;
    skipped["reviewed_receipt_id"] = p["receipt_id"].clone();
    rewrite(&f.admin, &end_id, &skipped).await;
    assert!(
        !change.apply(&f.admin, "skipped-conflicting-settled").await,
        "a real settled predecessor disappeared from the checked history"
    );
}
#[tokio::test]
async fn activation_preserves_operator_resolution_after_one_late_report() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let r = start(f).await;
    let p = report(f, &r, 0, false).await;
    operator(f).await;
    let mid = reconcile(f, &p, "pending-check", false, true).await;
    let follow = report(f, &mid, 1, true).await;
    let end = reconcile(f, &follow, "confirmed-check", true, true).await;
    let change = Change::prepare(&x).await;
    change
        .invalid(
            &f.admin,
            &end,
            "orphaned-observation",
            "/reviewed_receipt_id",
            mid["receipt_id"].clone(),
        )
        .await;
    let mut settled = payload(&f.admin, &text(&mid["receipt_id"])).await;
    settled["effects_settled"] = json!(true);
    settled["executor_stopped"] = json!(true);
    let id = text(&mid["receipt_id"]);
    let clean = payload(&f.admin, &id).await;
    rewrite(&f.admin, &id, &settled).await;
    assert!(
        !change
            .apply(&f.admin, "late-observation-after-settlement")
            .await
    );
    rewrite(&f.admin, &id, &clean).await;
    assert!(
        change
            .apply(&f.admin, "observation-after-pending-operator-check")
            .await
    );
}

fn check_record(f: &Fixture, name: &str) -> DeliveryRecord {
    DeliveryRecord::Verification(VerificationRun {
        binding: f.selection.candidate.binding.clone(),
        check: "report".into(),
        run_id: name.into(),
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://verification/{name}"),
            observed_at_unix_ms: None,
            recorded_at_unix_ms: 100,
        },
        result_artifact: Some(f.selection.candidate.manifest.entries[0].clone()),
        outcome: VerificationOutcome::Passed,
    })
}
async fn batch(
    f: &Fixture,
    name: &str,
    records: Vec<DeliveryRecord>,
) -> (IngestDeliveryFacts, Value) {
    let inspect = ReserveDeliveryInspection {
        request_id: format!("inspection-{name}"),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 120,
    };
    let reserved = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, inspect)
        .await
        .unwrap();
    let request = IngestDeliveryFacts {
        request_id: format!("commit-{name}"),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        inspection_id: text(&reserved["data"]["inspection_id"]),
        event_id: name.into(),
        records: records
            .into_iter()
            .map(|record| DeliveryEnvelope {
                record,
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
            })
            .collect(),
    };
    let result = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, request.clone())
        .await
        .unwrap();
    assert_eq!(result["data"]["event_replayed"], false);
    (request, result["data"]["observation_receipt"].clone())
}
async fn retry(f: &Fixture, req: &IngestDeliveryFacts, key: &str) -> PgResult<Value> {
    let mut again = req.clone();
    again.request_id = format!("retry-{key}");
    let before = effects(&f.admin).await;
    let reply = f.store.ingest_facts(TENANT, PROJECT, WORKER, again).await;
    let after = effects(&f.admin).await;
    if let Ok(value) = &reply {
        assert_eq!(value["data"]["event_replayed"], true);
        assert_eq!(before[3], after[3]);
        assert_eq!(before[7], after[7]);
    } else {
        assert_eq!(before, after);
    }
    println!(
        "retry={key} result={} revision={}=>{}",
        outcome(&reply),
        before[0],
        after[0]
    );
    reply
}
fn contains_pair(value: &Value, key: &str, expected: &Value) -> bool {
    match value {
        Value::Array(a) => a.iter().any(|v| contains_pair(v, key, expected)),
        Value::Object(o) => {
            o.get(key) == Some(expected) || o.values().any(|v| contains_pair(v, key, expected))
        }
        _ => false,
    }
}
async fn read_work(f: &Fixture, op: &str) -> Value {
    let mut q = query(op);
    q.work_id = Some("a".into());
    f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await.unwrap()
}
async fn five(f: &Fixture) -> Value {
    json!(
        DeliveryReleaseStore::from_config(f.config.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}
async fn check_views(f: &Fixture, r: &Value, run: &str) -> [bool; 4] {
    let neutral = f
        .store
        .inspect(TENANT, PROJECT, SUPERVISOR, "a")
        .await
        .unwrap();
    let current = neutral["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["fact_id"] == r["fact_ids"][0] && v["current"] == true);
    let projection = five(f).await;
    let verified = projection["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["run_id"] == run && v["outcome"] == "passed");
    let mut views = [current, verified, false, false];
    for (i, key) in ["work.observe", "work.snapshot"].iter().enumerate() {
        let mut q = query(key);
        q.work_id = Some("a".into());
        match f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await {
            Ok(response) => views[i + 2] = contains_pair(&response, "run_id", &json!(run)),
            Err(PgError::SourceDivergence) => println!("reader={key} SourceDivergence"),
            Err(e) => panic!("unexpected {key} read error {e:?}"),
        }
    }
    println!("batch={run} [neutral,verified,observe,snapshot]={views:?}");
    views
}
async fn original(f: &Fixture, r: &Value, journal: bool) -> (String, Value) {
    if journal {
        let row=f.admin.query_one("SELECT request_id,result_json FROM awr_team.delivery_sync_requests
            WHERE result_json#>>'{data,observation_receipt,receipt_id}'=$1 AND result_json#>'{data,event_replayed}'='false'::jsonb",&[&text(&r["receipt_id"])]).await.unwrap();
        (row.get(0), row.get(1))
    } else {
        let row=f.admin.query_one("SELECT id,payload_json FROM awr_team.events
            WHERE payload_json#>>'{observation_receipt,receipt_id}'=$1 AND payload_json->'event_replayed'='false'::jsonb",&[&text(&r["receipt_id"])]).await.unwrap();
        (row.get(0), row.get(1))
    }
}
async fn replace_record(db: &Client, journal: bool, id: &str, body: &Value) {
    let sql = if journal {
        "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1"
    } else {
        "UPDATE awr_team.events SET payload_json=$2 WHERE id=$1"
    };
    one(db, sql, &[&id, body]).await;
}
#[tokio::test]
async fn typed_unique_originals_order_and_all_check_readers() {
    let f = setup_simulated_content_integration().await;
    let name = "combined-run";
    let (req, r) = batch(
        &f,
        name,
        vec![
            check_record(&f, name),
            f.observation("matched", IntegrationOutcome::Applied),
        ],
    )
    .await;
    assert_eq!(check_views(&f, &r, name).await, [true; 4]);
    assert_eq!(
        retry(&f, &req, "first").await.unwrap()["data"]["observation_receipt"],
        r
    );
    for j in [true, false] {
        let (id, body) = original(&f, &r, j).await;
        let side = if j { "journal" } else { "event" };
        let mut cases = vec![("array", json!([body.clone()])), ("null", Value::Null)];
        for (label, wrong) in [
            ("text", json!("false")),
            ("integer", json!(0)),
            ("marker-null", Value::Null),
            ("retry", json!(true)),
        ] {
            let mut modified = body.clone();
            let d = if j {
                &mut modified["data"]
            } else {
                &mut modified
            };
            d["event_replayed"] = wrong;
            cases.push((label, modified));
        }
        if j {
            let mut changed = body.clone();
            changed["replayed"] = json!("false");
            cases.push(("text-replay", changed));
        }
        let mut swapped = body.clone();
        let data = if j {
            &mut swapped["data"]
        } else {
            &mut swapped
        };
        data["observation_receipt"]["fact_ids"]
            .as_array_mut()
            .unwrap()
            .reverse();
        cases.push(("reversed", swapped));
        for (case, changed) in cases {
            replace_record(&f.admin, j, &id, &changed).await;
            let res = retry(&f, &req, &format!("{side}-{case}")).await;
            assert!(matches!(res, Err(PgError::SourceDivergence)));
            assert_eq!(check_views(&f, &r, name).await, [false; 4]);
        }
        replace_record(&f.admin, j, &id, &body).await;
        let (peer, copy) = if j {
            ("retry-first".to_owned(),scalar(&f.admin,"SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id='retry-first'",&[]).await)
        } else {
            let row=f.admin.query_one("SELECT id,payload_json FROM awr_team.events WHERE payload_json#>>'{observation_receipt,receipt_id}'=$1 AND payload_json->'event_replayed'='true'::jsonb",&[&text(&r["receipt_id"])]).await.unwrap();
            (row.get(0), row.get(1))
        };
        let mut duplicate = copy.clone();
        let d = if j {
            &mut duplicate["data"]
        } else {
            &mut duplicate
        };
        d["event_replayed"] = json!(false);
        replace_record(&f.admin, j, &peer, &duplicate).await;
        assert!(matches!(
            retry(&f, &req, &format!("two-{side}")).await,
            Err(PgError::SourceDivergence)
        ));
        assert_eq!(check_views(&f, &r, name).await, [false; 4]);
        replace_record(&f.admin, j, &peer, &copy).await;
    }
    assert_eq!(check_views(&f, &r, name).await, [true; 4]);
    assert_eq!(
        retry(&f, &req, "restored").await.unwrap()["data"]["observation_receipt"],
        r
    );
}
async fn dispatch(f: &Fixture) -> String {
    let id = text(&f.prepared().await["integration_id"]);
    let permit = f.leased(&id).await;
    assert!(
        f.dispatched(&id, &text(&permit["lease_id"]))
            .await
            .permit
            .is_some()
    );
    id
}
async fn fact(db: &Client, id: &str) -> Value {
    scalar(
        db,
        "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
        &[&id],
    )
    .await
}
async fn set_fact(db: &Client, id: &str, body: &Value) {
    one(
        db,
        "UPDATE awr_team.delivery_facts SET envelope_json=$2 WHERE id=$1",
        &[&id, body],
    )
    .await
}
async fn extra(db: &Client, r: &Value, proof: &Value, n: usize) {
    let reference = format!("fixture://independent/{n}");
    let mut body = proof.clone();
    body["record"]["data"]["observation_reference"] = json!(&reference);
    serde_json::from_value::<DeliveryEnvelope>(body.clone())
        .unwrap()
        .validate()
        .unwrap();
    let slot = request_hash(&json!(["integration_content_proof", reference])).unwrap();
    let id = format!("extra-{n}");
    one(db,"INSERT INTO awr_team.delivery_facts (tenant_id,project_id,id,inbox_id,slot,envelope_json) VALUES ($1,$2,$3,$4,$5,$6)",
        &[&TENANT,&PROJECT,&id,&text(&r["receipt_id"]),&slot,&body]).await;
}
#[tokio::test]
async fn event_retry_counts_listed_and_extra_proofs_at_32_and_33() {
    let f = setup_simulated_content_integration().await;
    let id = dispatch(&f).await;
    let mut records = f.rewritten_records(&id);
    records.insert(0, check_record(&f, "proof-limit"));
    let (req, r) = batch(&f, "proof-limit", records).await;
    let proof = fact(&f.admin, &text(&r["fact_ids"][2])).await;
    for n in 1..=31 {
        extra(&f.admin, &r, &proof, n).await;
    }
    assert_eq!(
        retry(&f, &req, "32").await.unwrap()["data"]["observation_receipt"],
        r
    );
    assert_eq!(check_views(&f, &r, "proof-limit").await, [true; 4]);
    extra(&f.admin, &r, &proof, 32).await;
    assert!(matches!(
        retry(&f, &req, "33").await,
        Err(PgError::SourceDivergence)
    ));
    assert_eq!(check_views(&f, &r, "proof-limit").await, [false; 4]);
    one(
        &f.admin,
        "DELETE FROM awr_team.delivery_facts WHERE id='extra-32'",
        &[],
    )
    .await;
    let ok = fact(&f.admin, "extra-1").await;
    for (kind, bad) in [
        (
            "invalid-envelope",
            json!({"record":{"kind":"integration_content_proof"}}),
        ),
        ("wrong-slot", proof.clone()),
        ("wrong-kind", fact(&f.admin, &text(&r["fact_ids"][0])).await),
    ] {
        set_fact(&f.admin, "extra-1", &bad).await;
        assert!(matches!(
            retry(&f, &req, kind).await,
            Err(PgError::SourceDivergence)
        ));
        assert_eq!(check_views(&f, &r, "proof-limit").await, [false; 4]);
    }
    set_fact(&f.admin, "extra-1", &ok).await;
    assert_eq!(
        retry(&f, &req, "restored-32").await.unwrap()["data"]["observation_receipt"],
        r
    );
    let mut wrong_order = req.clone();
    wrong_order.records.swap(0, 1);
    assert!(matches!(
        retry(&f, &wrong_order, "different-input").await,
        Err(PgError::IdempotencyConflict)
    ));
}

#[tokio::test]
async fn matching_unlisted_proof_cannot_replace_an_observation_peer() {
    let f = setup_simulated_content_integration().await;
    let id = dispatch(&f).await;
    let mut records = f.rewritten_records(&id);
    let proof = DeliveryEnvelope {
        record: records.pop().unwrap(),
        protocol: DELIVERY_PROTOCOL.into(),
        protocol_version: DELIVERY_PROTOCOL_VERSION,
    };
    let (req, r) = batch(&f, "no-listed-proof", records).await;
    let body = json!(proof);
    let slot = request_hash(&json!([
        "integration_content_proof",
        body["record"]["data"]["observation_reference"]
    ]))
    .unwrap();
    one(&f.admin,"INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json) VALUES($1,$2,'matched-peer',$3,$4,$5)",
       &[&TENANT,&PROJECT,&text(&r["receipt_id"]),&slot,&body]).await;
    assert!(matches!(
        retry(&f, &req, "matching-unlisted").await,
        Err(PgError::SourceDivergence)
    ));
    let confirmation = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("missing-listed", &id, &text(&r["fact_ids"][0])),
        )
        .await;
    println!(
        "matching extra proof confirmation={}",
        outcome(&confirmation)
    );
    assert!(confirmation.is_err());
}
#[tokio::test]
async fn original_event_and_journal_receipts_must_describe_the_same_observation() {
    let f = setup_simulated_content_integration().await;
    let (req, r) = batch(
        &f,
        "receipt-identity",
        vec![check_record(&f, "receipt-identity")],
    )
    .await;
    let mut discrepancies = vec![];
    for j in [true, false] {
        let (key, body) = original(&f, &r, j).await;
        for (field, other) in [
            ("event_id", json!("unrelated-observation")),
            ("input_digest", json!("1".repeat(64))),
            ("notification_id", json!("other-notification")),
            ("candidate_digest", json!("2".repeat(64))),
        ] {
            let tag = format!("{}-{field}", if j { "journal" } else { "event" });
            let mut changed = body.clone();
            let d = if j {
                &mut changed["data"]
            } else {
                &mut changed
            };
            assert_ne!(d["observation_receipt"][field], other);
            d["observation_receipt"][field] = other;
            replace_record(&f.admin, j, &key, &changed).await;
            let retried = retry(&f, &req, &tag).await;
            let views = check_views(&f, &r, "receipt-identity").await;
            let exact = f
                .store
                .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
                .await
                .unwrap();
            let disagree = retried.as_ref().is_ok_and(|v| {
                v["data"]["observation_receipt"] != exact["data"]["observation_receipt"]
            });
            println!("case={tag} exact_and_event_receipts_differ={disagree}");
            if retried.is_ok() || views.iter().any(|b| *b) {
                discrepancies.push(tag);
            }
        }
        replace_record(&f.admin, j, &key, &body).await;
    }
    assert!(
        discrepancies.is_empty(),
        "conflicting original identities still supplied evidence {discrepancies:?}"
    );
}
#[tokio::test]
async fn a_listed_but_unreadable_proof_cannot_reduce_the_batch_count() {
    let f = setup_simulated_content_integration().await;
    let id = dispatch(&f).await;
    let mut records = f.rewritten_records(&id);
    records.insert(0, check_record(&f, "proof-count"));
    let (req, r) = batch(&f, "proof-count", records).await;
    let pid = text(&r["fact_ids"][2]);
    let proof = fact(&f.admin, &pid).await;
    for n in 0..32 {
        extra(&f.admin, &r, &proof, n).await;
    }
    assert_eq!(check_views(&f, &r, "proof-count").await, [false; 4]);
    let mut unreadable = proof.clone();
    unreadable["record"]["data"]["witness"] = Value::Null;
    set_fact(&f.admin, &pid, &unreadable).await;
    let count=scalar(&f.admin,"SELECT to_jsonb(count(*)) FROM awr_team.delivery_facts WHERE inbox_id=$1 AND envelope_json#>>'{record,kind}'='integration_content_proof'",&[&text(&r["receipt_id"])]).await;
    let views = check_views(&f, &r, "proof-count").await;
    let answer = retry(&f, &req, "listed-unreadable").await;
    println!(
        "persisted_proof_rows={count} listed_decodes=false retry={} views={views:?}",
        outcome(&answer)
    );
    assert_eq!(count, 33);
    assert!(matches!(answer, Err(PgError::SourceDivergence)));
    assert_eq!(
        views, [false; 4],
        "losing a listed proof's payload must not restore verification credit"
    );
}

#[tokio::test]
async fn publication_rechecks_original_before_prepare_and_before_file_write() {
    let p = publication::setup_publisher().await;
    let initial = p.bytes();
    let item = p
        .admin
        .query_one(
            "SELECT id,payload_json FROM awr_team.events WHERE event_type='delivery.facts.ingest'",
            &[],
        )
        .await
        .unwrap();
    let event: String = item.get(0);
    let body: Value = item.get(1);
    let mut broken = body.clone();
    broken["event_replayed"] = json!("false");
    let request = p.request("source-check").await;
    replace_record(&p.admin, false, &event, &broken).await;
    let before = effects(&p.admin).await;
    let bad = p
        .store
        .prepare_source_publication(TENANT, PROJECT, A, request.clone())
        .await;
    println!("publication invalid original prepare={}", outcome(&bad));
    assert!(matches!(bad, Err(PgError::EvidenceInvalid)));
    assert_eq!(effects(&p.admin).await, before);
    assert_eq!(p.bytes(), initial);
    replace_record(&p.admin, false, &event, &body).await;
    let valid = p
        .store
        .prepare_source_publication(TENANT, PROJECT, A, request)
        .await
        .unwrap();
    let step = p.step(&valid["data"], "source-apply");
    let planned = p.after_bytes(&valid["data"]).await;
    assert_ne!(planned, initial);
    replace_record(&p.admin, false, &event, &broken).await;
    let before = effects(&p.admin).await;
    let write = p
        .store
        .write_source_publication(TENANT, PROJECT, A, step.clone())
        .await;
    println!(
        "publication invalid original write={} unchanged={}",
        outcome(&write),
        initial == p.bytes()
    );
    assert!(write.is_err());
    assert_eq!(p.bytes(), initial);
    assert_eq!(before, effects(&p.admin).await);
    replace_record(&p.admin, false, &event, &body).await;
    p.store
        .write_source_publication(TENANT, PROJECT, A, step.clone())
        .await
        .unwrap();
    assert_eq!(p.bytes(), planned);
    p.store
        .confirm_source_publication(TENANT, PROJECT, A, p.step(&valid["data"], "source-confirm"))
        .await
        .unwrap();
}
async fn refresh(f: &Fixture) -> Value {
    let q = f
        .store
        .sync_intents(TENANT, PROJECT, WORKER, f.set.workstream_id, 64, None)
        .await
        .unwrap();
    q["intents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "refresh" && item["origin"] == "adapter_observation")
        .unwrap()
        .clone()
}
#[tokio::test]
async fn notification_work_change_after_lease_is_checked_before_acknowledgement() {
    let f = setup_simulated_content_integration().await;
    let intent = refresh(&f).await;
    assert_eq!(intent["binding_current"], true);
    let claim = ClaimDeliverySyncIntent {
        request_id: "take-refresh".into(),
        worker_id: "fixture-worker".into(),
        lease_seconds: 90,
        expected_fence: text(&intent["fence"]),
        intent_id: text(&intent["intent_id"]),
        read_set: serde_json::from_value(intent["read_set"].clone()).unwrap(),
    };
    let token = f
        .store
        .claim_sync_intent(TENANT, PROJECT, WORKER, claim)
        .await
        .unwrap()
        .unwrap();
    let note = text(&intent["notification_id"]);
    one(
        &f.admin,
        "UPDATE awr_team.delivery_notifications SET work_id='c' WHERE id=$1",
        &[&note],
    )
    .await;
    assert_eq!(refresh(&f).await["binding_current"], false);
    let before = effects(&f.admin).await;
    let result = f
        .store
        .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, &token)
        .await;
    println!(
        "work changed after claim ack={} unchanged={}",
        outcome(&result),
        before == effects(&f.admin).await
    );
    assert!(result.is_err());
    assert_eq!(effects(&f.admin).await, before);
    one(
        &f.admin,
        "UPDATE awr_team.delivery_notifications SET work_id='a' WHERE id=$1 AND state='pending'",
        &[&note],
    )
    .await;
    f.store
        .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, &token)
        .await
        .unwrap();
    assert_eq!(
        scalar(
            &f.admin,
            "SELECT to_jsonb(state) FROM awr_team.delivery_notifications WHERE id=$1",
            &[&note]
        )
        .await,
        "delivered"
    );
}
async fn inspect_integration(f: &Fixture, id: &str) -> Value {
    f.store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
        .unwrap()
}
async fn finish(f: &Fixture) -> PgResult<Value> {
    call(
        &f.reads,
        SUPERVISOR,
        "complete-verified",
        "delivery.finalize",
        json!({"context_complete":true,"evidence_id":f.evidence["evidence_id"]}),
    )
    .await
}
#[tokio::test]
async fn readable_rewritten_proof_must_still_match_the_confirmed_revision() {
    let f = setup_simulated_content_integration().await;
    let id = dispatch(&f).await;
    let pair = f
        .ingest_records("rewrite-revision", f.rewritten_records(&id))
        .await;
    let confirmed = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-revision", &id, &pair[0]),
        )
        .await
        .unwrap();
    assert_eq!(confirmed["data"]["content_proof"]["fact_id"], pair[1]);
    let original = inspect_integration(&f, &id).await;
    assert_eq!(original["current_binding"], true);
    assert_eq!(five(&f).await["merged"]["status"], "satisfied");
    let stored = fact(&f.admin, &pair[1]).await;
    let mut changed = stored.clone();
    changed["record"]["data"]["result_revision"]["value"] = json!("d".repeat(64));
    serde_json::from_value::<DeliveryEnvelope>(changed.clone())
        .unwrap()
        .validate()
        .unwrap();
    set_fact(&f.admin, &pair[1], &changed).await;
    let before = effects(&f.admin).await;
    let historical = inspect_integration(&f, &id).await;
    for field in [
        "integration_id",
        "integration_request",
        "confirmation_fact_id",
        "state",
        "candidate",
    ] {
        assert_eq!(historical[field], original[field]);
    }
    assert_eq!(historical["current_binding"], false);
    for op in ["work.observe", "work.snapshot", "delivery.neutral.inspect"] {
        let view = read_work(&f, op).await;
        println!(
            "mismatched proof view={op} current={}",
            contains_pair(&view, "current_binding", &json!(true))
        );
        assert!(!contains_pair(&view, "current_binding", &json!(true)));
    }
    let p = five(&f).await;
    let done = finish(&f).await;
    println!(
        "mismatched proof historical={} current_binding={} merged={} finalize={}",
        historical["state"],
        historical["current_binding"],
        p["merged"]["status"],
        outcome(&done)
    );
    assert_ne!(p["merged"]["status"], "satisfied");
    assert!(done.is_err());
    assert_eq!(before, effects(&f.admin).await);
    set_fact(&f.admin, &pair[1], &stored).await;
    assert_eq!(inspect_integration(&f, &id).await["current_binding"], true);
    assert_eq!(finish(&f).await.unwrap()["task_complete"], true);
}
#[tokio::test]
async fn confirmed_merge_loses_credit_when_its_original_record_is_missing() {
    let f = setup_simulated_content_integration().await;
    let id = dispatch(&f).await;
    let (req, r) = batch(
        &f,
        "integrated",
        vec![f.observation(&id, IntegrationOutcome::Applied)],
    )
    .await;
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirmed-merge", &id, &text(&r["fact_ids"][0])),
        )
        .await
        .unwrap();
    assert_eq!(five(&f).await["merged"]["status"], "satisfied");
    for j in [true, false] {
        let (key, v) = original(&f, &r, j).await;
        replace_record(&f.admin, j, &key, &json!({})).await;
        let state = effects(&f.admin).await;
        let p = five(&f).await;
        let attempt = retry(
            &f,
            &req,
            if j {
                "missing-request"
            } else {
                "missing-event"
            },
        )
        .await;
        let done = finish(&f).await;
        println!(
            "missing_original journal={j} merged={} retry={} finalize={}",
            p["merged"]["status"],
            outcome(&attempt),
            outcome(&done)
        );
        assert!(matches!(attempt, Err(PgError::SourceDivergence)));
        assert_ne!(p["merged"]["status"], "satisfied");
        assert!(done.is_err());
        assert_eq!(effects(&f.admin).await, state);
        replace_record(&f.admin, j, &key, &v).await;
    }
    assert_eq!(finish(&f).await.unwrap()["task_complete"], true);
}
async fn query_outcome(f: &Fixture, key: &str) -> PgResult<Value> {
    let mut q = query("delivery.neutral.outcome");
    q.work_id = Some("a".into());
    q.request_id = Some(key.to_owned());
    f.reads
        .query(TENANT, PROJECT, A, q)
        .await
        .map(|v| v["data"].clone())
}
#[tokio::test]
async fn outcome_and_exact_retry_require_an_object_with_boolean_false() {
    let f = setup_content_integration().await;
    let key = &f.selection.request_id;
    let before = effects(&f.admin).await;
    let live = query_outcome(&f, key).await.unwrap();
    let original = &live["receipt"];
    assert_eq!(live["outcome"], "committed");
    assert_eq!(
        query_outcome(&f, "unissued-key").await.unwrap()["outcome"],
        "unknown"
    );
    for v in [
        json!({}),
        json!([]),
        json!([original]),
        json!("false"),
        Value::Null,
        json!(42),
        json!(true),
        json!({"replayed":0,"work_id":"a"}),
        json!({"replayed":"false","work_id":"a"}),
        json!({"replayed":null,"work_id":"a"}),
        json!({"replayed":true,"work_id":"a"}),
    ] {
        replace_record(&f.admin, true, key, &v).await;
        let query = query_outcome(&f, key).await;
        let replay = f
            .store
            .select_candidate(TENANT, PROJECT, A, f.selection.clone())
            .await;
        println!(
            "object={} marker={} query={} exact={}",
            v.is_object(),
            v["replayed"],
            outcome(&query),
            outcome(&replay)
        );
        assert!(matches!(query, Err(PgError::SourceDivergence)));
        assert!(matches!(replay, Err(PgError::SourceDivergence)));
    }
    replace_record(&f.admin, true, key, original).await;
    assert_eq!(live, query_outcome(&f, key).await.unwrap());
    assert_eq!(before, effects(&f.admin).await);
}
#[tokio::test]
async fn committed_outcome_should_identify_the_queried_request() {
    let f = setup_content_integration().await;
    let key = &f.selection.request_id;
    let live = query_outcome(&f, key).await.unwrap();
    let mut body = live["receipt"].clone();
    body["request_id"] = json!("another-request");
    replace_record(&f.admin, true, key, &body).await;
    let response = query_outcome(&f, key).await;
    if let Ok(v) = &response {
        println!(
            "outcome={} queried={} returned_receipt_request={}",
            v["outcome"], v["request_id"], v["receipt"]["request_id"]
        );
    }
    assert!(
        matches!(response, Err(PgError::SourceDivergence)),
        "receipt names a different command"
    );
}

// Reverse both changes made by migration 77 on a populated fixture to exercise old row shapes.
async fn restore_v76_constraint(db: &Client) {
    db.batch_execute("BEGIN;
        ALTER TABLE awr_team.execution_receipts DROP CONSTRAINT execution_receipts_receipt_kind_check;
        ALTER TABLE awr_team.execution_receipts ADD CONSTRAINT execution_receipts_receipt_kind_check
            CHECK(receipt_kind IN ('caller_asserted','trusted_executor','reconcile'));
        UPDATE awr_team.schema_state SET version=76 WHERE component='awr_team';
        COMMIT").await.unwrap();
}
#[tokio::test]
async fn real_historical_ddl_76_to_77_is_transactional() {
    let (_guard, db, _) = common::historical_team_schema(68).await;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    // The production migration sequence goes directly from 68 to 70.
    for v in 70..=76 {
        let file = std::fs::read_dir(dir.clone())
            .unwrap()
            .map(|p| p.unwrap().path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains(&format!("0000{v}_"))
            })
            .unwrap();
        db.batch_execute(&std::fs::read_to_string(file).unwrap())
            .await
            .unwrap();
    }
    let original = schema(&db).await;
    assert_eq!(original["version"], 76);
    assert!(!text(&original["constraint"]).contains("caller_observation"));
    db.batch_execute(
        "ALTER TABLE awr_team.schema_state ADD CONSTRAINT frozen_version CHECK(version<77)",
    )
    .await
    .unwrap();
    let error = migrate(&db).await.unwrap_err();
    assert!(
        matches!(&error,PgError::Db(e) if e.as_db_error().and_then(|d|d.constraint())==Some("frozen_version"))
    );
    db.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(schema(&db).await, original);
    db.batch_execute("ALTER TABLE awr_team.schema_state DROP CONSTRAINT frozen_version")
        .await
        .unwrap();
    migrate(&db).await.unwrap();
    let current = schema(&db).await;
    assert_eq!(current["version"], 77);
    assert!(text(&current["constraint"]).contains("caller_observation"));
    println!(
        "historical DDL through 76 rollback preserved version and constraint, retry reached 77"
    );
}

#[tokio::test]
async fn completion_requires_counters_supported_by_the_retained_session_and_claim() {
    let mut unexpected = vec![];
    for field in [
        "/session_version",
        "/workspace_settlement/expected_lease_version",
    ] {
        let f = setup_content_integration().await;
        let root = first_run(&f).await;
        f.integrate().await;
        let retained = scalar(
            &f.admin,
            "SELECT jsonb_build_array(s.session_version,c.lease_version) FROM awr_team.sessions s
            JOIN awr_team.claims c ON c.session_id=s.id WHERE s.id='session-a' AND c.id=$1",
            &[&f.selection.claim_id],
        )
        .await;
        let rid = text(&root["receipt_id"]);
        let mut p = payload(&f.admin, &rid).await;
        assert!(retained[0].as_i64().unwrap() < 900001 && retained[1].as_i64().unwrap() < 900001);
        let old = p.pointer(field).unwrap().clone();
        *p.pointer_mut(field).unwrap() = json!("900001");
        rewrite(&f.admin, &rid, &p).await;
        let before = effects(&f.admin).await;
        let done = finish(&f).await;
        let after = effects(&f.admin).await;
        println!(
            "field={field} retained_session_lease={retained} recorded={old} changed=900001 finalize={} task_complete={} completion_rows={}=>{}",
            outcome(&done),
            done.as_ref().is_ok_and(|r| r["task_complete"] == true),
            before[6],
            after[6]
        );
        if done.is_ok() {
            unexpected.push(field);
        } else {
            assert_eq!(before, after);
        }
    }
    assert!(
        unexpected.is_empty(),
        "completion credited a counter beyond retained history {unexpected:?}"
    );
}
#[tokio::test]
async fn successful_recovery_paths_must_fit_the_declared_scope() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = start(f).await;
    let p = report(f, &run, 0, false).await;
    operator(f).await;
    let outside = json!(["src/billing/ledger.json"]);
    let invalid=call(&f.reads,SUPERVISOR,"out-of-scope","execution.reconcile",json!({
        "execution_id":p["execution_id"],"expected_execution_version":p["execution_version"],
        "reviewed_receipt_id":p["receipt_id"],"clear_recovery_block":true,
        "facts":{"outcome":"succeeded","input_digest":INPUT,"output_digest":result_digest(f),
        "environment_digest":"c".repeat(64),"executor_stopped":true,"observed_paths":outside,"note":"Checked output location."}
    })).await;
    println!(
        "scope=src/api proposed={outside} writer={}",
        outcome(&invalid)
    );
    assert!(matches!(invalid, Err(PgError::ScopeExceeded)));
    let end = reconcile(f, &p, "within-scope", true, true).await;
    let c = Change::prepare(&x).await;
    let id = text(&end["receipt_id"]);
    let mut stored = payload(&f.admin, &id).await;
    assert_eq!(stored["scope_violation"], false);
    stored["observed_paths"] = outside.clone();
    rewrite(&f.admin, &id, &stored).await;
    one(
        &f.admin,
        "UPDATE awr_team.executions SET observed_paths_json=$2 WHERE id=$1",
        &[&text(&end["execution_id"]), &outside],
    )
    .await;
    assert!(
        !c.apply(&f.admin, "outside-declared-scope-with-false-flag")
            .await
    );
}
#[tokio::test]
async fn settled_direct_history_requires_consistent_lease_observation_shape() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let root = first_run(f).await;
    let rid = text(&root["receipt_id"]);
    let mut p = payload(&f.admin, &rid).await;
    assert_eq!(p["settlement_policy"]["mode"], "independent_workspace_v1");
    assert!(p.get("lease_observation").is_none());
    p["lease_observation"] = json!({"basis":"expired_current","observed_at":"2026-01-01T00:00:01Z","expires_at":"2026-01-01T00:00:00Z"});
    rewrite(&f.admin, &rid, &p).await;
    f.check("verify-observation", VerificationOutcome::Passed)
        .await;
    let prepare = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    println!(
        "v1-with-expired-lease-observation prepare={}",
        outcome(&prepare)
    );
    assert!(matches!(prepare, Err(PgError::EvidenceInvalid)));
    let change = Change::prepare(&x).await;
    assert!(!change.apply(&f.admin, "v1-with-v2-lease-observation").await);
}
#[tokio::test]
async fn repeated_report_replay_keeps_one_receipt_and_the_previous_link() {
    let f = setup_content_integration().await;
    let e = start(&f).await;
    let root = report(&f, &e, 0, false).await;
    let p = prepare(&f.reads, A, "a").await;
    let cmd = command(
        &p,
        "repeated-report",
        "execution.report",
        json!({
        "session_id":"session-a","expected_session_version":"1",
        "execution_id":root["execution_id"],"expected_execution_version":root["execution_version"],
        "outcome":"unknown","observed_paths":[],"note":"Additional check pending."}),
    );
    let channel = f.reads.commands();
    let first = channel
        .execute(TENANT, PROJECT, A, cmd.clone())
        .await
        .unwrap();
    let before = effects(&f.admin).await;
    let duplicate = channel
        .execute(TENANT, PROJECT, A, cmd.clone())
        .await
        .unwrap();
    assert_eq!(duplicate["replayed"], true);
    assert_eq!(duplicate["receipt"], first["receipt"]);
    let mut changed = cmd;
    changed.args["note"] = json!("Different observation.");
    let other = channel.execute(TENANT, PROJECT, A, changed).await;
    assert!(other.is_err());
    assert_eq!(effects(&f.admin).await, before);
    let data = &first["receipt"]["data"];
    assert_eq!(data["receipt_kind"], "caller_observation");
    let actual = payload(&f.admin, &text(&data["receipt_id"])).await;
    assert_eq!(actual["reviewed_receipt_id"], root["receipt_id"]);
    println!(
        "exact_replay=true changed_input={} unchanged=true",
        outcome(&other)
    );
}

// Check that a discrepancy in the confirmation batch also prevents durable completion.
async fn confirm_observation(f: &Fixture, id: &str, receipt: &Value) -> Value {
    let confirmation = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-for-completion", id, &text(&receipt["fact_ids"][0])),
        )
        .await
        .unwrap();
    assert_eq!(inspect_integration(f, id).await["current_binding"], true);
    assert_eq!(five(f).await["merged"]["status"], "satisfied");
    confirmation["data"].clone()
}

async fn completion_command(f: &Fixture, request: &str) -> WorkstreamCommand {
    command(
        &prepare(&f.reads, SUPERVISOR, "a").await,
        request,
        "delivery.finalize",
        json!({
            "session_id":"session-supervisor","expected_session_version":"1",
            "context_complete":true,"evidence_id":f.evidence["evidence_id"]
        }),
    )
}

async fn verify_withdrawal(f: &Fixture, id: &str, cmd: WorkstreamCommand, case: &str) -> bool {
    let before = effects(&f.admin).await;
    let inspected = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await;
    let binding = inspected
        .as_ref()
        .is_ok_and(|r| r["current_binding"] == true);
    let merged = five(f).await["merged"]["status"].clone();
    let done = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, SUPERVISOR, cmd)
        .await;
    let after = effects(&f.admin).await;
    let complete = done
        .as_ref()
        .is_ok_and(|v| v["receipt"]["data"]["task_complete"] == true);
    println!(
        "case={case} inspection={} current_binding={binding} merged={merged} finalize={} task_complete={complete} completion_rows={}=>{}",
        outcome(&inspected),
        outcome(&done),
        before[6],
        after[6]
    );
    if done.is_err() {
        assert_eq!(before, after);
    } else {
        assert!(complete);
        assert_eq!(before[6], 0);
        assert_eq!(after[6], 1);
    }
    !binding && merged != "satisfied" && done.is_err()
}

#[tokio::test]
async fn verified_completion_checks_the_candidate_in_both_originals() {
    let mut discrepancies = Vec::new();
    for journal in [true, false] {
        let f = setup_simulated_content_integration().await;
        let id = dispatch(&f).await;
        let (_, r) = batch(
            &f,
            "applied-original",
            vec![f.observation(&id, IntegrationOutcome::Applied)],
        )
        .await;
        confirm_observation(&f, &id, &r).await;
        let (key, actual) = original(&f, &r, journal).await;
        let cmd = completion_command(&f, "finalize-original").await;
        let mut changed = actual.clone();
        let embedded = if journal {
            &mut changed["data"]
        } else {
            &mut changed
        };
        assert_eq!(embedded["observation_receipt"], r);
        assert_ne!(r["candidate_digest"], json!("2".repeat(64)));
        embedded["observation_receipt"]["candidate_digest"] = json!("2".repeat(64));
        replace_record(&f.admin, journal, &key, &changed).await;
        let label = if journal {
            "journal-candidate"
        } else {
            "event-candidate"
        };
        if !verify_withdrawal(&f, &id, cmd, label).await {
            discrepancies.push(label);
        } else {
            replace_record(&f.admin, journal, &key, &actual).await;
            assert_eq!(finish(&f).await.unwrap()["task_complete"], true);
        }
    }
    assert!(
        discrepancies.is_empty(),
        "candidate differences retained credit {discrepancies:?}"
    );
}

#[tokio::test]
async fn verified_completion_counts_all_listed_proofs_even_on_an_exact_revision() {
    let f = setup_simulated_content_integration().await;
    let id = dispatch(&f).await;
    let mut records = f.rewritten_records(&id);
    records[0] = f.observation(&id, IntegrationOutcome::Applied);
    let DeliveryRecord::IntegrationContentProof(other) = &mut records[1] else {
        unreachable!()
    };
    other.observation_reference = "fixture://different-revision".into();
    let (req, r) = batch(&f, "exact-and-secondary", records).await;
    let pid = text(&r["fact_ids"][1]);
    let proof = fact(&f.admin, &pid).await;
    for n in 0..31 {
        extra(&f.admin, &r, &proof, n).await;
    }
    let confirmed = confirm_observation(&f, &id, &r).await;
    assert_eq!(confirmed["content_proof"]["basis"], "exact_revision");
    let cmd = completion_command(&f, "finalize-exact").await;
    extra(&f.admin, &r, &proof, 31).await;
    assert!(verify_withdrawal(&f, &id, cmd.clone(), "33-readable").await);
    let mut changed = proof.clone();
    changed["record"]["data"]["witness"] = Value::Null;
    assert!(serde_json::from_value::<DeliveryEnvelope>(changed.clone()).is_err());
    set_fact(&f.admin, &pid, &changed).await;
    assert!(matches!(
        retry(&f, &req, "unreadable-secondary").await,
        Err(PgError::SourceDivergence)
    ));
    assert!(
        verify_withdrawal(&f, &id, cmd, "33-with-unreadable-secondary").await,
        "a listed proof with a missing witness restored credit to the batch"
    );
}

#[tokio::test]
async fn verified_rewritten_revision_with_31_distinct_supplements_can_complete() {
    let f = setup_simulated_content_integration().await;
    let id = dispatch(&f).await;
    let (req, r) = batch(&f, "revision-with-extras", f.rewritten_records(&id)).await;
    let proof = fact(&f.admin, &text(&r["fact_ids"][1])).await;
    for n in 0..31 {
        extra(&f.admin, &r, &proof, n).await;
    }
    assert_eq!(
        retry(&f, &req, "all-proofs").await.unwrap()["data"]["observation_receipt"],
        r
    );
    let c = confirm_observation(&f, &id, &r).await;
    assert_eq!(c["content_proof"]["fact_id"], r["fact_ids"][1]);
    assert_eq!(finish(&f).await.unwrap()["task_complete"], true);
    assert_eq!(effects(&f.admin).await[6], 1);
    println!(
        "rewritten proof_count=32 original_proof_selected=true current_binding=true merged=satisfied task_complete=true"
    );
}
