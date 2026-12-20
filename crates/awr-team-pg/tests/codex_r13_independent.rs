// Round 13 verification. Install under crates/awr-team-pg/tests for the pg-tests run.
// Only the repository's domain fixtures are shared. Every test starts in a fresh schema.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/delivery_acceptance.rs"]
mod delivery;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/governance.rs"]
mod governance;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use awr_team::{
    CompletionStage as Stage, ManualAttestationPolicy, WorkContract,
    delivery::{
        ArtifactEntry, ArtifactManifest, FactSource, IntegrationOperation, VerificationOutcome as V,
    },
};
use awr_team_pg::*;
use delivery::SourceFixture;
use fixture::*;
use integration_fixture::{Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, Config};

fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn result<T>(v: &PgResult<T>) -> String {
    match v {
        Ok(_) => "accepted".into(),
        Err(e) => format!("{e:?}"),
    }
}
async fn rpc(
    api: &WorkstreamReadStore,
    token: &str,
    session: &str,
    key: &str,
    op: &str,
    mut args: Value,
) -> PgResult<Value> {
    let prep = prepare(api, token, "a").await;
    args["session_id"] = json!(session);
    args["expected_session_version"] = json!("1");
    let r = api
        .commands()
        .execute(TENANT, PROJECT, token, command(&prep, key, op, args))
        .await?;
    Ok(r["receipt"]["data"].clone())
}
async fn facts(cfg: &Config) -> Value {
    let p = DeliveryReleaseStore::from_config(cfg.clone())
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    assert_eq!(p.goal_closable, p.missing_required_stages.is_empty());
    json!(p)
}
fn brief(p: &Value) -> String {
    format!(
        "I={} V={} A={} M={} R={} closable={} missing={} failed={}",
        p["implemented"]["status"],
        p["verified"]["status"],
        p["approved"]["status"],
        p["merged"]["status"],
        p["released_or_delivered"]["status"],
        p["goal_closable"],
        p["missing_required_stages"],
        p["verified"]["failed_checks"]
    )
}
async fn counts(db: &Client) -> Value {
    db.query_one("SELECT json_build_object('votes',(SELECT count(*) FROM awr_team.review_decisions WHERE tenant_id=$1 AND work_id='a'),'intents',(SELECT count(*) FROM awr_team.delivery_integration_intents WHERE tenant_id=$1 AND work_id='a'),'receipts',(SELECT count(*) FROM awr_team.completion_receipts WHERE tenant_id=$1 AND work_id='a'))",&[&TENANT]).await.unwrap().get(0)
}
async fn affected(db: &Client, sql: &str) {
    assert_eq!(db.execute(sql, &[]).await.unwrap(), 1, "{sql}");
}
async fn report(f: &Fixture, key: &str, mut body: Value) -> String {
    body["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    rpc(
        &f.reads,
        A,
        "session-a",
        key,
        "evidence.submit",
        json!({"dirty_tree":false,"input_digest":INPUT,"payload":body}),
    )
    .await
    .unwrap()["evidence_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
async fn admit(f: &Fixture, key: &str) -> PgResult<Value> {
    let mut req = f.request.clone();
    req.request_id = key.into();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
        .await
}
async fn close_ws(f: &Fixture, key: &str) -> PgResult<Value> {
    rpc(
        &f.reads,
        SUPERVISOR,
        "session-supervisor",
        key,
        "work.complete",
        json!({"evidence_id":f.request.evidence_id,"context_complete":true}),
    )
    .await
}
async fn integrated(sim: bool) -> SourceFixture {
    let s = SourceFixture::new(sim).await;
    s.f.integrate().await;
    let p = facts(&s.f.config).await;
    assert_eq!(p["goal_closable"], !sim);
    assert_eq!(
        p["approved"]["status"],
        if sim { "simulated_only" } else { "satisfied" }
    );
    assert_eq!(p["merged"]["status"], "satisfied");
    s
}

#[tokio::test]
async fn negative_binding_drift_is_not_a_rerun() {
    let mut failures = vec![];
    for route in ["prepare", "work", "finalize"] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        if route == "prepare" {
            f.check("green", V::Passed).await;
        } else {
            f.integrate().await;
        }
        let id = report(f, "red", json!({"check":"report","passed":false})).await;
        let before = facts(&f.config).await;
        assert_eq!(before["verified"]["status"], "failed");
        let attempt = match route {
            "prepare" => admit(f, "pre-1").await,
            "work" => close_ws(f, "pre-2").await,
            _ => s.try_finalize("pre-3").await,
        };
        assert!(matches!(attempt, Err(PgError::EvidenceInvalid)));
        let writes = counts(&f.admin).await;
        // Only drop the candidate field. The same active report still says false.
        assert_eq!(f.admin.execute("UPDATE awr_team.evidence SET payload_json=payload_json-'delivery_candidate_digest' WHERE tenant_id=$1 AND work_id='a' AND id=$2 AND payload_json->>'passed'='false'",&[&TENANT,&id]).await.unwrap(),1);
        let after = facts(&f.config).await;
        let r = match route {
            "prepare" => admit(f, "post-1").await,
            "work" => close_ws(f, "post-2").await,
            _ => s.try_finalize("post-3").await,
        };
        let now = counts(&f.admin).await;
        eprintln!(
            "\nR13 binding {route}: before=failed/EvidenceInvalid after={} action={} writes={writes}->{now}",
            brief(&after),
            result(&r)
        );
        if after["verified"]["status"] != "failed" || r.is_ok() || writes != now {
            failures.push(route);
        }
    }
    assert!(
        failures.is_empty(),
        "An edited negative unlocked {failures:?}"
    );
}

#[tokio::test]
async fn backdated_second_pass_cannot_resurrect_recovered_failure() {
    let s = integrated(false).await;
    let f = &s.f;
    report(f, "initial-red", json!({"check":"report","passed":false})).await;
    assert_eq!(facts(&f.config).await["verified"]["status"], "failed");
    f.check("good-retest", V::Passed).await;
    let recovered = facts(&f.config).await;
    assert_eq!(recovered["goal_closable"], true);
    f.check("second-retest", V::Passed).await;
    affected(&f.admin,"UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at-interval '1 hour', receipt_json=jsonb_set(receipt_json,'{recorded_at_unix_ms}',to_jsonb((receipt_json->>'recorded_at_unix_ms')::bigint-3600000)) WHERE tenant_id='reader-tenant' AND event_id='second-retest'").await;
    affected(&f.admin,"UPDATE awr_team.delivery_facts f SET envelope_json=jsonb_set(f.envelope_json,'{record,data,provenance,recorded_at_unix_ms}',i.receipt_json->'recorded_at_unix_ms',false) FROM awr_team.delivery_inbox i WHERE i.id=f.inbox_id AND i.tenant_id='reader-tenant' AND i.event_id='second-retest'").await;
    let history:Value=f.admin.query_one("SELECT json_agg(json_build_array(i.event_id,x.generation,i.recorded_at > e.created_at) ORDER BY x.generation) FROM awr_team.delivery_inbox i JOIN awr_team.delivery_inspections x ON x.id=i.inspection_id CROSS JOIN awr_team.evidence e WHERE i.event_id IN ('good-retest','second-retest') AND e.payload_json->>'passed'='false'",&[]).await.unwrap().get(0);
    assert_eq!(history[0][2], true);
    assert_eq!(history[1][2], false);
    let p = facts(&f.config).await;
    let r = s.try_finalize("after-retest").await;
    eprintln!(
        "\nR13 two passes: generation/time_after_red={history} before=closable after={} finalize={}",
        brief(&p),
        result(&r)
    );
    assert!(p["goal_closable"] == true && r.is_ok());
}

#[tokio::test]
async fn unnamed_failure_recovery_by_all_required_checks() {
    let s = integrated(false).await;
    let f = &s.f;
    report(f, "untitled", json!({"passed":false})).await;
    assert_eq!(facts(&f.config).await["verified"]["status"], "failed");
    f.check("sole-required-check", V::Passed).await;
    let p = facts(&f.config).await;
    assert_eq!(p["verified"]["required_checks"], json!(["report"]));
    let r = s.try_finalize("all-passed").await;
    eprintln!(
        "\nR13 unnamed: after fresh sole required pass {} finalize={}",
        brief(&p),
        result(&r)
    );
    if r.is_err() {
        let d = &f.selection.candidate.manifest.entries[0].sha256;
        report(
            f,
            "unrelated",
            json!({"passed":true,"check":"unrelated","output_digest":d}),
        )
        .await;
        let after = facts(&f.config).await;
        let recovery = s.try_finalize("unrelated-passed").await;
        eprintln!(
            "R13 unnamed: after unrelated JSON {} finalize={}",
            brief(&after),
            result(&recovery)
        );
    }
    assert_eq!(p["verified"]["status"], "satisfied");
    assert!(r.is_ok());
}

#[tokio::test]
async fn superseded_unrepresentable_numeric_clock() {
    let s = integrated(false).await;
    let f = &s.f;
    f.check("ancient", V::Passed).await;
    f.check("fresh", V::Passed).await;
    affected(&f.admin,"UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{recorded_at_unix_ms}','1e400'::jsonb) WHERE tenant_id='reader-tenant' AND event_id='ancient'").await;
    let cfg = f.config.clone();
    let projection = tokio::spawn(async move {
        DeliveryReleaseStore::from_config(cfg)
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
    })
    .await;
    let prepared = prepare(&f.reads, SUPERVISOR, "a").await;
    let cmd = command(
        &prepared,
        "huge-clock",
        "delivery.finalize",
        json!({"session_id":"session-supervisor","expected_session_version":"1","evidence_id":f.request.evidence_id,"context_complete":true}),
    );
    let api = WorkstreamReadStore::from_config(f.config.clone());
    let r = tokio::spawn(async move {
        api.commands()
            .execute(TENANT, PROJECT, SUPERVISOR, cmd)
            .await
    })
    .await;
    eprintln!(
        "\nR13 1e400: projection={:?} finalize={:?} writes={}",
        projection.as_ref().map(result),
        r.as_ref().map(result),
        counts(&f.admin).await
    );
    assert!(matches!(projection, Ok(Ok(_))) && matches!(r, Ok(Ok(_))));
}

#[tokio::test]
async fn obsolete_and_foreign_evidence_control() {
    let s = integrated(false).await;
    let f = &s.f;
    let d = &f.selection.candidate.manifest.entries[0].sha256;
    let foreign=rpc(&f.reads,A,"session-a","unrelated-failure","evidence.submit",json!({"dirty_tree":false,"input_digest":INPUT,"payload":{"check":"report","passed":false,"delivery_candidate_digest":"b".repeat(64),"output_digest":d}})).await;
    assert!(foreign.is_ok());
    assert_eq!(facts(&f.config).await["goal_closable"], true);
    let ev = report(
        f,
        "related-failure",
        json!({"check":"report","passed":false,"output_digest":d}),
    )
    .await;
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.evidence SET payload_json=payload_json-'passed' WHERE id=$1",
                &[&ev]
            )
            .await
            .unwrap(),
        1
    );
    assert_eq!(facts(&f.config).await["verified"]["status"], "failed");
    assert!(s.try_finalize("before-real-retest").await.is_err());
    f.check("pending", V::Unknown).await;
    assert_eq!(facts(&f.config).await["verified"]["status"], "failed");
    f.check("actual-pass", V::Passed).await;
    assert_eq!(facts(&f.config).await["goal_closable"], true);
    s.try_finalize("after-real-retest").await.unwrap();
    eprintln!(
        "\nR13 control: foreign ignored, missing verdict blocked, unknown blocked, fresh pass accepted"
    );
}

async fn provision_operator(f: &Fixture) {
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE tenant_id='reader-tenant' AND id='supervisor';
        UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE tenant_id='reader-tenant' AND actor_id='supervisor';
        UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE tenant_id='reader-tenant' AND client_id='cli-supervisor'").await.unwrap();
}
async fn reconcile(f: &Fixture, key: &str) -> PgResult<Value> {
    let p = prepare(&f.reads, SUPERVISOR, "a").await;
    let r=f.admin.query_one("SELECT x.id,x.execution_version::text,x.input_digest,x.result_digest,x.environment_digest,x.observed_paths_json,
        (SELECT rr.id FROM awr_team.execution_receipts rr WHERE rr.execution_id=x.id ORDER BY rr.created_at DESC,rr.id DESC LIMIT 1)
        FROM awr_team.executions x WHERE x.tenant_id=$1 AND x.work_id='a'",&[&TENANT]).await.unwrap();
    rpc(&f.reads,SUPERVISOR,"session-supervisor",key,"execution.reconcile",json!({
        "execution_id":r.get::<_,String>(0),"expected_execution_version":r.get::<_,String>(1),
        "expected_work_version":p["data"]["runtime"]["work_version"],"clear_recovery_block":true,
        "reviewed_receipt_id":r.get::<_,String>(6),
        "facts":{"input_digest":r.get::<_,String>(2),"output_digest":r.get::<_,String>(3),
            "outcome":"succeeded","observed_paths":r.get::<_,Value>(5),"environment_digest":r.get::<_,String>(4),
            "executor_stopped":true,"note":"Confirmed the same observed files and result."}
    })).await
}
#[tokio::test]
async fn repeat_reconciliation_keeps_a_traceable_original() {
    let mut bad = vec![];
    for sim in [false, true] {
        let s = integrated(sim).await;
        let f = &s.f;
        provision_operator(f).await;
        let first = reconcile(f, "r13-first").await.unwrap();
        assert_eq!(first["effects_settled"], true);
        let before = facts(&f.config).await;
        assert_eq!(
            before["approved"]["status"],
            if sim { "simulated_only" } else { "satisfied" }
        );
        let second = reconcile(f, "r13-second").await;
        let p = facts(&f.config).await;
        let r = s.try_finalize("check-repeat").await;
        let chain:Value=f.admin.query_one("SELECT json_agg(json_build_array(r.receipt_kind,r.payload_json->>'execution_version',parent.receipt_kind) ORDER BY r.created_at) FROM awr_team.execution_receipts r LEFT JOIN awr_team.execution_receipts parent ON parent.id=r.payload_json->>'reviewed_receipt_id' WHERE r.tenant_id=$1",&[&TENANT]).await.unwrap().get(0);
        eprintln!(
            "\nR13 repeat sim={sim}: before={} second={} chain={chain} after={} finalize={}",
            brief(&before),
            result(&second),
            brief(&p),
            result(&r)
        );
        if p["approved"]["status"] != before["approved"]["status"] || r.is_err() {
            bad.push(sim);
        }
    }
    assert!(
        bad.is_empty(),
        "The second review broke a verified settlement for {bad:?}"
    );
}

#[tokio::test]
async fn reconciliation_consistency_control() {
    for sim in [false, true] {
        let s = SourceFixture::new(sim).await;
        let f = &s.f;
        f.check("observed", V::Passed).await;
        provision_operator(f).await;
        reconcile(f, "confirm").await.unwrap();
        let baseline = facts(&f.config).await;
        assert_eq!(
            baseline["approved"]["status"],
            if sim { "simulated_only" } else { "satisfied" }
        );
        affected(&f.admin,"UPDATE awr_team.executions SET ownership_version=ownership_version+1 WHERE tenant_id='reader-tenant' AND work_id='a'").await;
        let bad = facts(&f.config).await;
        let prep = admit(f, "wrong-owner").await;
        assert_eq!(bad["approved"]["status"], "invalidated");
        assert!(prep.is_err());
        affected(&f.admin,"UPDATE awr_team.executions SET ownership_version=ownership_version-1 WHERE tenant_id='reader-tenant' AND work_id='a'").await;
        f.integrate().await;
        affected(&f.admin,"UPDATE awr_team.executions SET environment_digest=repeat('d',64) WHERE tenant_id='reader-tenant' AND work_id='a'").await;
        let blocked = facts(&f.config).await;
        let finish = s.try_finalize("bad-env").await;
        assert_eq!(blocked["approved"]["status"], "invalidated");
        assert!(finish.is_err());
        affected(&f.admin,"UPDATE awr_team.executions SET environment_digest=repeat('c',64) WHERE tenant_id='reader-tenant' AND work_id='a'").await;
        let p = facts(&f.config).await;
        assert_eq!(p["goal_closable"], !sim);
        s.try_finalize("fixed-env").await.unwrap();
        eprintln!(
            "\nR13 reconcile control sim={sim} wrong owner prepare={} bad environment finalize={} restored={} finalize=accepted",
            result(&prep),
            result(&finish),
            brief(&p)
        );
    }
}
#[tokio::test]
async fn reconciled_original_identity_must_belong_to_execution() {
    let mut wrong = vec![];
    for sim in [false, true] {
        let s = SourceFixture::new(sim).await;
        let f = &s.f;
        provision_operator(f).await;
        reconcile(f, "identity-review").await.unwrap();
        f.check("success", V::Passed).await;
        let original=f.admin.query_one("SELECT id,payload_json FROM awr_team.execution_receipts WHERE tenant_id=$1 AND receipt_kind='caller_asserted'",&[&TENANT]).await.unwrap();
        let mut payload: Value = original.get(1);
        let id: String = original.get(0);
        assert_eq!(payload["work_id"], "a");
        assert!(payload["execution_id"].is_string());
        payload["work_id"] = json!("c");
        payload["execution_id"] = json!("different-run");
        let hash = awr_team::request_hash(&payload).unwrap();
        assert_eq!(f.admin.execute("UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE tenant_id=$3 AND id=$4",&[&payload,&hash,&TENANT,&id]).await.unwrap(),1);
        let p = facts(&f.config).await;
        let a = admit(f, "identity-admission").await;
        let mut finish = String::from("not attempted");
        if a.is_ok() {
            // Drive this exact intent through the real lease, dispatch and confirmation methods.
            let x = a.as_ref().unwrap()["data"]["integration_id"]
                .as_str()
                .unwrap();
            let lease = f.leased(x).await;
            f.dispatched(x, lease["lease_id"].as_str().unwrap()).await;
            let obs = f
                .ingest_record(
                    "outcome",
                    f.observation(x, awr_team::delivery::IntegrationOutcome::Applied),
                )
                .await;
            f.store
                .confirm_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.confirm_request("confirm-observed", x, &obs),
                )
                .await
                .unwrap();
            finish = result(&s.try_finalize("identity-finalize").await);
        }
        let after = facts(&f.config).await;
        eprintln!(
            "\nR13 caller identity sim={sim}: stored work=c, run=different-run, caller digest valid; {} prepare={} final={} finalize={} writes={}",
            brief(&p),
            result(&a),
            brief(&after),
            finish,
            counts(&f.admin).await
        );
        if p["approved"]["status"] != "invalidated" || a.is_ok() {
            wrong.push(sim);
        }
    }
    assert!(
        wrong.is_empty(),
        "Reconciliation accepted a caller receipt for another work and execution: {wrong:?}"
    );
}

const DOC: &str = "Freight ledger, verified shipment totals";
const ANNEX: &str = "Supporting carrier notes";
const STRICT: &str = "independent_review";
const DIRECT: &str = "ordinary_confirm";
struct Job {
    guard: std::sync::MutexGuard<'static, ()>,
    db: Client,
    cfg: Config,
    api: WorkstreamReadStore,
    contract: WorkContract,
}
impl Job {
    async fn new(policy: &str, governed: bool) -> Self {
        let (guard, db, name, api) = if governed {
            setup_with_specs(governance::files(&governance::candidate(
                "governed_enforce",
                governance::complete(),
            )))
            .await
        } else {
            setup().await
        };
        let cfg = common::with_app_role(&common::test_config(), &name);
        enable_writes(&db).await;
        let mut contract: WorkContract = serde_json::from_value(
            prepare(&api, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        contract.completion_policy = policy.into();
        contract.required_completion_stages =
            vec![Stage::Implemented, Stage::Verified, Stage::Approved];
        db.batch_execute("UPDATE awr_team.workstream_grants SET can_manage=true WHERE tenant_id='reader-tenant' AND client_id='cli-a';
            UPDATE awr_team.project_memberships SET independent_review=true,role='developer',membership_version=membership_version+1 WHERE tenant_id='reader-tenant' AND actor_id='reviewer';
            INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
              ('reader-tenant','integrator','system','Freight exporter','active'), ('reader-tenant','supervisor','human','Delivery lead','active');
            INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role,business_roles) VALUES
              ('reader-tenant','reader-project','integrator','admin',NULL),('reader-tenant','reader-project','supervisor','maintainer','[\"deliverer\"]');").await.unwrap();
        let stream = awr_core::Id::from(1).to_string();
        for (token, user, client, session) in [
            (REVIEWER, "reviewer", "cli-reviewer", "audit-review"),
            (WORKER, "integrator", "cli-worker", "audit-system"),
            (
                SUPERVISOR,
                "supervisor",
                "cli-supervisor",
                "session-supervisor",
            ),
        ] {
            let kid = token.split('.').nth(1).unwrap();
            db.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) VALUES($1,$2,$3,$4,$5)",&[&TENANT,&kid,&user,&client,&workstream_credential_hash(token).unwrap()]).await.unwrap();
            db.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_manage) VALUES($1,$2,$3,$4,$5,1,true,true,$6)",&[&TENANT,&PROJECT,&user,&client,&stream,&(user=="integrator")]).await.unwrap();
            db.execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version) VALUES ($1,$2,$3,'main','a',$4,$5,$3,'active',$6,1)",&[&TENANT,&PROJECT,&session,&user,&client,&stream]).await.unwrap();
        }
        let j = Self {
            guard,
            db,
            cfg,
            api,
            contract,
        };
        j.set_contract().await;
        j
    }
    async fn set_contract(&self) {
        let c = &self.contract;
        assert_eq!(self.db.execute("UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2 WHERE tenant_id=$3 AND project_id=$4 AND work_id='a' AND scope_id='main'",&[&json!(c),&c.hash().unwrap(),&TENANT,&PROJECT]).await.unwrap(),1);
    }
    fn legacy(&self) -> ReviewStore {
        ReviewStore::from_config(self.cfg.clone())
    }
    async fn mode(&self, enabled: bool) {
        assert_eq!(self.db.execute("UPDATE awr_team.workstream_modes SET enabled=$1 WHERE tenant_id=$2 AND project_id=$3",&[&enabled,&TENANT,&PROJECT]).await.unwrap(),1);
    }
    async fn execute(&self) {
        self.db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,scope_id,work_id,contract_hash,executor_actor_id,input_digest,result_digest,coordinator_epoch,fence,state) VALUES($1,$2,'build-r13','main','a',$3,'integrator',$4,$5,'epoch-a',1,'succeeded')",&[&TENANT,&PROJECT,&self.contract.hash().unwrap(),&INPUT,&digest(DOC)]).await.unwrap();
    }
    async fn record(
        &self,
        legacy: bool,
        text: &str,
        check: Value,
        candidate: Option<&str>,
    ) -> String {
        let mut body = check;
        body["output_digest"] = json!(digest(text));
        if let Some(d) = candidate {
            body["delivery_candidate_digest"] = json!(d);
        }
        let ex = (text == DOC).then_some("build-r13");
        if legacy {
            self.legacy()
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "integrator",
                    "a",
                    &self.contract.hash().unwrap(),
                    None,
                    &body,
                    Some(text.as_bytes()),
                    Some(INPUT),
                    false,
                    ex,
                )
                .await
                .unwrap()
                .id
        } else {
            let key = if ex.is_some() {
                "store-primary"
            } else {
                "store-annex"
            };
            rpc(&self.api,WORKER,"audit-system",key,"evidence.submit",json!({"execution_id":ex,"input_digest":INPUT,"dirty_tree":false,"artifact_text":text,"payload":body})).await.unwrap()["evidence_id"].as_str().unwrap().to_owned()
        }
    }
    async fn open(&self, legacy: bool, id: &str, key: &str) -> PgResult<String> {
        if legacy {
            self.legacy()
                .open_review(TENANT, PROJECT, "agent", "a", id)
                .await
                .map(|r| r.id)
        } else {
            rpc(
                &self.api,
                A,
                "session-a",
                key,
                "review.open",
                json!({"evidence_id":id}),
            )
            .await
            .map(|r| r["round_id"].as_str().unwrap().to_owned())
        }
    }
    async fn vote(&self, legacy: bool, r: &str) -> PgResult<()> {
        if legacy {
            self.legacy()
                .decide_review(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    r,
                    "approve",
                    "Checked shipment totals and carrier records.",
                )
                .await
                .map(drop)
        } else {
            rpc(&self.api,REVIEWER,"audit-review","confirmed","review.decide",json!({"round_id":r,"decision":"approve","reason":"Checked shipment totals and carrier records."})).await.map(drop)
        }
    }
    async fn close(&self, legacy: bool, id: &str) -> PgResult<()> {
        if legacy {
            self.legacy()
                .complete(
                    TENANT, PROJECT, "agent", "cli-a", "receipt", "a", "main", id, None, true,
                )
                .await
                .map(drop)
        } else {
            rpc(
                &self.api,
                A,
                "session-a",
                "issue-receipt",
                "work.complete",
                json!({"evidence_id":id,"context_complete":true}),
            )
            .await
            .map(drop)
        }
    }
    async fn plain_round(&self, legacy: bool) -> (String, String) {
        if legacy {
            self.mode(false).await;
        }
        self.execute().await;
        let id = self
            .record(legacy, DOC, json!({"check":"report","passed":true}), None)
            .await;
        let r = self.open(legacy, &id, "review-a").await.unwrap();
        (id, r)
    }
    async fn select(&self, annex: bool) -> SelectDeliveryCandidate {
        let prep = prepare(&self.api, A, "a").await;
        let claim=rpc(&self.api,A,"session-a","claim-job","task.claim_available",json!({"ttl_seconds":1800,"expected_work_version":prep["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"expected_responsibility_version":prep["data"]["responsibility"]["version"]})).await.unwrap();
        let rs = integration_fixture::set(&prepare(&self.api, A, "a").await);
        let mut m = ArtifactManifest {
            entries: Vec::new(),
        };
        for (key, text) in [("freight", DOC), ("carrier", ANNEX)] {
            if !annex && text == ANNEX {
                continue;
            }
            m.entries.push(ArtifactEntry {
                artifact_id: key.into(),
                sha256: digest(text),
                byte_length: text.len().to_string(),
                locator: format!("git-path:src/{key}.txt"),
            });
        }
        let resource = "fixture://r13-shipment-repo";
        let candidate=serde_json::from_value(json!({"binding":{
            "tenant_id":TENANT,"project_id":PROJECT,"work_id":"a","scope_id":"main",
            "workstream_id":rs.workstream_id,"candidate_id":"freight","candidate_version":"1",
            "contract_hash":rs.contract_hash,"manifest_digest":m.digest().unwrap(),"required_checks":["report"],
            "source_revision":{"resource":resource,"format":"git_sha256","value":"c".repeat(64)},
            "target":{"resource":resource,"reference":"main","precondition":{"kind":"missing"}}},"manifest":m})).unwrap();
        let sel = SelectDeliveryCandidate {
            request_id: "select-export".into(),
            session_id: "session-a".into(),
            read_set: rs,
            expected_selected_digest: None,
            candidate,
            claim_id: claim["claim_id"].as_str().unwrap().into(),
            lease_version: claim["lease_version"].as_str().unwrap().into(),
            fence: claim["fence"].as_str().unwrap().into(),
        };
        DeliverySyncStore::from_config(self.cfg.clone())
            .select_candidate(TENANT, PROJECT, A, sel.clone())
            .await
            .unwrap();
        sel
    }
    async fn delivery(self) -> Fixture {
        let selection = self.select(false).await;
        let set = selection.read_set.clone();
        let store = DeliverySyncStore::from_config(self.cfg.clone());
        let candidate_digest = selection.candidate.binding.digest().unwrap();
        store
            .configure_connector(
                TENANT,
                PROJECT,
                WORKER,
                ConfigureDeliveryConnector {
                    read_set: set.clone(),
                    request_id: "connect".into(),
                    expected_connector_version: "0".into(),
                    mapping: DeliveryConnectorMapping {
                        connector_id: "git".into(),
                        provider: "reference".into(),
                        resource: selection.candidate.binding.target.resource.clone(),
                        principal_actor_id: "integrator".into(),
                        principal_client_id: "cli-worker".into(),
                        fact_source: FactSource::AdapterObservation,
                        enabled: true,
                        source_locator: None,
                    },
                },
            )
            .await
            .unwrap();
        self.execute().await;
        let id = self
            .record(
                false,
                DOC,
                json!({"check":"report","passed":true}),
                Some(&candidate_digest),
            )
            .await;
        let rr = self.open(false, &id, "open-totals").await.unwrap();
        self.vote(false, &rr).await.unwrap();
        let did = self
            .db
            .query_one(
                "SELECT id FROM awr_team.review_decisions WHERE review_round_id=$1",
                &[&rr],
            )
            .await
            .unwrap()
            .get::<_, String>(0);
        let request = PrepareDeliveryIntegration {
            request_id: "admit".into(),
            read_set: set.clone(),
            connector_id: "git".into(),
            connector_version: "1".into(),
            candidate_digest,
            selection_version: "1".into(),
            evidence_id: id.clone(),
            review_round_id: rr,
            review_decision_id: did,
            operation: IntegrationOperation::FastForward,
        };
        let f = Fixture {
            _guard: self.guard,
            admin: self.db,
            config: self.cfg,
            reads: self.api,
            store,
            set,
            selection,
            request,
            evidence: json!({"evidence_id":id}),
        };
        f.check("preflight", V::Passed).await;
        f
    }
}

#[tokio::test]
async fn human_integration_uses_same_resolved_author_as_completion() {
    let mut bad = vec![];
    for case in [
        "intact",
        "known-author",
        "resolve-author",
        "missing-reviewer",
    ] {
        let f = Job::new(STRICT, false).await.delivery().await;
        let sql = match case {
            "known-author" | "resolve-author" => {
                "UPDATE awr_team.review_decisions SET reviewer_person_id='agent' WHERE tenant_id='reader-tenant' AND work_id='a'"
            }
            "missing-reviewer" => {
                "UPDATE awr_team.review_decisions SET reviewer_person_id=NULL WHERE tenant_id='reader-tenant' AND work_id='a'"
            }
            _ => "",
        };
        if !sql.is_empty() {
            affected(&f.admin, sql).await;
        }
        if case == "resolve-author" {
            affected(&f.admin,"UPDATE awr_team.review_rounds SET author_person_id=NULL WHERE tenant_id='reader-tenant' AND work_id='a'").await;
        }
        let who:Value=f.admin.query_one("SELECT json_build_array(r.author_actor_id,r.author_person_id,d.reviewer_actor_id,d.reviewer_person_id,d.independence_kind) FROM awr_team.review_rounds r JOIN awr_team.review_decisions d ON d.review_round_id=r.id WHERE r.tenant_id=$1 AND r.work_id='a'",&[&TENANT]).await.unwrap().get(0);
        let p = facts(&f.config).await;
        let a = admit(&f, "prepare-shipment").await;
        let c = close_ws(&f, "finish-shipment").await;
        eprintln!(
            "\nR13 human {case} ids={who} {} prepare={} complete={} writes={}",
            brief(&p),
            result(&a),
            result(&c),
            counts(&f.admin).await
        );
        if case == "intact" {
            assert!(a.is_ok());
            assert_eq!(p["approved"]["status"], "satisfied");
        } else if a.is_ok() || c.is_ok() || p["approved"]["status"] != "invalidated" {
            bad.push(case);
        }
    }
    assert!(bad.is_empty(), "Approval gates diverged for {bad:?}");
}

#[tokio::test]
async fn legacy_approver_attribution_with_stale_round_contract() {
    let mut bad = vec![];
    for variant in ["intact", "contract", "governance", "result-pin"] {
        let j = Job::new(DIRECT, false).await;
        let (id, r) = j.plain_round(true).await;
        j.vote(true, &r).await.unwrap();
        let mutation = match variant {
            "contract" => "contract_hash=repeat('b',64)",
            "governance" => "governance_binding=repeat('c',64)",
            "result-pin" => "execution_result_digest=repeat('e',64)",
            _ => "",
        };
        if !mutation.is_empty() {
            affected(&j.db,&format!("UPDATE awr_team.review_rounds SET {mutation} WHERE tenant_id='reader-tenant' AND work_id='a'")).await;
        }
        let p = facts(&j.cfg).await;
        j.close(true, &id).await.unwrap();
        let receipt:Value=j.db.query_one("SELECT approved_by_json FROM awr_team.completion_receipts WHERE tenant_id=$1 AND work_id='a'",&[&TENANT]).await.unwrap().get(0);
        eprintln!(
            "\nR13 attribution {variant} {} direct=accepted approved_by={} reviewer_actor_id={}",
            brief(&p),
            receipt["approved_by"],
            receipt["reviewer_actor_id"]
        );
        let expected = if variant == "intact" {
            json!("reviewer")
        } else {
            Value::Null
        };
        assert_eq!(p["approved"]["status"] == "satisfied", variant == "intact");
        if receipt["approved_by"] != expected || receipt["reviewer_actor_id"] != expected {
            bad.push(variant);
        }
    }
    assert!(
        bad.is_empty(),
        "Invalid round credited on direct confirmation: {bad:?}"
    );
}

#[tokio::test]
async fn legacy_strict_governance_binding_must_match() {
    let mut bad = vec![];
    for legacy in [false, true] {
        let j = Job::new(STRICT, false).await;
        let (id, r) = j.plain_round(legacy).await;
        j.vote(legacy, &r).await.unwrap();
        assert_eq!(facts(&j.cfg).await["goal_closable"], true);
        affected(&j.db,"UPDATE awr_team.review_rounds SET governance_binding=repeat('a',64) WHERE tenant_id='reader-tenant' AND work_id='a' AND governance_binding IS NULL").await;
        let p = facts(&j.cfg).await;
        let c = j.close(legacy, &id).await;
        eprintln!(
            "\nR13 binding mismatch legacy={legacy} {} complete={} writes={}",
            brief(&p),
            result(&c),
            counts(&j.db).await
        );
        if p["approved"]["status"] != "invalidated" || c.is_ok() {
            bad.push(legacy);
        }
    }
    assert!(
        bad.is_empty(),
        "Governance mismatch passed completion for legacy={bad:?}"
    );
}

#[tokio::test]
async fn human_projection_is_read_only() {
    let j = Job::new(STRICT, false).await;
    let (_, round) = j.plain_round(true).await;
    j.vote(true, &round).await.unwrap();
    assert_eq!(facts(&j.cfg).await["goal_closable"], true);
    let mut read_cfg = j.cfg.clone();
    read_cfg.options("-c default_transaction_read_only=on");
    let attempt = DeliveryReleaseStore::from_config(read_cfg)
        .five_fact_projection(TENANT, PROJECT, "a")
        .await;
    let n =
        j.db.execute(
            "DELETE FROM awr_team.persons WHERE tenant_id=$1 AND project_id=$2 AND id='agent'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert_eq!(n, 1);
    let p = facts(&j.cfg).await;
    let inserted:i64=j.db.query_one("SELECT count(*) FROM awr_team.persons WHERE tenant_id=$1 AND project_id=$2 AND id='agent'",&[&TENANT,&PROJECT]).await.unwrap().get(0);
    eprintln!(
        "\nR13 human read-only={} normal={} author person rows before=0 after={inserted}",
        result(&attempt),
        brief(&p)
    );
    assert!(attempt.is_ok() && inserted == 0);
}

#[tokio::test]
async fn legacy_approval_rechecks_selected_manifest() {
    let mut bad = vec![];
    for legacy in [false, true] {
        for unpinned in [false, true] {
            if !legacy && unpinned {
                continue;
            }
            let j = Job::new(STRICT, false).await;
            let sel = j.select(true).await;
            let d = sel.candidate.binding.digest().unwrap();
            if legacy {
                j.mode(false).await;
            }
            j.execute().await;
            let side = j.record(legacy, ANNEX, json!({}), Some(&d)).await;
            let id = j
                .record(
                    legacy,
                    DOC,
                    json!({"passed":true,"check":"report"}),
                    Some(&d),
                )
                .await;
            let round = j.open(legacy, &id, "review").await.unwrap();
            if unpinned {
                affected(&j.db,"UPDATE awr_team.review_rounds SET evidence_id=NULL WHERE tenant_id='reader-tenant' AND work_id='a'").await;
            }
            assert_eq!(j.db.execute("UPDATE awr_team.artifacts SET content=NULL WHERE tenant_id=$1 AND id=(SELECT artifact_id FROM awr_team.evidence WHERE tenant_id=$1 AND id=$2)",&[&TENANT,&side]).await.unwrap(),1);
            let vote = j.vote(legacy, &round).await;
            let p = facts(&j.cfg).await;
            let c = j.close(legacy, &id).await;
            eprintln!(
                "\nR13 missing annex legacy={legacy} bundle_only={unpinned} vote={} {} completion={} writes={}",
                result(&vote),
                brief(&p),
                result(&c),
                counts(&j.db).await
            );
            if vote.is_ok() || c.is_ok() {
                bad.push((legacy, unpinned));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "Approval recorded with unreadable required annex: {bad:?}"
    );
}

#[tokio::test]
async fn legacy_negative_evidence_is_not_approvable() {
    let mut bad = vec![];
    for legacy in [false, true] {
        let j = Job::new(STRICT, false).await;
        if legacy {
            j.mode(false).await;
        }
        j.execute().await;
        let id = j
            .record(legacy, DOC, json!({"failed_checks":["report"]}), None)
            .await;
        let open = j.open(legacy, &id, "failed-review").await;
        let vote = if let Ok(r) = &open {
            Some(j.vote(legacy, r).await)
        } else {
            None
        };
        let p = facts(&j.cfg).await;
        let c = j.close(legacy, &id).await;
        eprintln!(
            "\nR13 explicit negative legacy={legacy} open={} vote={:?} {} complete={} writes={}",
            result(&open),
            vote.as_ref().map(result),
            brief(&p),
            result(&c),
            counts(&j.db).await
        );
        if vote.is_some_and(|v| v.is_ok()) || c.is_ok() {
            bad.push(legacy);
        }
    }
    assert!(
        bad.is_empty(),
        "Approved a known failed submission: {bad:?}"
    );
}

#[tokio::test]
async fn approval_for_missing_required_pins_is_refused_before_vote() {
    let mut bad = vec![];
    for pin in ["artifact_digest", "execution_id", "execution_result_digest"] {
        let j = Job::new(STRICT, false).await;
        let sel = j.select(false).await;
        let d = sel.candidate.binding.digest().unwrap();
        j.execute().await;
        let id = j
            .record(
                false,
                DOC,
                json!({"passed":true,"check":"report"}),
                Some(&d),
            )
            .await;
        let round = j.open(false, &id, "review").await.unwrap();
        affected(&j.db,&format!("UPDATE awr_team.review_rounds SET {pin}=NULL WHERE tenant_id='reader-tenant' AND work_id='a' AND {pin} IS NOT NULL")).await;
        let vote = j.vote(false, &round).await;
        let p = facts(&j.cfg).await;
        let c = j.close(false, &id).await;
        eprintln!(
            "\nR13 NULL {pin} vote={} {} complete={} writes={}",
            result(&vote),
            brief(&p),
            result(&c),
            counts(&j.db).await
        );
        if vote.is_ok() || c.is_ok() {
            bad.push(pin);
        }
    }
    assert!(
        bad.is_empty(),
        "An already invalid selection received a vote: {bad:?}"
    );
}

fn release(manual: bool) -> RecordReleaseRequest {
    RecordReleaseRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        work_id: "a".into(),
        completion_receipt_id: None,
        target_environment: "shipping".into(),
        recipient: Some("warehouse".into()),
        release_version: "2026.12.20".into(),
        artifact_digest: digest(DOC),
        delivery_receipt_ref: "fixture://shipping/113".into(),
        post_release_check_status: PostReleaseCheckStatus::Passed,
        trust_level: if manual {
            ReleaseTrustLevel::OperatorRecorded
        } else {
            ReleaseTrustLevel::AdapterObservation
        },
        automatically_verified: !manual,
        recorded_by_actor_id: "supervisor".into(),
        reason: None,
    }
}
#[tokio::test]
async fn prior_manual_release_after_contract_opt_out() {
    let mut j = Job::new(DIRECT, false).await;
    j.contract.required_completion_stages = vec![Stage::ReleasedOrDelivered];
    j.contract.manual_attestation_policy = Some(ManualAttestationPolicy {
        allow_operator_recorded_release: true,
        ..Default::default()
    });
    j.set_contract().await;
    let store = DeliveryReleaseStore::from_config(j.cfg.clone());
    let original = store.record_release(&release(true)).await.unwrap();
    let good = facts(&j.cfg).await;
    assert_eq!(good["goal_closable"], true);
    j.contract.manual_attestation_policy = None;
    j.set_contract().await;
    let replacement = store.record_release(&release(true)).await;
    assert!(matches!(replacement, Err(PgError::Forbidden)));
    let changed = facts(&j.cfg).await;
    assert_ne!(changed["contract_hash"], good["contract_hash"]);
    assert_eq!(
        changed["released_or_delivered"]["history"][0]["release_id"],
        original.release_id
    );
    let fixed = store.record_release(&release(false)).await.unwrap();
    let after = facts(&j.cfg).await;
    assert_eq!(
        after["released_or_delivered"]["current_effective_release_id"],
        fixed.release_id
    );
    eprintln!(
        "\nR13 opt-out: new manual={} existing={}; trust={} history={} after adapter={}",
        result(&replacement),
        brief(&changed),
        changed["released_or_delivered"]["trust_level"],
        changed["released_or_delivered"]["history"]
            .as_array()
            .unwrap()
            .len(),
        brief(&after)
    );
    assert_eq!(changed["goal_closable"], false);
    assert_eq!(after["goal_closable"], true);
}

#[tokio::test]
async fn merged_and_release_rollback_control() {
    let mut j = Job::new(STRICT, false).await;
    j.contract
        .required_completion_stages
        .extend([Stage::Merged, Stage::ReleasedOrDelivered]);
    j.set_contract().await;
    let f = j.delivery().await;
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    let before = facts(&f.config).await;
    assert_eq!(
        before["missing_required_stages"],
        json!(["merged", "released_or_delivered"])
    );
    let early = close_ws(&f, "early").await;
    assert!(matches!(
        early,
        Err(PgError::IntegrationNotConfirmed { .. })
    ));
    f.integrate().await;
    let merged = facts(&f.config).await;
    assert_eq!(
        merged["missing_required_stages"],
        json!(["released_or_delivered"])
    );
    close_ws(&f, "delivered").await.unwrap();
    let accepted = facts(&f.config).await;
    assert_eq!(accepted["goal_closable"], false);
    let r = store.record_release(&release(false)).await.unwrap();
    let done = facts(&f.config).await;
    assert_eq!(done["goal_closable"], true);
    store
        .record_rollback(&RecordRollbackRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "a".into(),
            rollback_of_release_id: r.release_id,
            restored_release_version: "2026.12.19".into(),
            restored_artifact_digest: digest("previous"),
            delivery_receipt_ref: "fixture://shipping/revert".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "supervisor".into(),
            reason: "Return to the previous shipping format".into(),
        })
        .await
        .unwrap();
    let back = facts(&f.config).await;
    eprintln!(
        "\nR13 delivery control: early={} integrated={} released={} rollback={}",
        result(&early),
        brief(&merged),
        brief(&done),
        brief(&back)
    );
    assert_eq!(back["released_or_delivered"]["status"], "rolled_back");
    assert_eq!(back["goal_closable"], false);
    assert_eq!(back["merged"]["status"], "satisfied");
}
#[tokio::test]
async fn unselected_candidate_claim_is_not_a_plain_report() {
    let mut bad = vec![];
    for legacy in [false, true] {
        let j = Job::new(DIRECT, false).await;
        if legacy {
            j.mode(false).await;
        }
        j.execute().await;
        let id = j
            .record(
                legacy,
                DOC,
                json!({"passed":true,"check":"report"}),
                Some(&"f".repeat(64)),
            )
            .await;
        let c = j.close(legacy, &id).await;
        eprintln!(
            "\nR13 absent selection legacy={legacy}: complete={} writes={}",
            result(&c),
            counts(&j.db).await
        );
        if c.is_ok() {
            bad.push(legacy);
        }
    }
    assert!(
        bad.is_empty(),
        "Receipted explicitly candidate-bound evidence without a selection: legacy={bad:?}"
    );
}

#[tokio::test]
async fn ordinary_unselected_execution_epoch_parity() {
    let mut bad = vec![];
    for legacy in [false, true] {
        let j = Job::new(DIRECT, false).await;
        let (id, r) = j.plain_round(legacy).await;
        j.vote(legacy, &r).await.unwrap();
        let good = facts(&j.cfg).await;
        assert_eq!(good["goal_closable"], true);
        affected(&j.db,"UPDATE awr_team.executions SET coordinator_epoch='prior' WHERE tenant_id='reader-tenant' AND id='build-r13'").await;
        let p = facts(&j.cfg).await;
        let c = j.close(legacy, &id).await;
        eprintln!(
            "\nR13 old execution epoch legacy={legacy}: {} complete={} writes={}",
            brief(&p),
            result(&c),
            counts(&j.db).await
        );
        if c.is_ok() || p["approved"]["status"] == "satisfied" {
            bad.push(legacy);
        }
    }
    assert!(
        bad.is_empty(),
        "Direct confirmation used stale execution evidence: legacy={bad:?}"
    );
}

#[tokio::test]
async fn supplemental_report_does_not_remove_intact_implementation() {
    let j = Job::new(DIRECT, false).await;
    let first = rpc(
        &j.api,
        A,
        "session-a",
        "main-output",
        "evidence.submit",
        json!({"dirty_tree":false,"artifact_text":DOC,"payload":{"passed":true,"check":"report"}}),
    )
    .await
    .unwrap();
    let id = first["evidence_id"].as_str().unwrap();
    let r = j.open(false, id, "main-round").await.unwrap();
    j.vote(false, &r).await.unwrap();
    let good = facts(&j.cfg).await;
    assert_eq!(good["goal_closable"], true);
    rpc(
        &j.api,
        A,
        "session-a",
        "add-memo",
        "evidence.submit",
        json!({"dirty_tree":false,"payload":{"note":"Reviewed by the dispatch team."}}),
    )
    .await
    .unwrap();
    let p = facts(&j.cfg).await;
    let c = j.close(false, id).await;
    let done = facts(&j.cfg).await;
    eprintln!(
        "\nR13 supplemental note: before={} after={} complete={} after receipt={}",
        brief(&good),
        brief(&p),
        result(&c),
        brief(&done)
    );
    assert!(c.is_ok());
    assert_eq!(p["implemented"]["artifact_digest"], digest(DOC));
    assert_eq!(p["goal_closable"], true);
}

#[tokio::test]
async fn implementation_is_main_scope_only() {
    let mut j = Job::new(DIRECT, false).await;
    j.contract.required_completion_stages = vec![Stage::Implemented];
    j.set_contract().await;
    assert_eq!(facts(&j.cfg).await["goal_closable"], false);
    j.db.execute("INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status) VALUES ($1,$2,'preview','Preview','active')",&[&TENANT,&PROJECT]).await.unwrap();
    j.db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,scope_id,work_id,contract_hash,executor_actor_id,input_digest,result_digest,coordinator_epoch,fence,state) VALUES($1,$2,'preview-run','preview','a',$3,'integrator',$4,$5,'epoch-a',1,'succeeded')",&[&TENANT,&PROJECT,&j.contract.hash().unwrap(),&INPUT,&digest(DOC)]).await.unwrap();
    let p = facts(&j.cfg).await;
    let n:i64=j.db.query_one("SELECT count(*) FROM awr_team.executions WHERE tenant_id=$1 AND work_id='a' AND scope_id='main'",&[&TENANT]).await.unwrap().get(0);
    eprintln!(
        "\nR13 other scope: main executions={n} projected={} {}",
        p["implemented"]["execution_id"],
        brief(&p)
    );
    assert_eq!(n, 0);
    assert_eq!(p["goal_closable"], false);
}

#[tokio::test]
async fn unselected_edited_attachment_does_not_clear_failure() {
    let mut bad = vec![];
    for legacy in [false, true] {
        let j = Job::new(STRICT, false).await;
        let (id, r) = j.plain_round(legacy).await;
        j.vote(legacy, &r).await.unwrap();
        let ev = if legacy {
            j.legacy()
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "agent",
                    "a",
                    &j.contract.hash().unwrap(),
                    None,
                    &json!({"passed":false,"check":"report"}),
                    Some(DOC.as_bytes()),
                    Some(INPUT),
                    false,
                    None,
                )
                .await
                .unwrap()
                .id
        } else {
            rpc(&j.api,A,"session-a","negative-copy","evidence.submit",json!({"dirty_tree":false,"input_digest":INPUT,"artifact_text":DOC,"payload":{"check":"report","passed":false}})).await.unwrap()["evidence_id"].as_str().unwrap().to_owned()
        };
        let before = facts(&j.cfg).await;
        assert_eq!(before["verified"]["status"], "failed");
        assert_eq!(j.db.execute("UPDATE awr_team.evidence SET artifact_id=NULL, payload_json=payload_json-'passed' WHERE tenant_id=$1 AND work_id='a' AND id=$2",&[&TENANT,&ev]).await.unwrap(),1);
        let p = facts(&j.cfg).await;
        let c = j.close(legacy, &id).await;
        eprintln!(
            "\nR13 unselected lost attachment legacy={legacy}: before=failed after={} complete={} writes={}",
            brief(&p),
            result(&c),
            counts(&j.db).await
        );
        if c.is_ok() || p["verified"]["status"] != "failed" {
            bad.push(legacy);
        }
    }
    assert!(
        bad.is_empty(),
        "Unlinked artifact removed failure: legacy={bad:?}"
    );
}

#[tokio::test]
async fn governance_open_finding_control() {
    for policy in [DIRECT, STRICT] {
        let j = Job::new(policy, true).await;
        let (id, earlier) = j.plain_round(false).await;
        let current = j.open(false, &id, "review-b").await.unwrap();
        j.vote(false, &current).await.unwrap();
        let good = facts(&j.cfg).await;
        assert_eq!(good["goal_closable"], true);
        let issue=rpc(&j.api,REVIEWER,"audit-review","return-earlier","review.return",json!({
            "round_id":earlier,"reason":"The carrier totals exclude weekend deliveries.",
            "findings":[{"finding_key":"Weekends","criterion":"verified","summary":"Weekend parcels are absent",
                "counterexample":{"given":"A parcel delivered on Saturday","when":"The weekly total is calculated","then":"It is absent"}}]})).await.unwrap();
        assert_eq!(issue["findings"]["open_blocking"], json!(["Weekends"]));
        let p = facts(&j.cfg).await;
        let c = j.close(false, &id).await;
        eprintln!(
            "\nR13 governance {policy} {} complete={}",
            brief(&p),
            result(&c)
        );
        assert_eq!(p["missing_required_stages"], json!(["approved"]));
        assert!(matches!(c, Err(PgError::FindingsBlock { .. })));
        assert_eq!(counts(&j.db).await["receipts"], 0);
    }
}

#[tokio::test]
async fn human_decision_and_receipt_controls() {
    for legacy in [false, true] {
        for variant in [
            "clean",
            "content",
            "result",
            "late_rejection",
            "new_contract",
        ] {
            let j = Job::new(STRICT, false).await;
            let (id, r) = j.plain_round(legacy).await;
            match variant{
                "content"=>affected(&j.db,"UPDATE awr_team.artifacts SET content=decode('00','hex') WHERE tenant_id='reader-tenant' AND id IN (SELECT artifact_id FROM awr_team.evidence WHERE tenant_id='reader-tenant' AND work_id='a')").await,
                "result"=>affected(&j.db,"UPDATE awr_team.review_rounds SET execution_result_digest=repeat('3',64) WHERE tenant_id='reader-tenant' AND work_id='a'").await,
                "new_contract"=>{
                    let mut revised=j.contract.clone();
                    revised.acceptance.push("Include Sunday deliveries".into());
                    assert_eq!(j.db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE tenant_id=$3 AND work_id='a'",&[&json!(revised),&revised.hash().unwrap(),&TENANT]).await.unwrap(),1);
                },
                _=>{}
            }
            let v = j.vote(legacy, &r).await;
            assert_eq!(v.is_ok(), matches!(variant, "clean" | "late_rejection"));
            if variant == "late_rejection" {
                affected(&j.db,"INSERT INTO awr_team.review_decisions(tenant_id,project_id,id,review_round_id,work_id,bundle_hash,reviewer_actor_id,reviewer_person_id,decision,reason,independence_kind,approval_basis,created_at)
                     SELECT tenant_id,project_id,'withdrawal',review_round_id,work_id,bundle_hash,reviewer_actor_id,reviewer_person_id,'reject','A shipment was omitted',independence_kind,approval_basis,created_at+interval '1 second' FROM awr_team.review_decisions WHERE tenant_id='reader-tenant' AND work_id='a'").await;
            }
            let p = facts(&j.cfg).await;
            let c = j.close(legacy, &id).await;
            eprintln!(
                "\nR13 control legacy={legacy} {variant} vote={} {} completion={}",
                result(&v),
                brief(&p),
                result(&c)
            );
            assert_eq!(c.is_ok(), variant == "clean");
            assert_eq!(p["goal_closable"], variant == "clean");
        }
    }
}

#[tokio::test]
async fn dispatch_with_late_failure_cannot_reuse_noncurrent_confirmation() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("before-dispatch", V::Passed).await;
    let request = f.prepared().await;
    let key = request["integration_id"].as_str().unwrap();
    let lease = f.leased(key).await;
    f.dispatched(key, lease["lease_id"].as_str().unwrap()).await;
    f.check("while-dispatched", V::Failed).await;
    let obs = f
        .ingest_record(
            "after-dispatch",
            f.observation(key, awr_team::delivery::IntegrationOutcome::Applied),
        )
        .await;
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-after-red", key, &obs),
        )
        .await
        .unwrap();
    let state:Value=f.admin.query_one("SELECT json_build_array(state,confirmation_current) FROM awr_team.delivery_integration_intents WHERE tenant_id=$1 AND id=$2",&[&TENANT,&key]).await.unwrap().get(0);
    let red = facts(&f.config).await;
    f.check("recovered", V::Passed).await;
    let green = facts(&f.config).await;
    let finish = s.try_finalize("finish-after-red").await;
    eprintln!(
        "\nR13 noncurrent: intent={state} during={} recovered={} finalize={} writes={}",
        brief(&red),
        brief(&green),
        result(&finish),
        counts(&f.admin).await
    );
    assert_eq!(red["verified"]["status"], "failed");
    assert_eq!(green["verified"]["status"], "satisfied");
    if state == json!(["confirmed", false]) {
        assert!(finish.is_err());
        assert_eq!(
            green["goal_closable"], false,
            "A noncurrent confirmation entered through its observation head"
        );
    } else {
        assert!(finish.is_ok() && green["goal_closable"] == true);
    }
}

#[tokio::test]
async fn contradictory_confirmation_payload_is_not_a_merge() {
    let s = integrated(false).await;
    let f = &s.f;
    let row=f.admin.query_one("SELECT i.id,i.confirmation_fact_id FROM awr_team.delivery_integration_intents i WHERE i.tenant_id=$1 AND i.work_id='a' AND i.confirmation_current AND i.state='confirmed'",&[&TENANT]).await.unwrap();
    let id: String = row.get(0);
    let fact: String = row.get(1);
    let envelope = awr_team::delivery::DeliveryEnvelope {
        protocol: awr_team::delivery::DELIVERY_PROTOCOL.into(),
        protocol_version: awr_team::delivery::DELIVERY_PROTOCOL_VERSION,
        record: f.observation(&id, awr_team::delivery::IntegrationOutcome::Rejected),
    };
    envelope.validate().unwrap();
    envelope
        .record
        .validate_against(&f.selection.candidate.binding)
        .unwrap();
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=$1 WHERE id=$2 AND tenant_id=$3 AND envelope_json#>>'{record,data,outcome}'='applied'",&[&json!(envelope),&fact,&TENANT]).await.unwrap(),1);
    let p = facts(&f.config).await;
    let finish = s.try_finalize("contradiction").await;
    eprintln!(
        "\nR13 contradictory confirmation: intent=confirmed/current, fact=valid same-request rejected {} finalize={} writes={}",
        brief(&p),
        result(&finish),
        counts(&f.admin).await
    );
    assert_ne!(p["merged"]["status"], "satisfied");
    assert!(finish.is_err());
}

#[tokio::test]
async fn loss_of_negative_attachment_bytes_alone() {
    let mut bad = vec![];
    for legacy in [false, true] {
        let j = Job::new(STRICT, false).await;
        let (id, r) = j.plain_round(legacy).await;
        j.vote(legacy, &r).await.unwrap();
        let negative = if legacy {
            j.legacy()
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "agent",
                    "a",
                    &j.contract.hash().unwrap(),
                    None,
                    &json!({"check":"report","passed":false}),
                    Some(DOC.as_bytes()),
                    Some(INPUT),
                    false,
                    None,
                )
                .await
                .unwrap()
                .id
        } else {
            rpc(&j.api,A,"session-a","additional-run","evidence.submit",json!({"input_digest":INPUT,"artifact_text":DOC,"dirty_tree":false,"payload":{"passed":false,"check":"report"}})).await.unwrap()["evidence_id"].as_str().unwrap().into()
        };
        assert_eq!(facts(&j.cfg).await["verified"]["status"], "failed");
        let ev=j.db.query_one("SELECT e.artifact_id,e.output_digest,e.payload_json,e.digest,e.artifact_id<>p.artifact_id FROM awr_team.evidence e JOIN awr_team.evidence p ON p.id=$1 WHERE e.id=$2 AND e.tenant_id=$3",&[&id,&negative,&TENANT]).await.unwrap();
        assert!(ev.get::<_, bool>(4));
        assert_eq!(ev.get::<_, String>(1), digest(DOC));
        let attachment: String = ev.get(0);
        assert_eq!(j.db.execute("UPDATE awr_team.artifacts SET content=NULL WHERE id=$1 AND tenant_id=$2 AND content IS NOT NULL",&[&attachment,&TENANT]).await.unwrap(),1);
        let intact:bool=j.db.query_one("SELECT payload_json=$1 AND digest=$2 AND output_digest=$3 AND artifact_id=$4 FROM awr_team.evidence WHERE tenant_id=$5 AND id=$6",&[&ev.get::<_,Value>(2),&ev.get::<_,String>(3),&digest(DOC),&attachment,&TENANT,&negative]).await.unwrap().get(0);
        assert!(intact);
        let p = facts(&j.cfg).await;
        let c = j.close(legacy, &id).await;
        eprintln!(
            "\nR13 loss of bytes legacy={legacy}: evidence unchanged={intact} check=report passed=false before=failed after={} complete={} writes={}",
            brief(&p),
            result(&c),
            counts(&j.db).await
        );
        if c.is_ok() || p["verified"]["status"] != "failed" {
            bad.push(legacy);
        }
    }
    assert!(
        bad.is_empty(),
        "Lost attachment bytes erased an intact failure: {bad:?}"
    );
}

#[tokio::test]
async fn strict_missing_selection_and_wrong_candidate() {
    let mut bad = vec![];
    for legacy in [false, true] {
        let j = Job::new(STRICT, false).await;
        if legacy {
            j.mode(false).await;
        }
        j.execute().await;
        let id = j
            .record(
                legacy,
                DOC,
                json!({"check":"report","passed":true}),
                Some(&"d".repeat(64)),
            )
            .await;
        let round = j.open(legacy, &id, "review-unselected").await;
        let vote = if let Ok(r) = &round {
            Some(j.vote(legacy, r).await)
        } else {
            None
        };
        let p = facts(&j.cfg).await;
        let c = j.close(legacy, &id).await;
        eprintln!(
            "\nR13 strict no selection legacy={legacy}: open={} vote={:?} {} complete={} writes={}",
            result(&round),
            vote.as_ref().map(result),
            brief(&p),
            result(&c),
            counts(&j.db).await
        );
        if c.is_ok() || p["goal_closable"] == true {
            bad.push(legacy);
        }
    }
    assert!(
        bad.is_empty(),
        "Unselected candidate granted approval or completion: {bad:?}"
    );
}

#[tokio::test]
async fn reconciled_report_must_match_execution_bytes() {
    let mut bad = vec![];
    for sim in [false, true] {
        for after in [false, true] {
            let mut s = SourceFixture::new(sim).await;
            let f = &mut s.f;
            f.check("known-good", V::Passed).await;
            if after {
                f.integrate().await;
            }
            let x: String = f
                .admin
                .query_one(
                    "SELECT execution_id FROM awr_team.evidence WHERE tenant_id=$1 AND id=$2",
                    &[&TENANT, &f.request.evidence_id],
                )
                .await
                .unwrap()
                .get(0);
            let original = &f.selection.candidate.manifest.entries[0].sha256;
            assert_ne!(*original, digest(ANNEX));
            let ev=rpc(&f.reads,A,"session-a","inconsistent-report","evidence.submit",json!({"execution_id":x,"input_digest":INPUT,"artifact_text":ANNEX,"dirty_tree":false,"payload":{"passed":true,"output_digest":original,"delivery_candidate_digest":f.request.candidate_digest}})).await.unwrap();
            let new_id = ev["evidence_id"].as_str().unwrap();
            assert_eq!(
                ev["execution_consistency"]["result_binding"]["status"],
                "differs"
            );
            // Model a historical approval predating the result-binding check. The manifest file still exists.
            assert_eq!(f.admin.execute("UPDATE awr_team.review_rounds r SET evidence_id=e.id,artifact_digest=e.output_digest,bundle_hash=e.digest FROM awr_team.evidence e WHERE r.id=$1 AND e.id=$2 AND r.execution_id=e.execution_id AND r.execution_result_digest=e.execution_result_digest AND r.tenant_id=$3",&[&f.request.review_round_id,&new_id,&TENANT]).await.unwrap(),1);
            assert_eq!(f.admin.execute("UPDATE awr_team.review_decisions d SET bundle_hash=e.digest FROM awr_team.evidence e WHERE d.id=$1 AND e.id=$2 AND d.tenant_id=$3",&[&f.request.review_decision_id,&new_id,&TENANT]).await.unwrap(),1);
            f.request.evidence_id = new_id.to_owned();
            let before = facts(&f.config).await;
            let c0 = if after {
                close_ws(f, "reject-before-reconcile").await
            } else {
                admit(f, "before-reconcile").await
            };
            assert_eq!(before["approved"]["status"], "invalidated");
            assert!(c0.is_err());
            provision_operator(f).await;
            reconcile(f, "operator-review").await.unwrap();
            let p = facts(&f.config).await;
            let c = if after {
                close_ws(f, "accept-after-reconcile").await
            } else {
                admit(f, "after-reconcile").await
            };
            eprintln!(
                "\nR13 different bytes sim={sim} after_integration={after} report={} before_approval={} before_action={} after={} action={} writes={}",
                ev["execution_consistency"]["result_binding"]["status"],
                before["approved"]["status"],
                result(&c0),
                brief(&p),
                result(&c),
                counts(&f.admin).await
            );
            if p["approved"]["status"] != "invalidated" || c.is_ok() {
                bad.push((sim, after));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "Reconciliation credited a report that differs from the execution: {bad:?}"
    );
}

#[tokio::test]
async fn drifted_declared_result_cannot_erase_still_bound_failure() {
    let s = integrated(false).await;
    let f = &s.f;
    let original = &f.selection.candidate.manifest.entries[0].sha256;
    let ev = report(
        f,
        "active-red",
        json!({"passed":false,"check":"report","output_digest":original}),
    )
    .await;
    let before = facts(&f.config).await;
    assert_eq!(before["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("original-block").await,
        Err(PgError::EvidenceInvalid)
    ));
    let tamper=f.admin.execute("UPDATE awr_team.evidence SET execution_result_digest=repeat('b',64) WHERE tenant_id=$1 AND work_id='a' AND id=$2 AND execution_result_digest=$3 AND payload_json->>'output_digest'=$3 AND payload_json->>'delivery_candidate_digest'=$4 AND payload_json->>'passed'='false'",&[&TENANT,&ev,&original,&f.request.candidate_digest]).await.unwrap();
    assert_eq!(tamper, 1);
    let p = facts(&f.config).await;
    let c = s.try_finalize("result-field-change").await;
    eprintln!(
        "\nR13 result drift: candidate, check, passed=false, payload output and original hash unchanged; failed/EvidenceInvalid -> {} finalize={} writes={}",
        brief(&p),
        result(&c),
        counts(&f.admin).await
    );
    assert!(p["verified"]["status"] == "failed" && c.is_err());
}

#[tokio::test]
async fn valid_preexisting_manual_and_adapter_history_control() {
    let mut j = Job::new(DIRECT, false).await;
    j.contract.required_completion_stages = vec![Stage::ReleasedOrDelivered];
    j.contract.manual_attestation_policy = Some(ManualAttestationPolicy {
        allow_operator_recorded_release: true,
        ..Default::default()
    });
    j.set_contract().await;
    let store = DeliveryReleaseStore::from_config(j.cfg.clone());
    let first = store.record_release(&release(true)).await.unwrap();
    let first_stage = facts(&j.cfg).await;
    assert_eq!(first_stage["goal_closable"], true);
    assert_eq!(
        first_stage["released_or_delivered"]["automatically_verified"],
        false
    );
    let mut replacement = release(false);
    replacement.post_release_check_status = PostReleaseCheckStatus::Failed;
    store.record_release(&replacement).await.unwrap();
    let p = facts(&j.cfg).await;
    assert_eq!(
        p["missing_required_stages"],
        json!(["released_or_delivered"])
    );
    assert_eq!(
        p["released_or_delivered"]["history"][0]["release_id"],
        first.release_id
    );
    store.record_release(&release(false)).await.unwrap();
    let q = facts(&j.cfg).await;
    assert_eq!(q["goal_closable"], true);
    assert_eq!(q["released_or_delivered"]["automatically_verified"], true);
    eprintln!(
        "\nR13 release control: allowed manual auto=false -> failed postcheck {} -> successful adapter {}",
        brief(&p),
        brief(&q)
    );
}

#[tokio::test]
async fn json_pass_recovers_unnamed_and_negative_retest_control() {
    let s = integrated(false).await;
    let f = &s.f;
    let d = &f.selection.candidate.manifest.entries[0].sha256;
    report(f, "unknown-name", json!({"passed":false})).await;
    report(
        f,
        "unrelated-only",
        json!({"check":"other","passed":true,"output_digest":d}),
    )
    .await;
    let before = facts(&f.config).await;
    assert_eq!(before["verified"]["status"], "failed");
    report(
        f,
        "json-green",
        json!({"check":"report","passed":true,"output_digest":d}),
    )
    .await;
    let recovered = facts(&f.config).await;
    assert_eq!(recovered["goal_closable"], true);
    f.check("real-new-failure", V::Failed).await;
    let failed = facts(&f.config).await;
    assert_eq!(failed["verified"]["status"], "failed");
    f.check("real-green", V::Passed).await;
    s.try_finalize("finish-affiliated").await.unwrap();
    eprintln!(
        "\nR13 ordering control: unrelated alone={} required JSON={} new connector red={} fresh pass finalize=accepted",
        brief(&before),
        brief(&recovered),
        brief(&failed)
    );
}
