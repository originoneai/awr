//! Round 24. Check public transitions and persisted state on isolated PostgreSQL fixtures.
//! Only the common setup modules are shared with repository tests.
#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;

use acceptance::SourceFixture;
use awr_team::{SourceActivationPlan, delivery::*};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::*;
use serde_json::{Value, json};
use tokio_postgres::types::ToSql;

fn string(v: &Value) -> String {
    v.as_str().unwrap().to_owned()
}
fn status<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn change(f: &Fixture, sql: &str, params: &[&(dyn ToSql + Sync)]) {
    assert_eq!(
        f.admin.execute(sql, params).await.unwrap(),
        1,
        "expected a single fixture row for {sql}"
    );
}
async fn value(f: &Fixture, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Value {
    f.admin.query_one(sql, params).await.unwrap().get(0)
}
async fn state(f: &Fixture) -> Value {
    value(
        f,
        "SELECT jsonb_build_object('revision',project_revision,'snapshot',active_snapshot_id,
        'events',(SELECT count(*) FROM awr_team.events),
        'requests',(SELECT count(*) FROM awr_team.delivery_sync_requests),
        'receipts',(SELECT count(*) FROM awr_team.execution_receipts),
        'guards',(SELECT count(*) FROM awr_team.delivery_integration_target_guards),
        'completions',(SELECT count(*) FROM awr_team.completion_receipts),
        'work',(SELECT state FROM awr_team.work_runtime WHERE work_id='a'),
        'intents',(SELECT jsonb_agg(state ORDER BY id) FROM awr_team.delivery_integration_intents))
        FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
        &[&TENANT, &PROJECT],
    )
    .await
}
async fn execute(f: &Fixture, op: &str, key: &str, mut args: Value) -> PgResult<Value> {
    let supervisor = matches!(op, "execution.reconcile" | "delivery.finalize");
    let actor = if supervisor { SUPERVISOR } else { A };
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    let p = f.reads.query(TENANT, PROJECT, actor, q).await?;
    args["session_id"] = json!(if supervisor {
        "session-supervisor"
    } else {
        "session-a"
    });
    args["expected_session_version"] = json!("1");
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "execution.reconcile"
    ) {
        args["expected_work_version"] = p["data"]["runtime"]["work_version"].clone();
    }
    Ok(f.reads
        .commands()
        .execute(TENANT, PROJECT, actor, command(&p, key, op, args))
        .await?["receipt"]["data"]
        .take())
}
async fn finish(f: &Fixture) -> PgResult<Value> {
    execute(
        f,
        "delivery.finalize",
        "complete-package",
        json!({"context_complete":true,"evidence_id":f.evidence["evidence_id"]}),
    )
    .await
}

fn lease_fields(f: &Fixture) -> Value {
    json!({"claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version})
}
async fn new_run(f: &Fixture) -> Value {
    let mut p = lease_fields(f);
    p["declared_scope"] = json!(["src/api"]);
    p["input_digest"] = json!(INPUT);
    let prepared = execute(f, "execution.prepare", "additional-plan", p)
        .await
        .unwrap();
    let mut args = lease_fields(f);
    args["execution_id"] = prepared["execution_id"].clone();
    args["expected_execution_version"] = prepared["execution_version"].clone();
    args["execution_mode"] = json!("caller_managed");
    execute(f, "execution.start", "additional-start", args)
        .await
        .unwrap()
}
async fn caller(f: &Fixture, step: &Value, key: &str, declared: bool) -> PgResult<Value> {
    let mut report = json!({"execution_id":step["execution_id"],"expected_execution_version":step["execution_version"],
        "observed_paths":["src/api/result.json"],"note":"The output is present but the workspace check is pending.",
        "outcome":"unknown","output_digest":f.selection.candidate.manifest.entries[0].sha256});
    if declared {
        let mut decl = lease_fields(f);
        decl.as_object_mut().unwrap().extend(json!({"workspace_id":"synthetic-workspace-a","input_digest":INPUT,
            "environment_digest":"c".repeat(64),"executor_stopped":false,"no_external_effects":true}).as_object().unwrap().clone());
        report["workspace_settlement"] = decl;
    }
    execute(f, "execution.report", key, report).await
}
async fn reconcile(f: &Fixture, run: &str, count: usize) {
    if count == 0 {
        return;
    }
    // Provision the same operator role for each independent fixture before recovery.
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
        UPDATE awr_team.project_memberships SET business_roles=NULL,role='admin' WHERE actor_id='supervisor';
        UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE actor_id='supervisor'").await.unwrap();
    let mut link = value(
        f,
        "SELECT jsonb_build_object('receipt_id',r.id,'execution_version',e.execution_version::text)
        FROM awr_team.execution_receipts r JOIN awr_team.executions e ON e.id=r.execution_id
        WHERE e.id=$1 ORDER BY (r.payload_json->>'execution_version')::bigint DESC LIMIT 1",
        &[&run],
    )
    .await;
    for j in 0..count {
        let final_step = j + 1 == count;
        let body = json!({"execution_id":run,"expected_execution_version":link["execution_version"],
            "reviewed_receipt_id":link["receipt_id"],"clear_recovery_block":final_step,
            "facts":{"input_digest":INPUT,"environment_digest":"c".repeat(64),"output_digest":f.selection.candidate.manifest.entries[0].sha256,
            "executor_stopped":final_step,"outcome":"succeeded","observed_paths":["src/api/result.json"],
            "note":format!("Workspace observation {}",j+1)}});
        link = execute(
            f,
            "execution.reconcile",
            &format!("workspace-check-{j}"),
            body,
        )
        .await
        .unwrap();
        assert_eq!(link["effects_settled"], final_step);
    }
    assert_eq!(link["recovery_blocked"], false);
}
struct Activation {
    source: SourceFixture,
    plan: SourceActivationPlan,
    proposal: String,
    rows: Vec<(String, Value)>,
}
impl Activation {
    async fn begin(x: SourceFixture, run: &str) -> Self {
        let f = &x.f;
        let rows=f.admin.query("SELECT id,payload_json FROM awr_team.execution_receipts WHERE execution_id=$1 ORDER BY (payload_json->>'execution_version')::bigint",&[&run]).await.unwrap().into_iter().map(|r|(r.get(0),r.get(1))).collect();
        execute(f, "claim.release", "release-package", lease_fields(f))
            .await
            .unwrap();
        let ledger = x.root.0.join("ledger.yaml");
        let original = std::fs::read_to_string(&ledger).unwrap();
        let next = original.replace("paths: [src/api]", "paths: [src/api, src/exports]");
        assert_ne!(original, next);
        std::fs::write(ledger, next).unwrap();
        let p = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(f.config.clone());
        let input = IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "supervisor".into(),
            files: p
                .files
                .into_iter()
                .map(|item| SourceFile {
                    bytes: item.bytes,
                    path: item.path,
                })
                .collect(),
            parser_version: p.parser_version,
        };
        let (c, _) = store.ingest_publish_candidate(input).await.unwrap();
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
        Self {
            source: x,
            proposal: c.proposal_id,
            rows,
            plan: SourceActivationPlan {
                parser_version: c.parser_version,
                expected_authority_epoch: c.base_epoch,
                approved_candidate_digest: c.manifest_digest.clone(),
                candidate_digest: c.manifest_digest,
            },
        }
    }
    async fn with_history(mode: &str, count: usize) -> Self {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        let run = if mode == "settled" {
            string(
                &value(
                    f,
                    "SELECT to_jsonb(id) FROM awr_team.executions WHERE work_id='a'",
                    &[],
                )
                .await,
            )
        } else {
            let started = new_run(f).await;
            let reported = caller(f, &started, "workspace-status", mode == "declared")
                .await
                .unwrap();
            assert_eq!(reported["state"], "unknown");
            string(&started["execution_id"])
        };
        reconcile(f, &run, count).await;
        let a = Self::begin(x, &run).await;
        assert_eq!(a.rows.len(), count + 1);
        a
    }
    async fn put(&self, index: usize, body: &Value) {
        let hash = awr_team::request_hash(body).unwrap();
        change(
            &self.source.f,
            "UPDATE awr_team.execution_receipts SET digest=$2,payload_json=$3 WHERE id=$1",
            &[&self.rows[index].0, &hash, body],
        )
        .await;
    }
    async fn try_apply(&self, case: &str) -> bool {
        let f = &self.source.f;
        let before = state(f).await;
        let result = SourceStore::from_config(f.config.clone())
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.proposal, &self.plan)
            .await;
        let after = state(f).await;
        let changed = before["snapshot"] != after["snapshot"];
        println!(
            "activation case={case} rows={} result={} snapshot_changed={changed} revision={}=>{}",
            self.rows.len(),
            status(&result),
            before["revision"],
            after["revision"]
        );
        assert!(matches!(result, Ok(_) | Err(PgError::RecoveryBlocked)));
        assert_eq!(changed, result.is_ok());
        if !changed {
            assert_eq!(before, after)
        }
        changed
    }
    async fn reject_changes(&self, index: usize, group: &str, values: Vec<(&str, Value)>) {
        let original = &self.rows[index].1;
        for (path, v) in values {
            let mut b = original.clone();
            let dst = b
                .pointer_mut(path)
                .unwrap_or_else(|| panic!("missing field {group}{path}"));
            assert_ne!(dst, &v);
            *dst = v;
            self.put(index, &b).await;
            assert!(
                !self.try_apply(&format!("{group}{path}")).await,
                "unexpected activation {group}{path}"
            );
        }
        self.put(index, original).await;
    }
}
fn common_changes() -> Vec<(&'static str, Value)> {
    vec![
        ("/outcome", json!("ready")),
        ("/output_digest", json!("short")),
        ("/execution_version", json!("02")),
        ("/contract_hash", json!("9".repeat(64))),
        ("/session_id", json!("other-session")),
        ("/client_id", json!("other-client")),
        ("/workstream_id", json!("other-stream")),
        ("/ownership_version", json!("7")),
        ("/coordinator_epoch", json!("other-epoch")),
        ("/note", json!(" \n")),
        ("/note", json!("n".repeat(4097))),
        ("/scope_violation", json!("false")),
    ]
}
fn settled_changes() -> Vec<(&'static str, Value)> {
    vec![
        ("/execution_id", json!("other-run")),
        ("/work_id", json!("c")),
        ("/claim_id", json!("other-claim")),
        ("/fence", json!("9")),
        ("/admission_lease_version", json!("2")),
        ("/session_version", json!("00")),
        ("/input_digest", json!("f".repeat(64))),
        ("/environment_digest", json!("5".repeat(64))),
        ("/settlement_policy/workspace_id", json!("secondary")),
        ("/settlement_policy/mode", json!("independent_workspace_v2")),
        ("/workspace_settlement/workspace_id", json!("secondary")),
        ("/workspace_settlement/claim_id", json!("other-claim")),
        ("/workspace_settlement/expected_fence", json!("9")),
        ("/workspace_settlement/expected_lease_version", json!("0")),
        ("/workspace_settlement/input_digest", json!("d".repeat(64))),
        (
            "/workspace_settlement/environment_digest",
            json!("d".repeat(64)),
        ),
        ("/workspace_settlement/no_external_effects", json!(false)),
        ("/workspace_settlement/executor_stopped", json!(false)),
        ("/scope_violation", json!(true)),
        ("/effects_settled", json!(false)),
        ("/terminal_reported", json!(false)),
        ("/artifact_verified", json!(true)),
        ("/settlement_scope", json!("other")),
        ("/admission_mode", json!("other")),
    ]
}
#[tokio::test]
async fn activation_direct_and_reconciled_caller_fields() {
    for count in [0, 1] {
        let a = Activation::with_history("settled", count).await;
        let label = if count == 0 { "direct" } else { "reconciled" };
        a.reject_changes(
            0,
            label,
            [
                common_changes(),
                settled_changes(),
                vec![("/output_digest", Value::Null)],
            ]
            .concat(),
        )
        .await;
        for parent in [json!("missing-parent"), json!(true), json!("")] {
            let mut b = a.rows[0].1.clone();
            b["reviewed_receipt_id"] = parent;
            a.put(0, &b).await;
            assert!(!a.try_apply("caller has parent").await);
        }
        let mut restored = a.rows[0].1.clone();
        restored["reviewed_receipt_id"] = Value::Null;
        a.put(0, &restored).await;
        let f = &a.source.f;
        change(f,"INSERT INTO awr_team.execution_receipts(tenant_id,project_id,id,execution_id,reporter_actor_id,receipt_kind,digest,payload_json)
              SELECT tenant_id,project_id,'second-root',execution_id,reporter_actor_id,receipt_kind,digest,payload_json FROM awr_team.execution_receipts WHERE id=$1",&[&a.rows[0].0]).await;
        assert!(!a.try_apply("extra caller with same valid body").await);
        change(
            f,
            "DELETE FROM awr_team.execution_receipts WHERE id='second-root'",
            &[],
        )
        .await;
        assert!(a.try_apply("restored caller with null parent").await);
    }
}
#[tokio::test]
async fn activation_unknown_and_retained_declaration_controls() {
    for mode in ["unknown", "declared"] {
        let a = Activation::with_history(mode, 1).await;
        assert_eq!(
            a.rows[0].1.get("workspace_settlement").is_some(),
            mode == "declared"
        );
        a.reject_changes(0, mode, common_changes()).await;
        if mode == "declared" {
            a.reject_changes(
                0,
                mode,
                vec![("/workspace_settlement/workspace_id", json!("other"))],
            )
            .await;
        } else {
            a.reject_changes(0, mode, vec![("/outcome", json!("succeeded"))])
                .await;
        }
        assert!(a.try_apply(mode).await);
    }
}
#[tokio::test]
async fn activation_deep_history_and_intermediate_recovery_matrix() {
    let a = Activation::with_history("unknown", 300).await;
    let idx = 11;
    let parent = &a.rows[idx].0;
    let f = &a.source.f;
    for kind in ["reconcile", "trusted_executor"] {
        change(
            f,
            "UPDATE awr_team.execution_receipts SET receipt_kind=$2 WHERE id=$1",
            &[parent, &kind],
        )
        .await;
        a.reject_changes(
            idx,
            kind,
            vec![
                ("/input_digest", json!("4".repeat(64))),
                ("/environment_digest", json!("g".repeat(64))),
                ("/environment_digest", json!("a".repeat(63))),
                ("/outcome", json!("finished")),
                ("/output_digest", Value::Null),
                ("/output_digest", json!(false)),
                ("/output_digest", json!("q".repeat(64))),
                ("/scope_violation", Value::Null),
                ("/executor_stopped", json!("false")),
                ("/executor_stopped", Value::Null),
                ("/effects_settled", json!(true)),
                ("/effects_settled", json!(0)),
                ("/execution_session_id", json!("other")),
                ("/execution_coordinator_epoch", json!("other")),
                ("/execution_version", json!("012")),
                ("/workstream_id", json!("other")),
                ("/ownership_version", json!("0")),
                ("/note", json!("")),
                ("/contract_hash", json!("8".repeat(64))),
                ("/reviewed_receipt_id", json!("missing")),
                ("/reviewed_receipt_id", json!(a.rows[idx + 1].0)),
                ("/reviewed_receipt_id", json!(parent)),
                ("/reviewed_receipt_id", Value::Null),
                ("/reviewed_receipt_id", json!("  ")),
            ],
        )
        .await;
    }
    change(
        f,
        "UPDATE awr_team.execution_receipts SET receipt_kind='reconcile' WHERE id=$1",
        &[parent],
    )
    .await;
    a.reject_changes(idx, "reconcile", vec![("/scope_violation", json!(true))])
        .await;
    a.reject_changes(
        300,
        "top",
        vec![
            ("/effects_settled", json!(false)),
            ("/executor_stopped", json!(false)),
            ("/output_digest", Value::Null),
            ("/input_digest", json!("3".repeat(64))),
            ("/environment_digest", json!("4".repeat(64))),
            ("/outcome", json!("failed")),
            ("/reviewed_receipt_id", json!(a.rows[300].0)),
        ],
    )
    .await;
    let mut valid = a.rows[idx].1.clone();
    valid["outcome"] = json!("unknown");
    valid["output_digest"] = Value::Null;
    valid.as_object_mut().unwrap().remove("executor_stopped");
    a.put(idx, &valid).await;
    assert!(
        a.try_apply("301 receipts, optional stop omitted on unknown")
            .await
    );
}

#[tokio::test]
async fn activation_repeated_reports_followed_by_operator_recovery() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let first = caller(f, &new_run(f).await, "workspace-open", false)
        .await
        .unwrap();
    let run = string(&first["execution_id"]);
    let repeated = caller(f, &first, "workspace-still-open", false).await;
    let total=value(f,"SELECT to_jsonb(count(*)) FROM awr_team.execution_receipts WHERE execution_id=$1 AND receipt_kind='caller_asserted'",&[&run]).await;
    println!(
        "second independent report={} caller_rows={total}",
        status(&repeated)
    );
    reconcile(f, &run, 1).await;
    let saved=value(f,"SELECT jsonb_build_object('execution',e.state,'blocked',w.recovery_blocked,'outstanding',
        (SELECT count(*) FROM awr_team.resource_reservations WHERE execution_id=e.id AND state<>'released'))
        FROM awr_team.executions e JOIN awr_team.work_runtime w ON w.work_id=e.work_id WHERE e.id=$1",&[&run]).await;
    println!("operator recovery {saved}");
    let a = Activation::begin(x, &run).await;
    let applied = a.try_apply("only command-generated receipt history").await;
    assert!(
        total == 1 && applied,
        "reporting twice must not create an unrecoverable execution history"
    );
}

async fn activation_variants(mode: &str, count: usize, cases: &[(&str, usize, &str, Value)]) {
    let mut failures = Vec::new();
    for (label, row, path, new_value) in cases {
        let a = Activation::with_history(mode, count).await;
        let mut body = a.rows[*row].1.clone();
        if *path == "paired_environment" {
            body["environment_digest"] = new_value.clone();
            body["workspace_settlement"]["environment_digest"] = new_value.clone();
        } else if *path == "partial_declaration" {
            body["workspace_settlement"] = json!({"workspace_id":"synthetic-workspace-a"});
        } else if let Some(slot) = body.pointer_mut(path) {
            assert_ne!(slot, new_value);
            *slot = new_value.clone();
        } else {
            body[path.trim_start_matches('/')] = new_value.clone();
        }
        a.put(*row, &body).await;
        if a.try_apply(label).await {
            failures.push(*label)
        } else {
            a.put(*row, &a.rows[*row].1).await;
            assert!(a.try_apply("original restored").await);
        }
    }
    assert!(
        failures.is_empty(),
        "inconsistent histories activated: {failures:?}"
    );
}
#[tokio::test]
async fn activation_terminal_recovery_requires_valid_scope() {
    activation_variants(
        "settled",
        1,
        &[
            (
                "terminal succeeded with scope violation",
                1,
                "/scope_violation",
                json!(true),
            ),
            (
                "terminal nonboolean scope",
                1,
                "/scope_violation",
                json!("false"),
            ),
        ],
    )
    .await;
}
#[tokio::test]
async fn activation_settled_root_must_agree_with_immediate_terminal_reconciliation() {
    activation_variants(
        "settled",
        1,
        &[
            (
                "settled result differs from immediate reconciliation",
                0,
                "/output_digest",
                json!("6".repeat(64)),
            ),
            (
                "settled environment and declaration both differ from execution",
                0,
                "paired_environment",
                json!("5".repeat(64)),
            ),
            (
                "settled failed immediately followed by succeeded",
                0,
                "/outcome",
                json!("failed"),
            ),
            (
                "settled observed paths contradict terminal reconciliation",
                0,
                "/observed_paths",
                json!(["src/api/other.json"]),
            ),
            (
                "settled empty resource proof",
                0,
                "/resource_proof",
                json!([]),
            ),
            (
                "settled caller before start",
                0,
                "/execution_version",
                json!("1"),
            ),
        ],
    )
    .await;
}
#[tokio::test]
async fn activation_retained_unsettled_declaration_preserves_admission() {
    activation_variants(
        "declared",
        1,
        &[
            (
                "retained claim differs",
                0,
                "/workspace_settlement/claim_id",
                json!("another-claim"),
            ),
            (
                "retained fence differs",
                0,
                "/workspace_settlement/expected_fence",
                json!("8"),
            ),
            (
                "retained input differs",
                0,
                "/workspace_settlement/input_digest",
                json!("d".repeat(64)),
            ),
            (
                "retained lease is zero",
                0,
                "/workspace_settlement/expected_lease_version",
                json!("0"),
            ),
            (
                "retained digest malformed",
                0,
                "/workspace_settlement/environment_digest",
                json!("short"),
            ),
            (
                "retained stop malformed",
                0,
                "/workspace_settlement/executor_stopped",
                json!("false"),
            ),
            (
                "retained external effects malformed",
                0,
                "/workspace_settlement/no_external_effects",
                json!("true"),
            ),
            (
                "unknown marked terminal",
                0,
                "/terminal_reported",
                json!(true),
            ),
            (
                "unsettled marked verified",
                0,
                "/artifact_verified",
                json!(true),
            ),
            (
                "unsettled malformed effects",
                0,
                "/effects_settled",
                json!("false"),
            ),
        ],
    )
    .await;
}
#[tokio::test]
async fn activation_unknown_shape_and_paths() {
    activation_variants(
        "unknown",
        2,
        &[
            (
                "unknown incomplete declaration",
                0,
                "partial_declaration",
                json!(true),
            ),
            (
                "unknown contradictory admitted work",
                0,
                "/work_id",
                json!("c"),
            ),
            (
                "unknown non-list observed paths",
                0,
                "/observed_paths",
                json!(17),
            ),
            (
                "intermediate non-list observed paths",
                1,
                "/observed_paths",
                json!(17),
            ),
            (
                "intermediate noncanonical observed paths",
                1,
                "/observed_paths",
                json!([""]),
            ),
            (
                "intermediate too many observed paths",
                1,
                "/observed_paths",
                json!(vec!["src/api/a"; 129]),
            ),
        ],
    )
    .await;
}
#[tokio::test]
async fn activation_trusted_intermediate_and_valid_unmodified_long_history() {
    for count in [2, 258] {
        let a = Activation::with_history("unknown", count).await;
        if count == 2 {
            change(&a.source.f,"UPDATE awr_team.execution_receipts SET receipt_kind='trusted_executor' WHERE id=$1",&[&a.rows[1].0]).await;
            let mut b = a.rows[1].1.clone();
            b["scope_violation"] = json!(true);
            b["executor_stopped"] = json!(true);
            b["effects_settled"] = json!(true);
            a.put(1, &b).await;
            assert!(!a.try_apply("trusted scope violation cannot settle").await);
            b["effects_settled"] = json!(false);
            b["observed_paths"] = json!(["outside/result.txt"]);
            a.put(1, &b).await;
        }
        assert!(
            a.try_apply(if count == 2 {
                "trusted unsettled link reviewed by operator"
            } else {
                "unmodified long history"
            })
            .await
        );
    }
}

// A fresh read set for each transition keeps fixture edits independent of stale headers.
async fn prepare_intent(f: &Fixture) -> PgResult<Value> {
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await
}
async fn send(f: &Fixture) -> String {
    let id = string(&f.prepared().await["integration_id"]);
    let lease = string(&f.leased(&id).await["lease_id"]);
    assert!(f.dispatched(&id, &lease).await.permit.is_some());
    id
}
async fn confirm(f: &Fixture, id: &str, fact: &str) -> PgResult<Value> {
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-observation", id, fact),
        )
        .await
}
async fn inspect(f: &Fixture, id: &str) -> PgResult<Value> {
    f.store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
}
async fn projection(f: &Fixture) -> Value {
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    match store.five_fact_projection(TENANT, PROJECT, "a").await {
        Ok(p) => json!(p),
        Err(e) => json!({"error":format!("{e:?}")}),
    }
}
async fn read(f: &Fixture, op: &str) -> PgResult<Value> {
    let mut q = query(op);
    q.work_id = Some("a".into());
    f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await
}
fn has_current(v: &Value) -> bool {
    match v {
        Value::Array(a) => a.iter().any(has_current),
        Value::Object(m) => {
            m.get("current_binding") == Some(&json!(true)) || m.values().any(has_current)
        }
        _ => false,
    }
}
async fn surface(f: &Fixture, id: &str, case: &str) -> (bool, bool, bool) {
    let d = inspect(f, id).await;
    let p = projection(f).await;
    let mut summary = Vec::new();
    for op in ["work.observe", "work.snapshot", "delivery.neutral.inspect"] {
        let v = read(f, op).await;
        summary.push((op, status(&v), v.as_ref().is_ok_and(has_current)));
    }
    let direct = d.as_ref().is_ok_and(|r| r["current_binding"] == true);
    let merged = p["merged"]["status"] == "satisfied";
    let verified = p["verified"]["status"] == "satisfied";
    println!(
        "read case={case} detail={} current={direct} verified={} merged={} projection_error={} reads={summary:?}",
        status(&d),
        p["verified"]["status"],
        p["merged"]["status"],
        p["error"]
    );
    (direct, merged, verified)
}
fn reserve(f: &Fixture, key: &str) -> ReserveDeliveryInspection {
    ReserveDeliveryInspection {
        request_id: key.to_owned(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 120,
    }
}
async fn ingest_request(
    f: &Fixture,
    key: &str,
    records: Vec<DeliveryRecord>,
) -> IngestDeliveryFacts {
    let ticket = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            reserve(f, &format!("reserve-{key}")),
        )
        .await
        .unwrap();
    IngestDeliveryFacts {
        read_set: f.set.clone(),
        inspection_id: string(&ticket["data"]["inspection_id"]),
        connector_id: "git".into(),
        request_id: format!("record-{key}"),
        event_id: key.into(),
        records: records
            .into_iter()
            .map(|record| DeliveryEnvelope {
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                protocol: DELIVERY_PROTOCOL.into(),
                record,
            })
            .collect(),
    }
}
async fn ingest(f: &Fixture, req: &IngestDeliveryFacts) -> PgResult<Value> {
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
        .await
}
async fn saved(f: &Fixture, id: &str) -> Value {
    value(
        f,
        "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
        &[&id],
    )
    .await
}
async fn write_envelope(f: &Fixture, id: &str, v: &Value) {
    change(
        f,
        "UPDATE awr_team.delivery_facts SET envelope_json=$2 WHERE id=$1",
        &[&id, v],
    )
    .await;
}
async fn inbox(f: &Fixture, key: &str) -> String {
    string(
        &value(
            f,
            "SELECT to_jsonb(id) FROM awr_team.delivery_inbox WHERE event_id=$1",
            &[&key],
        )
        .await,
    )
}

// Alter only an original ingest record. A fresh event replay must never stand in for the original.
async fn vary(f: &Fixture, batch: &str, case: &str) {
    let r = "result_json#>>'{data,observation_receipt,receipt_id}'=$1 AND result_json#>'{data,event_replayed}'='false'::jsonb";
    let e = "payload_json#>>'{observation_receipt,receipt_id}'=$1 AND payload_json->'event_replayed'='false'::jsonb";
    let requests = "awr_team.delivery_sync_requests";
    let events = "awr_team.events";
    let sql=match case {
        "missing request"=>format!("DELETE FROM {requests} WHERE {r}"),
        "missing event"=>format!("DELETE FROM {events} WHERE {e}"),
        "no originals"=>{change(f,&format!("DELETE FROM {requests} WHERE {r}"),&[&batch]).await;format!("DELETE FROM {events} WHERE {e}")},
        "duplicate request"=>format!("INSERT INTO {requests}(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json)
            SELECT tenant_id,project_id,actor_id,client_id,'other-original',request_hash,result_json FROM {requests} WHERE {r}"),
        "duplicate event"=>format!("INSERT INTO {events}(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json,workstream_id)
            SELECT tenant_id,project_id,'other-original',project_revision,900,event_type,actor_id,work_id,payload_json,workstream_id FROM {events} WHERE {e}"),
        "request work"=>format!("UPDATE {requests} SET result_json=jsonb_set(result_json,'{{work_id}}','\"c\"') WHERE {r}"),
        "event work"=>format!("UPDATE {events} SET work_id='c' WHERE {e}"),
        "request ids"=>format!("UPDATE {requests} SET result_json=jsonb_set(result_json,'{{data,observation_receipt,fact_ids}}','[\"unrelated\"]') WHERE {r}"),
        "event ids"=>format!("UPDATE {events} SET payload_json=jsonb_set(payload_json,'{{observation_receipt,fact_ids}}','[\"unrelated\"]') WHERE {e}"),
        "request replay flag"=>format!("UPDATE {requests} SET result_json=jsonb_set(result_json,'{{data,event_replayed}}','true') WHERE {r}"),
        "event replay flag"=>format!("UPDATE {events} SET payload_json=jsonb_set(payload_json,'{{event_replayed}}','\"false\"') WHERE {e}"),
        "request receipt"=>format!("UPDATE {requests} SET result_json=jsonb_set(result_json,'{{data,observation_receipt,receipt_id}}','\"other\"') WHERE {r}"),
        "event receipt"=>format!("UPDATE {events} SET payload_json=jsonb_set(payload_json,'{{observation_receipt,receipt_id}}','\"other\"') WHERE {e}"),
        "notification work"=>"UPDATE awr_team.delivery_notifications SET work_id='c' WHERE inbox_id=$1".into(),
        "unlisted verification"=>"INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json)
             SELECT tenant_id,project_id,'unlisted',$1,slot,envelope_json FROM awr_team.delivery_facts WHERE envelope_json#>>'{record,kind}'='verification' LIMIT 1".into(),
        _=>panic!("unexpected case {case}"),
    };
    change(f, &sql, &[&batch]).await;
}

#[tokio::test]
async fn originals_changed_or_duplicated_block_confirmation_and_completion() {
    for case in [
        "request work",
        "event work",
        "request ids",
        "event ids",
        "duplicate request",
        "duplicate event",
        "notification work",
        "unlisted verification",
    ] {
        let f = setup_simulated_content_integration().await;
        let id = send(&f).await;
        let facts = f.ingest_records("result", f.rewritten_records(&id)).await;
        let batch = inbox(&f, "result").await;
        f.admin
            .batch_execute(
                "CREATE TEMP TABLE original_j AS TABLE awr_team.delivery_sync_requests;
            CREATE TEMP TABLE original_e AS TABLE awr_team.events",
            )
            .await
            .unwrap();
        vary(&f, &batch, case).await;
        let before = state(&f).await;
        let result = confirm(&f, &id, &facts[0]).await;
        println!("confirmation case={case} result={}", status(&result));
        assert!(matches!(result, Err(PgError::EvidenceInvalid)));
        assert_eq!(before, state(&f).await);
        f.admin.batch_execute("DELETE FROM awr_team.delivery_sync_requests WHERE request_id='other-original';
            DELETE FROM awr_team.events WHERE id='other-original';
            DELETE FROM awr_team.delivery_facts WHERE id='unlisted';
            UPDATE awr_team.delivery_notifications SET work_id='a' WHERE work_id='c';
            UPDATE awr_team.delivery_sync_requests r SET result_json=t.result_json FROM original_j t WHERE r.request_id=t.request_id AND r.actor_id=t.actor_id AND r.client_id=t.client_id;
            UPDATE awr_team.events e SET payload_json=t.payload_json,work_id=t.work_id FROM original_e t WHERE e.id=t.id").await.unwrap();
        assert_eq!(
            confirm(&f, &id, &facts[0]).await.unwrap()["data"]["current"],
            true
        );
        assert_eq!(
            surface(&f, &id, "restored observation").await,
            (true, true, true)
        );
        vary(&f, &batch, case).await;
        let before = state(&f).await;
        let (current, merged, _) = surface(&f, &id, case).await;
        let outcome = finish(&f).await;
        println!("completion case={case} result={}", status(&outcome));
        assert!(!current && !merged && outcome.is_err());
        assert_eq!(before, state(&f).await);
    }
}
#[tokio::test]
async fn missing_or_unidentifiable_original_cannot_be_replaced_by_event_retry() {
    let mut accepted = vec![];
    for case in [
        "missing request",
        "missing event",
        "no originals",
        "request replay flag",
        "event replay flag",
        "request receipt",
        "event receipt",
    ] {
        let f = setup_simulated_member_integration().await;
        let id = send(&f).await;
        let mut req = ingest_request(
            &f,
            "observed",
            vec![f.observation(&id, IntegrationOutcome::Applied)],
        )
        .await;
        let original = ingest(&f, &req).await.unwrap();
        let batch = string(&original["data"]["observation_receipt"]["receipt_id"]);
        let fact = string(&original["data"]["observation_receipt"]["fact_ids"][0]);
        req.request_id = "record-again".into();
        let retry = ingest(&f, &req).await.unwrap();
        assert_eq!(retry["data"]["event_replayed"], true);
        assert_eq!(
            retry["data"]["observation_receipt"],
            original["data"]["observation_receipt"]
        );
        vary(&f, &batch, case).await;
        let counts=value(&f,"SELECT jsonb_build_array(
            (SELECT count(*) FROM awr_team.delivery_sync_requests WHERE result_json->>'op'='delivery.facts.ingest' AND result_json#>>'{data,observation_receipt,receipt_id}'=$1 AND result_json#>'{data,event_replayed}'='false'::jsonb),
            (SELECT count(*) FROM awr_team.events WHERE event_type='delivery.facts.ingest' AND payload_json#>>'{observation_receipt,receipt_id}'=$1 AND payload_json->'event_replayed'='false'::jsonb))",&[&batch]).await;
        assert_ne!(counts, json!([1, 1]));
        let before = state(&f).await;
        let applied = confirm(&f, &id, &fact).await;
        if applied.is_ok() {
            accepted.push(case);
            surface(&f, &id, case).await;
            let result = finish(&f).await;
            println!(
                "ingest case={case} original_counts={counts} confirm={} complete={} task_complete={} before={before} after={}",
                status(&applied),
                status(&result),
                result
                    .as_ref()
                    .map_or(Value::Null, |v| v["task_complete"].clone()),
                state(&f).await
            );
        } else {
            assert_eq!(before, state(&f).await)
        }
    }
    assert!(
        accepted.is_empty(),
        "confirmed without both original records: {accepted:?}"
    );
}
#[tokio::test]
async fn verification_original_records_are_required_before_and_after_prepare() {
    let mut mismatches = vec![];
    for case in [
        "missing request",
        "missing event",
        "no originals",
        "event replay flag",
    ] {
        let f = setup_simulated_member_integration().await;
        vary(&f, &inbox(&f, "initial-check").await, case).await;
        let result = prepare_intent(&f).await;
        println!("verification case={case} preparation={}", status(&result));
        if let Ok(v) = result {
            let id = string(&v["data"]["integration_id"]);
            let inspect_result = inspect(&f, &id).await;
            let next = f
                .store
                .lease_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.lease_request("lease-after-check", &id),
                )
                .await;
            println!(
                "verification case={case} inspection={} lease={}",
                status(&inspect_result),
                status(&next)
            );
            mismatches.push(case);
        }
    }
    assert!(
        mismatches.is_empty(),
        "prepared with missing original evidence: {mismatches:?}"
    );
}
#[tokio::test]
async fn verification_projection_and_pinned_batch_agree() {
    let mut credited = vec![];
    for case in [
        "request work",
        "event work",
        "request ids",
        "event ids",
        "duplicate request",
        "duplicate event",
        "notification work",
    ] {
        let f = setup_simulated_member_integration().await;
        let batch = inbox(&f, "initial-check").await;
        assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
        f.admin
            .batch_execute(
                "CREATE TEMP TABLE saved_j AS TABLE awr_team.delivery_sync_requests;
            CREATE TEMP TABLE saved_e AS TABLE awr_team.events",
            )
            .await
            .unwrap();
        vary(&f, &batch, case).await;
        let before = state(&f).await;
        let p = projection(&f).await;
        let gate = prepare_intent(&f).await;
        println!(
            "verification before preparation case={case} verified={} prepare={}",
            p["verified"]["status"],
            status(&gate)
        );
        assert!(matches!(gate, Err(PgError::EvidenceInvalid)));
        assert_eq!(before, state(&f).await);
        if p["verified"]["status"] == "satisfied" {
            credited.push(case);
        }
        f.admin.batch_execute("DELETE FROM awr_team.delivery_sync_requests WHERE request_id='other-original';
            DELETE FROM awr_team.events WHERE id='other-original';
            UPDATE awr_team.delivery_notifications SET work_id='a' WHERE work_id='c';
            UPDATE awr_team.delivery_sync_requests r SET result_json=t.result_json FROM saved_j t WHERE r.request_id=t.request_id AND r.actor_id=t.actor_id AND r.client_id=t.client_id;
            UPDATE awr_team.events e SET payload_json=t.payload_json,work_id=t.work_id FROM saved_e t WHERE e.id=t.id").await.unwrap();
        let id = f.integrate().await;
        assert_eq!(
            surface(&f, &id, "restored verification").await,
            (true, true, true)
        );
        vary(&f, &batch, case).await;
        let before = state(&f).await;
        let (current, merged, _) = surface(&f, &id, case).await;
        let finalized = finish(&f).await;
        println!(
            "pinned verification case={case} finalize={}",
            status(&finalized)
        );
        assert!(!current && !merged && finalized.is_err());
        assert_eq!(before, state(&f).await);
    }
    assert!(
        credited.is_empty(),
        "verified credit despite invalid batch: {credited:?}"
    );
}
#[tokio::test]
async fn original_record_disagreement_and_event_replay_consistency() {
    let mut replayed = vec![];
    for case in [
        "notification work",
        "request work",
        "event work",
        "request ids",
        "event ids",
        "duplicate request",
        "duplicate event",
    ] {
        let f = setup_content_integration().await;
        let id = send(&f).await;
        let mut req = ingest_request(&f, "observe-retry", f.rewritten_records(&id)).await;
        let first = ingest(&f, &req).await.unwrap();
        let receipt = &first["data"]["observation_receipt"];
        let batch = string(&receipt["receipt_id"]);
        let fact = string(&receipt["fact_ids"][0]);
        vary(&f, &batch, case).await;
        let before = state(&f).await;
        req.request_id = "new-request-same-event".into();
        let repeat = ingest(&f, &req).await;
        let after = state(&f).await;
        let confirmed = confirm(&f, &id, &fact).await;
        println!(
            "same event case={case} replay={} event_replayed={} confirm={} revision={}=>{} requests={}=>{}",
            status(&repeat),
            repeat
                .as_ref()
                .map_or(Value::Null, |v| v["data"]["event_replayed"].clone()),
            status(&confirmed),
            before["revision"],
            after["revision"],
            before["requests"],
            after["requests"]
        );
        assert!(confirmed.is_err());
        if repeat.is_ok() {
            replayed.push(case)
        } else {
            assert!(matches!(repeat, Err(PgError::SourceDivergence)));
            assert_eq!(before, after)
        }
    }
    assert!(
        replayed.is_empty(),
        "event replay recorded inconsistent evidence: {replayed:?}"
    );
}

async fn supplement(f: &Fixture, fact: &str, reference: &str, copy: &Value) {
    let slot = awr_team::request_hash(&json!(["integration_content_proof", reference])).unwrap();
    change(
        f,
        "INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json)
        SELECT tenant_id,project_id,$2,inbox_id,$3,$4 FROM awr_team.delivery_facts WHERE id=$1",
        &[&fact, &reference, &slot, copy],
    )
    .await;
}
#[tokio::test]
async fn rewritten_proof_decoding_order_membership_and_supplemental_boundaries() {
    let f = setup_simulated_content_integration().await;
    let id = send(&f).await;
    let pair = f
        .ingest_records("rewritten", f.rewritten_records(&id))
        .await;
    let obs = &pair[0];
    let proof = &pair[1];
    let batch = inbox(&f, "rewritten").await;
    let original = saved(&f, proof).await;
    let receipt = value(
        &f,
        "SELECT receipt_json FROM awr_team.delivery_inbox WHERE id=$1",
        &[&batch],
    )
    .await;
    for (case, order) in [
        ("inverted", json!([proof, obs])),
        ("omitted proof", json!([obs])),
        ("repeated proof", json!([obs, proof, proof])),
        ("nonexistent fact", json!([obs, proof, "absent"])),
    ] {
        change(&f,"UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{fact_ids}',$2) WHERE id=$1",&[&batch,&order]).await;
        let before = state(&f).await;
        let result = confirm(&f, &id, obs).await;
        println!("chosen receipt {case} confirmation={}", status(&result));
        assert!(matches!(result, Err(PgError::EvidenceInvalid)));
        assert_eq!(state(&f).await, before);
    }
    change(
        &f,
        "UPDATE awr_team.delivery_inbox SET receipt_json=$2 WHERE id=$1",
        &[&batch, &receipt],
    )
    .await;
    for (k, v) in [
        ("data", json!(23)),
        ("witness", json!({"kind":"unknown"})),
        ("observation_reference", json!("")),
    ] {
        let mut body = original.clone();
        if k == "data" {
            body["record"]["data"] = v
        } else {
            body["record"]["data"][k] = v
        }
        write_envelope(&f, proof, &body).await;
        let before = state(&f).await;
        let result = confirm(&f, &id, obs).await;
        println!(
            "same batch invalid proof field={k} confirm={}",
            status(&result)
        );
        assert!(matches!(result, Err(PgError::EvidenceInvalid)));
        assert_eq!(state(&f).await, before);
    }
    write_envelope(&f, proof, &original).await;
    let mut other = original.clone();
    other["record"]["data"]["observation_reference"] = json!("alternate");
    serde_json::from_value::<DeliveryEnvelope>(other.clone())
        .unwrap()
        .validate()
        .unwrap();
    supplement(&f, proof, "alternate", &other).await;
    let mut broken = other.clone();
    broken["record"]["data"]["witness"] = Value::Null;
    write_envelope(&f, "alternate", &broken).await;
    let r = confirm(&f, &id, obs).await;
    println!("supplementary malformed proof confirmation={}", status(&r));
    assert!(matches!(r, Err(PgError::EvidenceInvalid)));
    write_envelope(&f, "alternate", &other).await;
    let duplicate=f.admin.execute("INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json)
        SELECT tenant_id,project_id,'duplicate-slot',inbox_id,slot,envelope_json FROM awr_team.delivery_facts WHERE id=$1",&[proof]).await.unwrap_err();
    assert_eq!(
        duplicate.code(),
        Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION)
    );
    write_envelope(&f, "alternate", &original).await;
    let r = confirm(&f, &id, obs).await;
    println!("supplementary matching proof confirmation={}", status(&r));
    assert!(matches!(r, Err(PgError::EvidenceInvalid)));
    write_envelope(&f, "alternate", &other).await;
    let accepted = confirm(&f, &id, obs).await.unwrap();
    println!(
        "valid supplementary nonmatching proof current={} chosen_original={}",
        accepted["data"]["current"],
        accepted["data"]["content_proof"]["fact_id"] == *proof
    );
    assert_eq!(accepted["data"]["content_proof"]["fact_id"], *proof);
    assert_eq!(
        surface(&f, &id, "valid supplemental proof").await,
        (true, true, true)
    );
    assert_eq!(finish(&f).await.unwrap()["task_complete"], true);
}
#[tokio::test]
async fn missing_listed_sibling_even_when_not_used_for_revision_identity() {
    let f = setup_simulated_content_integration().await;
    let id = send(&f).await;
    let mut records = f.rewritten_records(&id);
    records[0] = f.observation(&id, IntegrationOutcome::Applied);
    let facts = f.ingest_records("direct-and-extra", records).await;
    change(
        &f,
        "DELETE FROM awr_team.delivery_fact_heads WHERE fact_id=$1",
        &[&facts[1]],
    )
    .await;
    change(
        &f,
        "DELETE FROM awr_team.delivery_facts WHERE id=$1",
        &[&facts[1]],
    )
    .await;
    let before = state(&f).await;
    let r = confirm(&f, &id, &facts[0]).await;
    println!(
        "missing listed proof on exact revision result={}",
        status(&r)
    );
    assert!(matches!(r, Err(PgError::EvidenceInvalid)));
    assert_eq!(state(&f).await, before);
}
#[tokio::test]
async fn proof_and_request_peers_are_checked_before_being_skipped() {
    for kind in ["proof", "request"] {
        let f = setup_content_integration().await;
        let id = send(&f).await;
        let pair = f.ingest_records("selected", f.rewritten_records(&id)).await;
        let peer = if kind == "proof" {
            f.rewritten_records(&id).pop().unwrap()
        } else {
            let request=value(&f,"SELECT dispatch_receipt_json#>'{data,integration_request}' FROM awr_team.delivery_integration_intents WHERE id=$1",&[&id]).await;
            DeliveryRecord::IntegrationRequest(serde_json::from_value(request).unwrap())
        };
        f.ingest_record("related", peer).await;
        let batch = inbox(&f, "related").await;
        let orig = value(
            &f,
            "SELECT receipt_json FROM awr_team.delivery_inbox WHERE id=$1",
            &[&batch],
        )
        .await;
        for field in [
            "event_id",
            "inspection_id",
            "input_digest",
            "candidate_digest",
            "generation",
            "source_snapshot_id",
            "selection_version",
            "fact_source",
            "recorded_at_unix_ms",
        ] {
            let mut edit = orig.clone();
            edit[field] = json!("inconsistent");
            change(
                &f,
                "UPDATE awr_team.delivery_inbox SET receipt_json=$2 WHERE id=$1",
                &[&batch, &edit],
            )
            .await;
            let before = state(&f).await;
            let r = confirm(&f, &id, &pair[0]).await;
            println!("cross-batch {kind} case={field} result={}", status(&r));
            assert!(matches!(r, Err(PgError::PreconditionsChanged)));
            assert_eq!(before, state(&f).await);
        }
        change(
            &f,
            "UPDATE awr_team.delivery_inbox SET receipt_json=$2 WHERE id=$1",
            &[&batch, &orig],
        )
        .await;
        vary(&f, &batch, "event work").await;
        assert!(matches!(
            confirm(&f, &id, &pair[0]).await,
            Err(PgError::PreconditionsChanged)
        ));
        change(&f,"UPDATE awr_team.events SET work_id='a' WHERE payload_json#>>'{observation_receipt,receipt_id}'=$1",&[&batch]).await;
        assert_eq!(
            confirm(&f, &id, &pair[0]).await.unwrap()["data"]["current"],
            true
        );
    }
}
#[tokio::test]
async fn read_binding_after_loss_of_rewritten_proof() {
    let f = setup_simulated_content_integration().await;
    let id = send(&f).await;
    let pair = f.ingest_records("observed", f.rewritten_records(&id)).await;
    let backup = saved(&f, &pair[1]).await;
    assert_eq!(
        confirm(&f, &id, &pair[0]).await.unwrap()["data"]["current"],
        true
    );
    assert_eq!(
        surface(&f, &id, "intact confirmation").await,
        (true, true, true)
    );
    let mut body = backup.clone();
    body["record"]["data"]["witness"] = json!(false);
    write_envelope(&f, &pair[1], &body).await;
    let before = state(&f).await;
    let (current, merged, _) = surface(&f, &id, "undecodable mandatory proof").await;
    let result = finish(&f).await;
    println!("undecodable confirmed proof finalize={}", status(&result));
    assert!(result.is_err() && !merged);
    assert_eq!(before, state(&f).await);
    write_envelope(&f, &pair[1], &backup).await;
    assert_eq!(finish(&f).await.unwrap()["task_complete"], true);
    assert!(
        !current,
        "current integration still reported with invalid required proof"
    );
}
#[tokio::test]
async fn supplementary_row_requires_a_decodable_proof_even_outside_a_rewrite() {
    let f = setup_simulated_content_integration().await;
    let id = send(&f).await;
    let fact = f
        .ingest_record(
            "direct-observation",
            f.observation(&id, IntegrationOutcome::Applied),
        )
        .await;
    let partial = json!({"record":{"kind":"integration_content_proof"}});
    assert!(serde_json::from_value::<DeliveryEnvelope>(partial.clone()).is_err());
    supplement(&f, &fact, "extra-incomplete", &partial).await;
    let result = confirm(&f, &id, &fact).await;
    println!(
        "unlisted incomplete proof on exact revision confirm={}",
        status(&result)
    );
    if result.is_ok() {
        surface(&f, &id, "exact revision with undecodable extra").await;
        println!(
            "unlisted incomplete proof finalize={}",
            status(&finish(&f).await)
        );
    }
    assert!(
        result.is_err(),
        "a record kind alone does not identify a valid nonmatching proof"
    );
}
fn claim(row: &Value, key: &str) -> ClaimDeliverySyncIntent {
    ClaimDeliverySyncIntent {
        request_id: key.into(),
        read_set: serde_json::from_value(row["read_set"].clone()).unwrap(),
        intent_id: string(&row["intent_id"]),
        worker_id: "observer".into(),
        expected_fence: string(&row["fence"]),
        lease_seconds: 90,
    }
}
async fn latest_queue(f: &Fixture, kind: &str) -> Value {
    let q = f
        .store
        .sync_intents(TENANT, PROJECT, WORKER, f.set.workstream_id, 64, None)
        .await
        .unwrap();
    q["intents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == kind && row["origin"] == "adapter_observation")
        .max_by_key(|v| string(&v["generation"]).parse::<i64>().unwrap())
        .unwrap()
        .clone()
}
#[tokio::test]
async fn inclusion_refresh_agrees_with_durable_batch() {
    let mut failures = Vec::new();
    for case in [
        "clean",
        "request ids",
        "event work",
        "notification work",
        "duplicate event",
        "missing request",
        "missing event",
        "no originals",
    ] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        let id = f.integrate().await;
        let done = finish(f).await.unwrap();
        assert_eq!(done["task_complete"], true);
        let inclusion = f
            .ingest_record("follow-up", f.observation(&id, IntegrationOutcome::Applied))
            .await;
        let batch = inbox(f, "follow-up").await;
        let row = latest_queue(f, "source").await;
        let lease = f
            .store
            .claim_sync_intent(TENANT, PROJECT, WORKER, claim(&row, "follow-up-source"))
            .await
            .unwrap()
            .unwrap();
        if case != "clean" {
            vary(f, &batch, case).await;
        }
        let prep = f
            .store
            .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
            .await;
        let note=value(f,"SELECT coalesce((SELECT note_json FROM awr_team.delivery_source_publications LIMIT 1),'{}'::jsonb)",&[]).await;
        let carried = note["completion_reference"]["receipt_id"] == done["receipt_id"];
        let listed = note["fact_ids"]
            .as_array()
            .is_some_and(|rows| rows.contains(&json!(inclusion)));
        let receipt_listed = note["observation_receipt_ids"]
            .as_array()
            .is_some_and(|rows| rows.contains(&json!(batch)));
        let mut written = false;
        if prep.is_ok() {
            let r = f
                .store
                .write_sync_source(TENANT, PROJECT, WORKER, &lease)
                .await;
            if r.is_ok() {
                written = std::fs::read_to_string(x.root.0.join("ledger.yaml"))
                    .unwrap()
                    .contains(&inclusion);
            }
        }
        println!(
            "refresh case={case} prepare={} completion_reference={carried} fact_listed={listed} receipt_listed={receipt_listed} fact_written={written}",
            status(&prep)
        );
        if case == "clean" {
            assert!(carried && listed && receipt_listed && written)
        } else if carried || listed || written || receipt_listed {
            failures.push(case)
        }
    }
    assert!(
        failures.is_empty(),
        "inconsistent source note entries: {failures:?}"
    );
}

// Each replay uses the same typed request as the original commit. Mutate one stored result,
// check the refusal and restore the original. Never use the altered value to prepare a new request.
async fn journal(f: &Fixture, key: &str) -> Value {
    value(
        f,
        "SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id=$1",
        &[&key],
    )
    .await
}
async fn write_journal(f: &Fixture, key: &str, v: &Value) {
    change(
        f,
        "UPDATE awr_team.delivery_sync_requests SET result_json=$2 WHERE request_id=$1",
        &[&key, v],
    )
    .await;
}
fn variants(original: &Value) -> Vec<(&'static str, Value)> {
    let mut missing = original.clone();
    missing.as_object_mut().unwrap().remove("replayed");
    let mut cases = vec![
        ("null", Value::Null),
        ("list", json!([])),
        ("number", json!(2)),
        ("text", json!("receipt")),
        ("bool", json!(false)),
        ("missing flag", missing),
    ];
    for (name, v) in [
        ("true flag", json!(true)),
        ("null flag", Value::Null),
        ("string flag", json!("false")),
        ("numeric flag", json!(0)),
        ("object flag", json!({})),
        ("array flag", json!([])),
    ] {
        let mut b = original.clone();
        b["replayed"] = v;
        cases.push((name, b));
    }
    cases
}
async fn replay_matrix<F, Fut>(f: &Fixture, key: &str, repeat: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = PgResult<Value>>,
{
    let original = journal(f, key).await;
    assert_eq!(original["replayed"], false);
    let before = state(f).await;
    let op = string(&original["op"]);
    let control = repeat().await.unwrap();
    if op != "delivery.pump.claim" {
        assert_eq!(control["replayed"], true, "{op}");
        assert_eq!(control["data"], original["data"]);
    } else {
        assert_eq!(control["intent_id"], original["data"]["intent_id"]);
        assert_eq!(control["fence"], original["data"]["fence"]);
    }
    let cases = variants(&original);
    for (case, v) in &cases {
        write_journal(f, key, v).await;
        let r = repeat().await;
        assert!(
            matches!(r, Err(PgError::SourceDivergence)),
            "{op} {case}: {}",
            status(&r)
        );
        assert_eq!(journal(f, key).await, *v);
        assert_eq!(state(f).await, before);
    }
    write_journal(f, key, &original).await;
    let restored = repeat().await.unwrap();
    assert_eq!(control, restored);
    assert_eq!(journal(f, key).await, original);
    assert_eq!(before, state(f).await);
    println!(
        "replay op={op} invalid={} all=SourceDivergence restored=true unchanged=true",
        cases.len()
    );
}
fn connector(set: DeliveryReadSet, key: &str, id: &str) -> ConfigureDeliveryConnector {
    ConfigureDeliveryConnector {
        request_id: key.into(),
        read_set: set,
        expected_connector_version: "0".into(),
        mapping: DeliveryConnectorMapping {
            connector_id: id.into(),
            provider: "reference".into(),
            resource: RESOURCE.into(),
            principal_actor_id: "integrator".into(),
            principal_client_id: "cli-worker".into(),
            fact_source: FactSource::AdapterObservation,
            enabled: true,
            source_locator: None,
        },
    }
}
#[tokio::test]
async fn replay_connector_and_route_operations() {
    let f = setup_unmapped_integration().await;
    let mut read_set = set(&prepare(&f.reads, WORKER, "c").await);
    read_set.work_id = "c".into();
    let c = connector(read_set.clone(), "register-source", "observed");
    let register = || {
        f.store
            .configure_connector(TENANT, PROJECT, WORKER, c.clone())
    };
    register().await.unwrap();
    replay_matrix(&f, &c.request_id, register).await;
    let cfg = ConfigureDeliveryRouteTemplate {
        read_set,
        request_id: "create-template".into(),
        template_id: "package".into(),
        expected_template_version: "0".into(),
        source_connector_id: "observed".into(),
        source_connector_version: "1".into(),
        enabled: true,
    };
    let publish = || {
        f.store
            .configure_route_template(TENANT, PROJECT, WORKER, cfg.clone())
    };
    publish().await.unwrap();
    replay_matrix(&f, &cfg.request_id, publish).await;
    let r = ReuseDeliveryRouteTemplate {
        read_set: f.set.clone(),
        request_id: "attach-route".into(),
        template_id: "package".into(),
        template_version: "1".into(),
        source_connector_version: "1".into(),
        connector_id: "local".into(),
    };
    let attach = || {
        f.store
            .reuse_route_template(TENANT, PROJECT, SUPERVISOR, r.clone())
    };
    attach().await.unwrap();
    replay_matrix(&f, &r.request_id, attach).await;
}
#[tokio::test]
async fn replay_selection_inspections_ingest_and_integration() {
    let f = setup_simulated_member_integration().await;
    replay_matrix(&f, &f.selection.request_id, || {
        f.store
            .select_candidate(TENANT, PROJECT, A, f.selection.clone())
    })
    .await;
    let id = string(&f.prepared().await["integration_id"]);
    replay_matrix(&f, &f.request.request_id, || prepare_intent(&f)).await;
    let lease = f.lease_request("lease-probe", &id);
    let take = || {
        f.store
            .lease_integration(TENANT, PROJECT, WORKER, lease.clone())
    };
    let l = take().await.unwrap();
    replay_matrix(&f, &lease.request_id, take).await;
    let request = f.dispatch_request("send-probe", &id, &string(&l["data"]["lease_id"]));
    let dispatch = || {
        f.store
            .dispatch_integration(TENANT, PROJECT, WORKER, request.clone())
    };
    assert!(dispatch().await.unwrap().permit.is_some());
    replay_matrix(&f, &request.request_id, || async {
        let retry = dispatch().await?;
        assert!(retry.permit.is_none());
        Ok(retry.receipt)
    })
    .await;
    let inspection = reserve(&f, "specific-observation");
    let observe = || {
        f.store
            .reserve_integration_inspection(TENANT, PROJECT, WORKER, &id, inspection.clone())
    };
    observe().await.unwrap();
    replay_matrix(&f, &inspection.request_id, observe).await;
    let normal = reserve(&f, "general-observation");
    let reserve_again = || {
        f.store
            .reserve_inspection(TENANT, PROJECT, WORKER, normal.clone())
    };
    reserve_again().await.unwrap();
    replay_matrix(&f, &normal.request_id, reserve_again).await;
    let mut req = ingest_request(
        &f,
        "revision",
        vec![f.observation(&id, IntegrationOutcome::Applied)],
    )
    .await;
    let first = ingest(&f, &req).await.unwrap();
    replay_matrix(&f, &req.request_id, || ingest(&f, &req)).await;
    req.request_id = "same-event".into();
    assert_eq!(
        ingest(&f, &req).await.unwrap()["data"]["event_replayed"],
        true
    );
    replay_matrix(&f, &req.request_id, || ingest(&f, &req)).await;
    let fact = string(&first["data"]["observation_receipt"]["fact_ids"][0]);
    let record = || confirm(&f, &id, &fact);
    record().await.unwrap();
    replay_matrix(&f, "confirm-observation", record).await;
    assert_eq!(finish(&f).await.unwrap()["task_complete"], true);
}
#[tokio::test]
async fn replay_rejected_preparation() {
    let f = setup_integration().await;
    let req = RejectPreparedDeliveryIntegration {
        read_set: f.set.clone(),
        request_id: "cancel-integration".into(),
        integration_id: string(&f.prepared().await["integration_id"]),
        reason: "The reviewed package will be rescheduled.".into(),
    };
    let cancel = || {
        f.store
            .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, req.clone())
    };
    cancel().await.unwrap();
    replay_matrix(&f, &req.request_id, cancel).await;
}
#[tokio::test]
async fn replay_publication_operations_and_file_stability() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let completed = x.finalize("complete-before-note").await;
    let path = x.root.0.join("ledger.yaml");
    let before = std::fs::read(&path).unwrap();
    let req = x
        .request("plan-note", &string(&completed["receipt_id"]))
        .await;
    let plan = || {
        f.store
            .prepare_source_publication(TENANT, PROJECT, WORKER, req.clone())
    };
    let initial = plan().await.unwrap()["data"].clone();
    replay_matrix(f, &req.request_id, plan).await;
    let renew = RenewDeliveryPublicationLease {
        step: x.step("renew-note", &initial),
        lease_seconds: 90,
    };
    let extend = || {
        f.store
            .renew_source_publication(TENANT, PROJECT, WORKER, renew.clone())
    };
    let renewed = extend().await.unwrap()["data"].clone();
    replay_matrix(f, &renew.step.request_id, extend).await;
    let abandon = x.step("withdraw-note", &renewed);
    let withdraw = || {
        f.store
            .abandon_source_publication(TENANT, PROJECT, WORKER, abandon.clone())
    };
    withdraw().await.unwrap();
    replay_matrix(f, &abandon.request_id, withdraw).await;
    assert_eq!(before, std::fs::read(&path).unwrap());
    let next = x
        .request("next-note", &string(&completed["receipt_id"]))
        .await;
    let pub_data = f
        .store
        .prepare_source_publication(TENANT, PROJECT, WORKER, next)
        .await
        .unwrap()["data"]
        .clone();
    let write = x.step("write-note", &pub_data);
    let store = || {
        f.store
            .write_source_publication(TENANT, PROJECT, WORKER, write.clone())
    };
    store().await.unwrap();
    let saved = std::fs::read(&path).unwrap();
    assert_ne!(before, saved);
    replay_matrix(f, &write.request_id, store).await;
    let confirm = x.step("commit-note", &pub_data);
    let record = || {
        f.store
            .confirm_source_publication(TENANT, PROJECT, WORKER, confirm.clone())
    };
    record().await.unwrap();
    replay_matrix(f, &confirm.request_id, record).await;
    assert_eq!(saved, std::fs::read(&path).unwrap());
}
#[tokio::test]
async fn replay_worker_claim_and_closed_worker_steps() {
    let f = setup_integration().await;
    for kind in ["refresh", "source"] {
        let request = claim(&latest_queue(&f, kind).await, &format!("claim-{kind}"));
        let take = || {
            f.store
                .claim_sync_intent(TENANT, PROJECT, WORKER, request.clone())
        };
        let lease = take().await.unwrap().unwrap();
        replay_matrix(&f, &request.request_id, || async {
            let recovered = take().await?.unwrap();
            Ok(json!({"intent_id":recovered.intent_id(),"fence":recovered.fence()}))
        })
        .await;
        // These two steps close the lease and do not call auth::replay.
        let close = || async {
            if kind == "refresh" {
                f.store
                    .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, &lease)
                    .await
            } else {
                f.store
                    .defer_sync_intent(TENANT, PROJECT, WORKER, &lease, "source_unavailable", 20)
                    .await
            }
        };
        let first = close().await.unwrap();
        let key = string(&first["request_id"]);
        let committed = journal(&f, &key).await;
        let after = state(&f).await;
        let clean = close().await;
        assert!(clean.is_err());
        for (_, invalid) in variants(&committed) {
            write_journal(&f, &key, &invalid).await;
            assert_eq!(status(&close().await), status(&clean));
            assert_eq!(after, state(&f).await);
        }
        write_journal(&f, &key, &committed).await;
        println!(
            "closed step={} refusal={} malformed_variants=12 unchanged=true",
            first["op"],
            status(&clean)
        );
    }
}
#[tokio::test]
async fn outcome_query_and_exact_replay_agree_on_committed_record() {
    let f = setup_integration().await;
    let key = &f.selection.request_id;
    let original = journal(&f, key).await;
    let mut q = query("delivery.neutral.outcome");
    q.work_id = Some("a".into());
    q.request_id = Some(key.clone());
    let outcome = || f.reads.query(TENANT, PROJECT, A, q.clone());
    let clean = outcome().await.unwrap();
    assert_eq!(clean["data"]["outcome"], "committed");
    let mut committed = vec![];
    for (name, bad) in variants(&original) {
        write_journal(&f, key, &bad).await;
        let exact = f
            .store
            .select_candidate(TENANT, PROJECT, A, f.selection.clone())
            .await;
        let observed = outcome().await;
        let positive = observed
            .as_ref()
            .is_ok_and(|v| v["data"]["outcome"] == "committed" && v["data"]["receipt"] == bad);
        println!(
            "outcome case={name} exact={} query={} malformed_as_committed={positive}",
            status(&exact),
            status(&observed)
        );
        assert!(matches!(exact, Err(PgError::SourceDivergence)));
        if positive {
            committed.push(name)
        }
    }
    write_journal(&f, key, &original).await;
    assert!(
        committed.is_empty(),
        "invalid journal still presented as committed: {committed:?}"
    );
}

// Independent controls for the origin of verification credit and current source notes.
#[tokio::test]
async fn projection_isolates_the_single_adapter_check() {
    let f = setup_simulated_member_integration().await;
    let batch = inbox(&f, "initial-check").await;
    let body = value(
        &f,
        "SELECT receipt_json FROM awr_team.delivery_inbox WHERE id=$1",
        &[&batch],
    )
    .await;
    let original = projection(&f).await["verified"].clone();
    let show = |v: &Value| {
        let runs = v["runs"].as_array().unwrap();
        let adapter = runs
            .iter()
            .filter(|r| r["run_id"] == "initial-check" && r["outcome"] == "passed")
            .count();
        println!(
            "verification status={} required={} adapter_passes={adapter}",
            v["status"], v["required_checks"]
        );
        adapter
    };
    assert_eq!(show(&original), 1);
    change(
        &f,
        "UPDATE awr_team.delivery_inbox SET receipt_json=receipt_json-'fact_ids' WHERE id=$1",
        &[&batch],
    )
    .await;
    let without = projection(&f).await["verified"].clone();
    assert_eq!(show(&without), 0);
    change(
        &f,
        "UPDATE awr_team.delivery_inbox SET receipt_json=$2 WHERE id=$1",
        &[&batch, &body],
    )
    .await;
    assert_eq!(original, projection(&f).await["verified"]);
    vary(&f, &batch, "request ids").await;
    let inconsistent = projection(&f).await["verified"].clone();
    let result = prepare_intent(&f).await;
    println!(
        "original request ids differ, preparation={}",
        status(&result)
    );
    assert!(matches!(result, Err(PgError::EvidenceInvalid)));
    assert_eq!(
        show(&inconsistent),
        0,
        "the affected adapter run must not supply verification credit"
    );
}

#[tokio::test]
async fn notification_work_is_bound_to_worker_refresh() {
    let f = setup_simulated_member_integration().await;
    let row = latest_queue(&f, "refresh").await;
    assert_eq!(row["binding_current"], true);
    let key = string(&row["notification_id"]);
    let before = value(
        &f,
        "SELECT jsonb_build_array(work_id,state) FROM awr_team.delivery_notifications WHERE id=$1",
        &[&key],
    )
    .await;
    assert_eq!(before, json!(["a", "pending"]));
    vary(&f, &inbox(&f, "initial-check").await, "notification work").await;
    let changed = latest_queue(&f, "refresh").await;
    let lease = f
        .store
        .claim_sync_intent(TENANT, PROJECT, WORKER, claim(&row, "claim-notification"))
        .await;
    let mut delivered = false;
    if let Ok(Some(lease)) = &lease {
        let result = f
            .store
            .acknowledge_sync_refresh(TENANT, PROJECT, WORKER, lease)
            .await;
        println!("wrong-work acknowledgement outcome={}", status(&result));
        delivered = result.is_ok();
    }
    let after = value(
        &f,
        "SELECT jsonb_build_array(work_id,state) FROM awr_team.delivery_notifications WHERE id=$1",
        &[&key],
    )
    .await;
    println!(
        "refresh request work={} notification_before={before} notification_after={after} binding_current={} claim={} delivered={delivered}",
        row["work_id"],
        changed["binding_current"],
        status(&lease)
    );
    assert!(
        !delivered && after[1] == "pending",
        "notification belongs to another work item"
    );
}
#[tokio::test]
async fn rewritten_inclusion_in_observation_refresh() {
    for case in [
        "valid",
        "unreadable proof",
        "invalid witness",
        "inconsistent receipt",
    ] {
        // Rebind the physical test ledger to a candidate with a defined base revision.
        let SourceFixture { f: seed, root } = SourceFixture::new(false).await;
        let mut candidate = seed.selection.candidate.clone();
        let mut base = candidate.binding.source_revision.clone().unwrap();
        base.value = "2".repeat(64);
        candidate.binding.target.precondition = TargetPrecondition::Exact(base);
        drop(seed);
        let mut f =
            setup_source_integration_with_checks(candidate, &root.0, &["report".to_owned()]).await;
        change(&f,"INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
            VALUES($1,$2,'session-supervisor','main','a','supervisor','cli-supervisor','workspace-observer','active',$3,1)",
            &[&TENANT,&PROJECT,&f.set.workstream_id.to_string()]).await;
        f.approve_source_review().await;
        let id = f.integrate().await;
        let done = finish(&f).await.unwrap();
        let facts = f
            .ingest_records("next-result", f.rewritten_records(&id))
            .await;
        let queue = latest_queue(&f, "source").await;
        let lease = f
            .store
            .claim_sync_intent(TENANT, PROJECT, WORKER, claim(&queue, "current-source"))
            .await
            .unwrap()
            .unwrap();
        let mut proof = saved(&f, &facts[1]).await;
        match case {
            "unreadable proof" => proof["record"]["data"] = json!(0),
            "invalid witness" => proof["record"]["data"]["observation_reference"] = json!(""),
            "inconsistent receipt" => vary(&f, &inbox(&f, "next-result").await, "event work").await,
            _ => {}
        }
        write_envelope(&f, &facts[1], &proof).await;
        let result = f
            .store
            .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 90)
            .await;
        let note=value(&f,"SELECT coalesce((SELECT note_json FROM awr_team.delivery_source_publications LIMIT 1),'{}'::jsonb)",&[]).await;
        let carried = note["completion_reference"]["receipt_id"] == done["receipt_id"];
        println!(
            "rewritten source case={case} prepare={} retained_completion={carried}",
            status(&result)
        );
        assert!(
            result.is_ok(),
            "the worker should still be able to prepare an observation-only note"
        );
        assert_eq!(carried, case == "valid");
    }
}
#[tokio::test]
async fn activation_non_success_and_unsettled_terminal_controls() {
    for (outcome, stopped) in [
        ("failed", true),
        ("cancelled", true),
        ("succeeded", false),
        ("failed", false),
    ] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        let step = new_run(f).await;
        let mut declaration = lease_fields(f);
        declaration.as_object_mut().unwrap().extend(json!({"workspace_id":"synthetic-workspace-a","input_digest":INPUT,
            "environment_digest":"c".repeat(64),"executor_stopped":stopped,"no_external_effects":true}).as_object().unwrap().clone());
        let mut report = json!({"execution_id":step["execution_id"],"expected_execution_version":step["execution_version"],
            "outcome":outcome,"observed_paths":["src/api/result.json"],"workspace_settlement":declaration,
            "note":"The package state was recorded during the workspace check."});
        if outcome == "succeeded" {
            report["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
        }
        let recorded = execute(f, "execution.report", "record-terminal-status", report)
            .await
            .unwrap();
        assert_eq!(recorded["effects_settled"], stopped);
        assert_eq!(recorded["terminal_reported"], true);
        let run = string(&step["execution_id"]);
        if !stopped {
            reconcile(f, &run, 1).await;
        }
        let activation = Activation::begin(x, &run).await;
        assert!(
            activation
                .try_apply(&format!("original {outcome} stopped={stopped}"))
                .await
        );
    }
}
#[tokio::test]
async fn activation_digest_alphabet_matches_write_contract() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let step = new_run(f).await;
    let report = json!({"execution_id":step["execution_id"],"expected_execution_version":step["execution_version"],
        "outcome":"unknown","output_digest":"A".repeat(64),"observed_paths":["src/api/result.json"],"note":"Checking workspace output."});
    let refused = execute(f, "execution.report", "uppercase-output", report).await;
    println!("uppercase output write={}", status(&refused));
    assert!(refused.is_err());
    caller(f, &step, "lowercase-output", false).await.unwrap();
    let run = string(&step["execution_id"]);
    reconcile(f, &run, 2).await;
    let a = Activation::begin(x, &run).await;
    let mut changed = a.rows[0].1.clone();
    changed["output_digest"] = json!("A".repeat(64));
    a.put(0, &changed).await;
    let accepted = a
        .try_apply("uppercase caller output rejected by writer")
        .await;
    drop(a);
    let b = Activation::with_history("unknown", 2).await;
    let mut intermediate = b.rows[1].1.clone();
    intermediate["environment_digest"] = json!("F".repeat(64));
    b.put(1, &intermediate).await;
    let accepted_intermediate = b.try_apply("uppercase intermediate environment").await;
    assert!(
        !accepted && !accepted_intermediate,
        "activation should use the same digest alphabet as the writers"
    );
}
#[tokio::test]
async fn activation_history_must_represent_each_terminal_recovery_transition() {
    let a = Activation::with_history("settled", 2).await;
    let mut parent = a.rows[1].1.clone();
    parent["executor_stopped"] = json!(true);
    parent["effects_settled"] = json!(true);
    parent["outcome"] = json!("cancelled");
    parent["output_digest"] = Value::Null;
    a.put(1, &parent).await;
    assert!(
        !a.try_apply("settled cancellation followed immediately by successful reconciliation")
            .await
    );
}
#[tokio::test]
async fn activation_top_trusted_and_caller_free_recovery() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = new_run(f).await;
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
        UPDATE awr_team.project_memberships SET business_roles=NULL,role='admin' WHERE actor_id='supervisor';
        UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE actor_id='supervisor'").await.unwrap();
    let close = json!({"execution_id":run["execution_id"],"expected_execution_version":run["execution_version"],
        "reviewed_receipt_id":null,"clear_recovery_block":true,
        "facts":{"outcome":"succeeded","input_digest":INPUT,"environment_digest":"c".repeat(64),
            "output_digest":f.selection.candidate.manifest.entries[0].sha256,"observed_paths":["src/api/result.json"],"note":"Verified the execution output directly."}});
    let recovered = execute(f, "execution.reconcile", "no-caller-recovery", close)
        .await
        .unwrap();
    assert_eq!(recovered["state"], "succeeded");
    let a = Activation::begin(x, &string(&run["execution_id"])).await;
    assert_eq!(a.rows.len(), 1);
    let mut other = a.rows[0].1.clone();
    other["reviewed_receipt_id"] = value(
        &a.source.f,
        "SELECT to_jsonb(id) FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'",
        &[],
    )
    .await;
    a.put(0, &other).await;
    assert!(!a.try_apply("parent from another execution").await);
    a.put(0, &a.rows[0].1).await;
    assert!(a.try_apply("legitimate operator-only history").await);
    drop(a);
    let b = Activation::with_history("unknown", 1).await;
    let mut trusted = b.rows[1].1.clone();
    trusted["scope_violation"] = json!(true);
    change(
        &b.source.f,
        "UPDATE awr_team.execution_receipts SET receipt_kind='trusted_executor' WHERE id=$1",
        &[&b.rows[1].0],
    )
    .await;
    b.put(1, &trusted).await;
    assert!(
        !b.try_apply("trusted terminal violation with settled effects")
            .await
    );
}

// Compare report-time counters with their monotonic upper bounds in the retained rows.
#[tokio::test]
async fn additional_versions_cannot_exceed_retained_counters() {
    let mut counted = Vec::new();
    for n in [0, 1] {
        for path in [
            "/session_version",
            "/workspace_settlement/expected_lease_version",
        ] {
            let a = Activation::with_history("settled", n).await;
            let mut root = a.rows[0].1.clone();
            let counters = value(
                &a.source.f,
                "SELECT jsonb_build_array(s.session_version,c.lease_version)
                FROM awr_team.executions e JOIN awr_team.sessions s ON s.id=e.session_id
                JOIN awr_team.claims c ON c.id=e.claim_id WHERE e.id=$1",
                &[&string(&root["execution_id"])],
            )
            .await;
            assert!(
                counters
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v.as_i64().unwrap() < 9001)
            );
            println!(
                "counter changes links={n} field={path} original={} retained={counters} supplied=9001",
                root.pointer(path).unwrap()
            );
            *root.pointer_mut(path).unwrap() = json!("9001");
            a.put(0, &root).await;
            if a.try_apply(&format!("future version {path}")).await {
                counted.push((n, path));
            }
        }
    }
    assert!(
        counted.is_empty(),
        "accepted version beyond retained history {counted:?}"
    );
}

#[tokio::test]
async fn additional_terminal_absent_digest_is_distinct_from_invalid_digest() {
    let mut accepted = Vec::new();
    for operator in [false, true] {
        let x = SourceFixture::new(false).await;
        let f = &x.f;
        let step = new_run(f).await;
        let id = string(&step["execution_id"]);
        if operator {
            f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
                UPDATE awr_team.project_memberships SET business_roles=NULL,role='admin' WHERE actor_id='supervisor';
                UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE actor_id='supervisor'").await.unwrap();
            let facts = json!({"input_digest":INPUT,"environment_digest":"c".repeat(64),"outcome":"failed",
                "observed_paths":["src/api/result.json"],"note":"The job failed before producing output.","executor_stopped":true});
            let command = json!({"execution_id":id,"expected_execution_version":step["execution_version"],"reviewed_receipt_id":null,
                "clear_recovery_block":true,"facts":facts});
            assert_eq!(
                execute(f, "execution.reconcile", "no-output-confirmed", command)
                    .await
                    .unwrap()["state"],
                "failed"
            );
        } else {
            let mut declaration = lease_fields(f);
            declaration.as_object_mut().unwrap().extend(json!({"workspace_id":"synthetic-workspace-a","input_digest":INPUT,
                "environment_digest":"c".repeat(64),"executor_stopped":true,"no_external_effects":true}).as_object().unwrap().clone());
            let report = json!({"execution_id":id,"expected_execution_version":step["execution_version"],"outcome":"failed",
                "observed_paths":["src/api/result.json"],"workspace_settlement":declaration,"note":"No output was produced."});
            assert_eq!(
                execute(f, "execution.report", "no-output", report)
                    .await
                    .unwrap()["state"],
                "failed"
            );
        }
        let a = Activation::begin(x, &id).await;
        let mut body = a.rows[0].1.clone();
        assert_eq!(body.get("output_digest"), Some(&Value::Null));
        body["output_digest"] = json!({"invalid":true});
        a.put(0, &body).await;
        if a.try_apply(&format!("failed with object output operator={operator}"))
            .await
        {
            accepted.push(operator);
        }
    }
    assert!(
        accepted.is_empty(),
        "non-string output treated as absent {accepted:?}"
    );
}

async fn current_in_batch(f: &Fixture, batch: &str) -> (usize, usize) {
    let snapshot = f
        .store
        .inspect(TENANT, PROJECT, SUPERVISOR, "a")
        .await
        .unwrap();
    let matching: Vec<_> = snapshot["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["receipt"]["receipt_id"] == batch)
        .collect();
    (
        matching.len(),
        matching.iter().filter(|v| v["current"] == true).count(),
    )
}
#[tokio::test]
async fn additional_neutral_fact_currentness_is_batch_specific() {
    let mut mismatches = Vec::new();
    for verification in [false, true] {
        for case in [
            "request ids",
            "event work",
            "duplicate event",
            "notification work",
        ] {
            let f = setup_simulated_member_integration().await;
            let (id, fact, batch) = if verification {
                (
                    String::new(),
                    String::new(),
                    inbox(&f, "initial-check").await,
                )
            } else {
                let id = send(&f).await;
                let fact = f
                    .ingest_record(
                        "deployment-observation",
                        f.observation(&id, IntegrationOutcome::Applied),
                    )
                    .await;
                (id, fact, inbox(&f, "deployment-observation").await)
            };
            let baseline = current_in_batch(&f, &batch).await;
            assert!(baseline.0 > 0 && baseline.0 == baseline.1);
            vary(&f, &batch, case).await;
            let before = state(&f).await;
            let after = current_in_batch(&f, &batch).await;
            let decision = if verification {
                prepare_intent(&f).await
            } else {
                confirm(&f, &id, &fact).await
            };
            println!(
                "neutral verification={verification} case={case} (listed,current) before={baseline:?} after={after:?} transition={}",
                status(&decision)
            );
            assert!(matches!(decision, Err(PgError::EvidenceInvalid)));
            assert_eq!(state(&f).await, before);
            if after.1 > 0 {
                mismatches.push((verification, case));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "neutral facts still marked current {mismatches:?}"
    );
}

#[tokio::test]
async fn additional_event_retry_with_valid_distinct_supplement() {
    let f = setup_simulated_content_integration().await;
    let id = send(&f).await;
    let mut req = ingest_request(&f, "review-contents", f.rewritten_records(&id)).await;
    let first = ingest(&f, &req).await.unwrap();
    let listed = &first["data"]["observation_receipt"]["fact_ids"];
    let fact = string(&listed[0]);
    let proof = string(&listed[1]);
    let mut copy = saved(&f, &proof).await;
    copy["record"]["data"]["observation_reference"] = json!("other-observation");
    serde_json::from_value::<DeliveryEnvelope>(copy.clone())
        .unwrap()
        .validate()
        .unwrap();
    supplement(&f, &proof, "other-observation", &copy).await;
    let exact = ingest(&f, &req).await.unwrap();
    assert_eq!(exact["replayed"], true);
    assert_eq!(exact["data"], first["data"]);
    req.request_id = "repeat-review-contents".to_owned();
    let before = state(&f).await;
    let repeat = ingest(&f, &req).await;
    if repeat.is_err() {
        assert_eq!(state(&f).await, before);
    }
    let confirmation = confirm(&f, &id, &fact).await.unwrap();
    let done = finish(&f).await.unwrap();
    println!(
        "valid nonmatching supplement exact={} event={} confirmation={} original_proof={} completion={}",
        exact["replayed"],
        status(&repeat),
        confirmation["data"]["current"],
        confirmation["data"]["content_proof"]["fact_id"] == proof,
        done["task_complete"]
    );
    assert_eq!(confirmation["data"]["content_proof"]["fact_id"], proof);
    assert_eq!(done["task_complete"], true);
    assert!(
        repeat
            .as_ref()
            .is_ok_and(|v| v["data"]["event_replayed"] == true
                && v["data"]["observation_receipt"] == first["data"]["observation_receipt"]),
        "event retry should return the original listed set"
    );
}

#[tokio::test]
async fn additional_ingest_record_checked_before_reuse_as_evidence() {
    let mut accepted = Vec::new();
    for (case, invalid) in [
        ("scalar", json!(7)),
        ("incorrect flag", json!(true)),
        ("text flag", json!("false")),
    ] {
        let f = setup_simulated_member_integration().await;
        let id = send(&f).await;
        let req = ingest_request(
            &f,
            "confirm-result",
            vec![f.observation(&id, IntegrationOutcome::Applied)],
        )
        .await;
        let mut stored = ingest(&f, &req).await.unwrap();
        let fact = string(&stored["data"]["observation_receipt"]["fact_ids"][0]);
        if case == "scalar" {
            stored = invalid;
        } else {
            stored["replayed"] = invalid;
        }
        write_journal(&f, &req.request_id, &stored).await;
        let before = state(&f).await;
        let exact = ingest(&f, &req).await;
        assert!(matches!(exact, Err(PgError::SourceDivergence)));
        assert_eq!(before, state(&f).await);
        let confirmed = confirm(&f, &id, &fact).await;
        let mut completed = false;
        if confirmed.is_ok() {
            accepted.push(case);
            completed = finish(&f).await.is_ok_and(|v| v["task_complete"] == true);
        }
        println!(
            "original result case={case} exact={} confirm={} task_complete={completed}",
            status(&exact),
            status(&confirmed)
        );
    }
    assert!(
        accepted.is_empty(),
        "unreadable original journal used to complete {accepted:?}"
    );
}
