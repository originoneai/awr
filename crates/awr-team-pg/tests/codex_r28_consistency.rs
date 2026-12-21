//! Round 28 independent PostgreSQL consistency checks.
//! Each scenario uses a fixture-owned database. Restoration checks distinguish
//! a rejection for the selected field from an unrelated precondition failure.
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
use awr_team::{SourceActivationPlan, delivery::*};
use awr_team_pg::*;
use fixture::setup;
use fixture::{A, PROJECT, TENANT, command, prepare, query};
use integration_fixture::{Fixture, INPUT, SUPERVISOR, WORKER};
use serde_json::{Value, json};
use tokio_postgres::{Client, types::ToSql};

fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}
fn key() -> String {
    format!("check-{}", awr_core::Id::new())
}
fn result<T>(r: &PgResult<T>) -> String {
    r.as_ref()
        .map(|_| "accepted".to_owned())
        .unwrap_or_else(|e| format!("{e:?}"))
}
async fn update(c: &Client, sql: &str, values: &[&(dyn ToSql + Sync)]) {
    let n = c.execute(sql, values).await.unwrap();
    assert_eq!(n, 1, "fixture update {sql}");
}
async fn state(c: &Client) -> Value {
    c.query_one("SELECT jsonb_build_object('rev',project_revision,'snapshot',active_snapshot_id,
      'events',(SELECT count(*) FROM awr_team.events),
      'results',(SELECT count(*) FROM awr_team.delivery_sync_requests),
      'inbox',(SELECT count(*) FROM awr_team.delivery_inbox),
      'completed',(SELECT count(*) FROM awr_team.completion_receipts),
      'receipts',(SELECT count(*) FROM awr_team.execution_receipts),
      'executions',(SELECT jsonb_agg(jsonb_build_array(id,execution_version,state,cancel_requested,result_digest,environment_digest,observed_paths_json) ORDER BY id) FROM awr_team.executions),
      'work',(SELECT jsonb_agg(jsonb_build_array(work_version,recovery_blocked,state) ORDER BY work_id) FROM awr_team.work_runtime))
      FROM awr_team.projects WHERE id=$1 AND tenant_id=$2",&[&PROJECT,&TENANT]).await.unwrap().get(0)
}
async fn issue(
    r: &WorkstreamReadStore,
    op: &str,
    cursor: &Value,
    mut fields: Value,
) -> PgResult<Value> {
    let (account, session) = if op == "execution.reconcile" {
        (SUPERVISOR, "session-supervisor")
    } else {
        (A, "session-a")
    };
    let p = prepare(r, account, "a").await;
    fields["session_id"] = json!(session);
    fields["expected_session_version"] = json!("1");
    if cursor["execution_id"].is_string() {
        fields["execution_id"] = cursor["execution_id"].clone();
        fields["expected_execution_version"] = cursor["execution_version"].clone();
    }
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "execution.reconcile"
    ) {
        fields["expected_work_version"] = p["data"]["runtime"]["work_version"].clone();
    }
    let response = r
        .commands()
        .execute(TENANT, PROJECT, account, command(&p, &key(), op, fields))
        .await?;
    Ok(response["receipt"]["data"].clone())
}
fn lease_fields(f: &Fixture) -> Value {
    json!({"expected_fence":f.selection.fence,"claim_id":f.selection.claim_id,
      "expected_lease_version":f.selection.lease_version})
}
async fn scenario() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    let c = &x.f.admin;
    c.batch_execute("UPDATE awr_team.project_memberships SET role='admin', business_roles=NULL WHERE actor_id='supervisor';
      UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
      UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE actor_id='supervisor'").await.unwrap();
    x
}
async fn launch(f: &Fixture, system: bool) -> Value {
    if system {
        runner::trust(&f.admin).await;
    }
    let mut p = lease_fields(f);
    p["declared_scope"] = json!(["src/api"]);
    p["input_digest"] = json!(INPUT);
    let e = issue(&f.reads, "execution.prepare", &Value::Null, p)
        .await
        .unwrap();
    let mut a = lease_fields(f);
    a["execution_mode"] = json!("caller_managed");
    if system {
        a["execution_mode"] = json!("reference_write_v1");
        a["expected_input_digest"] = json!(INPUT);
    }
    let started = issue(&f.reads, "execution.start", &e, a).await.unwrap();
    assert_eq!(started["execution_version"], "2");
    if system {
        assert_eq!(started["result_authority"], "trusted_executor");
    }
    started
}
fn rid(step: &Value) -> &str {
    text(&step["receipt_id"])
}
async fn direct(c: &Client) -> Value {
    c.query_one("SELECT jsonb_build_object('execution_version',e.execution_version::text,'execution_id',e.id,'receipt_id',r.id)
      FROM awr_team.executions e JOIN awr_team.execution_receipts r ON e.id=r.execution_id WHERE r.receipt_kind='caller_asserted'",&[]).await.unwrap().get(0)
}
async fn payload(c: &Client, step: &Value) -> Value {
    c.query_one(
        "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
        &[&rid(step)],
    )
    .await
    .unwrap()
    .get(0)
}
async fn put(c: &Client, step: &Value, data: &Value) {
    let h = awr_team::request_hash(data).unwrap();
    update(
        c,
        "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
        &[data, &h, &rid(step)],
    )
    .await
}
fn known(f: &Fixture, stopped: bool) -> Value {
    json!({"outcome":"succeeded","output_digest":f.selection.candidate.manifest.entries[0].sha256,
       "observed_paths":["src/api/result.json"],"environment_digest":"c".repeat(64),"input_digest":INPUT,
       "executor_stopped":stopped,"note":"Rechecked package, workspace and process status."})
}
fn pending(f: &Fixture) -> Value {
    let mut v = known(f, false);
    v["outcome"] = json!("unknown");
    v
}
fn observation() -> Value {
    json!({"outcome":"unknown","observed_paths":["src/api/result.json"],"note":"Package inspection is still in progress."})
}
fn report_fields(f: &Fixture, stop: bool) -> Value {
    let mut decl = lease_fields(f);
    decl["workspace_id"] = json!("synthetic-workspace-a");
    decl["input_digest"] = json!(INPUT);
    decl["environment_digest"] = json!("c".repeat(64));
    decl["no_external_effects"] = json!(true);
    decl["executor_stopped"] = json!(stop);
    json!({"note":"Inspected the workspace after generating the package.","outcome":"succeeded",
       "output_digest":f.selection.candidate.manifest.entries[0].sha256,
       "observed_paths":["src/api/result.json"],"workspace_settlement":decl})
}
async fn review(f: &Fixture, cursor: &Value, facts: Value, clear: bool) -> PgResult<Value> {
    issue(
        &f.reads,
        "execution.reconcile",
        cursor,
        json!({"reviewed_receipt_id":cursor["receipt_id"],
       "clear_recovery_block":clear,"facts":facts}),
    )
    .await
}
async fn confirm(
    f: &Fixture,
    cursor: &Value,
    facts: Value,
    reference: Option<&str>,
) -> PgResult<Value> {
    let mut a = json!({"facts":facts});
    if let Some(id) = reference {
        a["reviewed_receipt_id"] = json!(id);
    }
    issue(&f.reads, "execution.attest", cursor, a).await
}
async fn release(x: &SourceFixture) {
    issue(
        &x.f.reads,
        "claim.release",
        &Value::Null,
        lease_fields(&x.f),
    )
    .await
    .unwrap();
}
struct Publication {
    store: SourceStore,
    proposal: String,
    plan: SourceActivationPlan,
}
impl Publication {
    async fn prepare(x: &SourceFixture) -> Self {
        release(x).await;
        let file = x.root.0.join("ledger.yaml");
        let old = std::fs::read_to_string(&file).unwrap();
        let edited = old.replace("paths: [src/api]", "paths: [src/api, src/summary]");
        assert_ne!(old, edited);
        std::fs::write(&file, edited).unwrap();
        let package = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(x.f.config.clone());
        let mut files = Vec::new();
        for item in package.files {
            files.push(SourceFile {
                path: item.path,
                bytes: item.bytes,
            });
        }
        let input = IngestRequest {
            actor_id: "supervisor".into(),
            project_id: PROJECT.into(),
            tenant_id: TENANT.into(),
            files,
            parser_version: package.parser_version,
        };
        let (candidate, _) = store.ingest_publish_candidate(input).await.unwrap();
        let proposal = candidate.proposal_id;
        let digest = candidate.manifest_digest;
        store
            .approve(TENANT, PROJECT, &proposal, "integrator", &digest)
            .await
            .unwrap();
        let plan = SourceActivationPlan {
            candidate_digest: digest.clone(),
            approved_candidate_digest: digest,
            parser_version: candidate.parser_version,
            expected_authority_epoch: candidate.base_epoch,
        };
        Self {
            store,
            proposal,
            plan,
        }
    }
    async fn attempt(&self, c: &Client, label: &str) -> PgResult<()> {
        let old = state(c).await;
        let r = self
            .store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.proposal, &self.plan)
            .await;
        let now = state(c).await;
        println!(
            "activation {label} result={} rev={} -> {} snapshot_changed={}",
            result(&r),
            old["rev"],
            now["rev"],
            old["snapshot"] != now["snapshot"]
        );
        if r.is_err() {
            assert_eq!(old, now);
        } else {
            assert_ne!(old["snapshot"], now["snapshot"]);
        }
        r.map(|_| ())
    }
    async fn reject(&self, c: &Client, label: &str) {
        let r = self.attempt(c, label).await;
        assert!(
            matches!(r, Err(PgError::RecoveryBlocked)),
            "{label} should prevent activation, got {}",
            result(&r)
        );
    }
    async fn reject_edit(&self, c: &Client, step: &Value, field: &str, v: Value) {
        let original = payload(c, step).await;
        let mut changed = original.clone();
        changed[field] = v;
        assert_ne!(original, changed);
        put(c, step, &changed).await;
        self.reject(
            c,
            &format!(
                "version {} {field}={}",
                original["execution_version"], changed[field]
            ),
        )
        .await;
        put(c, step, &original).await;
    }
}
async fn finish(x: &SourceFixture, reason: &str, expected: bool) {
    let before = state(&x.f.admin).await;
    let response = x.try_finalize(&key()).await;
    let after = state(&x.f.admin).await;
    println!(
        "finalization {reason} result={} rows={} -> {} rev={} -> {}",
        result(&response),
        before["completed"],
        after["completed"],
        before["rev"],
        after["rev"]
    );
    if expected {
        assert_eq!(response.unwrap()["receipt"]["data"]["task_complete"], true);
        assert_eq!(after["completed"], 1);
    } else {
        assert!(
            matches!(response, Err(PgError::EvidenceInvalid)),
            "{reason} must reject invalid evidence"
        );
        assert_eq!(before, after);
    }
}

async fn must_preserve(f: &Fixture, step: &Value, system: bool, base: &Value) {
    let before = state(&f.admin).await;
    for (name, value) in [
        ("outcome", json!("cancelled")),
        ("output_digest", json!("8".repeat(64))),
        ("environment_digest", json!("9".repeat(64))),
        ("observed_paths", json!(["src/api/other.json"])),
    ] {
        let mut v = base.clone();
        v[name] = value;
        assert_ne!(base, &v);
        for op in ["reconcile", "attest"] {
            if op == "attest" && !system {
                continue;
            }
            let r = if op == "reconcile" {
                review(f, step, v.clone(), true).await
            } else {
                confirm(f, step, v.clone(), None).await
            };
            println!(
                "after version {} {op} change {name} -> {}",
                step["execution_version"],
                result(&r)
            );
            assert!(matches!(r, Err(PgError::PreconditionsChanged)));
            assert_eq!(state(&f.admin).await, before);
        }
    }
    for (op, args) in [
        ("execution.cancel", json!({})),
        ("execution.report", observation()),
    ] {
        let answer = issue(&f.reads, op, step, args).await;
        println!(
            "after version {} {op} -> {}",
            step["execution_version"],
            result(&answer)
        );
        assert!(matches!(answer, Err(PgError::PreconditionsChanged)));
        assert_eq!(state(&f.admin).await, before);
    }
}
#[tokio::test]
async fn repeated_direct_reviews_preserve_facts_and_can_complete() {
    let x = scenario().await;
    let f = &x.f;
    let root = direct(&f.admin).await;
    let original = payload(&f.admin, &root).await;
    let rejected = review(f, &root, pending(f), false).await;
    assert!(matches!(rejected, Err(PgError::PreconditionsChanged)));
    let mut step = root.clone();
    for i in 0..3 {
        step = review(f, &step, known(f, false), false).await.unwrap();
        assert_eq!(step["state"], "unknown");
        step = review(f, &step, pending(f), false).await.unwrap();
        assert_eq!(step["effects_settled"], false);
        if i == 0 || i == 2 {
            must_preserve(f, &step, false, &known(f, true)).await;
        }
        step = review(f, &step, known(f, true), true).await.unwrap();
        assert_eq!(step["state"], "succeeded");
        assert_eq!(step["recovery_blocked"], false);
    }
    assert_eq!(payload(&f.admin, &root).await, original);
    f.integrate().await;
    finish(&x, "unchanged history after three review cycles", true).await;
}
#[tokio::test]
async fn mixed_reviews_preserve_attested_success_and_history() {
    let x = scenario().await;
    let f = &x.f;
    let start = launch(f, true).await;
    let settled = confirm(f, &start, known(f, true), None).await.unwrap();
    let first = review(f, &settled, known(f, false), false).await.unwrap();
    let next = confirm(f, &first, pending(f), None).await.unwrap();
    let last = review(f, &next, pending(f), false).await.unwrap();
    must_preserve(f, &last, true, &known(f, true)).await;
    let closed = confirm(f, &last, known(f, true), Some(rid(&first)))
        .await
        .unwrap();
    assert_eq!(
        payload(&f.admin, &closed).await["previous_receipt_id"],
        rid(&last)
    );
    let end = review(f, &closed, known(f, true), true).await.unwrap();
    assert_eq!(end["recovery_blocked"], false);
    let p = Publication::prepare(&x).await;
    for (field, v) in [
        ("outcome", json!("failed")),
        ("observed_paths", json!(["src/api/note"])),
        ("environment_digest", json!("e".repeat(64))),
        ("output_digest", json!("a".repeat(64))),
    ] {
        p.reject_edit(&f.admin, &next, field, v).await;
    }
    p.attempt(
        &f.admin,
        "mixed valid confirmations including an unknown review",
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn terminal_failure_without_output_keeps_the_absence_of_output() {
    let x = scenario().await;
    let f = &x.f;
    let start = launch(f, true).await;
    let mut facts = known(f, true);
    facts["outcome"] = json!("failed");
    facts.as_object_mut().unwrap().remove("output_digest");
    let closed = confirm(f, &start, facts.clone(), None).await.unwrap();
    assert_eq!(closed["state"], "failed");
    let mut inner = facts.clone();
    inner["executor_stopped"] = json!(false);
    let a = review(f, &closed, inner.clone(), false).await.unwrap();
    inner["outcome"] = json!("unknown");
    let b = confirm(f, &a, inner, None).await.unwrap();
    must_preserve(f, &b, true, &facts).await;
    let done = review(f, &b, facts, true).await.unwrap();
    assert_eq!(done["state"], "failed");
    Publication::prepare(&x)
        .await
        .attempt(&f.admin, "failed execution retained no output")
        .await
        .unwrap();
}
#[tokio::test]
async fn direct_parent_shapes_and_paired_provenance_at_completion() {
    let x = SourceFixture::new(false).await;
    let c = &x.f.admin;
    let root = direct(c).await;
    let initial = payload(c, &root).await;
    x.f.integrate().await;
    for v in [
        json!(""),
        json!(false),
        json!(0),
        json!([]),
        json!({}),
        json!(rid(&root)),
    ] {
        let mut data = initial.clone();
        data["reviewed_receipt_id"] = v;
        put(c, &root, &data).await;
        finish(
            &x,
            &format!("non-null direct parent {}", data["reviewed_receipt_id"]),
            false,
        )
        .await;
    }
    let mut valid = initial.clone();
    valid["reviewed_receipt_id"] = Value::Null;
    let mut bad = valid.clone();
    bad["baseline_transition_provenance"] =
        json!({"origin":"caller_asserted","purpose":"provenance_only"});
    put(c, &root, &bad).await;
    finish(&x, "descriptor alone", false).await;
    put(c, &root, &valid).await;
    finish(&x, "explicit null direct parent", true).await;
}
fn baseline() -> Value {
    let revision = |digit: &str| json!({"resource":"local-repository:packages","format":"git_sha1","value":digit.repeat(40)});
    json!({"kind":"caller_asserted_git_baseline_v1","operation":"merge_no_ff",
        "workspace_before_revision":revision("1"),"imported_revision":revision("2"),"workspace_after_revision":revision("3"),
        "contribution_paths":["src/api/result.json"]})
}
#[tokio::test]
async fn declarations_and_baselines_across_direct_and_reviewed_callers() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let direct_step = direct(c).await;
    let first = launch(f, false).await;
    for field in [
        "workspace_settlement",
        "no_external_effects",
        "executor_stopped",
    ] {
        let mut a = report_fields(f, true);
        if field == "workspace_settlement" {
            a.as_object_mut().unwrap().remove(field);
        } else {
            a["workspace_settlement"]
                .as_object_mut()
                .unwrap()
                .remove(field);
        }
        let before = state(c).await;
        let answer = issue(&f.reads, "execution.report", &first, a).await;
        println!("missing {field} -> {}", result(&answer));
        assert!(answer.is_err());
        assert_eq!(state(c).await, before);
    }
    let mut a = report_fields(f, false);
    a["baseline_transition"] = baseline();
    let caller = issue(&f.reads, "execution.report", &first, a)
        .await
        .unwrap();
    assert_eq!(caller["effects_settled"], false);
    let mut b = observation();
    b["baseline_transition"] = baseline();
    let follow = issue(&f.reads, "execution.report", &caller, b)
        .await
        .unwrap();
    let top = review(f, &follow, known(f, true), true).await.unwrap();
    let p = Publication::prepare(&x).await;
    p.reject_edit(c, &direct_step, "baseline_transition", baseline())
        .await;
    for s in [&caller, &follow] {
        let mut wrong = baseline();
        wrong["contribution_paths"] = json!(["src/api/a", "src/api/a"]);
        p.reject_edit(c, s, "baseline_transition", wrong).await;
        p.reject_edit(
            c,
            s,
            "baseline_transition_provenance",
            json!({"origin":"caller_asserted","purpose":"review"}),
        )
        .await;
    }
    for s in [&direct_step, &caller, &follow, &top] {
        p.reject_edit(c, s, "previous_receipt_id", json!(rid(&direct_step)))
            .await;
    }
    let mut null = payload(c, &direct_step).await;
    null["reviewed_receipt_id"] = Value::Null;
    put(c, &direct_step, &null).await;
    p.attempt(c, "direct null and two well-formed caller transitions")
        .await
        .unwrap();
}
#[tokio::test]
async fn connected_predecessors_sessions_and_review_order() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, true).await;
    let root = issue(&f.reads, "execution.report", &start, observation())
        .await
        .unwrap();
    let follow = issue(&f.reads, "execution.report", &root, observation())
        .await
        .unwrap();
    let ordinary = confirm(f, &follow, pending(f), None).await.unwrap();
    let stale = confirm(f, &ordinary, pending(f), Some(rid(&root)))
        .await
        .unwrap();
    let final_step = confirm(f, &stale, known(f, true), Some(rid(&follow)))
        .await
        .unwrap();
    for (child, prev, reviewed) in [
        (&ordinary, &follow, Value::Null),
        (&stale, &ordinary, json!(rid(&root))),
        (&final_step, &stale, json!(rid(&follow))),
    ] {
        let data = payload(c, child).await;
        assert_eq!(data["previous_receipt_id"], rid(prev));
        assert_eq!(data["reviewed_receipt_id"], reviewed);
        println!(
            "v{} preserved predecessor and requested review",
            data["execution_version"]
        );
    }
    let cleared = review(f, &final_step, known(f, true), true).await.unwrap();
    let p = Publication::prepare(&x).await;
    for v in [
        json!(rid(&ordinary)),
        json!(rid(&stale)),
        json!(rid(&cleared)),
        json!("missing"),
        json!(4),
        json!(" "),
    ] {
        p.reject_edit(c, &ordinary, "reviewed_receipt_id", v).await;
    }
    for v in [
        json!(rid(&ordinary)),
        json!(rid(&stale)),
        json!(rid(&root)),
        json!("not-present"),
        json!(false),
    ] {
        p.reject_edit(c, &ordinary, "previous_receipt_id", v).await;
    }
    for step in [&ordinary, &stale, &final_step] {
        for (field, value) in [
            ("actor_kind", json!("human")),
            ("session_id", json!("session-supervisor")),
            ("client_id", json!("cli-supervisor")),
        ] {
            p.reject_edit(c, step, field, value).await;
        }
        update(
            c,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id='supervisor' WHERE id=$1",
            &[&rid(step)],
        )
        .await;
        p.reject(c, "intermediate reporter differs from executor")
            .await;
        update(
            c,
            "UPDATE awr_team.execution_receipts SET reporter_actor_id='agent' WHERE id=$1",
            &[&rid(step)],
        )
        .await;
    }
    p.attempt(c, "all omitted and older review references preserved")
        .await
        .unwrap();
}
#[tokio::test]
async fn top_attestation_retains_original_system_session() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, true).await;
    let top = confirm(f, &start, known(f, true), None).await.unwrap();
    let p = Publication::prepare(&x).await;
    update(c,"INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
        SELECT tenant_id,project_id,'alternate-session',scope_id,work_id,actor_id,client_id,'alternate-conversation',state,workstream_id,ownership_version FROM awr_team.sessions WHERE id='session-a'",&[]).await;
    p.reject_edit(c, &top, "session_id", json!("alternate-session"))
        .await;
    p.reject_edit(c, &top, "client_id", json!("cli-supervisor"))
        .await;
    p.reject_edit(c, &top, "actor_kind", json!("human")).await;
    update(
        c,
        "UPDATE awr_team.actors SET kind='human' WHERE id='agent'",
        &[],
    )
    .await;
    p.reject(c, "retained actor kind changed").await;
    update(
        c,
        "UPDATE awr_team.actors SET kind='system' WHERE id='agent'",
        &[],
    )
    .await;
    p.attempt(c, "original system session").await.unwrap();
}

async fn controlled(r: &WorkstreamReadStore, step: &Value) -> bool {
    let mut q = query("execution.inspect");
    q.work_id = Some("a".into());
    q.execution_id = Some(text(&step["execution_id"]).into());
    r.query(TENANT, PROJECT, A, q).await.unwrap()["data"]["controlled_confirmation_available"]
        .as_bool()
        .unwrap()
}
#[tokio::test]
async fn controlled_marker_inspection_and_confirmation_agree() {
    for mode in ["exact", "inverted", "extra-link", "null", "absent"] {
        let (_g, c, _, r) = setup().await;
        runner::trust(&c).await;
        let request = runner::request(&r, runner::writes()).await;
        let digest = request.plan.digest().unwrap();
        let start = r
            .commands()
            .execute(TENANT, PROJECT, A, request.command)
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let mut initial = observation();
        initial["outcome"] = json!("failed");
        let first = issue(&r, "execution.report", &start, initial)
            .await
            .unwrap();
        let last = issue(&r, "execution.report", &first, observation())
            .await
            .unwrap();
        assert!(controlled(&r, &last).await);
        let mut a = payload(&c, &first).await;
        let mut b = payload(&c, &last).await;
        a["terminal_reported"] = json!(true);
        b["terminal_reported"] = json!(false);
        put(&c, &first, &a).await;
        put(&c, &last, &b).await;
        assert!(controlled(&r, &last).await);
        match mode {
            "inverted" => a["terminal_reported"] = json!(false),
            "extra-link" => b["previous_receipt_id"] = json!(rid(&first)),
            "null" => b["terminal_reported"] = Value::Null,
            "absent" => {
                a.as_object_mut().unwrap().remove("terminal_reported");
                b.as_object_mut().unwrap().remove("terminal_reported");
            }
            _ => {}
        }
        put(&c, &first, &a).await;
        put(&c, &last, &b).await;
        let offered = controlled(&r, &last).await;
        let body = json!({"facts":{"input_digest":digest,"outcome":"succeeded","output_digest":"1".repeat(64),
          "environment_digest":"b".repeat(64),"observed_paths":["src/api/result.txt"],"note":"Confirmed the runner has stopped.","executor_stopped":true},
          "reviewed_receipt_id":rid(&last)});
        let done = issue(&r, "execution.attest", &last, body).await.unwrap();
        println!(
            "controlled {mode} preview={offered} cleared={} blocked={}",
            done["controlled_recovery_cleared"], done["recovery_blocked"]
        );
        assert_eq!(offered, matches!(mode, "exact" | "absent"));
        assert_eq!(done["controlled_recovery_cleared"], offered);
        assert_eq!(done["recovery_blocked"], !offered);
    }
}
async fn change_version(c: &Client, s: &Value, delta: i64) {
    let mut p = payload(c, s).await;
    let n = text(&p["execution_version"]).parse::<i64>().unwrap();
    p["execution_version"] = json!((n + delta).to_string());
    put(c, s, &p).await;
}
async fn move_tip(c: &Client, s: &Value, delta: i64) {
    change_version(c, s, delta).await;
    update(
        c,
        "UPDATE awr_team.executions SET execution_version=execution_version+$1 WHERE id=$2",
        &[&delta, &text(&s["execution_id"])],
    )
    .await;
}
#[tokio::test]
async fn cancellation_before_settlement_does_not_allow_later_gaps() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, false).await;
    let root = issue(&f.reads, "execution.report", &start, observation())
        .await
        .unwrap();
    let mut cancelled = issue(&f.reads, "execution.cancel", &root, json!({}))
        .await
        .unwrap();
    cancelled["receipt_id"] = root["receipt_id"].clone();
    let settled = review(f, &cancelled, known(f, true), true).await.unwrap();
    let pause = review(f, &settled, known(f, false), false).await.unwrap();
    let again = review(f, &pause, pending(f), false).await.unwrap();
    let end = review(f, &again, known(f, true), true).await.unwrap();
    let p = Publication::prepare(&x).await;
    move_tip(c, &end, 1).await;
    p.reject(c, "gap two reviews above settlement").await;
    move_tip(c, &end, -1).await;
    update(
        c,
        "UPDATE awr_team.executions SET cancel_requested=false WHERE id=$1",
        &[&text(&end["execution_id"])],
    )
    .await;
    p.reject(c, "unexplained gap before settlement").await;
    update(
        c,
        "UPDATE awr_team.executions SET cancel_requested=true WHERE id=$1",
        &[&text(&end["execution_id"])],
    )
    .await;
    p.attempt(c, "genuine cancellation only before settlement")
        .await
        .unwrap();
}
#[tokio::test]
async fn completion_checks_distant_gaps_and_changed_intermediate_facts() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let root = direct(c).await;
    let a = review(f, &root, known(f, false), false).await.unwrap();
    let b = review(f, &a, pending(f), false).await.unwrap();
    let d = review(f, &b, known(f, false), false).await.unwrap();
    let end = review(f, &d, known(f, true), true).await.unwrap();
    f.integrate().await;
    let original = payload(c, &b).await;
    for field in ["environment_digest", "output_digest", "observed_paths"] {
        let mut changed = original.clone();
        changed[field] = if field == "observed_paths" {
            json!([])
        } else {
            json!("f".repeat(64))
        };
        put(c, &b, &changed).await;
        finish(&x, field, false).await;
    }
    put(c, &b, &original).await;
    update(
        c,
        "UPDATE awr_team.executions SET cancel_requested=true WHERE id=$1",
        &[&text(&end["execution_id"])],
    )
    .await;
    move_tip(c, &end, 1).await;
    finish(&x, "gap after three unsettled reviews", false).await;
    move_tip(c, &end, -1).await;
    update(
        c,
        "UPDATE awr_team.executions SET cancel_requested=false WHERE id=$1",
        &[&text(&end["execution_id"])],
    )
    .await;
    finish(&x, "restored contiguous confirmations", true).await;
}

// A legacy top attestation predates the separate predecessor field. Its two
// earlier, unsettled recovery rows really are outside the connected walk.
async fn legacy() -> (SourceFixture, Publication, Value, Value, Value) {
    let x = scenario().await;
    let f = &x.f;
    let start = launch(f, true).await;
    let a = review(f, &start, pending(f), false).await.unwrap();
    let b = confirm(f, &a, pending(f), Some(rid(&a))).await.unwrap();
    let top = confirm(f, &b, known(f, true), None).await.unwrap();
    let end = review(f, &top, known(f, true), true).await.unwrap();
    assert_eq!(end["recovery_blocked"], false);
    let mut data = payload(&f.admin, &top).await;
    assert_eq!(
        data.as_object_mut().unwrap().remove("previous_receipt_id"),
        Some(json!(rid(&b)))
    );
    assert!(data["reviewed_receipt_id"].is_null());
    put(&f.admin, &top, &data).await;
    let p = Publication::prepare(&x).await;
    (x, p, a, b, top)
}
#[tokio::test]
async fn unvisited_versions_identity_scope_and_shape() {
    let (x, p, a, b, top) = legacy().await;
    let c = &x.f.admin;
    let va = payload(c, &a).await["execution_version"].clone();
    let vt = payload(c, &top).await["execution_version"].clone();
    p.reject_edit(c, &b, "execution_version", va).await;
    p.reject_edit(c, &a, "execution_version", vt).await;
    for step in [&a, &b] {
        for (key, value) in [
            ("note", json!(" ")),
            ("observed_paths", json!(["other/elsewhere"])),
            ("environment_digest", json!("invalid")),
            ("session_id", json!("session-reviewer")),
            ("effects_settled", json!(true)),
            ("execution_version", json!("02")),
        ] {
            p.reject_edit(c, step, key, value).await;
        }
    }
    p.attempt(
        c,
        "two well-formed unvisited recovery rows under a legacy attestation",
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn unvisited_reconcile_does_not_allow_previous_receipt_id() {
    let (x, p, a, b, _) = legacy().await;
    let c = &x.f.admin;
    p.reject_edit(c, &a, "previous_receipt_id", json!(rid(&b)))
        .await;
    p.attempt(c, "unvisited reconcile restored").await.unwrap();
}
#[tokio::test]
async fn unvisited_attestation_cannot_review_itself() {
    let (x, p, _, b, _) = legacy().await;
    let c = &x.f.admin;
    p.reject_edit(c, &b, "reviewed_receipt_id", json!(rid(&b)))
        .await;
    p.attempt(c, "unvisited review reference restored")
        .await
        .unwrap();
}
#[tokio::test]
async fn unvisited_attestation_cannot_name_a_later_predecessor() {
    let (x, p, _, b, top) = legacy().await;
    let c = &x.f.admin;
    p.reject_edit(c, &b, "previous_receipt_id", json!(rid(&top)))
        .await;
    p.attempt(c, "unvisited predecessor restored")
        .await
        .unwrap();
}
#[tokio::test]
async fn unvisited_recovery_must_follow_execution_start() {
    let (x, p, a, _, _) = legacy().await;
    let c = &x.f.admin;
    p.reject_edit(c, &a, "execution_version", json!("1")).await;
    p.attempt(c, "unvisited recovery at the running version")
        .await
        .unwrap();
}
#[tokio::test]
async fn completion_and_activation_agree_on_reconcile_predecessor() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let root = direct(c).await;
    let middle = review(f, &root, known(f, false), false).await.unwrap();
    let end = review(f, &middle, known(f, true), true).await.unwrap();
    f.integrate().await;
    let mut d = payload(c, &middle).await;
    d["previous_receipt_id"] = json!(rid(&end));
    put(c, &middle, &d).await;
    finish(
        &x,
        "non-trusted intermediate with a forward predecessor",
        false,
    )
    .await;
    d.as_object_mut().unwrap().remove("previous_receipt_id");
    put(c, &middle, &d).await;
    finish(&x, "restored intermediate", true).await;
}
#[tokio::test]
async fn activation_checks_same_nontrusted_intermediate() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let root = direct(c).await;
    let middle = review(f, &root, known(f, false), false).await.unwrap();
    let end = review(f, &middle, known(f, true), true).await.unwrap();
    let p = Publication::prepare(&x).await;
    p.reject_edit(c, &middle, "previous_receipt_id", json!(rid(&end)))
        .await;
    p.attempt(c, "restored intermediate").await.unwrap();
}
async fn reference_check(other_execution: bool) {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let foreign = direct(c).await;
    let start = launch(f, true).await;
    let first = issue(&f.reads, "execution.report", &start, observation())
        .await
        .unwrap();
    let next = issue(&f.reads, "execution.report", &first, observation())
        .await
        .unwrap();
    let reference = if other_execution {
        rid(&foreign)
    } else {
        rid(&first)
    };
    let old = state(c).await;
    let answer = confirm(f, &next, known(f, true), Some(reference)).await;
    println!(
        "same execution={} attest={} revision={} -> {}",
        !other_execution,
        result(&answer),
        old["rev"],
        state(c).await["rev"]
    );
    if other_execution && matches!(answer, Err(PgError::PreconditionsChanged)) {
        assert_eq!(old, state(c).await);
        return;
    }
    let accepted = answer.unwrap();
    let data = payload(c, &accepted).await;
    println!(
        "settled={} predecessor_is_latest={} review_preserved={}",
        accepted["effects_settled"],
        data["previous_receipt_id"] == rid(&next),
        data["reviewed_receipt_id"] == reference
    );
    let mut step = accepted;
    for n in 1..=2 {
        step = review(f, &step, known(f, true), true).await.unwrap();
        println!(
            "confirmation {n} settled={} blocked={} execution_version={}",
            step["effects_settled"], step["recovery_blocked"], step["execution_version"]
        );
        assert_eq!(step["recovery_blocked"], false);
    }
    let p = Publication::prepare(&x).await;
    let answer = p
        .attempt(c, "after two consistent operator confirmations")
        .await;
    assert!(
        answer.is_ok(),
        "an accepted and cleared command history must stay usable for activation"
    );
}
#[tokio::test]
async fn command_history_with_earlier_local_reference_activates() {
    reference_check(false).await;
}
#[tokio::test]
async fn command_history_with_reference_to_another_execution_is_refused_or_recoverable() {
    reference_check(true).await;
}

#[path = "fixtures/delivery_publication.rs"]
mod publication;
async fn lookup(r: &WorkstreamReadStore, actor: &str, work: &str, id: &str) -> PgResult<Value> {
    let mut q = query("delivery.neutral.outcome");
    q.request_id = Some(id.into());
    q.work_id = Some(work.into());
    let response = r.query(TENANT, PROJECT, actor, q).await?;
    assert_eq!(response["data"]["outcome"], "committed");
    Ok(response["data"]["receipt"].clone())
}
async fn receipt(c: &Client, id: &str) -> Value {
    c.query_one("SELECT result_json FROM awr_team.delivery_sync_requests WHERE tenant_id=$1 AND project_id=$2 AND request_id=$3",
        &[&TENANT,&PROJECT,&id]).await.unwrap().get(0)
}
async fn write_result(c: &Client, id: &str, v: &Value) {
    update(c,"UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE tenant_id=$2 AND project_id=$3 AND request_id=$4",&[v,&TENANT,&PROJECT,&id]).await;
}
fn revision(v: &Value) -> i64 {
    text(&v["committed_project_revision"]).parse().unwrap()
}
async fn write_event(c: &Client, rev: i64, v: &Value) {
    update(c,"UPDATE awr_team.events SET payload_json=$1 WHERE tenant_id=$2 AND project_id=$3 AND project_revision=$4 AND event_index=0",&[v,&TENANT,&PROJECT,&rev]).await;
}
fn identity_fields(op: &str) -> &'static [&'static str] {
    match op.strip_prefix("delivery.").unwrap() {
        "candidate.select" => &["/selection_version", "/candidate_digest"],
        "connector.configure" => &["/connector_id", "/connector_version"],
        "route.configure" => &["/template_version", "/template_id"],
        "route.reuse" => &["/connector_id", "/template_id", "/template_version"],
        "inspection.reserve" | "integration.inspection.reserve" => {
            &["/generation", "/inspection_id"]
        }
        "facts.ingest" => &["/observation_receipt/receipt_id", "/event_replayed"],
        "integration.prepare" => &["/eligibility_digest", "/integration_id"],
        "integration.lease" => &["/lease_id", "/integration_id"],
        "integration.dispatch" => &["/eligibility_digest", "/integration_id", "/lease_id"],
        "integration.confirm" => &["/fact_id", "/integration_id"],
        "integration.reject_prepared" => &["/state", "/integration_id"],
        "source.prepare" | "source.renew" | "source.write" | "source.confirm"
        | "source.abandon" => &["/phase", "/publication_id", "/fence"],
        "pump.refresh" | "pump.claim" | "pump.defer" => &["/fence", "/intent_id"],
        _ => panic!("Unexpected delivery operation {op}"),
    }
}
async fn check_operation<T, Fut: std::future::Future<Output = PgResult<T>>>(
    c: &Client,
    r: &WorkstreamReadStore,
    who: &str,
    id: &str,
    retry: impl Fn() -> Fut,
) {
    let v = receipt(c, id).await;
    let work = text(&v["work_id"]);
    let op = text(&v["op"]);
    let rev = revision(&v);
    let exact = !matches!(op, "delivery.pump.refresh" | "delivery.pump.defer");
    let initial = state(c).await;
    let original:Value=c.query_one("SELECT payload_json FROM awr_team.events WHERE event_index=0 AND project_revision=$1 AND tenant_id=$2 AND project_id=$3",&[&rev,&TENANT,&PROJECT]).await.unwrap().get(0);
    assert_eq!(original, v["data"]);
    assert_eq!(lookup(r, who, work, id).await.unwrap(), v);
    if exact {
        let ok = retry().await;
        assert!(ok.is_ok(), "initial {op} {}", result(&ok));
    }
    let mut tested = 0;
    for path in identity_fields(op) {
        for event in [true, false] {
            let mut data = original.clone();
            let cell = data.pointer_mut(path).unwrap();
            *cell = match cell {
                Value::Bool(b) => json!(!*b),
                Value::String(s) if s.len() == 64 => json!(if s.starts_with('a') {
                    "b".repeat(64)
                } else {
                    "a".repeat(64)
                }),
                Value::String(s) if s.parse::<u64>().is_ok() => {
                    json!((s.parse::<u64>().unwrap() + 2).to_string())
                }
                Value::String(_) => json!("unrelated-value"),
                _ => panic!("unexpected {path} shape in {op}"),
            };
            let mut changed = v.clone();
            changed["data"] = data.clone();
            if event {
                write_event(c, rev, &data).await;
            } else {
                write_result(c, id, &changed).await;
            }
            let got = lookup(r, who, work, id).await;
            let again = if exact { Some(retry().await) } else { None };
            if event {
                write_event(c, rev, &original).await;
            } else {
                write_result(c, id, &v).await;
            }
            println!(
                "component {op} {path} copy={} outcome={} replay={}",
                if event { "event" } else { "result" },
                result(&got),
                again
                    .as_ref()
                    .map(result)
                    .unwrap_or_else(|| "not offered".into())
            );
            assert!(matches!(got, Err(PgError::SourceDivergence)));
            assert!(again.is_none_or(|a| matches!(a, Err(PgError::SourceDivergence))));
            tested += 1;
        }
    }
    assert_eq!(lookup(r, who, work, id).await.unwrap(), v);
    if exact {
        let ok = retry().await;
        assert!(ok.is_ok(), "restored {op} {}", result(&ok));
    }
    assert_eq!(state(c).await, initial);
    println!("matrix {op} checked={tested} exact={exact} restored=true");
}
macro_rules! verify {
    ($f:expr, $actor:expr, $method:ident, $arg:expr) => {{
        let request = &$arg;
        check_operation(&$f.admin, &$f.reads, $actor, &request.request_id, || {
            $f.store.$method(TENANT, PROJECT, $actor, request.clone())
        })
        .await;
    }};
}
fn ticket(f: &Fixture) -> ReserveDeliveryInspection {
    ReserveDeliveryInspection {
        connector_id: "git".into(),
        lease_seconds: 180,
        connector_version: "1".into(),
        request_id: key(),
        candidate_digest: f.request.candidate_digest.clone(),
        read_set: f.set.clone(),
    }
}
async fn batch(f: &Fixture) -> (ReserveDeliveryInspection, IngestDeliveryFacts, Value) {
    let t = ticket(f);
    let reserved = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, t.clone())
        .await
        .unwrap();
    let fact = VerificationRun {
        run_id: key(),
        check: "report".into(),
        binding: f.selection.candidate.binding.clone(),
        result_artifact: Some(f.selection.candidate.manifest.entries[0].clone()),
        outcome: VerificationOutcome::Passed,
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: "fixture://package/inspection".into(),
            observed_at_unix_ms: None,
            recorded_at_unix_ms: 2800,
        },
    };
    let record = DeliveryEnvelope {
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        protocol: DELIVERY_PROTOCOL.into(),
        record: DeliveryRecord::Verification(fact),
    };
    let req = IngestDeliveryFacts {
        request_id: key(),
        event_id: key(),
        read_set: f.set.clone(),
        connector_id: t.connector_id.clone(),
        inspection_id: text(&reserved["data"]["inspection_id"]).into(),
        records: vec![record],
    };
    let saved = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
        .await
        .unwrap();
    (t, req, saved)
}
#[tokio::test]
async fn delivery_selection_inspection_and_ingestion() {
    let f = integration_fixture::setup_content_integration().await;
    verify!(f, A, select_candidate, f.selection);
    let (t, req, _) = batch(&f).await;
    verify!(f, WORKER, reserve_inspection, t);
    verify!(f, WORKER, ingest_facts, req);
}
#[tokio::test]
async fn delivery_integration_lifecycle() {
    let f = integration_fixture::setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = text(&prepared["integration_id"]);
    verify!(f, SUPERVISOR, prepare_integration, f.request);
    let lease = f.lease_request(&key(), id);
    let active = f
        .store
        .lease_integration(TENANT, PROJECT, WORKER, lease.clone())
        .await
        .unwrap();
    verify!(f, WORKER, lease_integration, lease);
    let dispatch = f.dispatch_request(&key(), id, text(&active["data"]["lease_id"]));
    let initial = f
        .store
        .dispatch_integration(TENANT, PROJECT, WORKER, dispatch.clone())
        .await
        .unwrap();
    assert!(initial.permit.is_some());
    check_operation(&f.admin, &f.reads, WORKER, &dispatch.request_id, || async {
        let d = f
            .store
            .dispatch_integration(TENANT, PROJECT, WORKER, dispatch.clone())
            .await?;
        assert!(d.permit.is_none());
        Ok(d.receipt)
    })
    .await;
    let t = ticket(&f);
    f.store
        .reserve_integration_inspection(TENANT, PROJECT, WORKER, id, t.clone())
        .await
        .unwrap();
    check_operation(&f.admin, &f.reads, WORKER, &t.request_id, || {
        f.store
            .reserve_integration_inspection(TENANT, PROJECT, WORKER, id, t.clone())
    })
    .await;
    let fact = f
        .ingest_record(&key(), f.observation(id, IntegrationOutcome::Applied))
        .await;
    let done = f.confirm_request(&key(), id, &fact);
    f.store
        .confirm_integration(TENANT, PROJECT, WORKER, done.clone())
        .await
        .unwrap();
    verify!(f, WORKER, confirm_integration, done);
}
#[tokio::test]
async fn delivery_integration_return() {
    let f = integration_fixture::setup_content_integration().await;
    let prepared = f.prepared().await;
    let cancel = RejectPreparedDeliveryIntegration {
        read_set: f.set.clone(),
        request_id: key(),
        integration_id: text(&prepared["integration_id"]).into(),
        reason: "The package needs a revised review.".into(),
    };
    f.store
        .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, cancel.clone())
        .await
        .unwrap();
    verify!(f, SUPERVISOR, reject_prepared_integration, cancel);
}
#[tokio::test]
async fn delivery_source_phases() {
    let f = publication::setup_publisher().await;
    let req = f.request(&key()).await;
    let initial = f
        .store
        .prepare_source_publication(TENANT, PROJECT, A, req.clone())
        .await
        .unwrap();
    verify!(f, A, prepare_source_publication, req);
    let stage = &initial["data"];
    update(&f.admin,"UPDATE awr_team.delivery_source_publications SET expires_at=now()-interval '1 minute' WHERE id=$1",&[&text(&stage["publication_id"])]).await;
    let renew = RenewDeliveryPublicationLease {
        step: f.step(stage, &key()),
        lease_seconds: 180,
    };
    let new = f
        .store
        .renew_source_publication(TENANT, PROJECT, A, renew.clone())
        .await
        .unwrap();
    check_operation(&f.admin, &f.reads, A, &renew.step.request_id, || {
        f.store
            .renew_source_publication(TENANT, PROJECT, A, renew.clone())
    })
    .await;
    let write = f.step(&new["data"], &key());
    f.store
        .write_source_publication(TENANT, PROJECT, A, write.clone())
        .await
        .unwrap();
    let bytes = f.bytes();
    verify!(f, A, write_source_publication, write);
    let finish = f.step(&new["data"], &key());
    f.store
        .confirm_source_publication(TENANT, PROJECT, A, finish.clone())
        .await
        .unwrap();
    verify!(f, A, confirm_source_publication, finish);
    assert_eq!(bytes, f.bytes());
}
#[tokio::test]
async fn delivery_source_abandonment() {
    let f = publication::setup_publisher().await;
    let before = f.bytes();
    let data = f.prepare(&key()).await;
    let req = f.step(&data, &key());
    f.store
        .abandon_source_publication(TENANT, PROJECT, A, req.clone())
        .await
        .unwrap();
    verify!(f, A, abandon_source_publication, req);
    assert_eq!(before, f.bytes());
}

async fn route_checks(compare_components: bool) {
    let (_g, c, name, r) = fixture::setup_with_assigned_tasks().await;
    fixture::enable_writes(&c).await;
    update(&c,"UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a' AND workstream_id=$1",&[&awr_core::Id::from(1).to_string()]).await;
    update(&c,"INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES($1,'collector28','system','Package collector','active')",&[&TENANT]).await;
    let store =
        DeliverySyncStore::from_config(common::with_app_role(&common::test_config(), &name));
    let owner = publication::set(&prepare(&r, A, "a").await);
    let mapping = DeliveryConnectorMapping {
        provider: "reference".into(),
        connector_id: "packages".into(),
        resource: "fixture://package-archive".into(),
        principal_actor_id: "collector28".into(),
        principal_client_id: "package-reader".into(),
        fact_source: FactSource::AdapterObservation,
        enabled: true,
        source_locator: None,
    };
    let create = ConfigureDeliveryConnector {
        read_set: owner.clone(),
        request_id: key(),
        expected_connector_version: "0".into(),
        mapping,
    };
    store
        .configure_connector(TENANT, PROJECT, A, create.clone())
        .await
        .unwrap();
    if !compare_components {
        check_operation(&c, &r, A, &create.request_id, || {
            store.configure_connector(TENANT, PROJECT, A, create.clone())
        })
        .await;
    }
    for route in ["blue", "blue:1:west"] {
        let template = ConfigureDeliveryRouteTemplate {
            read_set: owner.clone(),
            request_id: key(),
            template_id: route.into(),
            expected_template_version: "0".into(),
            source_connector_id: "packages".into(),
            source_connector_version: "1".into(),
            enabled: true,
        };
        store
            .configure_route_template(TENANT, PROJECT, A, template.clone())
            .await
            .unwrap();
        if !compare_components && route == "blue" {
            check_operation(&c, &r, A, &template.request_id, || {
                store.configure_route_template(TENANT, PROJECT, A, template.clone())
            })
            .await;
        }
    }
    c.batch_execute(r#"UPDATE awr_team.project_memberships SET assignment_grant=true, business_roles='["supervisor"]' WHERE actor_id='agent';
        UPDATE awr_team.workstream_grants SET can_manage=false WHERE client_id='cli-a'"#).await.unwrap();
    let other = publication::set(&prepare(&r, A, "aa-assigned").await);
    let req = ReuseDeliveryRouteTemplate {
        read_set: other,
        request_id: key(),
        template_id: "blue".into(),
        template_version: "1".into(),
        source_connector_version: "1".into(),
        connector_id: "west:1:api".into(),
    };
    let v = store
        .reuse_route_template(TENANT, PROJECT, A, req.clone())
        .await
        .unwrap();
    let id = &req.request_id;
    let replay = || store.reuse_route_template(TENANT, PROJECT, A, req.clone());
    if !compare_components {
        check_operation(&c, &r, A, id, replay).await;
        return;
    }
    let original = &v["data"];
    let mut other = original.clone();
    other["template_id"] = json!("blue:1:west");
    other["connector_id"] = json!("api");
    let work = &req.read_set.work_id;
    assert_eq!(lookup(&r, A, work, id).await.unwrap(), v);
    assert_eq!(replay().await.unwrap()["data"], *original);
    let before = state(&c).await;
    let mut differences = vec![];
    for side in ["event", "result"] {
        if side == "event" {
            write_event(&c, revision(&v), &other).await;
        } else {
            let mut changed = v.clone();
            changed["data"] = other.clone();
            write_result(&c, id, &changed).await;
        }
        let read = lookup(&r, A, work, id).await;
        let retry = replay().await;
        println!(
            "route {side}: original=(blue,1,west:1:api) other=(blue:1:west,1,api) outcome={} replay={} returned_connector={}",
            result(&read),
            result(&retry),
            read.as_ref()
                .map(|v| v["data"]["connector_id"].clone())
                .unwrap_or_default()
        );
        if !matches!(read, Err(PgError::SourceDivergence))
            || !matches!(retry, Err(PgError::SourceDivergence))
        {
            differences.push(side);
        }
        write_result(&c, id, &v).await;
        write_event(&c, revision(&v), original).await;
    }
    assert_eq!(before, state(&c).await);
    assert_eq!(lookup(&r, A, work, id).await.unwrap(), v);
    assert_eq!(replay().await.unwrap()["data"], *original);
    assert!(
        differences.is_empty(),
        "different component tuples accepted in {differences:?}"
    );
}
#[tokio::test]
async fn delivery_configure_and_reuse() {
    route_checks(false).await;
}
#[tokio::test]
async fn delivery_distinct_route_components_remain_distinct() {
    route_checks(true).await;
}
#[tokio::test]
async fn delivery_pump_claim_and_both_outcome_only_operations() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    x.finalize(&key()).await;
    let list = x.queue().await;
    let row = list["intents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "refresh")
        .unwrap();
    let claim = ClaimDeliverySyncIntent {
        request_id: key(),
        read_set: serde_json::from_value(row["read_set"].clone()).unwrap(),
        intent_id: text(&row["intent_id"]).into(),
        worker_id: "package-publisher".into(),
        expected_fence: text(&row["fence"]).into(),
        lease_seconds: 180,
    };
    let lease = f
        .store
        .claim_sync_intent(TENANT, PROJECT, WORKER, claim.clone())
        .await
        .unwrap()
        .unwrap();
    verify!(f, WORKER, claim_sync_intent, claim);
    let ack = f
        .store
        .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, &lease)
        .await
        .unwrap();
    let source = x.take(&key(), "source").await;
    let defer = f
        .store
        .defer_sync_intent(TENANT, PROJECT, WORKER, &source, "source_unavailable", 120)
        .await
        .unwrap();
    for done in [&ack, &defer] {
        assert!(matches!(
            text(&done["op"]),
            "delivery.pump.refresh" | "delivery.pump.defer"
        ));
        check_operation(
            &f.admin,
            &f.reads,
            WORKER,
            text(&done["request_id"]),
            || async {
                unreachable!("closed lease has no exact replay entry");
                #[allow(unreachable_code)]
                Ok(())
            },
        )
        .await;
    }
}

async fn check_batch_available(f: &Fixture, original: &Value) -> bool {
    let view = f.store.inspect(TENANT, PROJECT, SUPERVISOR, "a").await;
    match view {
        Err(PgError::SourceDivergence) => false,
        Ok(v) => v["facts"].as_array().unwrap().iter().any(|item| {
            item["fact_id"] == original["data"]["observation_receipt"]["fact_ids"][0]
                && item["current"] == true
        }),
        Err(e) => panic!("unexpected inspection error {e:?}"),
    }
}
#[tokio::test]
async fn inbox_preserves_cardinality_and_checks_index_zero() {
    let f = integration_fixture::setup_content_integration().await;
    let c = &f.admin;
    let (_, req, saved) = batch(&f).await;
    let rev = revision(&saved);
    assert!(check_batch_available(&f, &saved).await);
    for duplicate in [false, true] {
        let spare = key();
        if duplicate {
            update(c,"INSERT INTO awr_team.events(tenant_id,project_id,id,event_type,project_revision,event_index,work_id,workstream_id,actor_id,payload_json)
              SELECT tenant_id,project_id,$1,event_type,project_revision,7,work_id,workstream_id,actor_id,payload_json FROM awr_team.events
              WHERE tenant_id=$2 AND project_id=$3 AND project_revision=$4 AND event_index=0",&[&spare,&TENANT,&PROJECT,&rev]).await;
        } else {
            update(c,"UPDATE awr_team.events SET event_index=7 WHERE project_revision=$1 AND event_index=0",&[&rev]).await;
        }
        let mut retry = req.clone();
        retry.request_id = key();
        let before = state(c).await;
        let visible = check_batch_available(&f, &saved).await;
        let same_event = f.store.ingest_facts(TENANT, PROJECT, WORKER, retry).await;
        let historical = lookup(&f.reads, WORKER, "a", &req.request_id).await;
        let exact = f
            .store
            .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
            .await;
        println!(
            "inbox duplicate={duplicate} current={visible} new_request={} outcome={} exact={}",
            result(&same_event),
            result(&historical),
            result(&exact)
        );
        assert!(!visible && matches!(same_event, Err(PgError::SourceDivergence)));
        if !duplicate {
            assert!(
                matches!(historical, Err(PgError::SourceDivergence))
                    && matches!(exact, Err(PgError::SourceDivergence))
            );
        }
        assert_eq!(before, state(c).await);
        if duplicate {
            update(c, "DELETE FROM awr_team.events WHERE id=$1", &[&spare]).await;
        } else {
            update(c,"UPDATE awr_team.events SET event_index=0 WHERE project_revision=$1 AND event_index=7",&[&rev]).await;
        }
        assert!(check_batch_available(&f, &saved).await);
        assert_eq!(
            lookup(&f.reads, WORKER, "a", &req.request_id)
                .await
                .unwrap(),
            saved
        );
    }
}
#[tokio::test]
async fn receipt_header_and_unrelated_inspection_revision() {
    let f = integration_fixture::setup_content_integration().await;
    let c = &f.admin;
    let a = ticket(&f);
    let b = ticket(&f);
    let call =
        |t: ReserveDeliveryInspection| f.store.reserve_inspection(TENANT, PROJECT, WORKER, t);
    let first = call(a.clone()).await.unwrap();
    let second = call(b).await.unwrap();
    assert_ne!(
        first["data"]["inspection_id"],
        second["data"]["inspection_id"]
    );
    let before = state(c).await;
    for (field, bad) in [
        ("request_id", json!("unrelated")),
        ("source_snapshot_id", json!("not-recorded")),
        ("workstream_id", json!(awr_core::Id::from(2))),
        ("replayed", json!(true)),
        ("op", json!("delivery.integration.inspection.reserve")),
        ("work_id", json!("c")),
        (
            "committed_project_revision",
            second["committed_project_revision"].clone(),
        ),
        ("committed_project_revision", json!(revision(&first))),
        (
            "committed_project_revision",
            json!(format!("0{}", revision(&first))),
        ),
    ] {
        let mut changed = first.clone();
        changed[field] = bad;
        write_result(c, &a.request_id, &changed).await;
        let read = lookup(&f.reads, WORKER, "a", &a.request_id).await;
        let replay = call(a.clone()).await;
        println!(
            "header {field} {} outcome={} replay={}",
            changed[field],
            result(&read),
            result(&replay)
        );
        assert!(
            matches!(read, Err(PgError::SourceDivergence))
                || field == "work_id" && matches!(read, Err(PgError::Forbidden))
        );
        assert!(matches!(replay, Err(PgError::SourceDivergence)));
    }
    write_result(c, &a.request_id, &first).await;
    assert_eq!(
        lookup(&f.reads, WORKER, "a", &a.request_id).await.unwrap(),
        first
    );
    assert_eq!(call(a).await.unwrap()["replayed"], true);
    assert_eq!(state(c).await, before);
}
#[tokio::test]
async fn distinct_retry_requests_do_not_share_a_commit_revision() {
    let f = integration_fixture::setup_content_integration().await;
    let c = &f.admin;
    let (_, mut request, _) = batch(&f).await;
    let ingest = |req: IngestDeliveryFacts| f.store.ingest_facts(TENANT, PROJECT, WORKER, req);
    request.request_id = key();
    let one = ingest(request.clone()).await.unwrap();
    let mut second = request.clone();
    second.request_id = key();
    let two = ingest(second).await.unwrap();
    assert_eq!(one["data"]["event_replayed"], true);
    assert_eq!(one["data"], two["data"]);
    assert_ne!(revision(&one), revision(&two));
    let before = state(c).await;
    let mut changed = one.clone();
    changed["committed_project_revision"] = two["committed_project_revision"].clone();
    write_result(c, &request.request_id, &changed).await;
    let read = lookup(&f.reads, WORKER, "a", &request.request_id).await;
    let retry = ingest(request.clone()).await;
    let n: i64 = c
        .query_one(
            "SELECT COUNT(DISTINCT request_id) FROM awr_team.delivery_sync_requests
        WHERE result_json->>'committed_project_revision'=$1",
            &[&text(&two["committed_project_revision"])],
        )
        .await
        .unwrap()
        .get(0);
    println!(
        "original_revision={} second_revision={} requests_claiming_second_revision={n} outcome={} exact={} returned_revision={}",
        revision(&one),
        revision(&two),
        result(&read),
        result(&retry),
        read.as_ref().map(revision).unwrap_or(-1)
    );
    assert_eq!(n, 2);
    write_result(c, &request.request_id, &one).await;
    assert_eq!(
        lookup(&f.reads, WORKER, "a", &request.request_id)
            .await
            .unwrap(),
        one
    );
    assert_eq!(revision(&ingest(request).await.unwrap()), revision(&one));
    assert_eq!(state(c).await, before);
    assert!(
        matches!(read, Err(PgError::SourceDivergence))
            && matches!(retry, Err(PgError::SourceDivergence)),
        "two separate request commits were both attributed to the same project revision"
    );
}
#[tokio::test]
async fn ownership_is_checked_at_the_original_snapshot() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let id = &f.selection.request_id;
    let history = receipt(c, id).await;
    let old = text(&history["source_snapshot_id"]);
    let successor = x.activate_successor(Some("c")).await;
    assert_ne!(old, successor.snapshot_id);
    let read = || lookup(&f.reads, A, "a", id);
    assert_eq!(read().await.unwrap(), history);
    let exact = f
        .store
        .select_candidate(TENANT, PROJECT, A, f.selection.clone())
        .await;
    println!(
        "past receipt still readable with changed active snapshot, stale write preconditions={}",
        result(&exact)
    );
    assert!(matches!(exact, Err(PgError::PreconditionsChanged)));
    let update_owner = "UPDATE awr_team.workstream_snapshot_ownership SET workstream_id=$1 WHERE snapshot_id=$2 AND work_id='a'";
    update(c, update_owner, &[&awr_core::Id::from(2).to_string(), &old]).await;
    let response = read().await;
    println!("historical ownership changed -> {}", result(&response));
    assert!(matches!(response, Err(PgError::SourceDivergence)));
    update(c, update_owner, &[&text(&history["workstream_id"]), &old]).await;
    assert_eq!(read().await.unwrap(), history);
}
#[tokio::test]
async fn a_later_owned_snapshot_cannot_describe_an_earlier_selection() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let id = &f.selection.request_id;
    let saved = receipt(c, id).await;
    let newer = x.activate_successor(Some("c")).await;
    let activation:i64=c.query_one("SELECT project_revision FROM awr_team.events WHERE event_type='source.activated' AND payload_json->>'snapshot_id'=$1",&[&newer.snapshot_id]).await.unwrap().get(0);
    assert!(activation > revision(&saved));
    assert_ne!(saved["source_snapshot_id"], newer.snapshot_id);
    let read = || lookup(&f.reads, A, "a", id);
    assert_eq!(read().await.unwrap(), saved);
    let mut later = saved.clone();
    later["source_snapshot_id"] = json!(newer.snapshot_id);
    write_result(c, id, &later).await;
    let observed = read().await;
    println!(
        "commit_revision={} later_snapshot_activated_at={activation} outcome={} returned_later_snapshot={}",
        revision(&saved),
        result(&observed),
        observed
            .as_ref()
            .is_ok_and(|v| v["source_snapshot_id"] == newer.snapshot_id)
    );
    write_result(c, id, &saved).await;
    assert_eq!(read().await.unwrap(), saved);
    assert!(
        matches!(observed, Err(PgError::SourceDivergence)),
        "outcome used a snapshot that was not active yet"
    );
}
#[tokio::test]
async fn top_recovery_cannot_have_the_pre_start_version() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, true).await;
    let done = confirm(f, &start, known(f, true), None).await.unwrap();
    let p = Publication::prepare(&x).await;
    move_tip(c, &done, -1).await;
    println!(
        "first receipt version={} execution counter was reduced from 3 to 2",
        payload(c, &done).await["execution_version"]
    );
    p.reject(c, "settling attestation recorded at prepare version 1")
        .await;
    move_tip(c, &done, 1).await;
    p.attempt(c, "running version restored").await.unwrap();
}

#[tokio::test]
async fn precise_predecessor_cannot_skip_a_real_receipt_after_cancel() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, true).await;
    let cancelled = issue(&f.reads, "execution.cancel", &start, json!({}))
        .await
        .unwrap();
    let first = confirm(f, &cancelled, pending(f), None).await.unwrap();
    let next = confirm(f, &first, pending(f), Some(rid(&first)))
        .await
        .unwrap();
    let top = confirm(f, &next, known(f, true), None).await.unwrap();
    assert_eq!(payload(c, &top).await["previous_receipt_id"], rid(&next));
    let end = review(f, &top, known(f, true), true).await.unwrap();
    assert_eq!(end["recovery_blocked"], false);
    let p = Publication::prepare(&x).await;
    println!(
        "cancel at version 2, persisted recovery versions 3,4,5,6. Replacing explicit 5 -> 4 by 5 -> 3."
    );
    p.reject_edit(c, &top, "previous_receipt_id", json!(rid(&first)))
        .await;
    p.attempt(c, "exact predecessor after cancellation")
        .await
        .unwrap();
}
#[tokio::test]
async fn caller_observation_separated_from_a_settled_recovery_by_a_review() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, false).await;
    let a = issue(
        &f.reads,
        "execution.report",
        &start,
        report_fields(f, false),
    )
    .await
    .unwrap();
    let b = review(f, &a, known(f, false), false).await.unwrap();
    let d = review(f, &b, known(f, false), false).await.unwrap();
    let follow = issue(&f.reads, "execution.report", &d, report_fields(f, false))
        .await
        .unwrap();
    assert_eq!(follow["receipt_kind"], "caller_observation");
    let tip = review(f, &follow, known(f, true), true).await.unwrap();
    assert_eq!(tip["effects_settled"], true);
    let p = Publication::prepare(&x).await;
    let original = payload(c, &b).await;
    let mut settled = original.clone();
    settled["executor_stopped"] = json!(true);
    settled["effects_settled"] = json!(true);
    put(c, &b, &settled).await;
    p.reject(
        c,
        "caller observation two versions after operator settlement",
    )
    .await;
    put(c, &b, &original).await;
    p.attempt(c, "caller observation preceding first settlement")
        .await
        .unwrap();
}
#[tokio::test]
async fn completion_rejects_distant_observation_after_workspace_settlement() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let root = direct(c).await;
    let a = review(f, &root, known(f, false), false).await.unwrap();
    let middle = review(f, &a, known(f, false), false).await.unwrap();
    let b = review(f, &middle, known(f, false), false).await.unwrap();
    review(f, &b, known(f, true), true).await.unwrap();
    f.integrate().await;
    let saved = payload(c, &middle).await;
    let root_payload = payload(c, &root).await;
    let mut follow = report_fields(f, false);
    for prop in [
        "client_id",
        "session_id",
        "coordinator_epoch",
        "contract_hash",
        "scope_violation",
        "workstream_id",
        "ownership_version",
        "terminal_reported",
        "artifact_verified",
    ] {
        follow[prop] = root_payload[prop].clone();
    }
    follow["execution_version"] = saved["execution_version"].clone();
    follow["reviewed_receipt_id"] = json!(rid(&a));
    follow["effects_settled"] = json!(false);
    let sql =
        "UPDATE awr_team.execution_receipts SET receipt_kind=$1,reporter_actor_id=$2 WHERE id=$3";
    put(c, &middle, &follow).await;
    update(c, sql, &[&"caller_observation", &"agent", &rid(&middle)]).await;
    finish(
        &x,
        "observation separated from settled root by an unsettled review",
        false,
    )
    .await;
    put(c, &middle, &saved).await;
    update(c, sql, &[&"reconcile", &"supervisor", &rid(&middle)]).await;
    finish(&x, "unchanged operator review restored", true).await;
}
#[tokio::test]
async fn report_contract_for_all_terminal_outcomes_and_optional_stop() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    for outcome in ["failed", "cancelled", "succeeded"] {
        let s = launch(f, false).await;
        let original = state(c).await;
        for field in ["no_external_effects", "executor_stopped"] {
            let mut obj = report_fields(f, true);
            obj["outcome"] = json!(outcome);
            obj["workspace_settlement"][field] = Value::Null;
            let r = issue(&f.reads, "execution.report", &s, obj).await;
            println!("terminal {outcome} null {field} = {}", result(&r));
            assert!(r.is_err());
            assert_eq!(original, state(c).await);
        }
        let mut full = report_fields(f, true);
        full["outcome"] = json!(outcome);
        if outcome != "succeeded" {
            full.as_object_mut().unwrap().remove("output_digest");
        }
        let t = issue(&f.reads, "execution.report", &s, full).await.unwrap();
        assert_eq!(t["effects_settled"], true);
        assert_eq!(t["state"], outcome);
        println!("declared {outcome} settled={}", t["effects_settled"]);
    }
    let start = launch(f, false).await;
    let open = issue(&f.reads, "execution.report", &start, observation())
        .await
        .unwrap();
    assert_eq!(open["state"], "unknown");
    let mut facts = known(f, true);
    facts.as_object_mut().unwrap().remove("executor_stopped");
    let closed = review(f, &open, facts, true).await.unwrap();
    println!(
        "unknown without declaration -> {}, legacy review without stop field -> {}",
        open["state"], closed["state"]
    );
    assert_eq!(closed["effects_settled"], true);
    Publication::prepare(&x)
        .await
        .attempt(c, "terminal declaration and legacy review controls")
        .await
        .unwrap();
}
#[tokio::test]
async fn current_result_cannot_be_reassigned_to_an_older_owned_snapshot() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let c = &f.admin;
    let id = &f.selection.request_id;
    let v = receipt(c, id).await;
    let old=c.query_opt("SELECT o.snapshot_id FROM awr_team.workstream_snapshot_ownership o
        WHERE o.tenant_id=$1 AND o.project_id=$2 AND o.work_id='a' AND o.workstream_id=$3 AND o.snapshot_id<>$4 LIMIT 1",
        &[&TENANT,&PROJECT,&text(&v["workstream_id"]),&text(&v["source_snapshot_id"])]).await.unwrap();
    let old: String = old
        .expect("fixture must have an earlier owned snapshot")
        .get(0);
    let mut changed = v.clone();
    changed["source_snapshot_id"] = json!(old);
    let read = || lookup(&f.reads, A, "a", id);
    let replay = || {
        f.store
            .select_candidate(TENANT, PROJECT, A, f.selection.clone())
    };
    assert_eq!(read().await.unwrap(), v);
    assert_eq!(replay().await.unwrap()["replayed"], true);
    write_result(c, id, &changed).await;
    let got = read().await;
    let exact = replay().await;
    println!(
        "same owner with older snapshot, outcome={} replay={} older_snapshot_returned={}",
        result(&got),
        result(&exact),
        got.as_ref().is_ok_and(|r| r["source_snapshot_id"] == old)
    );
    write_result(c, id, &v).await;
    assert_eq!(read().await.unwrap(), v);
    assert_eq!(replay().await.unwrap()["replayed"], true);
    assert!(
        matches!(got, Err(PgError::SourceDivergence))
            && matches!(exact, Err(PgError::SourceDivergence))
    );
}

// Simulate retained history that predates permanent immutability. The first
// settlement and the current review agree, but another settlement does not.
#[tokio::test]
async fn recovery_does_not_clear_a_conflicting_second_settlement() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let root = direct(c).await;
    let second = review(f, &root, known(f, true), true).await.unwrap();
    let open = review(f, &second, known(f, false), false).await.unwrap();
    let mut different = payload(c, &second).await;
    different["environment_digest"] = json!("6".repeat(64));
    put(c, &second, &different).await;
    let before = state(c).await;
    let clear = review(f, &open, known(f, true), true).await;
    let after = state(c).await;
    println!(
        "two different settled environments, later confirmation={} revision={} -> {} recovery_blocked={}",
        result(&clear),
        before["rev"],
        after["rev"],
        clear
            .as_ref()
            .map(|v| v["recovery_blocked"].clone())
            .unwrap_or_default()
    );
    if let Ok(done) = &clear {
        assert_eq!(done["effects_settled"], true);
        if done["recovery_blocked"] == false {
            let p = Publication::prepare(&x).await;
            p.reject(c, "conflicting second settlement after reported clearance")
                .await;
            panic!("confirmation cleared a history with mutually inconsistent settlements");
        }
    } else {
        assert_eq!(before, after);
    }
}
#[tokio::test]
async fn connected_recovery_chain_starts_after_preparation() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, false).await;
    let root = review(f, &start, pending(f), false).await.unwrap();
    let end = review(f, &root, known(f, true), true).await.unwrap();
    let p = Publication::prepare(&x).await;
    change_version(c, &root, -1).await;
    move_tip(c, &end, -1).await;
    p.reject(
        c,
        "connected reconciliations at versions 1 and 2 before counter 3",
    )
    .await;
    change_version(c, &root, 1).await;
    move_tip(c, &end, 1).await;
    p.attempt(c, "restored versions 2 and 3").await.unwrap();
}
#[tokio::test]
async fn cancellation_with_an_exact_predecessor_is_supported() {
    let x = scenario().await;
    let f = &x.f;
    let c = &f.admin;
    let start = launch(f, true).await;
    let first = confirm(f, &start, pending(f), None).await.unwrap();
    let cancelled = issue(&f.reads, "execution.cancel", &first, json!({}))
        .await
        .unwrap();
    let next = confirm(f, &cancelled, pending(f), None).await.unwrap();
    let top = confirm(f, &next, known(f, true), None).await.unwrap();
    assert_eq!(payload(c, &next).await["previous_receipt_id"], rid(&first));
    assert_eq!(payload(c, &top).await["previous_receipt_id"], rid(&next));
    review(f, &top, known(f, true), true).await.unwrap();
    let p = Publication::prepare(&x).await;
    p.attempt(
        c,
        "v4 -> v2 across a cancellation without a version 3 receipt",
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn repeated_ingest_operations_remain_separate_receipts_when_intact() {
    let f = integration_fixture::setup_content_integration().await;
    let (_, mut req, original) = batch(&f).await;
    let mut last = revision(&original);
    for _ in 0..2 {
        req.request_id = key();
        let done = f
            .store
            .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
            .await
            .unwrap();
        assert!(revision(&done) > last);
        last = revision(&done);
        assert_eq!(done["data"]["event_replayed"], true);
        assert_eq!(
            done["data"]["observation_receipt"],
            original["data"]["observation_receipt"]
        );
        assert_eq!(
            lookup(&f.reads, WORKER, "a", &req.request_id)
                .await
                .unwrap(),
            done
        );
        let again = f
            .store
            .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
            .await
            .unwrap();
        assert_eq!(revision(&again), last);
        assert_eq!(again["replayed"], true);
        println!("valid event retry revision {last} exact and historical results agree");
    }
    assert!(check_batch_available(&f, &original).await);
}
