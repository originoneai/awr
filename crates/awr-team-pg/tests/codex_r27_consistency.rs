//! Independent Round 27 consistency checks. Run serially with the pg-tests feature.
//! All changes to persisted examples are confined to the shared test fixture's fresh database.
#![cfg(feature = "pg-tests")]
#![allow(clippy::await_holding_lock)]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance;
mod common;
#[path = "fixtures/scoped_runner.rs"]
mod controlled_runner;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;

use acceptance::SourceFixture;
use awr_team::{SourceActivationPlan, delivery::*};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{CONTENT, Fixture, INPUT, SUPERVISOR, WORKER};
use serde_json::{Value, json};
use tokio_postgres::{Client, types::ToSql};

fn s(v: &Value) -> &str {
    v.as_str().expect("expected string field")
}
fn status<T>(answer: &PgResult<T>) -> String {
    match answer {
        Ok(_) => "ok".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn edit(db: &Client, sql: &str, p: &[&(dyn ToSql + Sync)]) {
    assert_eq!(
        db.execute(sql, p).await.unwrap(),
        1,
        "expected one fixture row for {sql}"
    );
}
async fn counts(db: &Client) -> Value {
    db.query_one(
        "SELECT jsonb_build_array(project_revision,active_snapshot_id,
    (SELECT count(*) FROM awr_team.completion_receipts),
    (SELECT count(*) FROM awr_team.delivery_sync_requests),
    (SELECT count(*) FROM awr_team.events),
    (SELECT count(*) FROM awr_team.delivery_integration_intents),
    (SELECT count(*) FROM awr_team.delivery_notifications),
    (SELECT count(*) FROM awr_team.delivery_sync_intents)) FROM awr_team.projects WHERE id=$1 AND tenant_id=$2",
        &[&PROJECT,&TENANT],
    )
    .await
    .unwrap()
    .get(0)
}
async fn act(r: &WorkstreamReadStore, who: &str, op: &str, mut args: Value) -> PgResult<Value> {
    let prepared = prepare(r, who, "a").await;
    args["session_id"] = json!(if who == SUPERVISOR {
        "session-supervisor"
    } else {
        "session-a"
    });
    args["expected_session_version"] = json!("1");
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "execution.reconcile"
    ) {
        args["expected_work_version"] = prepared["data"]["runtime"]["work_version"].clone();
    }
    let cmd = command(&prepared, &format!("r27-{}", awr_core::Id::new()), op, args);
    r.commands()
        .execute(TENANT, PROJECT, who, cmd)
        .await
        .map(|r| r["receipt"]["data"].clone())
}
fn follow(run: &Value, mut body: Value) -> Value {
    body["execution_id"] = run["execution_id"].clone();
    body["expected_execution_version"] = run["execution_version"].clone();
    body
}
async fn cancel(r: &WorkstreamReadStore, run: &Value) -> Value {
    let mut next = act(r, A, "execution.cancel", follow(run, json!({})))
        .await
        .unwrap();
    assert_eq!(next["stop_confirmed"], false);
    assert_eq!(
        next["execution_version"],
        (s(&run["execution_version"]).parse::<u64>().unwrap() + 1).to_string()
    );
    next["receipt_id"] = run["receipt_id"].clone();
    next
}
fn claim(f: &Fixture) -> Value {
    let sel = &f.selection;
    json!({"claim_id":sel.claim_id,"expected_lease_version":sel.lease_version,"expected_fence":sel.fence})
}
async fn start(f: &Fixture) -> Value {
    let mut args = claim(f);
    args["input_digest"] = json!(INPUT);
    args["declared_scope"] = json!(["src/api"]);
    let intent = act(&f.reads, A, "execution.prepare", args).await.unwrap();
    let mut begin = follow(&intent, claim(f));
    begin["execution_mode"] = json!("caller_managed");
    act(&f.reads, A, "execution.start", begin).await.unwrap()
}
fn package(f: &Fixture) -> &str {
    &f.selection.candidate.manifest.entries[0].sha256
}
fn facts(f: &Fixture, stop: bool) -> Value {
    json!({"outcome":"succeeded","input_digest":INPUT,"environment_digest":"c".repeat(64),
        "output_digest":package(f),"observed_paths":["src/api/result.json"],
        "executor_stopped":stop,"note":"Checked the generated package and workspace state."})
}
async fn report(f: &Fixture, run: &Value, stop: bool) -> Value {
    let mut dec = claim(f);
    dec.as_object_mut().unwrap().extend(
        json!({"workspace_id":"synthetic-workspace-a",
        "input_digest":INPUT,"no_external_effects":true,"environment_digest":"c".repeat(64),
        "executor_stopped":stop})
        .as_object()
        .unwrap()
        .clone(),
    );
    act(&f.reads,A,"execution.report",follow(run,json!({"outcome":"succeeded",
        "output_digest":package(f),"observed_paths":["src/api/result.json"],
        "note":"Read the generated package in the independent workspace.","workspace_settlement":dec}))).await.unwrap()
}
async fn reconcile(f: &Fixture, run: &Value, done: bool) -> Value {
    let result=act(&f.reads,SUPERVISOR,"execution.reconcile",follow(run,json!({
        "facts":facts(f,done),"clear_recovery_block":done,"reviewed_receipt_id":run["receipt_id"]
    }))).await.unwrap();
    assert_eq!(result["effects_settled"], done);
    result
}
async fn operator(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.workstream_grants SET can_manage=TRUE,can_reconcile_execution=TRUE WHERE actor_id='supervisor';
        UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor';
        UPDATE awr_team.actors SET kind='human' WHERE id='supervisor'").await.unwrap();
}
async fn approve(f: &mut Fixture, done: &Value) {
    let ev = act(
        &f.reads,
        A,
        "evidence.submit",
        json!({"artifact_text":CONTENT,"dirty_tree":false,
        "input_digest":INPUT,"execution_id":done["execution_id"],"payload":{"passed":true,
        "output_digest":package(f),"delivery_candidate_digest":f.request.candidate_digest}}),
    )
    .await
    .unwrap();
    let rev = act(
        &f.reads,
        A,
        "review.open",
        json!({"evidence_id":ev["evidence_id"]}),
    )
    .await
    .unwrap();
    f.request.evidence_id = s(&ev["evidence_id"]).into();
    f.request.review_round_id = s(&rev["round_id"]).into();
    f.evidence = ev;
    f.request.review_decision_id.clear();
    f.approve_source_review_with_key("review-r27").await;
    f.check("package-r27", VerificationOutcome::Passed).await;
}
async fn initial_run(f: &Fixture) -> Value {
    f.admin.query_one("SELECT jsonb_build_object('execution_id',execution_id,'receipt_id',r.id,'execution_version',e.execution_version::text)
        FROM awr_team.execution_receipts r INNER JOIN awr_team.executions e ON e.id=r.execution_id",&[]).await.unwrap().get(0)
}
async fn body(db: &Client, step: &Value) -> Value {
    let row = db
        .query_one(
            "SELECT payload_json,digest FROM awr_team.execution_receipts WHERE id=$1",
            &[&s(&step["receipt_id"])],
        )
        .await
        .unwrap();
    let v: Value = row.get(0);
    assert_eq!(row.get::<_, String>(1), awr_team::request_hash(&v).unwrap());
    v
}
async fn save(db: &Client, step: &Value, v: &Value) {
    edit(
        db,
        "UPDATE awr_team.execution_receipts SET digest=$1,payload_json=$2 WHERE id=$3",
        &[
            &awr_team::request_hash(v).unwrap(),
            v,
            &s(&step["receipt_id"]),
        ],
    )
    .await;
}
async fn versions(db: &Client, run: &Value) -> Vec<i64> {
    db.query("SELECT (payload_json->>'execution_version')::bigint AS n FROM awr_team.execution_receipts WHERE execution_id=$1 ORDER BY n",
        &[&s(&run["execution_id"])]).await.unwrap().iter().map(|row|row.get(0)).collect()
}
async fn add_row(db: &Client, step: &Value, kind: &str, v: &Value) {
    edit(db,"INSERT INTO awr_team.execution_receipts(tenant_id,project_id,id,execution_id,reporter_actor_id,receipt_kind,digest,payload_json)
        SELECT tenant_id,project_id,'r27-extra',execution_id,reporter_actor_id,$1,$2,$3 FROM awr_team.execution_receipts WHERE id=$4",
        &[&kind,&awr_team::request_hash(v).unwrap(),v,&s(&step["receipt_id"])]).await;
}
async fn remove_row(db: &Client) {
    edit(
        db,
        "DELETE FROM awr_team.execution_receipts WHERE id='r27-extra'",
        &[],
    )
    .await
}
async fn expect_final(x: &SourceFixture, allow: bool, label: &str) {
    let old = counts(&x.f.admin).await;
    let result = x
        .try_finalize(&format!("final-{}", awr_core::Id::new()))
        .await;
    let new = counts(&x.f.admin).await;
    println!(
        "completion {label} result={} completion_rows={}=>{}",
        status(&result),
        old[2],
        new[2]
    );
    if allow {
        assert_eq!(result.unwrap()["receipt"]["data"]["task_complete"], true);
        assert_eq!(new[2], 1);
    } else {
        assert!(matches!(result, Err(PgError::EvidenceInvalid)), "{label}");
        assert_eq!(old, new);
        x.assert_no_completion().await;
    }
}
async fn limit_scope(db: &Client, run: &Value) -> (String, Value) {
    let row=db.query_one("SELECT ev.id, ev.payload_json FROM awr_team.events ev JOIN awr_team.executions e ON e.claim_id=ev.payload_json->>'claim_id'
        WHERE e.id=$1 AND ev.work_id='a' ORDER BY ev.project_revision LIMIT 1",&[&s(&run["execution_id"])]).await.unwrap();
    let id: String = row.get(0);
    let before: Value = row.get(1);
    let mut narrower = before.clone();
    narrower["parallel_intent"] =
        json!({"declared_scope":["src/api/reports"],"channel_id":"local"});
    edit(
        db,
        "UPDATE awr_team.events SET payload_json=$1 WHERE id=$2",
        &[&narrower, &id],
    )
    .await;
    (id, before)
}
async fn reset_scope(db: &Client, prior: (String, Value)) {
    edit(
        db,
        "UPDATE awr_team.events SET payload_json=$1 WHERE id=$2",
        &[&prior.1, &prior.0],
    )
    .await;
}
struct Successor(SourceStore, String, SourceActivationPlan);
impl Successor {
    async fn stage(x: &SourceFixture) -> Self {
        act(&x.f.reads, A, "claim.release", claim(&x.f))
            .await
            .unwrap();
        let path = x.root.0.join("ledger.yaml");
        let text = std::fs::read_to_string(&path).unwrap();
        let newer = text.replace("paths: [src/api]", "paths: [src/api, src/reports]");
        assert_ne!(text, newer);
        std::fs::write(path, newer).unwrap();
        let prepared = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(x.f.config.clone());
        let (proposal, _) = store
            .ingest_publish_candidate(IngestRequest {
                files: prepared
                    .files
                    .into_iter()
                    .map(|entry| SourceFile {
                        bytes: entry.bytes,
                        path: entry.path,
                    })
                    .collect(),
                parser_version: prepared.parser_version,
                actor_id: "supervisor".into(),
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
            })
            .await
            .unwrap();
        store
            .approve(
                TENANT,
                PROJECT,
                &proposal.proposal_id,
                "integrator",
                &proposal.manifest_digest,
            )
            .await
            .unwrap();
        Self(
            store,
            proposal.proposal_id,
            SourceActivationPlan {
                approved_candidate_digest: proposal.manifest_digest.clone(),
                candidate_digest: proposal.manifest_digest,
                expected_authority_epoch: proposal.base_epoch,
                parser_version: proposal.parser_version,
            },
        )
    }
    async fn expect(&self, db: &Client, allowed: bool, label: &str) {
        let old = counts(db).await;
        let result = self
            .0
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.1, &self.2)
            .await;
        let new = counts(db).await;
        println!(
            "activation {label} result={} snapshot_changed={} revision={}=>{}",
            status(&result),
            old[1] != new[1],
            old[0],
            new[0]
        );
        if allowed {
            result.unwrap();
            assert_ne!(old[1], new[1]);
        } else {
            assert!(
                matches!(result, Err(PgError::RecoveryBlocked)),
                "{label} should block activation"
            );
            assert_eq!(old, new);
        }
    }
}

#[tokio::test]
async fn direct_membership_and_effective_scope() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = initial_run(f).await;
    let db = &f.admin;
    let base = body(db, &run).await;
    assert_eq!(base["effects_settled"], true);
    assert_eq!(base["artifact_verified"], false);
    assert!(
        !base
            .as_object()
            .unwrap()
            .contains_key("reviewed_receipt_id")
    );
    f.integrate().await;
    for invalid in [json!("other"), json!(45), json!([]), json!(false)] {
        let mut changed = base.clone();
        changed["reviewed_receipt_id"] = invalid;
        save(db, &run, &changed).await;
        expect_final(&x, false, "non-null parent on direct receipt").await;
    }
    save(db, &run, &base).await;
    for k in ["caller_observation", "reconcile", "trusted_executor"] {
        let mut extra = base.clone();
        extra["execution_version"] = json!("1");
        add_row(db, &run, k, &extra).await;
        expect_final(&x, false, &format!("additional {k}")).await;
        remove_row(db).await;
    }
    let scope = limit_scope(db, &run).await;
    expect_final(&x, false, "claim excludes the result file").await;
    reset_scope(db, scope).await;
    expect_final(&x, true, "original scope and absent parent").await;
}
#[tokio::test]
async fn direct_null_parent_completion() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = initial_run(f).await;
    f.integrate().await;
    let mut v = body(&f.admin, &run).await;
    assert!(v.get("reviewed_receipt_id").is_none());
    v["reviewed_receipt_id"] = Value::Null;
    save(&f.admin, &run, &v).await;
    expect_final(&x, true, "single direct receipt with explicit null parent").await;
}
#[tokio::test]
async fn direct_null_parent_activation() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = initial_run(f).await;
    let proposal = Successor::stage(&x).await;
    let mut v = body(&f.admin, &run).await;
    v["reviewed_receipt_id"] = Value::Null;
    save(&f.admin, &run, &v).await;
    proposal
        .expect(
            &f.admin,
            true,
            "single direct receipt with explicit null parent",
        )
        .await;
}

// The first request precedes any receipt. Subsequent ones fall on either side
// of an intermediate review. Only the reports and reviews produce receipts.
async fn interrupted(f: &Fixture) -> Vec<Value> {
    operator(f).await;
    let mut run = start(f).await;
    run = cancel(&f.reads, &run).await;
    run = cancel(&f.reads, &run).await;
    let root = report(f, &run, false).await;
    let pause = cancel(&f.reads, &root).await;
    let again = cancel(&f.reads, &pause).await;
    let observation = report(f, &again, false).await;
    let mid = reconcile(f, &observation, false).await;
    let waiting = cancel(&f.reads, &mid).await;
    let latest = report(f, &waiting, true).await;
    let end = reconcile(f, &latest, true).await;
    let trail = vec![root, observation, mid, latest, end];
    for pair in trail.windows(2) {
        assert_eq!(
            body(&f.admin, &pair[1]).await["reviewed_receipt_id"],
            pair[0]["receipt_id"]
        );
    }
    let sequence = versions(&f.admin, &run).await;
    println!("five cancellation requests, receipt versions={sequence:?}");
    assert_eq!(sequence, [4, 7, 8, 10, 11]);
    trail
}
async fn mismatch_session(db: &Client) {
    edit(db,"INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
        SELECT tenant_id,project_id,'other-work','main','c',actor_id,client_id,'separate-work','active',workstream_id,ownership_version
        FROM awr_team.sessions WHERE id='session-supervisor'",&[]).await;
}
async fn check_operators(x: &SourceFixture, proposal: Option<&Successor>, trail: &[Value]) {
    let db = &x.f.admin;
    mismatch_session(db).await;
    for i in [2, 4] {
        let item = &trail[i];
        let original = body(db, item).await;
        for (key, value) in [
            ("client_id", json!("cli-reviewer")),
            ("session_id", json!("other-work")),
            ("session_id", json!("absent-session")),
            ("actor_kind", json!("agent")),
            ("actor_kind", json!("system")),
            ("session_id", Value::Null),
            ("client_id", json!(17)),
        ] {
            let mut changed = original.clone();
            changed[key] = value.clone();
            save(db, item, &changed).await;
            let label = format!("link {i} {key}={value}");
            match proposal {
                Some(p) => p.expect(db, false, &label).await,
                None => expect_final(x, false, &label).await,
            }
        }
        save(db, item, &original).await;
        let rid = s(&item["receipt_id"]);
        edit(
            db,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id='reviewer' WHERE id=$1",
            &[&rid],
        )
        .await;
        match proposal {
            Some(p) => p.expect(db, false, "different reporter").await,
            None => expect_final(x, false, "different reporter").await,
        }
        edit(
            db,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id='supervisor' WHERE id=$1",
            &[&rid],
        )
        .await;
    }
}
async fn flag(db: &Client, run: &Value, b: bool) {
    edit(
        db,
        "UPDATE awr_team.executions SET cancel_requested=$1 WHERE id=$2",
        &[&b, &s(&run["execution_id"])],
    )
    .await;
}
async fn shift(db: &Client, run: &Value, delta: i64) {
    let mut v = body(db, run).await;
    v["execution_version"] =
        json!((s(&v["execution_version"]).parse::<i64>().unwrap() + delta).to_string());
    save(db, run, &v).await;
    edit(
        db,
        "UPDATE awr_team.executions SET execution_version=execution_version+$1 WHERE id=$2",
        &[&delta, &s(&run["execution_id"])],
    )
    .await;
}
#[tokio::test]
async fn completion_versions_transitions_and_reporters() {
    let mut x = SourceFixture::new(false).await;
    let trail = interrupted(&x.f).await;
    let end = &trail[4];
    approve(&mut x.f, end).await;
    x.f.integrate().await;
    let db = &x.f.admin;
    check_operators(&x, None, &trail).await;
    flag(db, end, false).await;
    expect_final(&x, false, "gaps without cancellation flag").await;
    flag(db, end, true).await;
    let mut earlier = body(db, &trail[2]).await;
    let original = earlier.clone();
    earlier["effects_settled"] = json!(true);
    earlier["executor_stopped"] = json!(true);
    earlier["execution_version"] = json!("9");
    save(db, &trail[2], &earlier).await;
    expect_final(
        &x,
        false,
        "observation immediately follows settled reconciliation",
    )
    .await;
    save(db, &trail[2], &original).await;
    let top = body(db, end).await;
    let mut altered = top.clone();
    altered["execution_version"] = json!("12");
    save(db, end, &altered).await;
    expect_final(&x, false, "latest receipt is not the execution predecessor").await;
    save(db, end, &top).await;
    add_row(db, &trail[2], "reconcile", &original).await;
    expect_final(&x, false, "extra intermediate reconciliation").await;
    remove_row(db).await;
    expect_final(
        &x,
        true,
        "five actual cancellations and both operator sessions valid",
    )
    .await;
}
#[tokio::test]
async fn activation_cancellation_and_reporters() {
    let x = SourceFixture::new(false).await;
    let trail = interrupted(&x.f).await;
    let p = Successor::stage(&x).await;
    check_operators(&x, Some(&p), &trail).await;
    let db = &x.f.admin;
    let mut row = body(db, &trail[2]).await;
    let old = row.clone();
    row["effects_settled"] = json!(true);
    row["executor_stopped"] = json!(true);
    row["execution_version"] = json!("9");
    save(db, &trail[2], &row).await;
    p.expect(db, false, "observation follows settled operator decision")
        .await;
    save(db, &trail[2], &old).await;
    p.expect(
        db,
        true,
        "five actual cancellations and linked operator decisions",
    )
    .await;
}
#[tokio::test]
async fn activation_gap_without_cancel() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let root = report(f, &start(f).await, false).await;
    let top = reconcile(f, &root, true).await;
    let proposal = Successor::stage(&x).await;
    let db = &f.admin;
    assert_eq!(versions(db, &top).await, [2, 3]);
    shift(db, &top, 1).await;
    let state = db
        .query_one(
            "SELECT cancel_requested,execution_version FROM awr_team.executions WHERE id=$1",
            &[&s(&top["execution_id"])],
        )
        .await
        .unwrap();
    assert!(!state.get::<_, bool>(0));
    println!(
        "unsettled caller then reconcile, cancellation=false histories={:?} execution={}",
        versions(db, &top).await,
        state.get::<_, i64>(1)
    );
    proposal
        .expect(db, false, "missing version with no cancellation")
        .await;
}
#[tokio::test]
async fn settlement_disallows_subsequent_gaps() {
    for for_activation in [true, false] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        operator(f).await;
        let root = initial_run(f).await;
        let rejected = act(&f.reads, A, "execution.cancel", follow(&root, json!({}))).await;
        assert!(matches!(rejected, Err(PgError::PreconditionsChanged)));
        let confirm = reconcile(f, &root, true).await;
        let top = reconcile(f, &confirm, true).await;
        let db = &f.admin;
        let proposal = if for_activation {
            Some(Successor::stage(&x).await)
        } else {
            f.integrate().await;
            None
        };
        flag(db, &top, true).await;
        shift(db, &top, 1).await;
        if let Some(p) = &proposal {
            p.expect(db, false, "gap after settled reconcile").await
        } else {
            expect_final(&x, false, "gap after settled reconcile").await
        }
        let saved = body(db, &confirm).await;
        let mut moved = saved.clone();
        moved["execution_version"] = json!("4");
        save(db, &confirm, &moved).await;
        if let Some(p) = &proposal {
            p.expect(db, false, "gap after settled workspace root")
                .await
        } else {
            expect_final(&x, false, "gap after settled workspace root").await
        }
        save(db, &confirm, &saved).await;
        shift(db, &top, -1).await;
        flag(db, &top, false).await;
        if let Some(p) = &proposal {
            p.expect(db, true, "two contiguous confirmations").await
        } else {
            expect_final(&x, true, "two contiguous confirmations").await
        }
    }
}
async fn recovery_only(f: &Fixture) -> [Value; 3] {
    operator(f).await;
    let run = start(f).await;
    let first = reconcile(f, &run, false).await;
    let middle = reconcile(f, &first, false).await;
    let top = reconcile(f, &middle, true).await;
    assert_eq!(versions(&f.admin, &top).await, [2, 3, 4]);
    [first, middle, top]
}
#[tokio::test]
async fn activation_unvisited_recovery_versions_and_null_links() {
    let x = SourceFixture::new(false).await;
    let [first, middle, top] = recovery_only(&x.f).await;
    let db = &x.f.admin;
    let p = Successor::stage(&x).await;
    for step in [&middle, &top] {
        let v = body(db, step).await;
        let mut unlinked = v.clone();
        unlinked["reviewed_receipt_id"] = Value::Null;
        save(db, step, &unlinked).await;
        p.expect(db, false, "null reconciliation link with earlier history")
            .await;
        save(db, step, &v).await;
    }
    let mut unvisited = body(db, &first).await;
    for version in [
        json!(1),
        json!("01"),
        json!("0"),
        json!("+1"),
        json!(" 1"),
        json!("1.0"),
        json!("1000000000000000000"),
        Value::Null,
        json!(false),
        json!("4"),
        json!("5"),
        json!("1"),
    ] {
        unvisited["execution_version"] = version.clone();
        add_row(db, &first, "reconcile", &unvisited).await;
        p.expect(db, false, &format!("unlinked recovery version {version}"))
            .await;
        remove_row(db).await;
    }
    p.expect(db, true, "three connected recovery records").await;
}
#[tokio::test]
async fn activation_duplicate_intermediate_version() {
    let x = SourceFixture::new(false).await;
    let [_, middle, _] = recovery_only(&x.f).await;
    let db = &x.f.admin;
    let p = Successor::stage(&x).await;
    let mut different = body(db, &middle).await;
    different["note"] = json!("Separate record at the same execution version.");
    add_row(db, &middle, "reconcile", &different).await;
    println!(
        "three linked reconciliations with an unvisited record, versions={:?}",
        versions(db, &middle).await
    );
    p.expect(db, false, "two separate recovery receipts at version 3")
        .await;
}

// Only the test runner's provisioned system participant starts this execution.
async fn trusted_start(f: &Fixture) -> Value {
    controlled_runner::trust(&f.admin).await;
    let mut args = claim(f);
    args["input_digest"] = json!(INPUT);
    args["declared_scope"] = json!(["src/api"]);
    let draft = act(&f.reads, A, "execution.prepare", args).await.unwrap();
    let mut next = follow(&draft, claim(f));
    next["execution_mode"] = json!("reference_write_v1");
    next["expected_input_digest"] = json!(INPUT);
    let run = act(&f.reads, A, "execution.start", next).await.unwrap();
    assert_eq!(run["result_authority"], "trusted_executor");
    run
}
async fn attest(f: &Fixture, run: &Value, settle: bool) -> Value {
    let result = act(
        &f.reads,
        A,
        "execution.attest",
        follow(
            run,
            json!({"facts":facts(f,settle),
        "reviewed_receipt_id":run["receipt_id"]}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(result["receipt_kind"], "trusted_executor");
    result
}
#[tokio::test]
async fn trusted_executor_chain_and_operator_recovery() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let start = trusted_start(f).await;
    let first = attest(f, &start, false).await;
    let pause = cancel(&f.reads, &first).await;
    let second = attest(f, &pause, false).await;
    let end = reconcile(f, &second, true).await;
    let db = &f.admin;
    assert_eq!(versions(db, &end).await, [2, 4, 5]);
    let p = Successor::stage(&x).await;
    for current in [&first, &second] {
        let v = body(db, current).await;
        assert_eq!(v["actor_kind"], "system");
        for (key, val) in [
            ("actor_kind", json!("human")),
            ("client_id", json!("cli-supervisor")),
            ("session_id", json!("session-reviewer")),
            ("session_id", json!("unrecorded")),
        ] {
            let mut one = v.clone();
            one[key] = val;
            save(db, current, &one).await;
            p.expect(db, false, &format!("intermediate trusted receipt {key}"))
                .await;
        }
        save(db, current, &v).await;
    }
    p.expect(db, true, "trusted chain and human confirmation")
        .await;
}
#[tokio::test]
async fn trusted_executor_requires_original_system_session() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let start = trusted_start(f).await;
    let end = attest(f, &start, true).await;
    let db = &f.admin;
    let p = Successor::stage(&x).await;
    let mut record = body(db, &end).await;
    assert_eq!(record["execution_session_id"], "session-a");
    record["session_id"] = json!("session-supervisor");
    record["actor_kind"] = json!("human");
    record["client_id"] = json!("cli-supervisor");
    save(db, &end, &record).await;
    edit(
        db,
        "UPDATE awr_team.execution_receipts SET reporter_actor_id='supervisor' WHERE id=$1",
        &[&s(&end["receipt_id"])],
    )
    .await;
    println!(
        "trusted_executor record attributed to an existing human supervisor session on the same work, execution_session_id=session-a"
    );
    p.expect(
        db,
        false,
        "trusted executor belongs to original system session",
    )
    .await;
}
#[tokio::test]
async fn trusted_executor_top_session_fields() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let end = attest(f, &trusted_start(f).await, true).await;
    let db = &f.admin;
    let p = Successor::stage(&x).await;
    let base = body(db, &end).await;
    for (key, v) in [
        ("client_id", json!("cli-reviewer")),
        ("session_id", json!("no-session")),
        ("actor_kind", json!("human")),
    ] {
        let mut item = base.clone();
        item[key] = v;
        save(db, &end, &item).await;
        p.expect(db, false, &format!("top trusted {key}")).await;
    }
    save(db, &end, &base).await;
    p.expect(db, true, "original trusted terminal assertion")
        .await;
}
fn transition() -> Value {
    let rev = |digit: &str| json!({"format":"git_sha256","value":digit.repeat(64),"resource":"local-repository:r27"});
    json!({"kind":"caller_asserted_git_baseline_v1","operation":"fast_forward_only",
        "workspace_before_revision":rev("6"),"imported_revision":rev("7"),"workspace_after_revision":rev("7"),
        "contribution_paths":["src/api/result.txt"]})
}
async fn controlled_history(
    r: &WorkstreamReadStore,
    db: &Client,
    interrupt: bool,
) -> (String, Vec<Value>) {
    controlled_runner::trust(db).await;
    let request = controlled_runner::request(r, controlled_runner::writes()).await;
    let input = request.plan.digest().unwrap();
    let result = r
        .commands()
        .execute(TENANT, PROJECT, A, request.command)
        .await
        .unwrap();
    let mut step = result["receipt"]["data"].clone();
    let mut reports = Vec::new();
    for n in 0..3 {
        if interrupt {
            step = cancel(r, &step).await;
            if n == 1 {
                step = cancel(r, &step).await
            }
        }
        let mut args = follow(
            &step,
            json!({"observed_paths":["src/api/result.txt"],
          "outcome":"unknown","note":format!("Workspace inspection number {n}")}),
        );
        if n == 1 {
            args["baseline_transition"] = transition();
        }
        step = act(r, A, "execution.report", args).await.unwrap();
        assert_eq!(step["state"], "unknown");
        reports.push(step.clone());
    }
    if interrupt {
        step = cancel(r, &step).await;
        step = cancel(r, &step).await;
    }
    let actual = versions(db, &step).await;
    println!(
        "controlled cancel={interrupt} history={actual:?} execution={}",
        step["execution_version"]
    );
    assert_eq!(
        actual,
        if interrupt {
            vec![3, 6, 8]
        } else {
            vec![2, 3, 4]
        }
    );
    reports.push(step);
    (input, reports)
}
async fn available(r: &WorkstreamReadStore, item: &Value) -> bool {
    let mut q = query("execution.inspect");
    q.work_id = Some("a".into());
    q.execution_id = Some(s(&item["execution_id"]).to_owned());
    let read = r.query(TENANT, PROJECT, A, q).await.unwrap();
    read["data"]["controlled_confirmation_available"]
        .as_bool()
        .unwrap()
}
async fn confirm_controlled(
    db: &Client,
    r: &WorkstreamReadStore,
    item: &Value,
    input: &str,
    reviewed: Option<&str>,
    expected: bool,
) {
    let preview = available(r, item).await;
    let mut args = follow(
        item,
        json!({"facts":{"input_digest":input,"output_digest":"e".repeat(64),
        "environment_digest":"f".repeat(64),"note":"Confirmed file creation and process completion.",
        "executor_stopped":true,"outcome":"succeeded","observed_paths":["src/api/result.txt"]}}),
    );
    if let Some(id) = reviewed {
        args["reviewed_receipt_id"] = json!(id);
    }
    let done = act(r, A, "execution.attest", args).await.unwrap();
    let blocked: bool = db
        .query_one(
            "SELECT recovery_blocked FROM awr_team.work_runtime WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    println!(
        "confirmation preview={preview} latest_reviewed={} controlled_clear={} blocked={blocked}",
        reviewed == item["receipt_id"].as_str(),
        done["controlled_recovery_cleared"]
    );
    assert_eq!(done["effects_settled"], true);
    assert_eq!(done["controlled_recovery_cleared"], expected);
    assert_eq!(blocked, !expected);
}
#[tokio::test]
async fn controlled_inspection_rechecks_each_receipt_and_binding() {
    let (_guard, db, _, r) = setup().await;
    let (input, trail) = controlled_history(&r, &db, true).await;
    let item = &trail[3];
    assert!(available(&r, item).await);
    let mut tested = 0;
    for (index, step) in trail[..3].iter().enumerate() {
        let before = body(&db, step).await;
        let mut edits = vec![
            ("effects_settled", json!(true)),
            ("effects_settled", json!("false")),
            ("artifact_verified", json!(true)),
            ("artifact_verified", Value::Null),
            ("terminal_reported", json!(0)),
            ("scope_violation", json!(true)),
            ("observed_paths", json!(["src/api2/result.txt"])),
            ("observed_paths", json!(["src/api/../other"])),
            ("observed_paths", json!([42])),
            ("observed_paths", json!(vec!["src/api/a"; 129])),
            ("note", json!("   ")),
            ("note", json!("x".repeat(4097))),
            ("outcome", json!("complete")),
            ("outcome", json!("succeeded")),
            ("output_digest", json!("g".repeat(64))),
            ("output_digest", json!(true)),
            ("execution_version", json!("02")),
            ("baseline_transition", Value::Null),
            (
                "baseline_transition_provenance",
                json!({"origin":"caller_asserted","purpose":"delivery"}),
            ),
        ];
        for k in [
            "settlement_policy",
            "settlement_scope",
            "resource_proof",
            "admission_mode",
            "admission_lease_version",
            "lease_observation",
            "claim_id",
            "fence",
            "session_version",
            "environment_digest",
            "input_digest",
            "work_id",
            "execution_id",
            "workspace_settlement",
        ] {
            edits.push((k, Value::Null));
        }
        if index == 1 {
            let mut b = transition();
            b["contribution_paths"] = json!(["src/api/u", "src/api/u"]);
            edits.push(("baseline_transition", b));
            let mut b = transition();
            b["workspace_after_revision"]["resource"] = json!("local-repository:second");
            edits.push(("baseline_transition", b));
        }
        for (key, value) in edits {
            let mut changed = before.clone();
            changed[key] = value;
            assert_ne!(changed, before);
            save(&db, step, &changed).await;
            assert!(
                !available(&r, item).await,
                "unexpected availability at index {index}, key {key}"
            );
            tested += 1;
        }
        save(&db, step, &before).await;
        assert!(available(&r, item).await);
    }
    let prior = limit_scope(&db, item).await;
    assert!(!available(&r, item).await);
    reset_scope(&db, prior).await;
    let impossible = db
        .execute(
            "UPDATE awr_team.executions SET workspace_effects_settled=TRUE WHERE id=$1",
            &[&s(&item["execution_id"])],
        )
        .await
        .unwrap_err();
    assert_eq!(
        impossible.as_db_error().and_then(|d| d.constraint()),
        Some("executions_workspace_settlement_check")
    );
    println!("database refused workspace settlement on an unknown controlled run");
    for (column, temp, old) in [
        ("state", "'running'", "'unknown'"),
        ("cancel_requested", "FALSE", "TRUE"),
    ] {
        edit(
            &db,
            &format!("UPDATE awr_team.executions SET {column}={temp} WHERE id=$1"),
            &[&s(&item["execution_id"])],
        )
        .await;
        assert!(!available(&r, item).await, "{column}");
        edit(
            &db,
            &format!("UPDATE awr_team.executions SET {column}={old} WHERE id=$1"),
            &[&s(&item["execution_id"])],
        )
        .await;
    }
    let extra = body(&db, &trail[1]).await;
    add_row(&db, &trail[1], "caller_observation", &extra).await;
    assert!(!available(&r, item).await);
    remove_row(&db).await;
    assert!(available(&r, item).await);
    println!(
        "controlled receipt cases refused={tested} plus scope, state, flag and membership checks"
    );
    confirm_controlled(&db, &r, item, &input, item["receipt_id"].as_str(), true).await;
}
#[tokio::test]
async fn controlled_write_rechecks_chain_and_reviewed_id() {
    for case in [
        "valid", "outside", "metadata", "baseline", "stale", "absent", "gap",
    ] {
        let (_guard, db, _, r) = setup().await;
        let (input, trail) = controlled_history(&r, &db, false).await;
        let mut top = trail[3].clone();
        let mut middle = body(&db, &trail[1]).await;
        match case {
            "outside" => middle["observed_paths"] = json!(["src/another/output"]),
            "metadata" => middle["resource_proof"] = json!([]),
            "baseline" => {
                middle
                    .as_object_mut()
                    .unwrap()
                    .remove("baseline_transition_provenance");
            }
            "gap" => {
                shift(&db, &top, 1).await;
                top["execution_version"] = json!("6");
            }
            _ => {}
        }
        save(&db, &trail[1], &middle).await;
        let reviewed = match case {
            "stale" => trail[0]["receipt_id"].as_str(),
            "absent" => None,
            _ => top["receipt_id"].as_str(),
        };
        println!("case {case}");
        assert_eq!(
            available(&r, &top).await,
            matches!(case, "valid" | "absent" | "stale")
        );
        confirm_controlled(&db, &r, &top, &input, reviewed, case == "valid").await;
    }
}
#[tokio::test]
async fn report_without_required_workspace_declaration() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = start(f).await;
    let before = counts(&f.admin).await;
    let res = act(
        &f.reads,
        A,
        "execution.report",
        follow(
            &run,
            json!({"observed_paths":["src/api/result.json"],
        "note":"Finished producing the package.","outcome":"succeeded","output_digest":package(f)}),
        ),
    )
    .await;
    println!(
        "terminal report without workspace declaration={} rows_unchanged={}",
        status(&res),
        before == counts(&f.admin).await
    );
    assert!(res.is_err());
    assert_eq!(before, counts(&f.admin).await);
    assert!(versions(&f.admin, &run).await.is_empty());
    let done = report(f, &run, true).await;
    assert_eq!(done["effects_settled"], true);
    assert_eq!(done["artifact_verified"], false);
    assert_eq!(done["state"], "succeeded");
}

#[path = "fixtures/delivery_publication.rs"]
mod publication;

async fn outcome(r: &WorkstreamReadStore, who: &str, work: &str, key: &str) -> PgResult<Value> {
    let mut q = query("delivery.neutral.outcome");
    q.work_id = Some(work.into());
    q.request_id = Some(key.into());
    r.query(TENANT, PROJECT, who, q)
        .await
        .map(|v| v["data"].clone())
}
async fn journal(db: &Client, key: &str) -> Value {
    db.query_one(
        "SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id=$1",
        &[&key],
    )
    .await
    .unwrap()
    .get(0)
}
async fn journal_set(db: &Client, key: &str, v: &Value) {
    edit(
        db,
        "UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE request_id=$2",
        &[v, &key],
    )
    .await;
}
fn rev(v: &Value) -> i64 {
    s(&v["committed_project_revision"]).parse().unwrap()
}
async fn event_id(db: &Client, v: &Value) -> String {
    db.query_one(
        "SELECT id FROM awr_team.events WHERE project_revision=$1 AND event_index=0",
        &[&rev(v)],
    )
    .await
    .unwrap()
    .get(0)
}
async fn assert_parity<T, F, Fut>(
    db: &Client,
    r: &WorkstreamReadStore,
    caller: &str,
    key: &str,
    repeat: F,
) where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = PgResult<T>>,
{
    let row = journal(db, key).await;
    let op = s(&row["op"]);
    let work = s(&row["work_id"]);
    let eid = event_id(db, &row).await;
    let original = counts(db).await;
    let good = outcome(r, caller, work, key).await.unwrap();
    assert_eq!(good["receipt"], row);
    assert_eq!(good["outcome"], "committed");
    let control = repeat().await;
    assert!(control.is_ok(), "{op} control {}", status(&control));
    let mut total = 0;
    for field in [
        "request_id",
        "op",
        "work_id",
        "workstream_id",
        "committed_project_revision",
    ] {
        for replacement in [None, Some(json!(rev(&row))), Some(json!("different"))] {
            let mut v = row.clone();
            if let Some(repl) = replacement {
                v[field] = repl;
            } else {
                v.as_object_mut().unwrap().remove(field);
            }
            journal_set(db, key, &v).await;
            let got = outcome(r, caller, work, key).await;
            let exact = repeat().await;
            assert!(
                matches!(got, Err(PgError::SourceDivergence))
                    || (field == "work_id" && matches!(got, Err(PgError::Forbidden))),
                "{op} {field} outcome {}",
                status(&got)
            );
            assert!(
                matches!(exact, Err(PgError::SourceDivergence)),
                "{op} {field} exact {}",
                status(&exact)
            );
            total += 1;
        }
    }
    let mut padded = row.clone();
    padded["committed_project_revision"] = json!(format!("0{}", rev(&row)));
    journal_set(db, key, &padded).await;
    assert!(matches!(
        outcome(r, caller, work, key).await,
        Err(PgError::SourceDivergence)
    ));
    assert!(matches!(repeat().await, Err(PgError::SourceDivergence)));
    journal_set(db, key, &row).await;
    let event = db
        .query_one(
            "SELECT actor_id,work_id,workstream_id,event_type FROM awr_team.events WHERE id=$1",
            &[&eid],
        )
        .await
        .unwrap();
    for (index, col) in ["actor_id", "work_id", "workstream_id", "event_type"]
        .iter()
        .enumerate()
    {
        let old: String = event.get(index);
        let other = match *col {
            "actor_id" => if old == "agent" { "reviewer" } else { "agent" }.to_string(),
            "workstream_id" => awr_core::Id::from(2).to_string(),
            "work_id" => if old == "a" { "c" } else { "a" }.to_string(),
            _ => "delivery.unrelated".to_owned(),
        };
        let sql = format!("UPDATE awr_team.events SET {col}=$1 WHERE id=$2");
        edit(db, &sql, &[&other, &eid]).await;
        let read = outcome(r, caller, work, key).await;
        let exact = repeat().await;
        assert!(
            matches!(read, Err(PgError::SourceDivergence)),
            "{op} {col} outcome {}",
            status(&read)
        );
        assert!(
            matches!(exact, Err(PgError::SourceDivergence)),
            "{op} {col} replay {}",
            status(&exact)
        );
        edit(db, &sql, &[&old, &eid]).await;
        total += 1;
    }
    edit(
        db,
        "UPDATE awr_team.events SET event_index=9 WHERE id=$1",
        &[&eid],
    )
    .await;
    assert!(matches!(
        outcome(r, caller, work, key).await,
        Err(PgError::SourceDivergence)
    ));
    assert!(matches!(repeat().await, Err(PgError::SourceDivergence)));
    edit(
        db,
        "UPDATE awr_team.events SET event_index=0 WHERE id=$1",
        &[&eid],
    )
    .await;
    assert_eq!(outcome(r, caller, work, key).await.unwrap()["receipt"], row);
    assert!(repeat().await.is_ok());
    assert_eq!(original, counts(db).await);
    println!(
        "parity {op} original=ok restored=ok rejected_pairs={} revision={} counts_unchanged=true",
        total + 2,
        rev(&row)
    );
}
fn reservation(f: &Fixture, key: &str) -> ReserveDeliveryInspection {
    ReserveDeliveryInspection {
        request_id: key.into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        connector_version: "1".into(),
        lease_seconds: 240,
    }
}
fn ingest(f: &Fixture, inspection: &Value, key: &str) -> IngestDeliveryFacts {
    let record = DeliveryRecord::Verification(VerificationRun {
        run_id: format!("check-{key}"),
        check: "report".into(),
        outcome: VerificationOutcome::Passed,
        provenance: FactProvenance {
            reference: format!("fixture://reviews/{key}"),
            source: FactSource::AdapterObservation,
            recorded_at_unix_ms: 27,
            observed_at_unix_ms: None,
        },
        binding: f.selection.candidate.binding.clone(),
        result_artifact: Some(f.selection.candidate.manifest.entries[0].clone()),
    });
    IngestDeliveryFacts {
        request_id: key.into(),
        connector_id: "git".into(),
        read_set: f.set.clone(),
        event_id: format!("event-{key}"),
        inspection_id: s(&inspection["data"]["inspection_id"]).into(),
        records: vec![DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record,
        }],
    }
}
async fn new_batch(f: &Fixture, key: &str) -> (IngestDeliveryFacts, Value) {
    let ticket = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            reservation(f, &format!("review-{key}")),
        )
        .await
        .unwrap();
    let request = ingest(f, &ticket, key);
    let v = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, request.clone())
        .await
        .unwrap();
    (request, v)
}
macro_rules! parity {
    ($f:expr,$who:expr,$method:ident,$req:expr) => {{
        let ff = &$f;
        let request = &$req;
        assert_parity(&ff.admin, &ff.reads, $who, &request.request_id, || {
            ff.store.$method(TENANT, PROJECT, $who, request.clone())
        })
        .await;
    }};
}
#[tokio::test]
async fn parity_for_selection_inspection_and_ingest() {
    let f = integration_fixture::setup_content_integration().await;
    parity!(f, A, select_candidate, f.selection);
    let reservation = reservation(&f, "reserve-r27");
    let ticket = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, reservation.clone())
        .await
        .unwrap();
    parity!(f, WORKER, reserve_inspection, reservation);
    let request = ingest(&f, &ticket, "27001");
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, request.clone())
        .await
        .unwrap();
    parity!(f, WORKER, ingest_facts, request);
}
#[tokio::test]
async fn parity_for_connector_and_both_route_operations() {
    let (_guard, db, name, r) = fixture::setup_with_assigned_tasks().await;
    fixture::enable_writes(&db).await;
    db.batch_execute("UPDATE awr_team.workstream_grants SET can_manage=TRUE WHERE client_id='cli-a';
    INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES ('reader-tenant','review-worker','system','Review worker','active')").await.unwrap();
    let store =
        DeliverySyncStore::from_config(common::with_app_role(&common::test_config(), &name));
    let set = publication::set(&prepare(&r, A, "a").await);
    let config = ConfigureDeliveryConnector {
        request_id: "register-review".into(),
        read_set: set.clone(),
        expected_connector_version: "0".into(),
        mapping: DeliveryConnectorMapping {
            connector_id: "reports".into(),
            provider: "reference".into(),
            resource: "fixture://reviewed-project".into(),
            principal_actor_id: "review-worker".into(),
            principal_client_id: "review-collector".into(),
            fact_source: FactSource::AdapterObservation,
            enabled: true,
            source_locator: None,
        },
    };
    store
        .configure_connector(TENANT, PROJECT, A, config.clone())
        .await
        .unwrap();
    assert_parity(&db, &r, A, &config.request_id, || {
        store.configure_connector(TENANT, PROJECT, A, config.clone())
    })
    .await;
    let template = ConfigureDeliveryRouteTemplate {
        request_id: "create-route".into(),
        read_set: set,
        template_id: "review".into(),
        expected_template_version: "0".into(),
        source_connector_id: "reports".into(),
        source_connector_version: "1".into(),
        enabled: true,
    };
    store
        .configure_route_template(TENANT, PROJECT, A, template.clone())
        .await
        .unwrap();
    assert_parity(&db, &r, A, &template.request_id, || {
        store.configure_route_template(TENANT, PROJECT, A, template.clone())
    })
    .await;
    db.batch_execute(r#"UPDATE awr_team.project_memberships SET business_roles='["supervisor"]', assignment_grant=TRUE WHERE actor_id='agent';
        UPDATE awr_team.workstream_grants SET can_manage=FALSE WHERE client_id='cli-a'"#).await.unwrap();
    let target = publication::set(&prepare(&r, A, "aa-assigned").await);
    let reuse = ReuseDeliveryRouteTemplate {
        request_id: "select-route".into(),
        read_set: target,
        template_id: "review".into(),
        template_version: "1".into(),
        source_connector_version: "1".into(),
        connector_id: "reports-next".into(),
    };
    store
        .reuse_route_template(TENANT, PROJECT, A, reuse.clone())
        .await
        .unwrap();
    assert_parity(&db, &r, A, &reuse.request_id, || {
        store.reuse_route_template(TENANT, PROJECT, A, reuse.clone())
    })
    .await;
}
#[tokio::test]
async fn parity_for_integration_and_confirmation() {
    let f = integration_fixture::setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = s(&prepared["integration_id"]);
    parity!(f, SUPERVISOR, prepare_integration, f.request);
    let lease = f.lease_request("acquire-r27", id);
    let leased = f
        .store
        .lease_integration(TENANT, PROJECT, WORKER, lease.clone())
        .await
        .unwrap();
    parity!(f, WORKER, lease_integration, lease);
    let dispatch = f.dispatch_request("dispatch-r27", id, s(&leased["data"]["lease_id"]));
    assert!(
        f.store
            .dispatch_integration(TENANT, PROJECT, WORKER, dispatch.clone())
            .await
            .unwrap()
            .permit
            .is_some()
    );
    parity!(f, WORKER, dispatch_integration, dispatch);
    assert!(
        f.store
            .dispatch_integration(TENANT, PROJECT, WORKER, dispatch.clone())
            .await
            .unwrap()
            .permit
            .is_none()
    );
    let reservation = reservation(&f, "inspect-r27");
    f.store
        .reserve_integration_inspection(TENANT, PROJECT, WORKER, id, reservation.clone())
        .await
        .unwrap();
    assert_parity(&f.admin, &f.reads, WORKER, &reservation.request_id, || {
        f.store
            .reserve_integration_inspection(TENANT, PROJECT, WORKER, id, reservation.clone())
    })
    .await;
    let fact = f
        .ingest_record(
            "verified-integration",
            f.observation(id, IntegrationOutcome::Applied),
        )
        .await;
    let confirm = f.confirm_request("confirm-r27", id, &fact);
    f.store
        .confirm_integration(TENANT, PROJECT, WORKER, confirm.clone())
        .await
        .unwrap();
    parity!(f, WORKER, confirm_integration, confirm);
}
#[tokio::test]
async fn parity_for_integration_rejection() {
    let f = integration_fixture::setup_content_integration().await;
    let prepared = f.prepared().await;
    let req = RejectPreparedDeliveryIntegration {
        request_id: "decline-r27".into(),
        read_set: f.set.clone(),
        integration_id: s(&prepared["integration_id"]).into(),
        reason: "A new review is required.".into(),
    };
    f.store
        .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, req.clone())
        .await
        .unwrap();
    parity!(f, SUPERVISOR, reject_prepared_integration, req);
}
#[tokio::test]
async fn parity_for_publication_steps() {
    let f = publication::setup_publisher().await;
    let first = f.request("stage-r27").await;
    let prepared = f
        .store
        .prepare_source_publication(TENANT, PROJECT, A, first.clone())
        .await
        .unwrap();
    parity!(f, A, prepare_source_publication, first);
    let data = &prepared["data"];
    edit(&f.admin,"UPDATE awr_team.delivery_source_publications SET expires_at=clock_timestamp()-interval '2 seconds' WHERE id=$1",&[&s(&data["publication_id"])]).await;
    let req = RenewDeliveryPublicationLease {
        step: f.step(data, "extend-r27"),
        lease_seconds: 180,
    };
    let extended = f
        .store
        .renew_source_publication(TENANT, PROJECT, A, req.clone())
        .await
        .unwrap();
    assert_parity(&f.admin, &f.reads, A, &req.step.request_id, || {
        f.store
            .renew_source_publication(TENANT, PROJECT, A, req.clone())
    })
    .await;
    let write = f.step(&extended["data"], "write-r27");
    f.store
        .write_source_publication(TENANT, PROJECT, A, write.clone())
        .await
        .unwrap();
    let written = f.bytes();
    parity!(f, A, write_source_publication, write);
    let commit = f.step(&extended["data"], "commit-r27");
    f.store
        .confirm_source_publication(TENANT, PROJECT, A, commit.clone())
        .await
        .unwrap();
    parity!(f, A, confirm_source_publication, commit);
    assert_eq!(written, f.bytes());
}
#[tokio::test]
async fn parity_for_publication_withdrawal() {
    let f = publication::setup_publisher().await;
    let p = f.prepare("review-before-publish").await;
    let action = f.step(&p, "withdraw-r27");
    f.store
        .abandon_source_publication(TENANT, PROJECT, A, action.clone())
        .await
        .unwrap();
    parity!(f, A, abandon_source_publication, action);
}
#[tokio::test]
async fn parity_for_sync_claim() {
    let x = SourceFixture::new(false).await;
    x.finalize("complete-r27").await;
    let queue = x.queue().await;
    let row = queue["intents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["kind"] == "refresh")
        .unwrap();
    let request = ClaimDeliverySyncIntent {
        request_id: "claim-r27".into(),
        read_set: serde_json::from_value(row["read_set"].clone()).unwrap(),
        worker_id: "refresh-r27".into(),
        intent_id: s(&row["intent_id"]).into(),
        expected_fence: s(&row["fence"]).into(),
        lease_seconds: 180,
    };
    assert!(
        x.f.store
            .claim_sync_intent(TENANT, PROJECT, WORKER, request.clone())
            .await
            .unwrap()
            .is_some()
    );
    parity!(x.f, WORKER, claim_sync_intent, request);
}

async fn current(f: &Fixture, batch: &Value) -> bool {
    match f.store.inspect(TENANT, PROJECT, SUPERVISOR, "a").await {
        Err(PgError::SourceDivergence) => false,
        Ok(info) => info["facts"].as_array().unwrap().iter().any(|row| {
            row["current"] == true
                && row["fact_id"] == batch["data"]["observation_receipt"]["fact_ids"][0]
        }),
        Err(e) => panic!("unexpected read result {e:?}"),
    }
}
async fn event_retry(f: &Fixture, request: &IngestDeliveryFacts) -> PgResult<Value> {
    let mut next = request.clone();
    next.request_id = format!("reread-{}", awr_core::Id::new());
    f.store.ingest_facts(TENANT, PROJECT, WORKER, next).await
}
async fn inbox_refusal(f: &Fixture, req: &IngestDeliveryFacts, original: &Value, case: &str) {
    let before = counts(&f.admin).await;
    let result = event_retry(f, req).await;
    let shown = current(f, original).await;
    let after = counts(&f.admin).await;
    println!(
        "inbox {case} event_retry={} current={shown} revision={}=>{}",
        status(&result),
        before[0],
        after[0]
    );
    assert!(matches!(result, Err(PgError::SourceDivergence)), "{case}");
    assert!(!shown && before == after, "{case}");
}
async fn replace_copy(f: &Fixture, request: &str, event: &str, where_: &str, value: &Value) {
    if where_ == "event" {
        edit(
            &f.admin,
            "UPDATE awr_team.events SET payload_json=$1 WHERE id=$2",
            &[value, &event],
        )
        .await;
    } else {
        journal_set(&f.admin, request, value).await;
    }
}
#[tokio::test]
async fn inbox_fields_return_clean_consistency_errors() {
    let f = integration_fixture::setup_content_integration().await;
    let (req, original) = new_batch(&f, "27009").await;
    let db = &f.admin;
    let eid = event_id(db, &original).await;
    assert!(current(&f, &original).await);
    for area in ["outer", "journal", "event"] {
        let clean = if area == "event" {
            &original["data"]
        } else {
            &original
        };
        let mut keys = if area == "outer" {
            vec![
                "op",
                "request_id",
                "committed_project_revision",
                "work_id",
                "workstream_id",
                "replayed",
            ]
        } else {
            vec![
                "receipt_id",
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
                "fact_ids",
                "acceptance_ready",
                "source_synchronized",
            ]
        };
        if area != "outer" {
            keys.push("event_replayed");
        }
        for key in keys {
            for form in ["absent", "null", "other-type"] {
                let mut saved = clean.clone();
                let path = match (area, key) {
                    ("outer", _) | ("event", "event_replayed") => "",
                    ("journal", "event_replayed") => "/data",
                    ("journal", _) => "/data/observation_receipt",
                    _ => "/observation_receipt",
                };
                let obj = saved.pointer_mut(path).unwrap().as_object_mut().unwrap();
                let was = obj.remove(key).unwrap();
                if form != "absent" {
                    let v = if form == "null" {
                        Value::Null
                    } else if let Some(n) = was.as_str().and_then(|s| s.parse::<u64>().ok()) {
                        json!(n)
                    } else if was.is_boolean() {
                        json!(was.to_string())
                    } else {
                        json!({"value":was})
                    };
                    obj.insert(key.into(), v);
                }
                replace_copy(&f, &req.request_id, &eid, area, &saved).await;
                inbox_refusal(&f, &req, &original, &format!("{area} {key} {form}")).await;
            }
        }
        replace_copy(&f, &req.request_id, &eid, area, clean).await;
        assert!(current(&f, &original).await);
    }
    let next = event_retry(&f, &req).await.unwrap();
    assert_eq!(next["data"]["event_replayed"], true);
    assert_eq!(
        next["data"]["observation_receipt"],
        original["data"]["observation_receipt"]
    );
}
#[tokio::test]
async fn inbox_candidate_connector_actor_and_revision() {
    let f = integration_fixture::setup_content_integration().await;
    let db = &f.admin;
    let (req, original) = new_batch(&f, "27031").await;
    let eid = event_id(db, &original).await;
    let other = awr_core::Id::from(2).to_string();
    let orig_ws = s(&original["workstream_id"]);
    assert!(current(&f, &original).await);
    edit(
        db,
        "UPDATE awr_team.events SET actor_id='agent' WHERE id=$1",
        &[&eid],
    )
    .await;
    inbox_refusal(&f, &req, &original, "actor differs from journal").await;
    edit(
        db,
        "UPDATE awr_team.events SET actor_id='integrator' WHERE id=$1",
        &[&eid],
    )
    .await;
    let mut v = original.clone();
    v["committed_project_revision"] = json!((rev(&original) + 1).to_string());
    journal_set(db, &req.request_id, &v).await;
    inbox_refusal(&f, &req, &original, "different numeric revision").await;
    v = original.clone();
    v["workstream_id"] = json!(other);
    journal_set(db, &req.request_id, &v).await;
    edit(
        db,
        "UPDATE awr_team.events SET workstream_id=$1 WHERE id=$2",
        &[&other, &eid],
    )
    .await;
    inbox_refusal(
        &f,
        &req,
        &original,
        "both original copies differ from candidate",
    )
    .await;
    journal_set(db, &req.request_id, &original).await;
    edit(
        db,
        "UPDATE awr_team.events SET workstream_id=$1 WHERE id=$2",
        &[&orig_ws, &eid],
    )
    .await;
    edit(
        db,
        "UPDATE awr_team.delivery_connectors SET workstream_id=$1 WHERE id='git'",
        &[&other],
    )
    .await;
    let wrong = event_retry(&f, &req).await;
    let visible = current(&f, &original).await;
    println!(
        "connector stream differs from candidate retry={} current={visible}",
        status(&wrong)
    );
    assert!(wrong.is_err() && !visible);
    edit(
        db,
        "UPDATE awr_team.delivery_connectors SET workstream_id=$1 WHERE id='git'",
        &[&orig_ws],
    )
    .await;
    let candidate: Value = db
        .query_one(
            "SELECT body_json FROM awr_team.delivery_candidates WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let mut changed = candidate.clone();
    changed["binding"]["workstream_id"] = json!(other);
    edit(
        db,
        "UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE work_id='a'",
        &[&changed],
    )
    .await;
    inbox_refusal(
        &f,
        &req,
        &original,
        "candidate body differs from its digest",
    )
    .await;
    edit(
        db,
        "UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE work_id='a'",
        &[&candidate],
    )
    .await;
    assert!(current(&f, &original).await);
    assert_eq!(
        event_retry(&f, &req).await.unwrap()["data"]["event_replayed"],
        true
    );
}
#[tokio::test]
async fn inbox_companion_event_index() {
    let f = integration_fixture::setup_content_integration().await;
    let (req, original) = new_batch(&f, "27032").await;
    let id = event_id(&f.admin, &original).await;
    assert!(current(&f, &original).await);
    edit(
        &f.admin,
        "UPDATE awr_team.events SET event_index=1 WHERE id=$1",
        &[&id],
    )
    .await;
    let read = outcome(&f.reads, WORKER, "a", &req.request_id).await;
    let exact = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
        .await;
    println!(
        "event index=1 outcome={} exact={}",
        status(&read),
        status(&exact)
    );
    assert!(
        matches!(read, Err(PgError::SourceDivergence))
            && matches!(exact, Err(PgError::SourceDivergence))
    );
    inbox_refusal(&f, &req, &original, "original event only at index 1").await;
}
#[tokio::test]
async fn matching_but_unrelated_project_revision() {
    let f = integration_fixture::setup_content_integration().await;
    let (one, original) = new_batch(&f, "27061").await;
    let (_, other) = new_batch(&f, "27062").await;
    assert_ne!(
        original["data"]["observation_receipt"]["receipt_id"],
        other["data"]["observation_receipt"]["receipt_id"]
    );
    let db = &f.admin;
    let mut wrong = original.clone();
    wrong["committed_project_revision"] = other["committed_project_revision"].clone();
    journal_set(db, &one.request_id, &wrong).await;
    let read = outcome(&f.reads, WORKER, "a", &one.request_id).await;
    let exact = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, one.clone())
        .await;
    let retry = event_retry(&f, &one).await;
    println!(
        "same work, actor, stream and operation. actual revision={} supplied revision={} event receipt differs=true outcome={} exact={} event_retry={}",
        rev(&original),
        rev(&other),
        status(&read),
        status(&exact),
        status(&retry)
    );
    assert!(matches!(retry, Err(PgError::SourceDivergence)));
    if let (Ok(a), Ok(b)) = (&read, &exact) {
        assert_eq!(a["outcome"], "committed");
        assert_eq!(a["receipt"]["data"], original["data"]);
        assert_eq!(b["data"], original["data"]);
        assert_eq!(
            b["committed_project_revision"],
            other["committed_project_revision"]
        );
        println!(
            "outcome=committed and exact replay both report another ingestion's revision for the first receipt"
        );
    }
    assert!(
        matches!(read, Err(PgError::SourceDivergence))
            && matches!(exact, Err(PgError::SourceDivergence))
    );
}
#[tokio::test]
async fn outcome_and_retry_with_inconsistent_workstream() {
    let f = integration_fixture::setup_content_integration().await;
    let (req, original) = new_batch(&f, "27044").await;
    let db = &f.admin;
    let eid = event_id(db, &original).await;
    let mut both = original.clone();
    let other = awr_core::Id::from(2).to_string();
    assert_ne!(both["workstream_id"], other);
    both["workstream_id"] = json!(other);
    journal_set(db, &req.request_id, &both).await;
    edit(
        db,
        "UPDATE awr_team.events SET workstream_id=$1 WHERE id=$2",
        &[&other, &eid],
    )
    .await;
    let read = outcome(&f.reads, WORKER, "a", &req.request_id).await;
    let exact = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
        .await;
    let retry = event_retry(&f, &req).await;
    println!(
        "unchanged candidate and ownership, stream={} recorded={} outcome={} committed={} exact={} event_retry={}",
        original["workstream_id"],
        other,
        status(&read),
        read.as_ref().is_ok_and(|a| a["outcome"] == "committed"),
        status(&exact),
        status(&retry)
    );
    assert!(
        matches!(exact, Err(PgError::SourceDivergence))
            && matches!(retry, Err(PgError::SourceDivergence))
    );
    assert!(matches!(
        read,
        Err(PgError::SourceDivergence) | Err(PgError::Forbidden)
    ));
}

// This transition uses only public execution commands after fixture provisioning.
#[tokio::test]
async fn terminal_confirmation_cannot_reopen_and_replace_the_result() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let run = initial_run(f).await;
    let original = body(&f.admin, &run).await;
    assert_eq!(original["effects_settled"], true);
    let before = counts(&f.admin).await;
    let mut conflict = facts(f, true);
    conflict["output_digest"] = json!("d".repeat(64));
    conflict["outcome"] = json!("failed");
    let direct = act(
        &f.reads,
        SUPERVISOR,
        "execution.reconcile",
        follow(
            &run,
            json!({
        "facts":conflict,"reviewed_receipt_id":run["receipt_id"],"clear_recovery_block":true}),
        ),
    )
    .await;
    println!("direct replacement of a settled result={}", status(&direct));
    assert!(matches!(direct, Err(PgError::PreconditionsChanged)));
    assert_eq!(before, counts(&f.admin).await);
    let followup=act(&f.reads,SUPERVISOR,"execution.reconcile",follow(&run,json!({
        "facts":facts(f,false),"reviewed_receipt_id":run["receipt_id"],"clear_recovery_block":false}))).await;
    println!(
        "stored terminal success, same output with executor_stopped=false reconciliation={}",
        status(&followup)
    );
    if let Ok(next) = &followup {
        println!(
            "reconciliation state={} settled={} recovery_blocked={}",
            next["state"], next["effects_settled"], next["recovery_blocked"]
        );
        if next["state"] == "unknown" {
            let changed_digest = "d".repeat(64);
            assert_ne!(original["output_digest"], changed_digest);
            let mut replacement = facts(f, true);
            replacement["output_digest"] = json!(changed_digest);
            replacement["outcome"] = json!("failed");
            let final_result=act(&f.reads,SUPERVISOR,"execution.reconcile",follow(next,json!({
                "facts":replacement,"reviewed_receipt_id":next["receipt_id"],"clear_recovery_block":true}))).await;
            let row=f.admin.query_one("SELECT state,result_digest,workspace_effects_settled FROM awr_team.executions WHERE id=$1",
                &[&s(&run["execution_id"])]).await.unwrap();
            println!(
                "second reconciliation={} original=succeeded stored={} digest_changed={} retained_workspace_settlement={}",
                status(&final_result),
                row.get::<_, String>(0),
                row.get::<_, String>(1) != s(&original["output_digest"]),
                row.get::<_, bool>(2)
            );
            if final_result
                .as_ref()
                .is_ok_and(|v| v["recovery_blocked"] == false)
            {
                let successor = Successor::stage(&x).await;
                let before_source = counts(&f.admin).await;
                let applied = successor
                    .0
                    .activate_workstreams(TENANT, PROJECT, "supervisor", &successor.1, &successor.2)
                    .await;
                let after_source = counts(&f.admin).await;
                println!(
                    "after replacement, source activation={} snapshot_changed={} revision={}=>{}",
                    status(&applied),
                    before_source[1] != after_source[1],
                    before_source[0],
                    after_source[0]
                );
            }
        }
    }
    let persisted = f
        .admin
        .query_one(
            "SELECT state,result_digest FROM awr_team.executions WHERE id=$1",
            &[&s(&run["execution_id"])],
        )
        .await
        .unwrap();
    assert_eq!(
        persisted.get::<_, String>(1),
        s(&original["output_digest"]),
        "a later decision must preserve the terminal result digest"
    );
    assert_ne!(
        persisted.get::<_, String>(0),
        "failed",
        "the recorded success must not be replaced by a failure"
    );
    if followup.is_err() {
        assert_eq!(before, counts(&f.admin).await);
    }
}
#[tokio::test]
async fn activation_excludes_observation_after_settled_workspace_root() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let root = initial_run(f).await;
    let next = reconcile(f, &root, true).await;
    let top = reconcile(f, &next, true).await;
    let db = &f.admin;
    let p = Successor::stage(&x).await;
    let mut observed = body(db, &root).await;
    let declaration = observed["workspace_settlement"].clone();
    for k in [
        "resource_proof",
        "settlement_scope",
        "settlement_policy",
        "admission_mode",
        "admission_lease_version",
        "claim_id",
        "fence",
        "session_version",
        "environment_digest",
        "input_digest",
        "execution_id",
        "work_id",
    ] {
        observed.as_object_mut().unwrap().remove(k);
    }
    observed["workspace_settlement"] = declaration;
    observed["effects_settled"] = json!(false);
    observed["execution_version"] = json!("3");
    observed["reviewed_receipt_id"] = root["receipt_id"].clone();
    save(db, &next, &observed).await;
    edit(db,"UPDATE awr_team.execution_receipts SET receipt_kind='caller_observation',reporter_actor_id='agent' WHERE id=$1",&[&s(&next["receipt_id"])]).await;
    edit(
        db,
        "UPDATE awr_team.executions SET workspace_effects_settled=false WHERE id=$1",
        &[&s(&top["execution_id"])],
    )
    .await;
    p.expect(db, false, "observation after a settled workspace root")
        .await;
}

// The retained first receipt may have a higher canonical version. Test the
// lower bound separately from a gap between two stored links. See the
// decimal-domain controls in codex_r18_consistency.rs.
#[tokio::test]
async fn controlled_initial_version_without_cancellation() {
    let (_guard, db, _, r) = setup().await;
    let (input, trail) = controlled_history(&r, &db, false).await;
    let root = body(&db, &trail[0]).await;
    let mut invalid = root.clone();
    invalid["execution_version"] = json!("1");
    save(&db, &trail[0], &invalid).await;
    assert!(!available(&r, &trail[3]).await);
    save(&db, &trail[0], &root).await;
    for step in &trail[..3] {
        let mut original = body(&db, step).await;
        original["execution_version"] =
            json!((s(&original["execution_version"]).parse::<i64>().unwrap() + 1).to_string());
        save(&db, step, &original).await;
    }
    let mut top = trail[3].clone();
    top["execution_version"] = json!("6");
    edit(
        &db,
        "UPDATE awr_team.executions SET execution_version=6 WHERE id=$1 AND NOT cancel_requested",
        &[&s(&top["execution_id"])],
    )
    .await;
    let allowed = available(&r, &top).await;
    println!(
        "controlled run admitted at 2 with no cancellation, shifted receipts={:?} confirmation_available={allowed}",
        versions(&db, &top).await
    );
    assert!(allowed);
    confirm_controlled(&db, &r, &top, &input, top["receipt_id"].as_str(), true).await;
}

#[tokio::test]
async fn completion_initial_version_without_cancellation() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let direct = initial_run(f).await;
    f.integrate().await;
    let db = &f.admin;
    assert_eq!(versions(db, &direct).await, [2]);
    shift(db, &direct, -1).await;
    expect_final(&x, false, "direct first version below two").await;
    shift(db, &direct, 2).await;
    let cancel: bool = db
        .query_one(
            "SELECT cancel_requested FROM awr_team.executions WHERE id=$1",
            &[&s(&direct["execution_id"])],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!cancel);
    println!(
        "direct execution admitted at 2, cancellation={cancel} versions={:?}",
        versions(db, &direct).await
    );
    expect_final(
        &x,
        true,
        "retained root at 3 with matching terminal counter",
    )
    .await;
}

#[tokio::test]
async fn real_cancel_before_direct_settlement() {
    let mut x = SourceFixture::new(false).await;
    let f = &mut x.f;
    let run = start(f).await;
    let pause = cancel(&f.reads, &run).await;
    let again = cancel(&f.reads, &pause).await;
    let final_run = report(f, &again, true).await;
    assert_eq!(versions(&f.admin, &run).await, [4]);
    assert_eq!(final_run["effects_settled"], true);
    approve(f, &final_run).await;
    f.integrate().await;
    expect_final(
        &x,
        true,
        "direct receipt at version 4 after two real cancellation requests",
    )
    .await;
}

#[tokio::test]
async fn completion_rejects_observation_after_settled_root() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let root = initial_run(f).await;
    let next = reconcile(f, &root, true).await;
    let top = reconcile(f, &next, true).await;
    f.integrate().await;
    let db = &f.admin;
    let mut link = body(db, &root).await;
    for field in [
        "settlement_policy",
        "settlement_scope",
        "resource_proof",
        "admission_mode",
        "admission_lease_version",
        "claim_id",
        "fence",
        "session_version",
        "environment_digest",
        "input_digest",
        "execution_id",
        "work_id",
    ] {
        link.as_object_mut().unwrap().remove(field);
    }
    link["effects_settled"] = json!(false);
    link["reviewed_receipt_id"] = root["receipt_id"].clone();
    link["execution_version"] = json!("3");
    save(db, &next, &link).await;
    edit(db,"UPDATE awr_team.execution_receipts SET receipt_kind='caller_observation',reporter_actor_id='agent' WHERE id=$1",&[&s(&next["receipt_id"])]).await;
    edit(
        db,
        "UPDATE awr_team.executions SET workspace_effects_settled=false WHERE id=$1",
        &[&s(&top["execution_id"])],
    )
    .await;
    expect_final(
        &x,
        false,
        "observation immediately after settled caller root",
    )
    .await;
}

#[tokio::test]
async fn controlled_terminal_marker_agrees_with_reported_outcome() {
    let (_guard, db, _, r) = setup().await;
    let (input, trail) = controlled_history(&r, &db, false).await;
    let mut rec = body(&db, &trail[1]).await;
    assert_eq!(rec["outcome"], "unknown");
    rec["terminal_reported"] = json!(true);
    save(&db, &trail[1], &rec).await;
    let end = &trail[3];
    println!("controlled intermediate outcome=unknown with terminal_reported=true");
    confirm_controlled(&db, &r, end, &input, end["receipt_id"].as_str(), false).await;
}

#[tokio::test]
async fn activation_requires_original_executor_on_intermediate_attestation() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let run = trusted_start(f).await;
    let pending = attest(f, &run, false).await;
    let final_step = reconcile(f, &pending, true).await;
    assert_eq!(final_step["state"], "succeeded");
    let p = Successor::stage(&x).await;
    let mut v = body(&f.admin, &pending).await;
    v["client_id"] = json!("cli-supervisor");
    v["actor_kind"] = json!("human");
    v["session_id"] = json!("session-supervisor");
    save(&f.admin, &pending, &v).await;
    edit(
        &f.admin,
        "UPDATE awr_team.execution_receipts SET reporter_actor_id='supervisor' WHERE id=$1",
        &[&s(&pending["receipt_id"])],
    )
    .await;
    println!(
        "intermediate trusted_executor assigned to a different human session, final operator record unchanged"
    );
    p.expect(
        &f.admin,
        false,
        "intermediate trusted_executor requires original system session",
    )
    .await;
}
#[tokio::test]
async fn activation_rejects_unvisited_recovery_with_invalid_versions_below_trusted_top() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let run = trusted_start(f).await;
    let first = attest(f, &run, false).await;
    let unlinked = act(
        &f.reads,
        A,
        "execution.attest",
        follow(&first, json!({"facts":facts(f,true)})),
    )
    .await
    .unwrap();
    assert_eq!(unlinked["recovery_blocked"], true);
    assert!(body(&f.admin, &unlinked).await["reviewed_receipt_id"].is_null());
    let end = reconcile(f, &unlinked, true).await;
    assert_eq!(end["recovery_blocked"], false);
    let p = Successor::stage(&x).await;
    let db = &f.admin;
    let base = body(db, &first).await;
    for bad in [
        Value::Null,
        json!("002"),
        json!(2),
        json!([]),
        json!("+2"),
        json!("6"),
    ] {
        let mut v = base.clone();
        v["execution_version"] = bad.clone();
        save(db, &first, &v).await;
        p.expect(db, false, &format!("unvisited trusted version {bad}"))
            .await;
    }
    save(db, &first, &base).await;
    p.expect(
        db,
        true,
        "valid unlinked legacy attestation followed by operator clearance",
    )
    .await;
}
#[tokio::test]
async fn activation_initial_version_without_cancellation() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let root = initial_run(f).await;
    let proposal = Successor::stage(&x).await;
    shift(&f.admin, &root, -1).await;
    proposal
        .expect(&f.admin, false, "root below the minimum report version")
        .await;
    shift(&f.admin, &root, 2).await;
    println!("direct root shifted from 2 to 3, no cancellation, execution version 4");
    proposal
        .expect(
            &f.admin,
            true,
            "canonical retained root with matching terminal counter",
        )
        .await;
}
#[tokio::test]
async fn activation_inconsistent_provenance_on_direct_settlement() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let root = initial_run(f).await;
    let proposal = Successor::stage(&x).await;
    let mut v = body(&f.admin, &root).await;
    v["baseline_transition"] = transition();
    assert!(v.get("baseline_transition_provenance").is_none());
    save(&f.admin, &root, &v).await;
    proposal
        .expect(
            &f.admin,
            false,
            "baseline transition without the matching descriptor",
        )
        .await;
}

#[tokio::test]
async fn direct_completion_requires_paired_baseline_metadata() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let direct = initial_run(f).await;
    f.integrate().await;
    let mut v = body(&f.admin, &direct).await;
    v["baseline_transition"] = transition();
    save(&f.admin, &direct, &v).await;
    expect_final(&x, false, "transition missing its descriptor").await;
    v["baseline_transition_provenance"] =
        json!({"origin":"caller_asserted","purpose":"provenance_only"});
    save(&f.admin, &direct, &v).await;
    expect_final(&x, true, "transition and matching descriptor").await;
}
#[tokio::test]
async fn confirmation_and_source_read_the_same_terminal_marker() {
    for change in [false, true] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        let run = trusted_start(f).await;
        let first = act(
            &f.reads,
            A,
            "execution.report",
            follow(
                &run,
                json!({"outcome":"unknown",
            "observed_paths":["src/api/result.json"],"note":"Reviewing the package."}),
            ),
        )
        .await
        .unwrap();
        let later = act(
            &f.reads,
            A,
            "execution.report",
            follow(
                &first,
                json!({"outcome":"unknown",
            "observed_paths":["src/api/result.json"],"note":"Waiting for the report."}),
            ),
        )
        .await
        .unwrap();
        assert!(available(&f.reads, &later).await);
        if change {
            let mut record = body(&f.admin, &first).await;
            record["terminal_reported"] = json!(true);
            save(&f.admin, &first, &record).await;
        }
        let preview = available(&f.reads, &later).await;
        let confirmed = attest(f, &later, true).await;
        let cleared = confirmed["controlled_recovery_cleared"] == true;
        println!("controlled root contradiction={change} preview={preview} cleared={cleared}");
        if cleared {
            let p = Successor::stage(&x).await;
            let before = counts(&f.admin).await;
            let result =
                p.0.activate_workstreams(TENANT, PROJECT, "supervisor", &p.1, &p.2)
                    .await;
            let after = counts(&f.admin).await;
            println!(
                "same retained caller chain, activation={} snapshot_changed={}",
                status(&result),
                before[1] != after[1]
            );
            if !change {
                assert!(result.is_ok());
            }
        }
        assert_eq!(preview, !change);
        assert_eq!(cleared, !change);
    }
}
#[tokio::test]
async fn completion_gap_without_cancellation() {
    let mut x = SourceFixture::new(false).await;
    let f = &mut x.f;
    operator(f).await;
    let root = report(f, &start(f).await, false).await;
    let top = reconcile(f, &root, true).await;
    approve(f, &top).await;
    f.integrate().await;
    assert_eq!(versions(&f.admin, &top).await, [2, 3]);
    shift(&f.admin, &top, 1).await;
    assert_eq!(versions(&f.admin, &top).await, [2, 4]);
    expect_final(
        &x,
        false,
        "unsettled caller 2 then reconcile 4, cancellation=false",
    )
    .await;
    shift(&x.f.admin, &top, -1).await;
    expect_final(&x, true, "unsettled caller 2 then reconcile 3").await;
}

// A caller may use the legacy attestation form. After an operator has
// confirmed identical facts, the retained history must still be usable.
#[tokio::test]
async fn activation_after_operator_confirms_ordinary_attestation() {
    let mut unresolved = vec![];
    for basis in ["latest", "omitted", "previous"] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        operator(f).await;
        let run = trusted_start(f).await;
        let mut tip = run.clone();
        let mut first_id = Value::Null;
        for sequence in 1..=2 {
            let args = follow(
                &tip,
                json!({"outcome":"unknown","observed_paths":["src/api/result.json"],
                "note":format!("Checking workspace output, review {sequence}.")}),
            );
            tip = act(&f.reads, A, "execution.report", args).await.unwrap();
            if sequence == 1 {
                first_id = tip["receipt_id"].clone();
            }
        }
        assert!(available(&f.reads, &tip).await);
        let mut args = follow(&tip, json!({"facts":facts(f,true)}));
        match basis {
            "latest" => args["reviewed_receipt_id"] = tip["receipt_id"].clone(),
            "previous" => args["reviewed_receipt_id"] = first_id,
            _ => {}
        }
        let outcome = act(&f.reads, A, "execution.attest", args).await;
        if basis == "previous" && matches!(outcome, Err(PgError::PreconditionsChanged)) {
            println!("earlier reviewed ID declined before writing");
            continue;
        }
        let confirmed = outcome.unwrap();
        assert_eq!(confirmed["effects_settled"], true);
        assert_eq!(confirmed["recovery_blocked"], basis != "latest");
        let acknowledged = reconcile(f, &confirmed, true).await;
        assert_eq!(acknowledged["recovery_blocked"], false);
        let again = reconcile(f, &acknowledged, true).await;
        assert_eq!(again["recovery_blocked"], false);
        let p = Successor::stage(&x).await;
        let old = counts(&f.admin).await;
        let applied =
            p.0.activate_workstreams(TENANT, PROJECT, "supervisor", &p.1, &p.2)
                .await;
        let new = counts(&f.admin).await;
        println!(
            "attestation reference={basis} settled={} initially_blocked={} after_operator={} versions={:?} activation={} snapshot_changed={} revision={}=>{}",
            confirmed["effects_settled"],
            confirmed["recovery_blocked"],
            again["recovery_blocked"],
            versions(&f.admin, &again).await,
            status(&applied),
            old[1] != new[1],
            old[0],
            new[0]
        );
        if applied.is_err() {
            assert!(matches!(applied, Err(PgError::RecoveryBlocked)));
            assert_eq!(old, new);
            unresolved.push(basis);
        } else {
            assert_ne!(old[1], new[1]);
        }
    }
    assert!(
        unresolved.is_empty(),
        "operator-confirmed histories still block activation for {unresolved:?}"
    );
}

#[tokio::test]
async fn activation_uses_claim_scope_with_direct_and_reviewed_roots() {
    for reviewed in [false, true] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        let root = initial_run(f).await;
        if reviewed {
            operator(f).await;
            reconcile(f, &root, true).await;
        }
        let proposal = Successor::stage(&x).await;
        let restore = limit_scope(&f.admin, &root).await;
        proposal
            .expect(
                &f.admin,
                false,
                &format!("claim excludes observed paths, reviewed={reviewed}"),
            )
            .await;
        reset_scope(&f.admin, restore).await;
        proposal
            .expect(
                &f.admin,
                true,
                &format!("original declared scope, reviewed={reviewed}"),
            )
            .await;
    }
}

#[tokio::test]
async fn activation_requires_the_cancellation_flag_for_observation_gaps() {
    let x = SourceFixture::new(false).await;
    let steps = interrupted(&x.f).await;
    let proposal = Successor::stage(&x).await;
    let db = &x.f.admin;
    flag(db, &steps[4], false).await;
    proposal
        .expect(
            db,
            false,
            "observation and operator gaps after removing the cancellation flag",
        )
        .await;
}

#[tokio::test]
async fn activation_unlinked_earlier_attestation_retains_attribution() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    operator(f).await;
    let initial = attest(f, &trusted_start(f).await, false).await;
    let confirmed = act(
        &f.reads,
        A,
        "execution.attest",
        follow(&initial, json!({"facts":facts(f,true)})),
    )
    .await
    .unwrap();
    let end = reconcile(f, &confirmed, true).await;
    assert_eq!(end["recovery_blocked"], false);
    let p = Successor::stage(&x).await;
    let mut earlier = body(&f.admin, &initial).await;
    assert_eq!(earlier["session_id"], "session-a");
    earlier["session_id"] = json!("absent-session");
    save(&f.admin, &initial, &earlier).await;
    p.expect(
        &f.admin,
        false,
        "unlinked earlier trusted record with absent reporting session",
    )
    .await;
}

#[tokio::test]
async fn companion_payload_identifies_the_same_delivery_observation() {
    let f = integration_fixture::setup_content_integration().await;
    let (req, original) = new_batch(&f, "27081").await;
    let db = &f.admin;
    let eid = event_id(db, &original).await;
    let before = counts(db).await;
    let mut misses = Vec::new();
    for side in ["journal", "event"] {
        let clean = if side == "journal" {
            &original
        } else {
            &original["data"]
        };
        let mut changed = clean.clone();
        let data = if side == "journal" {
            &mut changed["data"]
        } else {
            &mut changed
        };
        let id = data["observation_receipt"]
            .as_object_mut()
            .unwrap()
            .remove("receipt_id")
            .unwrap();
        assert!(id.is_string());
        replace_copy(&f, &req.request_id, &eid, side, &changed).await;
        let read = outcome(&f.reads, WORKER, "a", &req.request_id).await;
        let exact = f
            .store
            .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
            .await;
        let retry = event_retry(&f, &req).await;
        println!(
            "missing original {side} observation receipt_id outcome={} exact={} event_retry={} current={}",
            status(&read),
            status(&exact),
            status(&retry),
            current(&f, &original).await
        );
        assert!(matches!(retry, Err(PgError::SourceDivergence)));
        if !matches!(read, Err(PgError::SourceDivergence))
            || !matches!(exact, Err(PgError::SourceDivergence))
        {
            misses.push(side);
        }
        replace_copy(&f, &req.request_id, &eid, side, clean).await;
        assert_eq!(
            outcome(&f.reads, WORKER, "a", &req.request_id)
                .await
                .unwrap()["receipt"],
            original
        );
        assert!(
            f.store
                .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
                .await
                .is_ok()
        );
        assert_eq!(before, counts(db).await);
    }
    assert!(
        misses.is_empty(),
        "readers returned success for incomplete observations in {misses:?}"
    );
}
