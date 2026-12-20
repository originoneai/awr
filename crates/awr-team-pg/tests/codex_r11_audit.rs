//! Standalone R11 invariants. Only shared AWR fixture modules are imported.
//! Every scenario gets a locally migrated schema. The service methods return real receipts.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/governance.rs"]
mod gov;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/delivery_acceptance.rs"]
mod source;

use awr_team::delivery::{
    DELIVERY_PROTOCOL, DELIVERY_PROTOCOL_VERSION, DeliveryEnvelope, DeliveryRecord, FactProvenance,
    FactSource, VerificationOutcome as O, VerificationRun,
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, INPUT, SUPERVISOR, WORKER};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use source::SourceFixture;
use tokio_postgres::{Client, Config};

fn hex(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn show<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "accepted".to_string(),
        Err(e) => format!("{e:?}"),
    }
}
fn blocked(p: &Value) -> bool {
    p["missing_required_stages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "approved")
        && p["goal_closable"] == false
}
async fn facts(c: &Config) -> Value {
    let v = json!(
        DeliveryReleaseStore::from_config(c.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    );
    assert_eq!(
        v["goal_closable"],
        v["missing_required_stages"].as_array().unwrap().is_empty()
    );
    v
}
async fn counts(db: &Client) -> (i64, i64, i64) {
    let row=db.query_one("SELECT (select count(*) from awr_team.review_decisions),(select count(*) from awr_team.delivery_integration_intents),(select count(*) from awr_team.completion_receipts)",&[]).await.unwrap();
    (row.get(0), row.get(1), row.get(2))
}
#[derive(Default)]
struct Audit(Vec<String>);
impl Audit {
    async fn record(&mut self, db: &Client, key: &str, want: &str, p: &Value, op: &str, ok: bool) {
        let (d, i, r) = counts(db).await;
        eprintln!(
            "R11\t{key}\t{}\t{want}\t{}\t{}\t{}\t{}\t{}\t{}\t{op}\t{d}\t{i}\t{r}",
            if ok { "PASS" } else { "FAIL" },
            p["approved"]["status"],
            p["verified"]["status"],
            p["verified"]["failed_checks"],
            p["verified"]["missing_required_checks"],
            p["missing_required_stages"],
            p["goal_closable"]
        );
        if !ok {
            self.0.push(key.to_owned())
        }
    }
    fn finish(self) {
        assert!(self.0.is_empty(), "violated invariants: {:?}", self.0)
    }
}
async fn call(
    store: &WorkstreamReadStore,
    token: &str,
    session: &str,
    k: &str,
    op: &str,
    mut args: Value,
) -> PgResult<Value> {
    args["session_id"] = json!(session);
    args["expected_session_version"] = json!("1");
    let prep = prepare(store, token, "a").await;
    store
        .commands()
        .execute(TENANT, PROJECT, token, command(&prep, k, op, args))
        .await
        .map(|reply| reply["receipt"]["data"].clone())
}
async fn selected_report(
    f: &Fixture,
    key: &str,
    mut payload: Value,
    attachment: Option<&str>,
) -> Value {
    payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    payload["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
    call(&f.reads,A,"session-a",key,"evidence.submit",json!({"payload":payload,"dirty_tree":false,"input_digest":INPUT,"artifact_text":attachment})).await.unwrap()
}
async fn admission(f: &Fixture, k: &str) -> PgResult<Value> {
    let mut req = f.request.clone();
    req.request_id = k.to_owned();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
        .await
}
async fn other_route(f: &Fixture) {
    let mapping = DeliveryConnectorMapping {
        connector_id: "aux-ci".into(),
        provider: "reference".into(),
        resource: f.selection.candidate.binding.target.resource.clone(),
        principal_actor_id: "integrator".into(),
        principal_client_id: "cli-worker".into(),
        fact_source: FactSource::AdapterObservation,
        enabled: true,
        source_locator: None,
    };
    let req = ConfigureDeliveryConnector {
        mapping,
        read_set: f.set.clone(),
        request_id: "r11-add-ci".into(),
        expected_connector_version: "0".into(),
    };
    f.store
        .configure_connector(TENANT, PROJECT, WORKER, req)
        .await
        .unwrap();
}
async fn aux(f: &Fixture, k: &str, outcome: O) {
    let reservation = ReserveDeliveryInspection {
        request_id: format!("hold-{k}"),
        read_set: f.set.clone(),
        connector_id: "aux-ci".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 90,
    };
    let res = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, reservation)
        .await
        .unwrap();
    let check = VerificationRun {
        check: "report".into(),
        run_id: k.into(),
        binding: f.selection.candidate.binding.clone(),
        result_artifact: (outcome == O::Passed)
            .then(|| f.selection.candidate.manifest.entries[0].clone()),
        outcome,
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://r11/{k}"),
            recorded_at_unix_ms: 100,
            observed_at_unix_ms: None,
        },
    };
    let envelope = DeliveryEnvelope {
        protocol: DELIVERY_PROTOCOL.to_owned(),
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        record: DeliveryRecord::Verification(check),
    };
    let request = IngestDeliveryFacts {
        request_id: format!("commit-{k}"),
        event_id: k.into(),
        inspection_id: res["data"]["inspection_id"].as_str().unwrap().into(),
        connector_id: "aux-ci".into(),
        read_set: f.set.clone(),
        records: vec![envelope],
    };
    let reply = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, request)
        .await
        .unwrap();
    assert_eq!(
        reply["data"]["observation_receipt"]["fact_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
async fn route(f: &Fixture, s: &SourceFixture, mode: &str, k: &str) -> PgResult<Value> {
    match mode {
        "prepare" => admission(f, k).await,
        "finalize" => s.try_finalize(k).await,
        "work" => {
            call(
                &f.reads,
                SUPERVISOR,
                "session-supervisor",
                k,
                "work.complete",
                json!({"context_complete":true,"evidence_id":f.request.evidence_id}),
            )
            .await
        }
        _ => unreachable!(),
    }
}
#[tokio::test]
async fn competing_head_clock_step() {
    let mut audit = Audit::default();
    for mode in ["prepare", "finalize", "work"] {
        for pending in [O::Running, O::Unknown] {
            let s = SourceFixture::new(false).await;
            let f = &s.f;
            if mode != "prepare" {
                f.integrate().await;
            }
            other_route(f).await;
            selected_report(
                f,
                "initial-failure",
                json!({"failed_checks":["report"]}),
                None,
            )
            .await;
            assert_eq!(facts(&f.config).await["verified"]["status"], "failed");
            f.check("older-green", O::Passed).await;
            aux(f, "last-green", O::Passed).await;
            assert_eq!(facts(&f.config).await["verified"]["status"], "satisfied");
            aux(f, "in-flight", pending.clone()).await;
            let k = format!("{mode}-{pending:?}");
            let before = counts(&f.admin).await;
            let p = facts(&f.config).await;
            let r = route(f, &s, mode, "at-real-time").await;
            audit
                .record(
                    &f.admin,
                    &format!("ordered-{k}"),
                    "missing, EvidenceInvalid, no write",
                    &p,
                    &show(&r),
                    p["verified"]["status"] == "missing"
                        && matches!(r, Err(PgError::EvidenceInvalid))
                        && counts(&f.admin).await == before,
                )
                .await;
            // This changes only the pending receipt's clock. Both green observations predate this inspection.
            assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at - interval '2 hours' WHERE event_id='in-flight'",&[]).await.unwrap(),1);
            let p = facts(&f.config).await;
            let r = route(f, &s, mode, "after-clock-step").await;
            eprintln!("CLOCK {k} {:?}", p["verified"]["runs"]);
            audit
                .record(
                    &f.admin,
                    &format!("backstep-{k}"),
                    "missing, EvidenceInvalid, no write",
                    &p,
                    &show(&r),
                    p["verified"]["status"] == "missing"
                        && matches!(r, Err(PgError::EvidenceInvalid))
                        && counts(&f.admin).await == before,
                )
                .await;
        }
    }
    audit.finish()
}
#[tokio::test]
async fn recovery_and_refailure() {
    let mut audit = Audit::default();
    for other in [false, true] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.integrate().await;
        other_route(f).await;
        f.check("red", O::Failed).await;
        aux(f, "green", O::Passed).await;
        aux(f, "busy", O::Unknown).await;
        f.admin.batch_execute("UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at - interval '1 hour' WHERE event_id='busy'").await.unwrap();
        let p = facts(&f.config).await;
        let r = s.try_finalize("before-retry").await;
        audit
            .record(
                &f.admin,
                &format!("no-competing-pass-{other}"),
                "missing, blocked",
                &p,
                &show(&r),
                p["verified"]["status"] == "missing" && matches!(r, Err(PgError::EvidenceInvalid)),
            )
            .await;
        aux(f, "red-again", O::Failed).await;
        let p = facts(&f.config).await;
        let r = s.try_finalize("after-refailure").await;
        audit
            .record(
                &f.admin,
                &format!("refailure-{other}"),
                "failed, blocked",
                &p,
                &show(&r),
                p["verified"]["status"] == "failed" && matches!(r, Err(PgError::EvidenceInvalid)),
            )
            .await;
        if other {
            f.check("real-recovery", O::Passed).await;
        } else {
            aux(f, "real-recovery", O::Passed).await;
        }
        let p = facts(&f.config).await;
        let r = s.try_finalize("after-fresh-pass").await;
        audit
            .record(
                &f.admin,
                &format!("fresh-pass-other-{other}"),
                "satisfied and one receipt",
                &p,
                &show(&r),
                r.is_ok() && p["goal_closable"] == true && counts(&f.admin).await.2 == 1,
            )
            .await;
    }
    audit.finish()
}

const BUILD: &str = "awr1.r11-job.3333333333333333333333333333333333333333333333333333333333333333";
const SIGN: &str = "awr1.r11-vote.4444444444444444444444444444444444444444444444444444444444444444";
const BLOB: &str = "Release inventory 11";
const STRICT: &str = "trusted_execution_and_review";
struct Project {
    _guard: std::sync::MutexGuard<'static, ()>,
    db: Client,
    name: String,
    cfg: Config,
    api: WorkstreamReadStore,
    old: bool,
    ch: String,
    ev: String,
    round: String,
}
impl Project {
    async fn fresh(policy: &str, old: bool, governed: bool, execution: bool) -> Self {
        let (_guard, db, name, api) = if governed {
            fixture::setup_with_specs(gov::files(&gov::candidate(
                "governed_enforce",
                gov::complete(),
            )))
            .await
        } else {
            fixture::setup().await
        };
        let cfg = common::with_app_role(&common::test_config(), &name);
        fixture::enable_writes(&db).await;
        db.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) SELECT tenant_id,'ci-r11','system','Packaging','active' FROM awr_team.actors WHERE id='reviewer';
   INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) SELECT tenant_id,project_id,'ci-r11','worker' FROM awr_team.project_memberships WHERE actor_id='reviewer';
   INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) SELECT tenant_id,project_id,actor_id,actor_id,'active' FROM awr_team.project_memberships WHERE actor_id in ('reviewer','agent') ON CONFLICT DO NOTHING;
   UPDATE awr_team.project_memberships SET role='developer',independent_review=true,membership_version=membership_version+1 WHERE actor_id='reviewer'").await.unwrap();
        for (who, client, tag, synthetic) in [
            ("ci-r11", "job-client", "r11-job", BUILD),
            ("reviewer", "vote-client", "r11-vote", SIGN),
        ] {
            let auth = workstream_credential_hash(synthetic).unwrap();
            db.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) values ($1,$2,$3,$4,$5)",&[&TENANT,&tag,&who,&client,&auth]).await.unwrap();
            db.execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
    SELECT tenant_id,project_id,$1,scope_id,work_id,$2,$3,$1,state,workstream_id,ownership_version FROM awr_team.sessions WHERE id='session-a'",&[&tag,&who,&client]).await.unwrap();
            db.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
    SELECT tenant_id,project_id,$1,$2,workstream_id,authority_version,true,true FROM awr_team.workstream_grants WHERE client_id='cli-a'",&[&who,&client]).await.unwrap();
        }
        let mut w: awr_team::WorkContract = serde_json::from_value(
            prepare(&api, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        if w.completion_policy != policy {
            assert!(!governed);
            w.completion_policy = policy.into();
            w.required_completion_stages = vec![
                awr_team::CompletionStage::Verified,
                awr_team::CompletionStage::Approved,
            ];
            w.validate().unwrap();
            db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(w),&w.hash().unwrap()]).await.unwrap();
        }
        let ch = w.hash().unwrap();
        if old {
            db.batch_execute("UPDATE awr_team.workstream_modes SET enabled=false")
                .await
                .unwrap();
        }
        let mut t = Self {
            _guard,
            db,
            name,
            cfg,
            api,
            old,
            ch,
            ev: String::new(),
            round: String::new(),
        };
        if execution {
            t.job("pkg-run", "a", 1).await;
        }
        t.ev = t
            .report(
                "evidence",
                json!({"check":"report","passed":true,"output_digest":hex(BLOB)}),
                execution.then_some("pkg-run"),
                Some(BLOB),
            )
            .await;
        t.round = t.open("initial-round").await;
        t
    }
    async fn job(&self, id: &str, work: &str, fence: i64) {
        self.db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,scope_id,fence,contract_hash,executor_actor_id,input_digest,state,result_digest,coordinator_epoch)
    VALUES ($1,$2,$3,$4,'main',$5,$6,'ci-r11',$7,'succeeded',$8,'epoch-a')",&[&TENANT,&PROJECT,&id,&work,&fence,&self.ch,&INPUT,&hex(BLOB)]).await.unwrap();
    }
    fn legacy(&self) -> ReviewStore {
        ReviewStore::from_config(self.cfg.clone())
    }
    async fn report(&self, k: &str, v: Value, job: Option<&str>, bytes: Option<&str>) -> String {
        if self.old {
            return self
                .legacy()
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "ci-r11",
                    "a",
                    &self.ch,
                    None,
                    &v,
                    bytes.map(str::as_bytes),
                    Some(INPUT),
                    false,
                    job,
                )
                .await
                .unwrap()
                .id;
        }
        call(&self.api,BUILD,"r11-job",k,"evidence.submit",json!({"input_digest":INPUT,"dirty_tree":false,"artifact_text":bytes,"payload":v,"execution_id":job})).await.unwrap()["evidence_id"].as_str().unwrap().to_string()
    }
    async fn open(&self, k: &str) -> String {
        if self.old {
            return self
                .legacy()
                .open_review(TENANT, PROJECT, "agent", "a", &self.ev)
                .await
                .unwrap()
                .id;
        }
        call(
            &self.api,
            A,
            "session-a",
            k,
            "review.open",
            json!({"evidence_id":self.ev}),
        )
        .await
        .unwrap()["round_id"]
            .as_str()
            .unwrap()
            .into()
    }
    async fn vote(&self, k: &str, decision: &str) -> PgResult<()> {
        if self.old {
            return self
                .legacy()
                .decide_review(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    &self.round,
                    decision,
                    "Checked inventory references.",
                )
                .await
                .map(|_| ());
        }
        call(&self.api,SIGN,"r11-vote",k,"review.decide",json!({"round_id":self.round,"decision":decision,"reason":"Reviewed package inventory against the shipping criteria."})).await.map(|_|())
    }
    async fn close(&self, k: &str) -> PgResult<()> {
        if self.old {
            return self
                .legacy()
                .complete(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    "vote-client",
                    k,
                    "a",
                    "main",
                    &self.ev,
                    None,
                    true,
                )
                .await
                .map(|_| ());
        }
        call(
            &self.api,
            A,
            "session-a",
            k,
            "work.complete",
            json!({"evidence_id":self.ev,"context_complete":true}),
        )
        .await
        .map(|_| ())
    }
    async fn accepted(policy: &str, old: bool) -> Self {
        let t = Self::fresh(policy, old, false, true).await;
        t.vote("sign", "approve").await.unwrap();
        assert_eq!(facts(&t.cfg).await["goal_closable"], true);
        t
    }
    async fn update(&self, sql: &str) {
        assert_eq!(self.db.execute(sql, &[]).await.unwrap(), 1, "{sql}")
    }
}
#[tokio::test]
async fn human_policy_controls() {
    let mut audit = Audit::default();
    for old in [true, false] {
        for (policy, exec, allowed) in [
            ("review", false, false),
            ("ordinary_confirm", false, true),
            ("review", true, true),
            ("independent_review", true, true),
            (STRICT, true, true),
            ("trusted_execution_and_author_self_review", true, true),
        ] {
            let t = Project::fresh(policy, old, false, exec).await;
            t.vote("review-ok", "approve").await.unwrap();
            let p = facts(&t.cfg).await;
            let r = t.close("finish").await;
            audit
                .record(
                    &t.db,
                    &format!("control-{policy}-exec-{exec}-legacy-{old}"),
                    if allowed {
                        "close, one receipt"
                    } else {
                        "history only, no receipt"
                    },
                    &p,
                    &show(&r),
                    p["approved"]["status"] == "satisfied"
                        && p["goal_closable"] == allowed
                        && r.is_ok() == allowed
                        && counts(&t.db).await.2 == i64::from(allowed),
                )
                .await;
        }
    }
    audit.finish()
}
#[tokio::test]
async fn binding_at_consumption() {
    let mut audit = Audit::default();
    for old in [false, true] {
        for (label, mutation) in [
            (
                "foreign-decision",
                "UPDATE awr_team.review_decisions SET work_id='c'",
            ),
            (
                "wrong-decision-bundle",
                "UPDATE awr_team.review_decisions SET bundle_hash=repeat('8',64)",
            ),
            (
                "rejected-decision",
                "UPDATE awr_team.review_decisions SET decision='reject'",
            ),
            ("no-decision", "DELETE FROM awr_team.review_decisions"),
            (
                "wrong-round-result",
                "UPDATE awr_team.review_rounds SET execution_result_digest=repeat('7',64)",
            ),
            (
                "wrong-round-artifact",
                "UPDATE awr_team.review_rounds SET artifact_digest=repeat('9',64)",
            ),
            (
                "wrong-round-exec",
                "UPDATE awr_team.review_rounds SET execution_id='nonexistent-execution'",
            ),
            (
                "wrong-length",
                "UPDATE awr_team.artifacts SET byte_length=byte_length+1 WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a' AND execution_id='pkg-run')",
            ),
            (
                "foreign-execution",
                "UPDATE awr_team.executions SET work_id='c'",
            ),
            (
                "detached-artifact",
                "UPDATE awr_team.evidence SET artifact_id=NULL",
            ),
            (
                "tampered-content",
                "UPDATE awr_team.artifacts SET content=decode('525252','hex') WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a' AND execution_id='pkg-run')",
            ),
        ] {
            let t = Project::accepted("independent_review", old).await;
            t.update(mutation).await;
            let p = facts(&t.cfg).await;
            let r = t.close("consume").await;
            let ok = blocked(&p) && r.is_err() && counts(&t.db).await.2 == 0;
            audit
                .record(
                    &t.db,
                    &format!("{label}-legacy-{old}"),
                    "approval blocked, refuse, zero receipts",
                    &p,
                    &show(&r),
                    ok,
                )
                .await;
        }
    }
    audit.finish()
}
#[tokio::test]
async fn decision_admission() {
    let mut audit = Audit::default();
    for old in [false, true] {
        for (tag, edit, allow) in [
            (
                "unpinned-match",
                "UPDATE awr_team.review_rounds SET evidence_id=NULL",
                true,
            ),
            (
                "unpinned-empty",
                "UPDATE awr_team.review_rounds SET evidence_id=NULL,bundle_hash=''",
                false,
            ),
            (
                "unpinned-orphan",
                "UPDATE awr_team.review_rounds SET evidence_id=NULL,bundle_hash=repeat('5',64)",
                false,
            ),
            (
                "pinned-orphan",
                "UPDATE awr_team.review_rounds SET bundle_hash=repeat('5',64)",
                false,
            ),
            (
                "pinned-empty",
                "UPDATE awr_team.review_rounds SET bundle_hash=''",
                false,
            ),
            (
                "pinned-foreign",
                "UPDATE awr_team.evidence SET work_id='c'",
                false,
            ),
            (
                "pinned-drift",
                "UPDATE awr_team.evidence SET payload_json=payload_json || '{\"revision\":2}'::jsonb",
                false,
            ),
            (
                "unpinned-drift",
                "UPDATE awr_team.evidence SET payload_json=payload_json || '{\"revision\":2}'::jsonb",
                false,
            ),
        ] {
            let t = Project::fresh(STRICT, old, false, true).await;
            if tag == "unpinned-drift" {
                t.update("UPDATE awr_team.review_rounds SET evidence_id=NULL")
                    .await;
            }
            t.update(edit).await;
            let r = t.vote("try-approval", "approve").await;
            let p = facts(&t.cfg).await;
            let ok = r.is_ok() == allow
                && counts(&t.db).await.0 == i64::from(allow)
                && p["goal_closable"] == allow;
            audit
                .record(
                    &t.db,
                    &format!("vote-{tag}-legacy-{old}"),
                    if allow {
                        "valid historical vote"
                    } else {
                        "refuse, no approval decision"
                    },
                    &p,
                    &show(&r),
                    ok,
                )
                .await;
            if !old && r.is_err() {
                assert!(t.vote("return-to-author", "reject").await.is_ok());
            }
        }
    }
    audit.finish()
}

#[tokio::test]
async fn governed_scope_change_without_sql_drift() {
    let mut audit = Audit::default();
    let mut t = Project::fresh("review", false, true, true).await;
    t.vote("approve-v1", "approve").await.unwrap();
    let old = gov::admission_read(&t.api, A, "a").await.unwrap();
    let p = facts(&t.cfg).await;
    assert_eq!(p["goal_closable"], true);
    let mut g = gov::candidate("governed_enforce", gov::complete());
    let mut def = json!(g.works[0].definition.as_ref().unwrap());
    def["deliverable"] = json!("Inventory plus a compatibility table for every exported format");
    g.works[0].definition = Some(serde_json::from_value(def).unwrap());
    gov::publish(&t.name, Some(&g)).await.unwrap();
    let new = gov::admission_read(&t.api, A, "a").await.unwrap();
    assert_ne!(old["binding_fingerprint"], new["binding_fingerprint"]);
    let p = facts(&t.cfg).await;
    assert_eq!(p["contract_hash"], t.ch);
    let r = t.close("try-v1").await;
    audit
        .record(
            &t.db,
            "changed-definition",
            "old approval not closable, ReviewRequired",
            &p,
            &show(&r),
            blocked(&p) && matches!(r, Err(PgError::ReviewRequired)),
        )
        .await;
    t.round = t.open("round-v2").await;
    t.vote("approve-v2", "approve").await.unwrap();
    let p = facts(&t.cfg).await;
    let r = t.close("finish-v2").await;
    audit
        .record(
            &t.db,
            "fresh-definition",
            "new review closes",
            &p,
            &show(&r),
            p["goal_closable"] == true && r.is_ok(),
        )
        .await;
    audit.finish()
}
#[tokio::test]
async fn governed_concurrent_return() {
    let mut audit = Audit::default();
    let mut t = Project::fresh("review", false, true, true).await;
    let early = t.round.clone();
    t.round = t.open("other-review").await;
    t.vote("second-approves", "approve").await.unwrap();
    assert_eq!(facts(&t.cfg).await["goal_closable"], true);
    // A delayed response to the first round registers an unresolved blocker on the same evidence.
    let late=call(&t.api,SIGN,"r11-vote","late-return","review.return",json!({
 "round_id":early,"reason":"The export missed an inventory row.",
 "findings":[{"finding_key":"MissingRow","summary":"The inventory omits a shipped file","criterion":"verified",
 "counterexample":{"given":"Two entries with different extensions","when":"Generate inventory","then":"Only one extension appears"}}]})).await.unwrap();
    eprintln!("RETURN {late}");
    assert_eq!(late["findings"]["open_blocking"], json!(["MissingRow"]));
    let p = facts(&t.cfg).await;
    let r = t.close("held").await;
    audit
        .record(
            &t.db,
            "open-blocker",
            "not closable, FindingsBlock",
            &p,
            &show(&r),
            blocked(&p) && matches!(r, Err(PgError::FindingsBlock { .. })),
        )
        .await;
    t.round = t.open("verify-both-files").await;
    call(&t.api,SIGN,"r11-vote","settled","review.accept",json!({"round_id":t.round,"reason":"Verified all file types.",
 "resolutions":[{"finding_key":"MissingRow","resolution":"Both extensions are present in the complete export."}]})).await.unwrap();
    let p = facts(&t.cfg).await;
    let r = t.close("resolved").await;
    audit
        .record(
            &t.db,
            "blocker-resolved",
            "closable and accepted",
            &p,
            &show(&r),
            p["goal_closable"] == true && r.is_ok(),
        )
        .await;
    audit.finish()
}
#[tokio::test]
async fn secondary_integrity() {
    let mut audit = Audit::default();
    for old in [true, false] {
        for case in [
            "red-rewritten",
            "green-rewritten",
            "missing-log",
            "foreign-job",
            "valid-retry",
            "mixed-retry",
        ] {
            let t = Project::accepted(STRICT, old).await;
            let red = t
                .report(
                    "defect",
                    json!({"check":"report","passed":false,"output_digest":hex(BLOB)}),
                    None,
                    None,
                )
                .await;
            assert_eq!(facts(&t.cfg).await["verified"]["status"], "failed");
            assert!(matches!(
                t.close("confirm-failing").await,
                Err(PgError::EvidenceInvalid)
            ));
            if case == "red-rewritten" {
                assert_eq!(t.db.execute("UPDATE awr_team.evidence SET payload_json=jsonb_set(payload_json,'{passed}','true') WHERE id=$1",&[&red]).await.unwrap(),1);
            } else {
                let mut body = json!({"passed":true,"check":"report","output_digest":hex(BLOB)});
                if case == "mixed-retry" {
                    body["failed_checks"] = json!(["lint"]);
                }
                let retry = t
                    .report(
                        "retest",
                        body,
                        Some("pkg-run"),
                        Some("secondary check transcript"),
                    )
                    .await;
                let change = match case {
                    "green-rewritten" | "mixed-retry" => {
                        Some("UPDATE awr_team.evidence SET digest=repeat('1',64) WHERE id=$1")
                    }
                    "missing-log" => Some(
                        "UPDATE awr_team.artifacts SET content=NULL WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE id=$1)",
                    ),
                    "foreign-job" => {
                        t.job("c-job", "c", 2).await;
                        Some("UPDATE awr_team.evidence SET execution_id='c-job' WHERE id=$1")
                    }
                    _ => None,
                };
                if let Some(sql) = change {
                    assert_eq!(t.db.execute(sql, &[&retry]).await.unwrap(), 1);
                }
            }
            let p = facts(&t.cfg).await;
            let r = t.close("re-evaluate").await;
            let allow = case == "valid-retry";
            let ok = if allow {
                p["goal_closable"] == true && r.is_ok()
            } else {
                p["verified"]["status"] == "failed"
                    && matches!(r, Err(PgError::EvidenceInvalid))
                    && counts(&t.db).await.2 == 0
                    && p["verified"]["failed_checks"]
                        .as_array()
                        .is_some_and(|v| v.contains(&json!("report")))
            };
            eprintln!("TRACE {case} legacy={old} runs={}", p["verified"]["runs"]);
            audit
                .record(
                    &t.db,
                    &format!("secondary-{case}-legacy-{old}"),
                    if allow {
                        "fresh pass closes"
                    } else {
                        "report stays failed, no receipt"
                    },
                    &p,
                    &show(&r),
                    ok,
                )
                .await;
        }
    }
    audit.finish()
}
#[tokio::test]
async fn selected_negative_rewrite() {
    let mut audit = Audit::default();
    for mode in ["prepare", "finalize", "work"] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        if mode == "prepare" {
            f.check("green-base", O::Passed).await;
        } else {
            f.integrate().await;
        }
        let bad = selected_report(
            f,
            "negative",
            json!({"passed":false,"check":"report"}),
            None,
        )
        .await;
        let before = counts(&f.admin).await;
        assert!(matches!(
            route(f, &s, mode, "confirm-negative").await,
            Err(PgError::EvidenceInvalid)
        ));
        assert_eq!(f.admin.execute("UPDATE awr_team.evidence SET payload_json=jsonb_set(payload_json,'{passed}','true') WHERE id=$1",&[&bad["evidence_id"].as_str().unwrap()]).await.unwrap(),1);
        let p = facts(&f.config).await;
        let r = route(f, &s, mode, "edited-negative").await;
        eprintln!(
            "TRACE {mode} edited failure {} runs={}",
            bad["evidence_id"], p["verified"]["runs"]
        );
        audit
            .record(
                &f.admin,
                &format!("mutated-negative-{mode}"),
                "report remains failed, no write",
                &p,
                &show(&r),
                p["verified"]["status"] == "failed"
                    && matches!(r, Err(PgError::EvidenceInvalid))
                    && counts(&f.admin).await == before,
            )
            .await;
    }
    audit.finish()
}

#[tokio::test]
async fn agent_round_after_integration() {
    let mut audit = Audit::default();
    for (key, edit) in [
        ("agent-clean", ""),
        (
            "agent-decision-other-bundle",
            "UPDATE awr_team.review_decisions SET bundle_hash=repeat('2',64)",
        ),
        (
            "agent-decision-other-work",
            "UPDATE awr_team.review_decisions SET work_id='c'",
        ),
        (
            "agent-reviewer-is-executor",
            "UPDATE awr_team.review_decisions SET reviewer_actor_id='agent'",
        ),
        (
            "agent-identical-client",
            "UPDATE awr_team.review_decisions SET reviewer_client_id='cli-a'",
        ),
        (
            "agent-wrong-basis",
            "UPDATE awr_team.review_decisions SET independence_kind='team_independent',approval_basis='human_independent_review'",
        ),
        (
            "agent-round-unpinned",
            "UPDATE awr_team.review_rounds SET evidence_id=NULL",
        ),
        (
            "agent-drifted-scope",
            "UPDATE awr_team.review_rounds SET governance_binding=repeat('c',64)",
        ),
        (
            "agent-receipt-drift",
            "UPDATE awr_team.execution_receipts SET digest=repeat('6',64) WHERE receipt_kind='caller_asserted'",
        ),
        (
            "agent-owner-drift",
            "UPDATE awr_team.executions SET ownership_version=ownership_version+1 WHERE work_id='a'",
        ),
    ] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.integrate().await;
        assert_eq!(facts(&f.config).await["goal_closable"], true);
        if !edit.is_empty() {
            assert_eq!(f.admin.execute(edit, &[]).await.unwrap(), 1);
        }
        let p = facts(&f.config).await;
        let r = s.try_finalize("close-reviewed-candidate").await;
        let ok = if edit.is_empty() {
            r.is_ok() && p["goal_closable"] == true
        } else {
            blocked(&p) && r.is_err() && counts(&f.admin).await.2 == 0
        };
        audit
            .record(
                &f.admin,
                key,
                if edit.is_empty() {
                    "valid approval closes"
                } else {
                    "approval blocked, no final receipt"
                },
                &p,
                &show(&r),
                ok,
            )
            .await;
    }
    audit.finish()
}
#[tokio::test]
async fn simulated_policy_no_upgrade() {
    let mut audit = Audit::default();
    for bad in [false, true] {
        let s = SourceFixture::new(true).await;
        let f = &s.f;
        f.integrate().await;
        let baseline = facts(&f.config).await;
        assert_eq!(baseline["approved"]["status"], "simulated_only");
        assert!(blocked(&baseline));
        if bad {
            // A later imported decision lacking any simulated member basis must not upgrade a simulated contract.
            assert_eq!(f.admin.execute("INSERT INTO awr_team.review_decisions(tenant_id,project_id,id,review_round_id,work_id,bundle_hash,reviewer_actor_id,decision,reason,independence_kind,approval_basis,reviewer_client_id,created_at)
    SELECT tenant_id,project_id,'unsupported-decision',review_round_id,work_id,bundle_hash,reviewer_actor_id,'approve','Imported vote','agent_review','agent_review',reviewer_client_id,created_at + interval '1 second' FROM awr_team.review_decisions WHERE id=$1",&[&f.request.review_decision_id]).await.unwrap(),1);
        }
        let p = facts(&f.config).await;
        let r = s.try_finalize("close-simulation").await;
        audit
            .record(
                &f.admin,
                if bad {
                    "simulated-plus-agent"
                } else {
                    "simulated-clean"
                },
                "never human-grade closable, only valid simulated receipt",
                &p,
                &show(&r),
                blocked(&p) && p["approved"]["status"] != "satisfied" && r.is_ok() != bad,
            )
            .await;
    }
    audit.finish()
}
#[tokio::test]
async fn selected_manifest_replacement() {
    let mut audit = Audit::default();
    let notes = "Ship manual for archive eleven";
    let s = SourceFixture::new_with_extra(false, Some(notes)).await;
    let f = &s.f;
    f.integrate().await;
    let p = facts(&f.config).await;
    assert_eq!(p["goal_closable"], true);
    let withdrawn: String = f
        .admin
        .query_one(
            "SELECT id FROM awr_team.evidence WHERE output_digest=$1",
            &[&hex(notes)],
        )
        .await
        .unwrap()
        .get(0);
    f.admin
        .query_one(
            "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let state:String=f.admin.query_one("SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Recheck the shipped manual')",&[&TENANT,&PROJECT,&withdrawn]).await.unwrap().get(0);
    assert_eq!(state, "revoked");
    for (key, body) in [
        ("uncovered", None),
        (
            "foreign-copy",
            Some(json!({"delivery_candidate_digest":hex("other")})),
        ),
        (
            "correct-copy",
            Some(json!({"delivery_candidate_digest":f.request.candidate_digest})),
        ),
    ] {
        if let Some(mut payload) = body {
            payload["output_digest"] = json!(hex(notes));
            payload["description"] = json!("Manual verified");
            call(&f.reads,A,"session-a",&format!("upload-{key}"),"evidence.submit",json!({"payload":payload,"artifact_text":notes,"input_digest":INPUT,"dirty_tree":false})).await.unwrap();
        }
        let p = facts(&f.config).await;
        let r = s.try_finalize(key).await;
        let yes = key == "correct-copy";
        audit
            .record(
                &f.admin,
                key,
                if yes {
                    "valid replacement closes"
                } else {
                    "incomplete selected manifest held"
                },
                &p,
                &show(&r),
                p["goal_closable"] == yes
                    && r.is_ok() == yes
                    && counts(&f.admin).await.2 == i64::from(yes),
            )
            .await;
    }
    audit.finish()
}
#[tokio::test]
async fn ordinary_explicit_approval_integrity() {
    let mut audit = Audit::default();
    for (case, edit) in [
        (
            "missing-bundle",
            "UPDATE awr_team.review_rounds SET evidence_id=NULL,bundle_hash=''",
        ),
        (
            "foreign-vote",
            "UPDATE awr_team.review_decisions SET work_id='c'",
        ),
        (
            "unrelated-bundle",
            "UPDATE awr_team.review_decisions SET bundle_hash=repeat('e',64)",
        ),
    ] {
        let t = Project::fresh("ordinary_confirm", false, false, false).await;
        if case == "missing-bundle" {
            t.update(edit).await;
        }
        let r = t.vote("vote", "approve").await;
        if case != "missing-bundle" {
            t.update(edit).await;
        }
        let p = facts(&t.cfg).await;
        assert!(
            p["required_completion_stages"]
                .as_array()
                .unwrap()
                .contains(&json!("approved"))
        );
        let finish = t.close("confirm-without-review").await;
        audit.record(&t.db,&format!("ordinary-{case}"),"unrelated decision cannot supply required approved stage; separate human confirmation permitted",&p,&format!("vote={} confirm={}",show(&r),show(&finish)),blocked(&p)&&finish.is_ok()).await;
    }
    audit.finish()
}
#[tokio::test]
async fn trusted_selection_without_repository_route() {
    use awr_team::delivery::{ArtifactEntry, ArtifactManifest};
    let mut audit = Audit::default();
    for (key, edit) in [
        ("trusted-selected-control", ""),
        ("trusted-legacy-selected-control", ""),
        ("trusted-selected-revoked-member", ""),
        ("trusted-legacy-selected-revoked-member", ""),
        (
            "trusted-selected-unpin",
            "UPDATE awr_team.review_rounds SET evidence_id=NULL WHERE state='approved'",
        ),
        (
            "trusted-selected-exec",
            "UPDATE awr_team.review_rounds SET execution_id=NULL WHERE state='approved'",
        ),
        (
            "trusted-selected-decision",
            "UPDATE awr_team.review_decisions SET work_id='c'",
        ),
    ] {
        let mut t = Project::fresh(STRICT, false, false, true).await;
        t.update("UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a'")
            .await;
        let prep = prepare(&t.api, A, "a").await;
        let lock=call(&t.api,A,"session-a","acquire","task.claim_available",json!({"expected_responsibility_version":prep["data"]["responsibility"]["version"],"expected_work_version":prep["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":1200})).await.unwrap();
        let set = integration_fixture::set(&prepare(&t.api, A, "a").await);
        let note = "Export notes";
        let inventory = ArtifactManifest {
            entries: vec![
                ArtifactEntry {
                    artifact_id: "release-inventory".into(),
                    byte_length: BLOB.len().to_string(),
                    sha256: hex(BLOB),
                    locator: "artifact:inventory.csv".into(),
                },
                ArtifactEntry {
                    artifact_id: "notes".into(),
                    byte_length: note.len().to_string(),
                    sha256: hex(note),
                    locator: "artifact:notes.txt".into(),
                },
            ],
        };
        let req=SelectDeliveryCandidate{request_id:"publish-inventory".into(),read_set:set.clone(),session_id:"session-a".into(),claim_id:lock["claim_id"].as_str().unwrap().into(),fence:lock["fence"].as_str().unwrap().into(),lease_version:lock["lease_version"].as_str().unwrap().into(),expected_selected_digest:None,
     candidate:serde_json::from_value(json!({"binding":{"tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","work_id":"a","workstream_id":set.workstream_id,"candidate_id":"inventory","candidate_version":"1","contract_hash":t.ch,"manifest_digest":inventory.digest().unwrap(),"required_checks":["report"],"target":{"resource":"fixture://r11-manual","reference":"main","precondition":{"kind":"missing"}}},"manifest":inventory})).unwrap()};
        let candidate = req.candidate.binding.digest().unwrap();
        DeliverySyncStore::from_config(t.cfg.clone())
            .select_candidate(TENANT, PROJECT, A, req)
            .await
            .unwrap();
        t.ev=t.report("selected-report",json!({"delivery_candidate_digest":candidate,"check":"report","passed":true,"output_digest":hex(BLOB)}),Some("pkg-run"),Some(BLOB)).await;
        let aux_id = t
            .report(
                "inventory-notes",
                json!({"delivery_candidate_digest":candidate,"output_digest":hex(note)}),
                None,
                Some(note),
            )
            .await;
        t.round = t.open("review-selected").await;
        t.vote("accept-selected", "approve").await.unwrap();
        let green = facts(&t.cfg).await;
        assert_eq!(green["approved"]["status"], "satisfied");
        if !edit.is_empty() {
            t.update(edit).await;
        }
        if key.contains("legacy") {
            t.old = true;
            t.db.batch_execute("UPDATE awr_team.workstream_modes SET enabled=false")
                .await
                .unwrap();
        }
        if key.ends_with("-revoked-member") {
            t.db.query_one(
                "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
            let withdrawal:String=t.db.query_one("SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Withdraw obsolete file')",&[&TENANT,&PROJECT,&aux_id]).await.unwrap().get(0);
            assert_eq!(withdrawal, "revoked");
        }
        let p = facts(&t.cfg).await;
        let r = t.close("settle-selected").await;
        let ok = if key.ends_with("control") {
            r.is_ok() && !blocked(&p)
        } else {
            r.is_err() && blocked(&p) && counts(&t.db).await.2 == 0
        };
        audit
            .record(
                &t.db,
                key,
                if key.ends_with("control") {
                    "correct pins satisfy approval and permit completion"
                } else {
                    "approval held, no receipt"
                },
                &p,
                &show(&r),
                ok,
            )
            .await;
    }
    audit.finish()
}

#[tokio::test]
async fn forward_then_backward_and_fresh_pass() {
    let mut audit = Audit::default();
    for check in ["report", "optional-lint"] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.integrate().await;
        other_route(f).await;
        let required = check == "report";

        for (id, outcome) in [
            ("future", O::Running),
            ("failure", O::Failed),
            ("resolved", O::Passed),
        ] {
            let run = VerificationRun {
                check: check.into(),
                run_id: id.into(),
                binding: f.selection.candidate.binding.clone(),
                result_artifact: (outcome == O::Passed)
                    .then(|| f.selection.candidate.manifest.entries[0].clone()),
                outcome,
                provenance: FactProvenance {
                    source: FactSource::AdapterObservation,
                    reference: format!("fixture://r11/schedule/{id}"),
                    recorded_at_unix_ms: 9000,
                    observed_at_unix_ms: None,
                },
            };
            f.ingest_record(id, DeliveryRecord::Verification(run)).await;
            if id == "future" {
                assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at+interval '1 day' WHERE event_id='future'",&[]).await.unwrap(),1);
            }
            let p = facts(&f.config).await;
            let expected = match id {
                "failure" => "failed",
                "future" if required => "missing",
                _ => "satisfied",
            };
            let op = if id == "failure" || (id == "future" && required) || id == "resolved" {
                Some(s.try_finalize(&format!("attempt-{id}")).await)
            } else {
                None
            };
            let ok = p["verified"]["status"] == expected
                && op
                    .as_ref()
                    .is_none_or(|r| r.is_ok() == (expected == "satisfied"));
            audit
                .record(
                    &f.admin,
                    &format!("future-{check}-{id}"),
                    expected,
                    &p,
                    &op.as_ref().map(show).unwrap_or("read".into()),
                    ok,
                )
                .await;
        }
    }
    audit.finish()
}
#[tokio::test]
async fn unselected_human_independence() {
    let mut audit = Audit::default();
    for (key, edit) in [
        (
            "same-person",
            "UPDATE awr_team.review_decisions SET reviewer_person_id='agent'",
        ),
        (
            "same-actor",
            "UPDATE awr_team.review_decisions SET reviewer_actor_id='agent'",
        ),
        (
            "wrong-kind",
            "UPDATE awr_team.review_decisions SET independence_kind='agent_review',approval_basis='agent_review'",
        ),
        (
            "wrong-basis",
            "UPDATE awr_team.review_decisions SET approval_basis='human_author_self_review'",
        ),
    ] {
        let t = Project::accepted("independent_review", false).await;
        t.update(edit).await;
        let p = facts(&t.cfg).await;
        let r = t.close("acceptance").await;
        audit
            .record(
                &t.db,
                &format!("independence-{key}"),
                "independent approval required, no receipt",
                &p,
                &show(&r),
                blocked(&p) && r.is_err(),
            )
            .await;
    }
    audit.finish()
}
#[tokio::test]
async fn invalid_old_target_cannot_hide_failure() {
    let mut audit = Audit::default();
    for kind in [
        "governance",
        "vote",
        "round",
        "artifact-length",
        "independence",
    ] {
        let t = Project::accepted("independent_review", false).await;
        t.job("new-generation", "a", 2).await;
        t.update(
            "UPDATE awr_team.executions SET result_digest=repeat('f',64) WHERE id='new-generation'",
        )
        .await;
        let failed = t
            .report(
                "fresh-negative",
                json!({"output_digest":"f".repeat(64),"failed_checks":["report"]}),
                Some("new-generation"),
                None,
            )
            .await;
        let base = facts(&t.cfg).await;
        assert_eq!(base["implemented"]["execution_id"], "new-generation");
        assert_eq!(base["verified"]["status"], "satisfied");
        t.update(match kind {
            "governance" => "UPDATE awr_team.review_rounds SET governance_binding=repeat('a',64)",
            "vote" => "UPDATE awr_team.review_decisions SET work_id='c'",
            "round" => "UPDATE awr_team.review_rounds SET execution_result_digest=repeat('b',64)",
            "artifact-length" => "UPDATE awr_team.artifacts SET byte_length=byte_length+1 WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a' AND execution_id='pkg-run')",
            _ => "UPDATE awr_team.review_decisions SET reviewer_person_id='agent'",
        })
        .await;
        let p = facts(&t.cfg).await;
        let visible = p["verified"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == failed);
        audit
            .record(
                &t.db,
                &format!("retarget-{kind}"),
                "invalid approval cannot obscure failed new execution",
                &p,
                &format!("failure-visible={visible}"),
                visible && blocked(&p) && p["verified"]["status"] == "failed",
            )
            .await;
    }
    audit.finish()
}

#[tokio::test]
async fn sole_attachment_recovery() {
    let mut audit = Audit::default();
    for old in [false, true] {
        for drift in ["control", "missing-bytes", "wrong-bytes", "missing-link"] {
            let t = Project::accepted(STRICT, old).await;
            t.report(
                "red",
                json!({"passed":false,"check":"report","output_digest":hex(BLOB)}),
                None,
                None,
            )
            .await;
            assert!(matches!(
                t.close("first").await,
                Err(PgError::EvidenceInvalid)
            ));
            let body = json!({"passed":true,"check":"report"});
            let refused = if old {
                t.legacy()
                    .record_evidence(
                        TENANT,
                        PROJECT,
                        "ci-r11",
                        "a",
                        &t.ch,
                        None,
                        &body,
                        None,
                        Some(INPUT),
                        false,
                        None,
                    )
                    .await
                    .map(|_| ())
            } else {
                call(
                    &t.api,
                    BUILD,
                    "r11-job",
                    "no-output",
                    "evidence.submit",
                    json!({"input_digest":INPUT,"dirty_tree":false,"payload":body}),
                )
                .await
                .map(|_| ())
            };
            assert!(matches!(refused, Err(PgError::EvidenceInvalid)));
            let id = t.report("retest", body, None, Some(BLOB)).await;
            let stmt = match drift {
                "missing-bytes" => Some(
                    "UPDATE awr_team.artifacts SET content=NULL WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE id=$1)",
                ),
                "wrong-bytes" => Some(
                    "UPDATE awr_team.artifacts SET content=decode('61','hex') WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE id=$1)",
                ),
                "missing-link" => Some("UPDATE awr_team.evidence SET artifact_id=NULL WHERE id=$1"),
                _ => None,
            };
            assert_eq!(facts(&t.cfg).await["verified"]["status"], "satisfied");
            if let Some(sql) = stmt {
                assert_eq!(t.db.execute(sql, &[&id]).await.unwrap(), 1);
            }
            let p = facts(&t.cfg).await;
            let r = t.close("reconsider").await;
            let good = stmt.is_none();
            let ok = if good {
                p["goal_closable"] == true && r.is_ok()
            } else {
                p["verified"]["status"] == "failed"
                    && matches!(r, Err(PgError::EvidenceInvalid))
                    && counts(&t.db).await.2 == 0
            };
            audit
                .record(
                    &t.db,
                    &format!("sole-attachment-{drift}-legacy-{old}"),
                    if good {
                        "intact sole basis recovers"
                    } else {
                        "unavailable sole basis cannot recover, zero receipts"
                    },
                    &p,
                    &show(&r),
                    ok,
                )
                .await;
        }
    }
    audit.finish()
}

#[tokio::test]
async fn competing_head_refailure_and_new_cross_source_pass() {
    let mut audit = Audit::default();
    for outcome in [O::Running, O::Failed] {
        let s = SourceFixture::new(false).await;
        let f = &s.f;
        f.integrate().await;
        other_route(f).await;
        f.check("primary-pass", O::Passed).await;
        aux(f, "second-pass", O::Passed).await;
        aux(f, "waiting", O::Unknown).await;
        aux(f, "new-check", outcome.clone()).await;
        let expected = if outcome == O::Failed {
            "failed"
        } else {
            "missing"
        };
        let real = facts(&f.config).await;
        assert_eq!(real["verified"]["status"], expected);
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at - interval '2 hours' WHERE event_id IN ('waiting','new-check')",&[]).await.unwrap(),2);
        let p = facts(&f.config).await;
        audit
            .record(
                &f.admin,
                &format!("backdated-head-{outcome:?}"),
                expected,
                &p,
                "read",
                p["verified"]["status"] == expected && p["goal_closable"] == false,
            )
            .await;
        f.check("actual-new-pass", O::Passed).await;
        let p = facts(&f.config).await;
        let r = s.try_finalize("after-new-observation").await;
        audit
            .record(
                &f.admin,
                &format!("new-other-pass-after-{outcome:?}"),
                "fresh other pass closes",
                &p,
                &show(&r),
                p["goal_closable"] == true && r.is_ok() && counts(&f.admin).await.2 == 1,
            )
            .await;
    }
    audit.finish()
}

#[tokio::test]
async fn change_definition_reveals_newer_failed_result() {
    let mut audit = Audit::default();
    let t = Project::fresh("review", false, true, true).await;
    t.vote("first-accept", "approve").await.unwrap();
    let old = gov::admission_read(&t.api, A, "a").await.unwrap();
    t.job("rebuild", "a", 2).await;
    t.update("UPDATE awr_team.executions SET result_digest=repeat('d',64) WHERE id='rebuild'")
        .await;
    let failed = t
        .report(
            "regression",
            json!({"output_digest":"d".repeat(64),"failed_checks":["report"]}),
            Some("rebuild"),
            None,
        )
        .await;
    let initial = facts(&t.cfg).await;
    assert_eq!(initial["implemented"]["execution_id"], "rebuild");
    assert_eq!(initial["verified"]["status"], "satisfied");
    let mut g = gov::candidate("governed_enforce", gov::complete());
    let mut def = json!(g.works[0].definition.as_ref().unwrap());
    def["deliverable"] = json!("List all entries in the export including the compatibility matrix");
    g.works[0].definition = Some(serde_json::from_value(def).unwrap());
    gov::publish(&t.name, Some(&g)).await.unwrap();
    let new = gov::admission_read(&t.api, A, "a").await.unwrap();
    assert_ne!(old["binding_fingerprint"], new["binding_fingerprint"]);
    let p = facts(&t.cfg).await;
    assert_eq!(p["contract_hash"], t.ch);
    assert_eq!(p["implemented"]["execution_id"], "rebuild");
    let shown = p["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["run_id"] == failed);
    let r = t.close("old-scope").await;
    audit
        .record(
            &t.db,
            "changed-definition-and-new-output",
            "must expose failing newer output and require current review",
            &p,
            &format!("failure-visible={shown} {:?}", show(&r)),
            blocked(&p)
                && shown
                && p["verified"]["status"] == "failed"
                && matches!(r, Err(PgError::ReviewRequired)),
        )
        .await;
    audit.finish()
}
