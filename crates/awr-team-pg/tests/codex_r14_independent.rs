// Round 14. Independent transition checks using the exported domain fixture modules.
// Each case uses the standard PostgreSQL gate database and a freshly migrated schema.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/delivery_acceptance.rs"]
mod package;
use awr_team::{
    CompletionStage, ManualAttestationPolicy, WorkContract,
    delivery::{DeliveryEnvelope, VerificationOutcome as Check},
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, INPUT, SUPERVISOR};
use package::SourceFixture;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::MutexGuard;
use tokio_postgres::{Client, Config};

fn status<T>(result: &PgResult<T>) -> String {
    match result {
        Ok(_) => "accepted".into(),
        Err(err) => format!("{err:?}"),
    }
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
async fn snap(cfg: &Config) -> Value {
    let result = DeliveryReleaseStore::from_config(cfg.clone())
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    assert_eq!(
        result.goal_closable,
        result.missing_required_stages.is_empty()
    );
    json!(result)
}
fn view(p: &Value) -> String {
    format!(
        "implemented={} verified={} approved={} merged={} release={} closable={} missing={}",
        p["implemented"]["status"],
        p["verified"]["status"],
        p["approved"]["status"],
        p["merged"]["status"],
        p["released_or_delivered"]["status"],
        p["goal_closable"],
        p["missing_required_stages"]
    )
}
async fn receipts(db: &Client) -> i64 {
    db.query_one("SELECT count(*) FROM awr_team.completion_receipts WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",&[&TENANT,&PROJECT]).await.unwrap().get(0)
}
async fn one(db: &Client, sql: &str) {
    assert_eq!(db.execute(sql, &[]).await.unwrap(), 1, "{sql}");
}
async fn act(
    api: &WorkstreamReadStore,
    who: &str,
    session: &str,
    key: &str,
    op: &str,
    mut arguments: Value,
) -> PgResult<Value> {
    arguments["session_id"] = json!(session);
    arguments["expected_session_version"] = json!("1");
    let context = prepare(api, who, "a").await;
    let request = command(&context, key, op, arguments);
    api.commands()
        .execute(TENANT, PROJECT, who, request)
        .await
        .map(|v| v["receipt"]["data"].clone())
}
async fn delivered() -> SourceFixture {
    let s = SourceFixture::new(false).await;
    s.f.integrate().await;
    assert_eq!(snap(&s.f.config).await["goal_closable"], true);
    assert_eq!(receipts(&s.f.admin).await, 0);
    s
}
async fn additional(f: &Fixture, key: &str, mut body: Value) -> String {
    body["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    let v = act(
        &f.reads,
        A,
        "session-a",
        key,
        "evidence.submit",
        json!({"input_digest":INPUT,"dirty_tree":false,"payload":body}),
    )
    .await
    .unwrap();
    v["evidence_id"].as_str().unwrap().to_owned()
}
async fn try_close(f: &Fixture, key: &str) -> PgResult<Value> {
    act(
        &f.reads,
        SUPERVISOR,
        "session-supervisor",
        key,
        "work.complete",
        json!({"evidence_id":f.request.evidence_id,"context_complete":true}),
    )
    .await
}
async fn try_prepare(f: &Fixture, key: &str) -> PgResult<Value> {
    let mut req = f.request.clone();
    req.request_id = key.to_owned();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
        .await
}

// Alter one historical field after the adapter fixture completes normal confirmation.
// No alteration to the live selection, result revision, evidence or vote.
async fn crosscheck_fact(field: &str, work_route: bool) {
    let s = delivered().await;
    let f = &s.f;
    let row=f.admin.query_one("SELECT d.id,f.id,f.envelope_json FROM awr_team.delivery_integration_intents d JOIN awr_team.delivery_facts f ON f.id=d.confirmation_fact_id WHERE d.work_id='a' AND d.state='confirmed' AND d.confirmation_current",&[]).await.unwrap();
    let intent: String = row.get(0);
    let id: String = row.get(1);
    let mut body: Value = row.get(2);
    assert_eq!(body["record"]["data"]["request_id"], intent);
    let original: DeliveryEnvelope = serde_json::from_value(body.clone()).unwrap();
    original.validate().unwrap();
    match field {
        "request_id" => body["record"]["data"][field] = json!("other-integration"),
        "contains_manifest_digest" => body["record"]["data"][field] = json!("9".repeat(64)),
        "protocol_version" => body[field] = json!(77),
        _ => unreachable!(),
    }
    let changed: DeliveryEnvelope = serde_json::from_value(body.clone()).unwrap();
    let valid = changed.validate().is_ok();
    assert_eq!(valid, field == "request_id");
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET envelope_json=$1 WHERE id=$2",
                &[&body, &id]
            )
            .await
            .unwrap(),
        1
    );
    let p = snap(&f.config).await;
    let res = if work_route {
        try_close(f, "check-linked-work").await
    } else {
        s.try_finalize("check-linked-finalize").await
    };
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 LINK field={field} valid_envelope={valid} request_matches={} previously_closable=true {} {}={} receipts={n}",
        intent == body["record"]["data"]["request_id"],
        view(&p),
        if work_route { "complete" } else { "finalize" },
        status(&res)
    );
    assert!(
        p["merged"]["status"] != "satisfied" && res.is_err() && n == 0,
        "contradictory confirmation was credited"
    );
}
#[tokio::test]
async fn linked_manifest_must_match() {
    crosscheck_fact("contains_manifest_digest", false).await
}
#[tokio::test]
async fn linked_request_must_match() {
    crosscheck_fact("request_id", true).await
}
#[tokio::test]
async fn linked_protocol_must_be_supported() {
    crosscheck_fact("protocol_version", false).await
}

#[tokio::test]
async fn wrong_selection_intent_does_not_become_external_merge() {
    let s = delivered().await;
    let f = &s.f;
    one(&f.admin,"UPDATE awr_team.delivery_integration_intents SET request_json=jsonb_set(request_json,'{prepare,selection_version}',to_jsonb('987'::text),false) WHERE state='confirmed' AND confirmation_current AND request_json#>>'{prepare,selection_version}'='1'").await;
    let p = snap(&f.config).await;
    let result = s.try_finalize("different-selection").await;
    let n = receipts(&f.admin).await;
    one(&f.admin,"UPDATE awr_team.delivery_integration_intents SET confirmation_current=false WHERE state='confirmed' AND confirmation_current").await;
    let excluded = snap(&f.config).await;
    eprintln!(
        "R14 HEAD confirmed intent selection=987 active=1 {} finalize={} receipts={n} same head with current=false merged={}",
        view(&p),
        status(&result),
        excluded["merged"]["status"]
    );
    assert!(
        result.is_err()
            && n == 0
            && p["goal_closable"] == false
            && p["merged"]["status"] != "satisfied"
    );
}
#[tokio::test]
async fn unselected_noncurrent_confirmation_cannot_supply_merged() {
    let s = delivered().await;
    let f = &s.f;
    one(&f.admin,"UPDATE awr_team.delivery_integration_intents SET confirmation_current=false WHERE work_id='a' AND confirmation_current").await;
    let with_selection = snap(&f.config).await;
    assert_ne!(with_selection["merged"]["status"], "satisfied");
    one(
        &f.admin,
        "DELETE FROM awr_team.delivery_selections WHERE work_id='a'",
    )
    .await;
    let without = snap(&f.config).await;
    eprintln!(
        "R14 NOSEL current=false selected_merged={} after_selection_loss {}",
        with_selection["merged"]["status"],
        view(&without)
    );
    assert_ne!(without["merged"]["status"], "satisfied");
}
#[tokio::test]
async fn disconnected_fact_has_no_receipt_credit() {
    let s = delivered().await;
    let f = &s.f;
    one(&f.admin,"UPDATE awr_team.delivery_integration_intents SET confirmation_fact_id=(SELECT id FROM awr_team.delivery_facts WHERE envelope_json#>>'{record,kind}'='verification' LIMIT 1) WHERE state='confirmed' AND confirmation_current").await;
    let p = snap(&f.config).await;
    let res = s.try_finalize("lost-link").await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 DETACHED confirmed/current linked to verification instead of observation {} finalize={} receipts={n}",
        view(&p),
        status(&res)
    );
    assert!(res.is_err() && n == 0 && p["merged"]["status"] != "satisfied");
}

// Use normal reconciliation commands with the latest receipt and current work/execution versions.
async fn enable_reconciliation(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
    UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor';
    UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE client_id='cli-supervisor';").await.unwrap();
}
async fn record_inspection(f: &Fixture, key: &str, stopped: bool) -> PgResult<Value> {
    let prep = prepare(&f.reads, SUPERVISOR, "a").await;
    let row=f.admin.query_one("SELECT x.id,x.execution_version::text,r.id,json_build_object('input_digest',x.input_digest,'output_digest',x.result_digest,'environment_digest',x.environment_digest,'observed_paths',x.observed_paths_json) FROM awr_team.executions x JOIN awr_team.execution_receipts r ON r.execution_id=x.id WHERE x.work_id='a' ORDER BY r.created_at DESC,r.id DESC LIMIT 1",&[]).await.unwrap();
    let mut data: Value = row.get(3);
    data["outcome"] = json!("succeeded");
    data["note"] = json!("Rechecked the stored delivery and recorded process state.");
    data["executor_stopped"] = json!(stopped);
    act(&f.reads,SUPERVISOR,"session-supervisor",key,"execution.reconcile",json!({
        "execution_id":row.get::<_,String>(0),"expected_execution_version":row.get::<_,String>(1),
        "expected_work_version":prep["data"]["runtime"]["work_version"],"reviewed_receipt_id":row.get::<_,String>(2),
        "clear_recovery_block":stopped,"facts":data
    })).await
}
#[tokio::test]
async fn repeat_review_boundary_keeps_valid_settlement() {
    let s = delivered().await;
    let f = &s.f;
    enable_reconciliation(f).await;
    for i in 1..=33 {
        let result = record_inspection(f, &format!("r14-check-{i}"), true).await;
        assert_eq!(result.unwrap()["effects_settled"], true);
        if i == 32 {
            assert_eq!(snap(&f.config).await["approved"]["status"], "satisfied");
        }
    }
    let p = snap(&f.config).await;
    let finish = s.try_finalize("long-history").await;
    eprintln!(
        "R14 LENGTH command_only=33 successful_reconciliations=33 approved_at_32=satisfied at_33 {} finalize={} receipts={}",
        view(&p),
        status(&finish),
        receipts(&f.admin).await
    );
    assert!(p["goal_closable"] == true && finish.is_ok());
}
#[tokio::test]
async fn uncertain_then_stopped_reconciliation() {
    let s = delivered().await;
    let f = &s.f;
    enable_reconciliation(f).await;
    let first = record_inspection(f, "process-active", false).await;
    if let Err(ref err) = first {
        let detail = match err {
            PgError::Db(e) => format!(
                "db={} constraint={:?}",
                e.code().map(|c| c.code()).unwrap_or("unknown"),
                e.as_db_error().and_then(|d| d.constraint())
            ),
            _ => status(&first),
        };
        let state:Value=f.admin.query_one("SELECT json_build_array(x.state,w.recovery_blocked,(SELECT count(*) FROM awr_team.execution_receipts WHERE receipt_kind='reconcile')) FROM awr_team.executions x JOIN awr_team.work_runtime w ON x.work_id=w.work_id WHERE x.work_id='a'",&[]).await.unwrap().get(0);
        let follow = s.try_finalize("running-rejected").await;
        eprintln!(
            "R14 RECOVERY prior=workspace_settled executor_stopped=false reconcile={detail} [state,blocked,reconciles]={state} finalize={} receipts={}",
            status(&follow),
            receipts(&f.admin).await
        );
        assert!(
            !matches!(err, PgError::Db(_)),
            "reconciliation surfaced a database constraint error"
        );
        return;
    }
    let a = first.unwrap();
    assert_eq!(a["effects_settled"], false);
    let interim = s.try_finalize("running-final").await;
    assert!(interim.is_err());
    let b = record_inspection(f, "process-exited", true).await.unwrap();
    assert_eq!(b["effects_settled"], true);
    let runtime:Value=f.admin.query_one("SELECT json_build_array(x.state,w.recovery_blocked) FROM awr_team.executions x JOIN awr_team.work_runtime w ON x.work_id=w.work_id WHERE x.work_id='a'",&[]).await.unwrap().get(0);
    let p = snap(&f.config).await;
    let finish = s.try_finalize("stopped-final").await;
    eprintln!(
        "R14 RECOVERY command_only=true while_active={} stopped=true settled=true [state,blocked]={runtime} {} finalize={} receipts={}",
        status(&interim),
        view(&p),
        status(&finish),
        receipts(&f.admin).await
    );
    assert!(finish.is_ok() && p["goal_closable"] == true);
}
async fn root_parity(field: &str) {
    let s = delivered().await;
    let f = &s.f;
    enable_reconciliation(f).await;
    let row=f.admin.query_one("SELECT id,payload_json FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'",&[]).await.unwrap();
    let mut root: Value = row.get(1);
    let id: String = row.get(0);
    let old = root[field].clone();
    root[field] = match field {
        "execution_version" => json!("999"),
        "input_digest" => json!("7".repeat(64)),
        "effects_settled" => json!(false),
        "fence" => json!("500"),
        _ => unreachable!(),
    };
    assert_ne!(old, root[field]);
    assert!(!old.is_null());
    let hash = awr_team::request_hash(&root).unwrap();
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
                &[&root, &hash, &id]
            )
            .await
            .unwrap(),
        1
    );
    let before = snap(&f.config).await;
    let reject = s.try_finalize("initial-root").await;
    assert!(reject.is_err() && before["approved"]["status"] == "invalidated");
    let op = record_inspection(f, "same-inspection", true).await;
    let after = snap(&f.config).await;
    let end = s.try_finalize("reconciled-root").await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 ROOT changed={field} hash_valid=true before_approved={} before_finalize={} reconcile={} after_approved={} final={} receipts={n}",
        before["approved"]["status"],
        status(&reject),
        status(&op),
        after["approved"]["status"],
        status(&end)
    );
    assert!(end.is_err() && n == 0 && after["approved"]["status"] == "invalidated");
}
#[tokio::test]
async fn reconcile_root_input() {
    root_parity("input_digest").await
}
#[tokio::test]
async fn reconcile_root_fence() {
    root_parity("fence").await
}
#[tokio::test]
async fn reconcile_root_version() {
    root_parity("execution_version").await
}
#[tokio::test]
async fn reconcile_root_settlement() {
    root_parity("effects_settled").await
}

// A separate small fixture for work without a delivery route. Use the same live
// SQL records for the two APIs, changing only the required operating mode.
const TEXT: &[u8] = b"Invoice totals and rounding verified";
const HUMAN: &str = "ordinary_confirm";
const TRUSTED: &str = "independent_review";
struct Plain {
    _guard: MutexGuard<'static, ()>,
    db: Client,
    cfg: Config,
    api: WorkstreamReadStore,
    contract: WorkContract,
    review: ReviewStore,
}
impl Plain {
    async fn start(policy: &str, stages: Vec<CompletionStage>, checks: &[&str]) -> Self {
        let (lock, db, name, api) = setup().await;
        enable_writes(&db).await;
        let cfg = common::with_app_role(&common::test_config(), &name);
        let review = ReviewStore::from_config(cfg.clone());
        let mut contract: WorkContract = serde_json::from_value(
            prepare(&api, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        contract.completion_policy = policy.to_owned();
        contract.required_completion_stages = stages;
        contract.verification_requirements = checks.iter().map(|x| x.to_string()).collect();
        db.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES ('reader-tenant','engine','system','Accounting job','active');
            INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES ('reader-tenant','reader-project','engine','admin');
            UPDATE awr_team.project_memberships SET role='developer',independent_review=true,membership_version=membership_version+1 WHERE actor_id='reviewer';
            UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a'").await.unwrap();
        let t = Plain {
            _guard: lock,
            db,
            cfg,
            api,
            contract,
            review,
        };
        t.update().await;
        t
    }
    async fn update(&self) {
        assert_eq!(self.db.execute("UPDATE awr_team.work_contracts SET contract_hash=$1,contract_json=$2 WHERE work_id='a' AND scope_id='main' AND tenant_id=$3 AND project_id=$4",&[&self.contract.hash().unwrap(),&json!(self.contract),&TENANT,&PROJECT]).await.unwrap(),1);
    }
    async fn legacy(&self, legacy: bool) {
        assert_eq!(self.db.execute("UPDATE awr_team.workstream_modes SET enabled=$1 WHERE tenant_id=$2 AND project_id=$3",&[&(!legacy),&TENANT,&PROJECT]).await.unwrap(),1);
    }
    async fn execution(&self, scope: &str) {
        if scope != "main" {
            self.db.execute("INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status) VALUES($1,$2,$3,'Provisional','active')",&[&TENANT,&PROJECT,&scope]).await.unwrap();
        }
        assert_eq!(self.db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,scope_id,contract_hash,executor_actor_id,input_digest,result_digest,state,coordinator_epoch,fence) VALUES($1,$2,'ledger-run','a',$3,$4,'engine',$5,$6,'succeeded','epoch-a',1)",&[&TENANT,&PROJECT,&scope,&self.contract.hash().unwrap(),&INPUT,&sha(TEXT)]).await.unwrap(),1);
    }
    async fn evidence(&self, body: Value, with_run: bool, with_bytes: bool) -> String {
        self.review
            .record_evidence(
                TENANT,
                PROJECT,
                "engine",
                "a",
                &self.contract.hash().unwrap(),
                None,
                &body,
                with_bytes.then_some(TEXT),
                Some(INPUT),
                false,
                with_run.then_some("ledger-run"),
            )
            .await
            .unwrap()
            .id
    }
    async fn report(&self, passed: bool) -> String {
        self.evidence(
            json!({"passed":passed,"check":"report","output_digest":sha(TEXT)}),
            true,
            true,
        )
        .await
    }
    async fn open(&self, id: &str) -> PgResult<String> {
        self.review
            .open_review(TENANT, PROJECT, "agent", "a", id)
            .await
            .map(|r| r.id)
    }
    async fn vote(&self, round: &str) -> PgResult<()> {
        self.review
            .decide_review(
                TENANT,
                PROJECT,
                "reviewer",
                round,
                "approve",
                "Compared line items with shipment totals.",
            )
            .await
            .map(drop)
    }
    async fn approve(&self, e: &str) -> String {
        let round = self.open(e).await.unwrap();
        self.vote(&round).await.unwrap();
        round
    }
    async fn close(&self, id: &str, key: &str) -> PgResult<()> {
        self.review
            .complete(
                TENANT, PROJECT, "agent", "cli-a", key, "a", "main", id, None, true,
            )
            .await
            .map(drop)
    }
    async fn command_close(&self, id: &str, key: &str) -> PgResult<Value> {
        act(
            &self.api,
            A,
            "session-a",
            key,
            "work.complete",
            json!({"context_complete":true,"evidence_id":id}),
        )
        .await
    }
    async fn imported_round(&self, id: &str, pinned: bool, approved: bool) {
        self.db.batch_execute("INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES ('reader-tenant','reader-project','reviewer','Reviewer','active') ON CONFLICT DO NOTHING").await.unwrap();
        assert_eq!(self.db.execute("INSERT INTO awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,state,evidence_id)
            SELECT tenant_id,project_id,'legacy-round',work_id,1,digest,contract_hash,'agent',CASE WHEN $2 THEN 'approved' ELSE 'open' END,CASE WHEN $3 THEN id END FROM awr_team.evidence WHERE id=$1",
            &[&id,&approved,&pinned]).await.unwrap(),1);
        let actual:Option<String>=self.db.query_one("SELECT evidence_id FROM awr_team.review_rounds WHERE id='legacy-round' AND artifact_digest IS NULL AND execution_id IS NULL AND execution_result_digest IS NULL AND author_person_id IS NULL",&[]).await.unwrap().get(0);
        assert_eq!(actual.as_deref(), pinned.then_some(id));
        if approved {
            one(&self.db,"INSERT INTO awr_team.review_decisions(tenant_id,project_id,id,review_round_id,work_id,bundle_hash,reviewer_actor_id,decision,reason,reviewer_person_id,independence_kind,approval_basis)
            SELECT tenant_id,project_id,'legacy-decision',id,work_id,bundle_hash,'reviewer','approve','Confirmed ledger','reviewer','team_independent','human_independent_review' FROM awr_team.review_rounds WHERE id='legacy-round'").await;
        }
    }
}
fn iva() -> Vec<CompletionStage> {
    use CompletionStage::*;
    vec![Implemented, Verified, Approved]
}
#[tokio::test]
async fn sparse_historical_negative_both_pin_modes() {
    for pinned in [false, true] {
        let t = Plain::start(TRUSTED, iva(), &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let negative = t.report(false).await;
        assert!(matches!(
            t.open(&negative).await,
            Err(PgError::EvidenceInvalid)
        ));
        t.imported_round(&negative, pinned, true).await;
        let retry = t.report(true).await;
        let p = snap(&t.cfg).await;
        let old = t.close(&negative, "neg").await;
        let new = t.close(&retry, "retry-unreviewed").await;
        assert_eq!(receipts(&t.db).await, 0);
        t.approve(&retry).await;
        let approved = t.close(&retry, "retry-reviewed").await;
        eprintln!(
            "R14 SPARSE pinned={pinned} other_pins=NULL {} old={} retry={} reviewed={} receipts={}",
            view(&p),
            status(&old),
            status(&new),
            status(&approved),
            receipts(&t.db).await
        );
        assert_eq!(p["approved"]["status"], "satisfied");
        assert_eq!(p["verified"]["status"], "satisfied");
        assert_eq!(p["missing_required_stages"], json!(["approved"]));
        assert!(old.is_err() && new.is_err() && approved.is_ok());
    }
}
#[tokio::test]
async fn historic_open_negative_cannot_receive_vote() {
    for pinned in [false, true] {
        let t = Plain::start(TRUSTED, iva(), &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let id=t.evidence(json!({"passed":true,"failed_checks":[{"reason":"needs investigation"}],"output_digest":sha(TEXT)}),true,true).await;
        let refusal = t.open(&id).await;
        assert!(matches!(refusal, Err(PgError::EvidenceInvalid)));
        t.imported_round(&id, pinned, false).await;
        let r = t.vote("legacy-round").await;
        let votes: i64 =
            t.db.query_one("SELECT count(*) FROM awr_team.review_decisions", &[])
                .await
                .unwrap()
                .get(0);
        eprintln!(
            "R14 NEGATIVE pinned={pinned} open={} vote={} votes={votes}",
            status(&refusal),
            status(&r)
        );
        assert!(matches!(r, Err(PgError::EvidenceInvalid)) && votes == 0);
    }
}
#[tokio::test]
async fn ordinary_epoch_fallback_matrix() {
    let mut bad = vec![];
    for (origin, exec, expected) in [
        ("earlier", None, false),
        ("earlier", Some(""), false),
        ("epoch-a", None, true),
        ("earlier", Some("epoch-a"), true),
        ("epoch-a", Some("earlier"), false),
    ] {
        let t = Plain::start(HUMAN, iva(), &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let id = t.report(true).await;
        t.approve(&id).await;
        assert_eq!(snap(&t.cfg).await["goal_closable"], true);
        assert_eq!(t.db.execute("UPDATE awr_team.events SET payload_json=jsonb_set(payload_json,'{coordinator_epoch}',to_jsonb($1::text)) WHERE event_type='evidence.recorded' AND payload_json->>'evidence_id'=$2",&[&origin,&id]).await.unwrap(),1);
        assert_eq!(
            t.db.execute(
                "UPDATE awr_team.executions SET coordinator_epoch=$1 WHERE id='ledger-run'",
                &[&exec]
            )
            .await
            .unwrap(),
            1
        );
        let p = snap(&t.cfg).await;
        let legacy = if !expected {
            status(&t.close(&id, "legacy-stale").await)
        } else {
            "skipped-positive".to_owned()
        };
        t.legacy(false).await;
        let cmd = t.command_close(&id, "command-main").await;
        let n = receipts(&t.db).await;
        eprintln!(
            "R14 EPOCH execution={exec:?} event={origin} current=epoch-a expected_accept={expected} {} legacy={legacy} command={} receipts={n}",
            view(&p),
            status(&cmd)
        );
        if cmd.is_ok() != expected
            || (!expected && legacy == "accepted")
            || p["goal_closable"] != expected
            || n != i64::from(expected)
        {
            bad.push((exec, origin));
        }
    }
    assert!(
        bad.is_empty(),
        "unselected epoch fallback diverged at {bad:?}"
    );
}
#[tokio::test]
async fn ordinary_stale_event_no_execution() {
    let t = Plain::start(HUMAN, vec![CompletionStage::Verified], &["report"]).await;
    t.legacy(true).await;
    let id = t
        .evidence(json!({"passed":true,"check":"report"}), false, true)
        .await;
    one(&t.db,"UPDATE awr_team.events SET payload_json=jsonb_set(payload_json,'{coordinator_epoch}',to_jsonb('prior'::text)) WHERE event_type='evidence.recorded'").await;
    t.legacy(false).await;
    let c = t.command_close(&id, "no-run").await;
    eprintln!(
        "R14 EVENT unbound prior event command={} receipts={}",
        status(&c),
        receipts(&t.db).await
    );
    assert!(matches!(c, Err(PgError::EvidenceInvalid)));
}
#[tokio::test]
async fn read_only_projection_and_governance_recovery() {
    let t = Plain::start(TRUSTED, iva(), &["report"]).await;
    t.legacy(true).await;
    t.execution("main").await;
    let id = t.report(true).await;
    let r = t.open(&id).await.unwrap();
    one(
        &t.db,
        "UPDATE awr_team.review_rounds SET governance_binding=repeat('f',64) WHERE state='open'",
    )
    .await;
    let rejected = t.vote(&r).await;
    assert!(matches!(rejected, Err(PgError::ReviewRequired)));
    one(
        &t.db,
        "UPDATE awr_team.review_rounds SET governance_binding=NULL WHERE state='open'",
    )
    .await;
    t.vote(&r).await.unwrap();
    one(&t.db, "DELETE FROM awr_team.persons WHERE id='agent'").await;
    let mut ro = t.cfg.clone();
    ro.options("-c default_transaction_read_only=on");
    let a = snap(&ro).await;
    let b = snap(&ro).await;
    assert_eq!(a, b);
    let n: i64 =
        t.db.query_one(
            "SELECT count(*) FROM awr_team.persons WHERE id='agent'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    one(
        &t.db,
        "UPDATE awr_team.review_rounds SET governance_binding=repeat('f',64) WHERE state='approved'",
    )
    .await;
    let drift = snap(&ro).await;
    let r = t.close(&id, "drifted").await;
    one(
        &t.db,
        "UPDATE awr_team.review_rounds SET governance_binding=NULL WHERE state='approved'",
    )
    .await;
    let restored = t.close(&id, "restored").await;
    eprintln!(
        "R14 READONLY same_twice=true author_rows={n} initial={} drift={} completion={} restored={}",
        a["goal_closable"],
        drift["approved"]["status"],
        status(&r),
        status(&restored)
    );
    assert!(
        n == 0
            && a["goal_closable"] == true
            && drift["goal_closable"] == false
            && r.is_err()
            && restored.is_ok()
    );
}
#[tokio::test]
async fn foreign_execution_with_attachment_is_not_main() {
    let t = Plain::start(TRUSTED, vec![CompletionStage::Implemented], &["report"]).await;
    t.legacy(true).await;
    t.execution("preview").await;
    let before = snap(&t.cfg).await;
    assert_eq!(before["goal_closable"], false);
    let id = t.report(true).await;
    let after = snap(&t.cfg).await;
    let close = t.close(&id, "foreign").await;
    let main: i64 =
        t.db.query_one(
            "SELECT count(*) FROM awr_team.executions WHERE scope_id='main' AND work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "R14 SCOPE main_runs={main} before={} after_linked_artifact={} projected_execution={} {} legacy={}",
        before["implemented"]["status"],
        after["implemented"]["status"],
        after["implemented"]["execution_id"],
        view(&after),
        status(&close)
    );
    assert!(
        after["goal_closable"] == false && after["implemented"]["execution_id"] != "ledger-run"
    );
}

#[tokio::test]
async fn stale_contract_report_preserves_live_round() {
    let mut lost = Vec::new();
    for legacy in [true, false] {
        let t = Plain::start(TRUSTED, iva(), &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let id = t.report(true).await;
        let good = t.approve(&id).await;
        let obsolete = t
            .review
            .record_evidence(
                TENANT,
                PROJECT,
                "engine",
                "a",
                &"d".repeat(64),
                None,
                &json!({"check":"report","passed":true,"output_digest":sha(TEXT)}),
                Some(TEXT),
                Some(INPUT),
                false,
                Some("ledger-run"),
            )
            .await
            .unwrap();
        assert_eq!(snap(&t.cfg).await["goal_closable"], true);
        t.legacy(legacy).await;
        let r = if legacy {
            t.open(&obsolete.id).await
        } else {
            act(
                &t.api,
                A,
                "session-a",
                "stale-open",
                "review.open",
                json!({"evidence_id":obsolete.id}),
            )
            .await
            .map(|x| x["round_id"].as_str().unwrap().to_owned())
        };
        let live: String =
            t.db.query_one(
                "SELECT state FROM awr_team.review_rounds WHERE id=$1",
                &[&good],
            )
            .await
            .unwrap()
            .get(0);
        let vote = if legacy && r.is_ok() {
            status(&t.vote(r.as_ref().unwrap()).await)
        } else {
            "n/a".into()
        };
        let p = snap(&t.cfg).await;
        t.legacy(true).await;
        let close = t.close(&id, "current-contract").await;
        eprintln!(
            "R14 STALE_OPEN legacy={legacy} before_closable=true obsolete_open={} stale_vote={vote} previous_approval={live} after_closable={} current_complete={} receipts={}",
            status(&r),
            p["goal_closable"],
            status(&close),
            receipts(&t.db).await
        );
        if live != "approved" || close.is_err() || p["goal_closable"] != true {
            lost.push(legacy);
        }
    }
    assert!(
        lost.is_empty(),
        "a stale report displaced the live approval: legacy={lost:?}"
    );
}
#[tokio::test]
async fn negative_with_intact_attachment_and_missing_column() {
    let mut gaps = Vec::new();
    for column in ["output_digest", "execution_result_digest"] {
        let t = Plain::start(TRUSTED, iva(), &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let passing = t.report(true).await;
        t.approve(&passing).await;
        let failed = t
            .evidence(json!({"check":"report","passed":false}), false, true)
            .await;
        let initial = snap(&t.cfg).await;
        assert_eq!(initial["verified"]["status"], "failed");
        let gate = t.close(&passing, "prior-to-drift").await;
        assert!(matches!(gate, Err(PgError::EvidenceInvalid)));
        let assignment = if column == "output_digest" {
            "output_digest=NULL"
        } else {
            "execution_result_digest=repeat('0',64)"
        };
        assert_eq!(t.db.execute(&format!("UPDATE awr_team.evidence SET {assignment} WHERE id=$1 AND payload_json->>'passed'='false'"),&[&failed]).await.unwrap(),1);
        let still_bound:bool=t.db.query_one("SELECT a.content=$1 AND a.sha256=$2 AND a.state='finalized' AND e.payload_json->>'passed'='false' AND e.status='active' FROM awr_team.evidence e JOIN awr_team.artifacts a ON e.artifact_id=a.id WHERE e.id=$3",&[&TEXT,&sha(TEXT),&failed]).await.unwrap().get(0);
        assert!(still_bound);
        let p = snap(&t.cfg).await;
        let end = t.close(&passing, "without-rerun").await;
        let n = receipts(&t.db).await;
        eprintln!(
            "R14 NEG_ATTACH changed={assignment} active_red=true exact_bytes=true before=failed/{} after={} complete={} receipts={n}",
            status(&gate),
            view(&p),
            status(&end)
        );
        if p["verified"]["status"] != "failed" || end.is_ok() || n != 0 {
            gaps.push(column);
        }
    }
    assert!(
        gaps.is_empty(),
        "unrecovered negative disappeared at {gaps:?}"
    );
}
#[tokio::test]
async fn multiple_required_recovery_and_ties() {
    let t = Plain::start(HUMAN, vec![CompletionStage::Verified], &["tax", "fees"]).await;
    t.legacy(true).await;
    for name in ["fees", "tax"] {
        t.evidence(
            json!({"passed":true,"check":name,"output_digest":sha(TEXT)}),
            false,
            true,
        )
        .await;
    }
    assert_eq!(snap(&t.cfg).await["goal_closable"], true);
    t.evidence(json!({"passed":false}), false, true).await;
    let mut states = vec![];
    for name in ["misc", "tax", "fees"] {
        t.evidence(
            json!({"passed":true,"check":name,"output_digest":sha(TEXT)}),
            false,
            true,
        )
        .await;
        states.push(snap(&t.cfg).await["verified"]["status"].clone());
    }
    assert_eq!(
        states,
        json!(["failed", "failed", "satisfied"])
            .as_array()
            .unwrap()
            .clone()
    );
    let id1 = t
        .evidence(json!({"passed":false,"check":"tax"}), false, true)
        .await;
    let id2 = t
        .evidence(
            json!({"passed":true,"check":"tax","output_digest":sha(TEXT)}),
            false,
            true,
        )
        .await;
    assert_eq!(t.db.execute("UPDATE awr_team.evidence SET created_at=(SELECT created_at FROM awr_team.evidence WHERE id=$1) WHERE id=$2",&[&id1,&id2]).await.unwrap(),1);
    let a = snap(&t.cfg).await;
    let b = snap(&t.cfg).await;
    eprintln!(
        "R14 MULTI unnamed_then_misc_tax_fees={states:?} equal_microseconds pass_id_later={} verified={} stable={}",
        id2 > id1,
        a["verified"]["status"],
        a == b
    );
    assert_eq!(a, b);
    assert_eq!(a["goal_closable"], id2 > id1);
}
#[tokio::test]
async fn valid_later_failure_after_backdated_pass() {
    let s = delivered().await;
    let f = &s.f;
    additional(f, "failed-a", json!({"passed":false,"check":"report"})).await;
    f.check("pass-b", Check::Passed).await;
    f.check("pass-c", Check::Passed).await;
    one(&f.admin,"UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at-interval '2 hours',receipt_json=jsonb_set(receipt_json,'{recorded_at_unix_ms}',to_jsonb('  14  '::text)) WHERE event_id='pass-c'").await;
    let before = snap(&f.config).await;
    assert_eq!(before["goal_closable"], true);
    f.check("fresh-red", Check::Failed).await;
    f.check("fresh-running", Check::Running).await;
    let failed = snap(&f.config).await;
    let a = s.try_finalize("after-new-red").await;
    assert_eq!(receipts(&f.admin).await, 0);
    f.check("pass-d", Check::Passed).await;
    let ok = s.try_finalize("after-rerun").await;
    eprintln!(
        "R14 CLOCK recovered={} new_failure_then_running={} finalize={} fresh_pass={} receipts={}",
        before["goal_closable"],
        failed["verified"]["status"],
        status(&a),
        status(&ok),
        receipts(&f.admin).await
    );
    assert!(failed["verified"]["status"] == "failed" && a.is_err() && ok.is_ok());
}
#[tokio::test]
async fn unrepresentable_clock_inside_superseded_envelope() {
    let s = delivered().await;
    let f = &s.f;
    let id = f.check("old-numeric", Check::Passed).await;
    f.check("valid-current", Check::Passed).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,provenance,recorded_at_unix_ms}','1e400'::jsonb) WHERE id=$1 AND envelope_json#>>'{record,kind}'='verification'",&[&id]).await.unwrap(),1);
    let cfg = f.config.clone();
    let projection = tokio::spawn(async move {
        DeliveryReleaseStore::from_config(cfg)
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
    })
    .await;
    let prep = prepare(&f.reads, SUPERVISOR, "a").await;
    let cmd = command(
        &prep,
        "clock-in-envelope",
        "delivery.finalize",
        json!({"session_id":"session-supervisor","expected_session_version":"1","context_complete":true,"evidence_id":f.request.evidence_id}),
    );
    let api = WorkstreamReadStore::from_config(f.config.clone());
    let finalize = tokio::spawn(async move {
        api.commands()
            .execute(TENANT, PROJECT, SUPERVISOR, cmd)
            .await
    })
    .await;
    eprintln!(
        "R14 CLOCK_ENV superseded=1e400 current=valid projection_panicked={} finalize_panicked={} receipts={}",
        projection.as_ref().is_err_and(|e| e.is_panic()),
        finalize.as_ref().is_err_and(|e| e.is_panic()),
        receipts(&f.admin).await
    );
    assert!(matches!(projection, Ok(Ok(_))) && matches!(finalize, Ok(Ok(_))));
}
#[tokio::test]
async fn newest_pass_missing_its_result_proof() {
    let s = delivered().await;
    let f = &s.f;
    f.check("connector-failed", Check::Failed).await;
    let id = f.check("connector-recovery", Check::Passed).await;
    assert_eq!(snap(&f.config).await["goal_closable"], true);
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=envelope_json#-'{record,data,result_artifact}' WHERE id=$1",&[&id]).await.unwrap(),1);
    let p = snap(&f.config).await;
    let res = s.try_finalize("bad-passing-record").await;
    eprintln!(
        "R14 CHECK missing_result verified={} finalize={} receipts={}",
        p["verified"]["status"],
        status(&res),
        receipts(&f.admin).await
    );
    assert!(p["verified"]["status"] == "failed" && res.is_err());
}
#[tokio::test]
async fn current_failure_still_blocks_after_target_drift() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("checks-ok", Check::Passed).await;
    let current=additional(f,"first-err",json!({"passed":false,"check":"report","output_digest":f.selection.candidate.manifest.entries[0].sha256})).await;
    assert!(try_prepare(f, "before").await.is_err());
    assert_eq!(f.admin.execute("UPDATE awr_team.evidence SET payload_json=jsonb_set(payload_json,'{target_reference}',to_jsonb('obsolete'::text)) WHERE id=$1",&[&current]).await.unwrap(),1);
    let still_red = snap(&f.config).await;
    let blocked = try_prepare(f, "drift").await;
    f.check("repeated-green", Check::Passed).await;
    let valid = try_prepare(f, "actual-pass").await;
    eprintln!(
        "R14 REBIND failed_row_target_drift={} prepare={} after_fresh_check={}",
        still_red["verified"]["status"],
        status(&blocked),
        status(&valid)
    );
    assert!(still_red["verified"]["status"] == "failed" && blocked.is_err() && valid.is_ok());
}
fn shipping(manual: bool) -> RecordReleaseRequest {
    RecordReleaseRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        completion_receipt_id: None,
        target_environment: "accounting".into(),
        recipient: Some("accountant".into()),
        release_version: "close-14".into(),
        artifact_digest: sha(TEXT),
        delivery_receipt_ref: "fixture://closing/14".into(),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: if manual {
            ReleaseTrustLevel::OperatorRecorded
        } else {
            ReleaseTrustLevel::AdapterObservation
        },
        automatically_verified: !manual,
        recorded_by_actor_id: "agent".into(),
        reason: None,
    }
}
#[tokio::test]
async fn effective_release_flag_is_authoritative() {
    let t = Plain::start(
        HUMAN,
        vec![CompletionStage::ReleasedOrDelivered],
        &["report"],
    )
    .await;
    let store = DeliveryReleaseStore::from_config(t.cfg.clone());
    let rec = store.record_release(&shipping(false)).await.unwrap();
    assert_eq!(snap(&t.cfg).await["goal_closable"], true);
    one(&t.db,"UPDATE awr_team.delivery_releases SET is_current_effective=false WHERE work_id='a' AND is_current_effective").await;
    let history = store
        .list_releases(TENANT, PROJECT, "a", None)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert!(!history[0].is_current_effective);
    let p = snap(&t.cfg).await;
    let r = &p["released_or_delivered"];
    eprintln!(
        "R14 RELEASE effective_rows=0 history=1 returned_inactive_id={} status={} closable={}",
        r["current_effective_release_id"] == rec.release_id,
        r["status"],
        p["goal_closable"]
    );
    assert!(r["current_effective_release_id"].is_null() && p["goal_closable"] == false);
}
#[tokio::test]
async fn manual_opt_out_and_reinstatement() {
    let mut t = Plain::start(
        HUMAN,
        vec![CompletionStage::ReleasedOrDelivered],
        &["report"],
    )
    .await;
    let store = DeliveryReleaseStore::from_config(t.cfg.clone());
    let req = shipping(true);
    assert!(store.record_release(&req).await.is_err());
    t.contract.manual_attestation_policy = Some(ManualAttestationPolicy {
        allow_operator_recorded_release: true,
        ..Default::default()
    });
    t.update().await;
    store.record_release(&req).await.unwrap();
    let enabled = snap(&t.cfg).await;
    t.contract
        .manual_attestation_policy
        .as_mut()
        .unwrap()
        .allow_operator_recorded_release = false;
    t.update().await;
    let disabled = snap(&t.cfg).await;
    t.contract
        .manual_attestation_policy
        .as_mut()
        .unwrap()
        .allow_operator_recorded_release = true;
    t.update().await;
    let returned = snap(&t.cfg).await;
    eprintln!(
        "R14 MANUAL true_false_true={}/{}/{} same_history={}",
        enabled["goal_closable"],
        disabled["goal_closable"],
        returned["goal_closable"],
        enabled["released_or_delivered"]["history"] == returned["released_or_delivered"]["history"]
    );
    assert!(
        enabled["goal_closable"] == true
            && disabled["goal_closable"] == false
            && returned["goal_closable"] == true
    );
}

#[tokio::test]
async fn agent_round_and_evidence_both_without_execution() {
    let mut s = SourceFixture::new(false).await;
    let f = &mut s.f;
    f.check("current-green", Check::Passed).await;
    let ev=act(&f.reads,A,"session-a","aux-no-run","evidence.submit",json!({
        "artifact_text":integration_fixture::CONTENT, "input_digest":INPUT, "dirty_tree":false,
        "payload":{"passed":true,"check":"report","output_digest":f.selection.candidate.manifest.entries[0].sha256,"delivery_candidate_digest":f.request.candidate_digest}
    })).await.unwrap();
    let id = ev["evidence_id"].as_str().unwrap().to_owned();
    let open = act(
        &f.reads,
        A,
        "session-a",
        "review-no-exec",
        "review.open",
        json!({"evidence_id":id}),
    )
    .await;
    let Ok(r) = &open else {
        eprintln!("R14 BOTH_NULL refused at open={}", status(&open));
        return;
    };
    let round = r["round_id"].as_str().unwrap();
    let no_execution:bool=f.admin.query_one("SELECT r.execution_id IS NULL AND e.execution_id IS NULL FROM awr_team.review_rounds r JOIN awr_team.evidence e ON e.id=r.evidence_id WHERE r.id=$1",&[&round]).await.unwrap().get(0);
    assert!(no_execution);
    let vote=act(&f.reads,integration_fixture::REVIEWER,"session-reviewer","decide-no-exec","review.decide",json!({"round_id":round,"decision":"approve","reason":"Compared package contents against the supplied invoice."})).await;
    let p = snap(&f.config).await;
    let votes:i64=f.admin.query_one("SELECT count(*) FROM awr_team.review_decisions WHERE review_round_id=$1 AND decision='approve'",&[&round]).await.unwrap().get(0);
    let mut prepared = String::from("not-voted");
    if let Ok(d) = &vote {
        f.request.review_decision_id = d["decision_id"].as_str().unwrap().into();
        f.request.review_round_id = round.into();
        f.request.evidence_id = id;
        prepared = status(&try_prepare(f, "no-exec-prepare").await);
    }
    eprintln!(
        "R14 BOTH_NULL command_only=true selected_agent=true round_exec=NULL evidence_exec=NULL open={} vote={} votes={votes} approval={} prepare={prepared}",
        status(&open),
        status(&vote),
        p["approved"]["status"]
    );
    assert!(vote.is_err() && votes == 0);
}
#[tokio::test]
async fn malformed_latest_negative_does_not_revive_pass() {
    let s = delivered().await;
    let f = &s.f;
    let fail = f.check("latest-red", Check::Failed).await;
    let before = snap(&f.config).await;
    let denied = s.try_finalize("before-red-drift").await;
    assert_eq!(before["verified"]["status"], "failed");
    assert!(denied.is_err());
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,run_id}',to_jsonb(''::text),false) WHERE id=$1 AND envelope_json#>>'{record,data,outcome}'='failed'",&[&fail]).await.unwrap(),1);
    let still_red:bool=f.admin.query_one("SELECT f.envelope_json#>>'{record,data,outcome}'='failed' AND f.envelope_json#>>'{record,data,check}'='report' FROM awr_team.delivery_fact_heads h JOIN awr_team.delivery_facts f ON f.id=h.fact_id WHERE f.id=$1",&[&fail]).await.unwrap().get(0);
    assert!(still_red);
    let after = snap(&f.config).await;
    let finish = s.try_finalize("after-red-drift").await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 NEG_HEAD run_id=empty head_still_failed=true before=failed/{} after={} finalize={} receipts={n}",
        status(&denied),
        view(&after),
        status(&finish)
    );
    assert!(after["goal_closable"] == false && finish.is_err() && n == 0);
}
#[tokio::test]
async fn empty_active_snapshot_governance() {
    let t = Plain::start(TRUSTED, iva(), &["report"]).await;
    t.legacy(true).await;
    t.execution("main").await;
    let id = t.report(true).await;
    t.approve(&id).await;
    one(
        &t.db,
        "UPDATE awr_team.review_rounds SET governance_binding=repeat('e',64) WHERE work_id='a'",
    )
    .await;
    one(&t.db,"UPDATE awr_team.projects SET active_snapshot_id=NULL WHERE tenant_id='reader-tenant' AND active_snapshot_id IS NOT NULL").await;
    let p = snap(&t.cfg).await;
    let r = t.close(&id, "missing-snapshot").await;
    eprintln!(
        "R14 GOV active_snapshot=NULL historical_binding=present {} complete={}",
        view(&p),
        status(&r)
    );
    assert!(p["approved"]["status"] == "invalidated" && r.is_err());
}
#[tokio::test]
async fn missing_active_contract_must_not_admit_negative() {
    let t = Plain::start(TRUSTED, iva(), &["report"]).await;
    t.legacy(true).await;
    t.execution("main").await;
    let valid = t.report(true).await;
    t.approve(&valid).await;
    let id = t.report(false).await;
    assert!(matches!(t.open(&id).await, Err(PgError::EvidenceInvalid)));
    let prior: String =
        t.db.query_one(
            "SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    one(&t.db,"UPDATE awr_team.projects SET active_snapshot_id=NULL WHERE tenant_id='reader-tenant' AND active_snapshot_id IS NOT NULL").await;
    let r = t.open(&id).await;
    let states:Value=t.db.query_one("SELECT json_agg(state ORDER BY round_index) FROM awr_team.review_rounds WHERE work_id='a'",&[]).await.unwrap().get(0);
    assert_eq!(
        t.db.execute(
            "UPDATE awr_team.projects SET active_snapshot_id=$1 WHERE tenant_id=$2 AND id=$3",
            &[&prior, &TENANT, &PROJECT]
        )
        .await
        .unwrap(),
        1
    );
    let vote = if let Ok(rid) = &r {
        status(&t.vote(rid).await)
    } else {
        "n/a".into()
    };
    eprintln!(
        "R14 NO_CONTRACT failed_live_open=EvidenceInvalid active_snapshot=NULL negative_open={} round_states={states} vote_after_restore={vote}",
        status(&r)
    );
    assert!(r.is_err() && states == json!(["approved"]));
}
#[tokio::test]
async fn receipt_clock_reversal_keeps_latest_version() {
    let s = delivered().await;
    let f = &s.f;
    enable_reconciliation(f).await;
    record_inspection(f, "first-verification", true)
        .await
        .unwrap();
    assert_eq!(snap(&f.config).await["goal_closable"], true);
    one(&f.admin,"UPDATE awr_team.execution_receipts SET created_at=clock_timestamp()+interval '1 hour' WHERE receipt_kind='reconcile'").await;
    let b = record_inspection(f, "second-verification", true).await;
    let versions:Value=f.admin.query_one("SELECT json_agg(payload_json->>'execution_version' ORDER BY created_at DESC,id DESC) FROM awr_team.execution_receipts WHERE receipt_kind='reconcile'",&[]).await.unwrap().get(0);
    let p = snap(&f.config).await;
    let finish = s.try_finalize("skewed-finish").await;
    eprintln!(
        "R14 RECEIPT_TIME second={} reconcile_versions_timestamp_desc={versions} approval={} finalize={} receipts={}",
        status(&b),
        p["approved"]["status"],
        status(&finish),
        receipts(&f.admin).await
    );
    assert!(b.is_err() || (finish.is_ok() && p["goal_closable"] == true));
}
#[tokio::test]
async fn intermediate_receipt_digest_must_hold() {
    let s = delivered().await;
    let f = &s.f;
    enable_reconciliation(f).await;
    for k in ["alpha", "beta", "gamma"] {
        record_inspection(f, k, true).await.unwrap();
    }
    assert_eq!(snap(&f.config).await["goal_closable"], true);
    one(&f.admin,"UPDATE awr_team.execution_receipts SET digest=repeat('b',64) WHERE id=(SELECT id FROM awr_team.execution_receipts WHERE receipt_kind='reconcile' ORDER BY created_at DESC,id DESC OFFSET 1 LIMIT 1)").await;
    let p = snap(&f.config).await;
    let finish = s.try_finalize("bad-link").await;
    eprintln!(
        "R14 MID_CHAIN broken_middle_digest=true approval={} finalize={} receipts={}",
        p["approved"]["status"],
        status(&finish),
        receipts(&f.admin).await
    );
    assert!(finish.is_err() && p["approved"]["status"] == "invalidated");
}

// A normal cross-task transition. No SQL writes after setting up the fixture.
// c changes its own paths. Work a keeps exactly its contract and selection.
// Check the acceptance result both before and after c changes.
async fn unrelated_transition(kind: &str, sim: bool, work: bool) {
    let s = SourceFixture::new(sim).await;
    let f = &s.f;
    f.integrate().await;
    let baseline = snap(&f.config).await;
    assert_eq!(baseline["verified"]["status"], "satisfied");
    match kind {
        "adapter" => {
            f.check("red-again", Check::Failed).await;
        }
        "evidence" => {
            additional(f, "failed-report", json!({"check":"report","passed":false})).await;
        }
        "pending" => {
            f.check("still-running", Check::Running).await;
        }
        "green" => {}
        _ => unreachable!(),
    }
    let prior = snap(&f.config).await;
    let denied = if kind == "green" {
        "control".into()
    } else {
        let a = if work {
            try_close(f, "prior-work").await
        } else {
            s.try_finalize("prior-final").await
        };
        assert!(matches!(a, Err(PgError::EvidenceInvalid)), "{}", status(&a));
        status(&a)
    };
    let count = receipts(&f.admin).await;
    assert_eq!(count, 0);
    s.publish_successor(Some("c")).await;
    let p = snap(&f.config).await;
    let unchanged:bool=f.admin.query_one("SELECT c.contract_hash=$1 AND s.binding_digest=$2 AND s.selection_version=1 AND s.source_snapshot_id<>p.active_snapshot_id FROM awr_team.projects p JOIN awr_team.delivery_selections s ON s.tenant_id=p.tenant_id AND s.project_id=p.id JOIN awr_team.work_contracts c ON c.tenant_id=p.tenant_id AND c.project_id=p.id AND c.work_id=s.work_id AND c.snapshot_id=p.active_snapshot_id WHERE s.work_id='a' AND s.scope_id='main'",&[&f.set.contract_hash,&f.request.candidate_digest]).await.unwrap().get(0);
    assert!(unchanged);
    let after = if work {
        try_close(f, "after-work").await
    } else {
        s.try_finalize("after-final").await
    };
    let n = receipts(&f.admin).await;
    let final_view = snap(&f.config).await;
    let durable:bool=f.admin.query_one("SELECT w.state='completed' AND EXISTS (SELECT 1 FROM awr_team.completion_receipts c WHERE c.id=w.selected_completion_id AND c.work_id=w.work_id) FROM awr_team.work_runtime w WHERE w.work_id='a' AND w.scope_id='main'",&[]).await.unwrap().get(0);
    eprintln!(
        "R14 UNRELATED input={kind} simulated={sim} route={} same_contract_selection=true no_retest=true before={}/{} after_change={}/{} receipts={count}->{n} completed_with_selected_receipt={durable} post_verified={} post_closable={}",
        if work {
            "work.complete"
        } else {
            "delivery.finalize"
        },
        prior["verified"]["status"],
        denied,
        p["verified"]["status"],
        status(&after),
        final_view["verified"]["status"],
        final_view["goal_closable"]
    );
    assert_eq!(
        after.is_ok(),
        kind == "green",
        "an unrelated source activation must not change the latest check's verdict"
    );
    assert_eq!(n, i64::from(kind == "green"));
    assert_eq!(durable, kind == "green");
}
#[tokio::test]
async fn unrelated_change_after_connector_failure() {
    unrelated_transition("adapter", false, false).await
}
#[tokio::test]
async fn unrelated_change_after_negative_report() {
    unrelated_transition("evidence", false, true).await
}
#[tokio::test]
async fn unrelated_change_during_rerun() {
    unrelated_transition("pending", false, false).await
}
#[tokio::test]
async fn unrelated_change_after_simulated_failure() {
    unrelated_transition("adapter", true, false).await
}
#[tokio::test]
async fn unrelated_change_after_green() {
    unrelated_transition("green", false, false).await
}

// Confirmation-time and recovery-time checks should agree about the original
// inspection, even where a syntactically valid observation is still attached.
#[tokio::test]
async fn confirmation_cannot_predate_dispatch() {
    let s = delivered().await;
    let f = &s.f;
    one(&f.admin,"UPDATE awr_team.delivery_inbox i SET recorded_at=d.dispatched_at-interval '1 second' FROM awr_team.delivery_facts b JOIN awr_team.delivery_integration_intents d ON b.id=d.confirmation_fact_id WHERE b.inbox_id=i.id AND d.state='confirmed' AND i.recorded_at>=d.dispatched_at").await;
    let p = snap(&f.config).await;
    let r = s.try_finalize("early-observation").await;
    let count = receipts(&f.admin).await;
    eprintln!(
        "R14 PRE_DISPATCH linked_inbox=dispatch-1s {} finalize={} receipts={count}",
        view(&p),
        status(&r)
    );
    assert!(r.is_err() && count == 0 && p["merged"]["status"] != "satisfied");
}

#[tokio::test]
async fn changed_intent_epoch_is_not_current() {
    let s = delivered().await;
    let f = &s.f;
    one(&f.admin,"UPDATE awr_team.delivery_integration_intents d SET request_json=jsonb_set(request_json,'{prepare,read_set,coordinator_epoch}',to_jsonb('previous'::text),false) FROM awr_team.projects p WHERE p.id=d.project_id AND d.state='confirmed' AND d.confirmation_current AND d.request_json#>>'{prepare,read_set,coordinator_epoch}'=p.coordinator_epoch AND p.coordinator_epoch<>''").await;
    let p = snap(&f.config).await;
    let r = s.try_finalize("old-intent-epoch").await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 INTENT_EPOCH intent=previous project=unchanged {} finalize={} receipts={n}",
        view(&p),
        status(&r)
    );
    assert!(r.is_err() && n == 0 && p["merged"]["status"] != "satisfied");
}

#[tokio::test]
async fn unknown_protocol_cannot_recover_failed_check() {
    let s = delivered().await;
    let f = &s.f;
    f.check("failed-first", Check::Failed).await;
    let blocked = s.try_finalize("fail-first").await;
    assert!(matches!(blocked, Err(PgError::EvidenceInvalid)));
    let key = f.check("newer-pass", Check::Passed).await;
    assert_eq!(snap(&f.config).await["goal_closable"], true);
    let body:Value=f.admin.query_one("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{protocol_version}','77'::jsonb,false) WHERE id=$1 AND envelope_json#>>'{record,data,outcome}'='passed' RETURNING envelope_json",&[&key]).await.unwrap().get(0);
    assert!(
        serde_json::from_value::<DeliveryEnvelope>(body)
            .unwrap()
            .validate()
            .is_err()
    );
    let p = snap(&f.config).await;
    let r = s.try_finalize("old-protocol").await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 PASS_PROTOCOL failed_then_pass=true version=77 envelope_invalid=true {} finalize={} receipts={n}",
        view(&p),
        status(&r)
    );
    assert!(r.is_err() && n == 0 && p["goal_closable"] == false);
}

#[tokio::test]
async fn unsettled_middle_link_cannot_confirm_completion() {
    let s = delivered().await;
    let f = &s.f;
    enable_reconciliation(f).await;
    let first = record_inspection(f, "review1", true).await.unwrap();
    let id = first["receipt_id"].as_str().unwrap();
    record_inspection(f, "review2", true).await.unwrap();
    assert_eq!(snap(&f.config).await["goal_closable"], true);
    let mut data:Value=f.admin.query_one("SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1 AND receipt_kind='reconcile'",&[&id]).await.unwrap().get(0);
    assert_eq!(data["executor_stopped"], true);
    assert_eq!(data["effects_settled"], true);
    data["executor_stopped"] = json!(false);
    let digest = awr_team::request_hash(&data).unwrap();
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.execution_receipts SET payload_json=$2,digest=$3 WHERE id=$1",
                &[&id, &data, &digest]
            )
            .await
            .unwrap(),
        1
    );
    let p = snap(&f.config).await;
    let r = s.try_finalize("middle-contradiction").await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 MID_STOP middle_hash_valid=true executor_stopped=false effects_settled=true {} finalize={} receipts={n}",
        view(&p),
        status(&r)
    );
    assert!(r.is_err() && n == 0 && p["approved"]["status"] != "satisfied");
}

#[tokio::test]
async fn recovery_after_new_pass_before_unrelated_change() {
    let s = delivered().await;
    let f = &s.f;
    f.check("red", Check::Failed).await;
    let blocked = try_close(f, "red-before-change").await;
    assert!(matches!(blocked, Err(PgError::EvidenceInvalid)));
    f.check("rerun", Check::Passed).await;
    assert_eq!(snap(&f.config).await["goal_closable"], true);
    s.publish_successor(Some("c")).await;
    let r = try_close(f, "real-retest-before-change").await;
    let p = snap(&f.config).await;
    let n = receipts(&f.admin).await;
    eprintln!(
        "R14 REPAIR old_fail={} fresh_pass=true unrelated_change=true complete={} receipts={n} {}",
        status(&blocked),
        status(&r),
        view(&p)
    );
    assert!(r.is_ok() && n == 1 && p["goal_closable"] == true);
}

#[tokio::test]
async fn declared_candidate_without_selection_open_parity() {
    for policy in [TRUSTED, HUMAN] {
        let t = Plain::start(policy, iva(), &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let id=t.evidence(json!({"delivery_candidate_digest":"e".repeat(64),"output_digest":sha(TEXT),"check":"report","passed":true}),true,true).await;
        let l = t.open(&id).await;
        t.legacy(false).await;
        let w = act(
            &t.api,
            A,
            "session-a",
            "missing-selection",
            "review.open",
            json!({"evidence_id":id}),
        )
        .await;
        let count: i64 =
            t.db.query_one(
                "SELECT count(*) FROM awr_team.review_rounds WHERE work_id='a'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        eprintln!(
            "R14 ADMISSION policy={policy} no_selection explicit_candidate=true legacy={} command={} rounds={count}",
            status(&l),
            status(&w)
        );
        assert!(l.is_err() && w.is_err() && count == 0);
    }
}

#[tokio::test]
async fn equal_timestamp_same_check_both_id_orders() {
    for later_pass in [false, true] {
        let t = Plain::start(HUMAN, vec![CompletionStage::Verified], &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let ids = [t.report(false).await, t.report(true).await];
        let (pass_id, fail_id) = if later_pass {
            ("z-check", "a-check")
        } else {
            ("a-check", "z-check")
        };
        for (id, ordered) in ids.iter().zip([fail_id, pass_id]) {
            assert_eq!(t.db.execute("UPDATE awr_team.evidence SET id=$1,created_at='2026-10-11 12:00:00+00' WHERE id=$2",&[&ordered,id]).await.unwrap(),1);
        }
        let p = snap(&t.cfg).await;
        assert_eq!(p, snap(&t.cfg).await);
        eprintln!(
            "R14 TIE pass_id={pass_id} fail_id={fail_id} same_clock=true verified={} stable=true",
            p["verified"]["status"]
        );
        assert_eq!(p["goal_closable"], later_pass);
    }
}

// A responsible person remains one of the active author bindings. Adding a
// conflicting second binding must not turn the same person into an independent reviewer.
#[tokio::test]
async fn ambiguous_author_cannot_restore_reviewer_independence() {
    let mut mismatches = Vec::new();
    for legacy in [true, false] {
        let t = Plain::start(TRUSTED, iva(), &["report"]).await;
        t.legacy(true).await;
        t.execution("main").await;
        let id = t.report(true).await;
        t.db.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES('reader-tenant','report-writer','agent','Report writer','active');
            INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES ('reader-tenant','reader-project','editor','Editor','active'),('reader-tenant','reader-project','reviewer','Reviewer','active') ON CONFLICT DO NOTHING;
            INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,agent_id,person_id,status) VALUES ('reader-tenant','reader-project','first','report-writer','editor','active')").await.unwrap();
        let r = t
            .review
            .open_review(TENANT, PROJECT, "report-writer", "a", &id)
            .await
            .unwrap();
        t.vote(&r.id).await.unwrap();
        assert_eq!(snap(&t.cfg).await["goal_closable"], true);
        t.db.batch_execute("UPDATE awr_team.person_agent_bindings SET status='disabled' WHERE id='first';
            INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,agent_id,person_id,status) VALUES ('reader-tenant','reader-project','second','report-writer','reviewer','active')").await.unwrap();
        let rejected = snap(&t.cfg).await;
        assert_eq!(rejected["approved"]["status"], "invalidated");
        t.legacy(legacy).await;
        let before = if legacy {
            t.close(&id, "one-binding").await
        } else {
            t.command_close(&id, "one-binding").await.map(drop)
        };
        assert!(before.is_err() && receipts(&t.db).await == 0);
        one(
            &t.db,
            "UPDATE awr_team.person_agent_bindings SET status='active' WHERE id='first'",
        )
        .await;
        let state:Value=t.db.query_one("SELECT json_agg(person_id ORDER BY person_id) FROM awr_team.person_agent_bindings WHERE agent_id='report-writer' AND status='active'",&[]).await.unwrap().get(0);
        assert_eq!(state, json!(["editor", "reviewer"]));
        let after = snap(&t.cfg).await;
        let finish = if legacy {
            t.close(&id, "two-bindings").await
        } else {
            t.command_close(&id, "two-bindings").await.map(drop)
        };
        let n = receipts(&t.db).await;
        eprintln!(
            "R14 PERSON legacy={legacy} only_reviewer={} approved={} plus_other={state} approved={} closable={} complete={} receipts={n}",
            status(&before),
            rejected["approved"]["status"],
            after["approved"]["status"],
            after["goal_closable"],
            status(&finish)
        );
        if finish.is_ok() || n != 0 || after["goal_closable"] != false {
            mismatches.push(legacy);
        }
    }
    assert!(
        mismatches.is_empty(),
        "ambiguous author revived approval on legacy={mismatches:?}"
    );
}

#[tokio::test]
async fn ambiguous_author_does_not_receive_fresh_independent_vote() {
    let t = Plain::start(TRUSTED, iva(), &["report"]).await;
    t.legacy(true).await;
    t.execution("main").await;
    let id = t.report(true).await;
    t.db.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES('reader-tenant','report-writer','agent','Report writer','active');
        INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES ('reader-tenant','reader-project','editor','Editor','active'),('reader-tenant','reader-project','reviewer','Reviewer','active') ON CONFLICT DO NOTHING;
        INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,agent_id,person_id,status) VALUES ('reader-tenant','reader-project','writer-primary','report-writer','reviewer','active')").await.unwrap();
    let r = t
        .review
        .open_review(TENANT, PROJECT, "report-writer", "a", &id)
        .await
        .unwrap();
    let single = t.vote(&r.id).await;
    assert!(matches!(single, Err(PgError::AuthorCannotReview)));
    one(&t.db,"INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,agent_id,person_id,status) VALUES ('reader-tenant','reader-project','writer-secondary','report-writer','editor','active')").await;
    let double = t.vote(&r.id).await;
    let kind: Option<String> =
        t.db.query_opt(
            "SELECT independence_kind FROM awr_team.review_decisions WHERE review_round_id=$1",
            &[&r.id],
        )
        .await
        .unwrap()
        .map(|row| row.get(0));
    let finish = t.close(&id, "fresh-conflict").await;
    let n = receipts(&t.db).await;
    eprintln!(
        "R14 PERSON_VOTE reviewer_binding_only={} reviewer_still_active=true plus_editor={} independence={kind:?} complete={} receipts={n}",
        status(&single),
        status(&double),
        status(&finish)
    );
    assert!(double.is_err() && kind.is_none() && finish.is_err() && n == 0);
}

// Live human-reviewed selection for the integration admission counterpart of the
// missing-author-person tests. The connector, review and check use the public APIs.
async fn human_delivery() -> Fixture {
    use awr_team::delivery::{ArtifactEntry, ArtifactManifest, FactSource, IntegrationOperation};
    use integration_fixture::{REVIEWER, WORKER};
    let t = Plain::start(TRUSTED, iva(), &["report"]).await;
    let initial = prepare(&t.api, A, "a").await;
    let stream = initial["workstream_id"].as_str().unwrap();
    t.db.batch_execute(
        "INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
        ('reader-tenant','supervisor','human','Coordinator','active'),
        ('reader-tenant','report-writer','agent','Report writer','active');
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role,business_roles)
        VALUES ('reader-tenant','reader-project','supervisor','maintainer','[\"deliverer\"]')",
    )
    .await
    .unwrap();
    for (actor, key, client, session) in [
        (
            "supervisor",
            SUPERVISOR,
            "cli-supervisor",
            "session-supervisor",
        ),
        ("engine", WORKER, "cli-worker", "session-engine"),
        ("reviewer", REVIEWER, "cli-reviewer", "session-reviewer"),
    ] {
        let name = key.split('.').nth(1).unwrap();
        t.db.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) VALUES($1,$2,$3,$4,$5)",&[&TENANT,&name,&actor,&client,&workstream_credential_hash(key).unwrap()]).await.unwrap();
        t.db.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_manage) VALUES($1,$2,$3,$4,$5,1,true,true,$6)",&[&TENANT,&PROJECT,&actor,&client,&stream,&(actor=="engine")]).await.unwrap();
        t.db.execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version) VALUES($1,$2,$3,'main','a',$4,$5,$3,'active',$6,1)",&[&TENANT,&PROJECT,&session,&actor,&client,&stream]).await.unwrap();
    }
    let claim=act(&t.api,A,"session-a","claim-ledger","task.claim_available",json!({"ttl_seconds":1200,"expected_work_version":initial["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"expected_responsibility_version":initial["data"]["responsibility"]["version"]})).await.unwrap();
    let store = DeliverySyncStore::from_config(t.cfg.clone());
    let set = integration_fixture::set(&prepare(&t.api, A, "a").await);
    let resource = "fixture://accounting-record";
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "invoice".into(),
            sha256: sha(TEXT),
            byte_length: TEXT.len().to_string(),
            locator: "git-path:src/invoice.txt".into(),
        }],
    };
    let selection=SelectDeliveryCandidate{request_id:"invoice-revision".into(),session_id:"session-a".into(),read_set:set.clone(),
        expected_selected_digest:None,claim_id:claim["claim_id"].as_str().unwrap().into(),lease_version:claim["lease_version"].as_str().unwrap().into(),fence:claim["fence"].as_str().unwrap().into(),
        candidate:serde_json::from_value(json!({"binding":{"tenant_id":TENANT,"project_id":PROJECT,"work_id":"a","scope_id":"main","workstream_id":stream,"candidate_id":"invoice","candidate_version":"1","contract_hash":set.contract_hash,"manifest_digest":manifest.digest().unwrap(),"required_checks":["report"],"source_revision":{"resource":resource,"format":"git_sha256","value":"1".repeat(64)},"target":{"resource":resource,"reference":"main","precondition":{"kind":"missing"}}},"manifest":manifest})).unwrap()};
    store
        .select_candidate(TENANT, PROJECT, A, selection.clone())
        .await
        .unwrap();
    store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                request_id: "connect-ledger".into(),
                read_set: set.clone(),
                expected_connector_version: "0".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "git".into(),
                    resource: resource.into(),
                    principal_actor_id: "engine".into(),
                    principal_client_id: "cli-worker".into(),
                    provider: "reference".into(),
                    fact_source: FactSource::AdapterObservation,
                    enabled: true,
                    source_locator: None,
                },
            },
        )
        .await
        .unwrap();
    t.execution("main").await;
    let candidate_digest = selection.candidate.binding.digest().unwrap();
    let evidence=act(&t.api,WORKER,"session-engine","ledger-bytes","evidence.submit",json!({"dirty_tree":false,"execution_id":"ledger-run","input_digest":INPUT,"artifact_text":std::str::from_utf8(TEXT).unwrap(),"payload":{"passed":true,"check":"report","output_digest":sha(TEXT),"delivery_candidate_digest":candidate_digest}})).await.unwrap();
    let round = act(
        &t.api,
        A,
        "session-a",
        "ledger-round",
        "review.open",
        json!({"evidence_id":evidence["evidence_id"]}),
    )
    .await
    .unwrap();
    let decision=act(&t.api,REVIEWER,"session-reviewer","ledger-accept","review.decide",json!({"round_id":round["round_id"],"decision":"approve","reason":"Amounts match the invoices and calculated tax."})).await.unwrap();
    let request = PrepareDeliveryIntegration {
        request_id: "accounting-prepare".into(),
        read_set: set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest,
        selection_version: "1".into(),
        evidence_id: evidence["evidence_id"].as_str().unwrap().into(),
        review_round_id: round["round_id"].as_str().unwrap().into(),
        review_decision_id: decision["decision_id"].as_str().unwrap().into(),
        operation: IntegrationOperation::FastForward,
    };
    let f = Fixture {
        _guard: t._guard,
        admin: t.db,
        config: t.cfg,
        reads: t.api,
        store,
        set,
        selection,
        request,
        evidence,
    };
    f.check("good-ledger", Check::Passed).await;
    f
}
#[tokio::test]
async fn ambiguous_author_on_human_integration() {
    let f = human_delivery().await;
    assert_eq!(snap(&f.config).await["approved"]["status"], "satisfied");
    one(&f.admin,"UPDATE awr_team.review_rounds SET author_actor_id='report-writer',author_person_id=NULL WHERE work_id='a' AND state='approved'").await;
    one(&f.admin,"INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,agent_id,person_id,status) SELECT tenant_id,project_id,'writer-primary','report-writer',reviewer_person_id,'active' FROM awr_team.review_decisions WHERE decision='approve' AND reviewer_person_id='reviewer'").await;
    let same = try_prepare(&f, "writer-one").await;
    assert!(matches!(same, Err(PgError::ReviewRequired)));
    one(&f.admin,"INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,agent_id,person_id,status) VALUES('reader-tenant','reader-project','writer-second','report-writer','agent','active')").await;
    let p = snap(&f.config).await;
    let changed = try_prepare(&f, "writer-two").await;
    let n: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_integration_intents WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "R14 PERSON_PREPARE only_reviewer={} reviewer_still_active=true plus_other={} approval={} intents={n}",
        status(&same),
        status(&changed),
        p["approved"]["status"]
    );
    assert!(changed.is_err() && n == 0 && p["approved"]["status"] == "invalidated");
}
