//! Round 10. Independent assertions using only the project's shared PG fixture modules.
//! All SQL in this test is confined to the process's fresh loopback fixture database.
#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance_fixture;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use acceptance_fixture::SourceFixture;
use awr_team::delivery::{
    DELIVERY_PROTOCOL, DELIVERY_PROTOCOL_VERSION, DeliveryEnvelope, DeliveryRecord, FactProvenance,
    FactSource, VerificationOutcome as Outcome, VerificationRun,
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{CONTENT, Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER, run};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

const TRUST: &str = "trusted_execution_and_review";
const AUDITOR: &str =
    "awr1.audit-test.1111111111111111111111111111111111111111111111111111111111111111";
const MACHINE: &str =
    "awr1.builder-test.2222222222222222222222222222222222222222222222222222222222222222";
const NOTES: &str = "Round ten release instructions";
const SUMMARY: &str = "Round ten external execution summary";
fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
fn passing(text: &str) -> Value {
    json!({"check":"report","passed":true,"output_digest":hash(text)})
}
fn has(v: &Value, s: &str) -> bool {
    v.as_array().unwrap().iter().any(|i| i == s)
}
fn observed(p: &Value, id: &str) -> bool {
    p["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["run_id"] == id)
}
fn stage(p: &Value, s: &str) -> bool {
    has(&p["missing_required_stages"], s)
}
fn outcome<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "accepted".into(),
        Err(e) => format!("{e:?}"),
    }
}
#[derive(Default)]
struct Checks(Vec<String>);
impl Checks {
    fn record(&mut self, name: &str, ok: bool, expected: &str, p: &Value, action: &str, n: i64) {
        let v = &p["verified"];
        eprintln!(
            "R10\t{name}\t{}\t{expected}\t{}\t{}\t{}\t{}\t{}\t{}\t{action}\t{n}",
            if ok { "PASS" } else { "FAIL" },
            p["approved"]["status"],
            v["status"],
            v["failed_checks"],
            v["missing_required_checks"],
            p["missing_required_stages"],
            p["goal_closable"]
        );
        if !ok {
            self.0.push(name.into());
        }
    }
    fn done(self) {
        assert!(self.0.is_empty(), "failed assertions: {:?}", self.0)
    }
}
async fn receipts(db: &Client) -> i64 {
    db.query_one(
        "select count(*) from awr_team.completion_receipts where work_id='a'",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}
async fn project(cfg: &tokio_postgres::Config) -> Value {
    let p = json!(
        DeliveryReleaseStore::from_config(cfg.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    );
    assert_eq!(
        p["goal_closable"],
        p["missing_required_stages"].as_array().unwrap().is_empty()
    );
    p
}
async fn cmd(
    store: &WorkstreamReadStore,
    who: &str,
    session: &str,
    key: &str,
    op: &str,
    mut args: Value,
) -> PgResult<Value> {
    let prep = prepare(store, who, "a").await;
    args["session_id"] = json!(session);
    args["expected_session_version"] = json!("1");
    store
        .commands()
        .execute(TENANT, PROJECT, who, command(&prep, key, op, args))
        .await
        .map(|r| r["receipt"]["data"].clone())
}
struct Desk {
    _guard: std::sync::MutexGuard<'static, ()>,
    db: Client,
    cfg: tokio_postgres::Config,
    api: WorkstreamReadStore,
    legacy: ReviewStore,
    contract: String,
    old: bool,
}
impl Desk {
    async fn create(policy: &str, old: bool) -> Self {
        let (guard, db, name, api) = setup().await;
        let cfg = common::with_app_role(&common::test_config(), &name);
        let legacy = ReviewStore::from_config(cfg.clone());
        enable_writes(&db).await;
        let prep = prepare(&api, A, "a").await;
        let mut contract: awr_team::WorkContract =
            serde_json::from_value(prep["data"]["published_contract"].clone()).unwrap();
        contract.completion_policy = policy.into();
        contract.required_completion_stages = vec![
            awr_team::CompletionStage::Verified,
            awr_team::CompletionStage::Approved,
        ];
        contract.validate().unwrap();
        let ch = contract.hash().unwrap();
        db.execute("update awr_team.work_contracts set contract_hash=$1,contract_json=$2 where work_id='a'",&[&ch,&json!(contract)]).await.unwrap();
        db.batch_execute("insert into awr_team.actors(tenant_id,id,kind,display_name,status) values ('reader-tenant','builder','system','Test build service','active');
   insert into awr_team.project_memberships(tenant_id,project_id,actor_id,role) values ('reader-tenant','reader-project','builder','worker');
   update awr_team.project_memberships set role='developer',independent_review=true,membership_version=membership_version+1 where actor_id='reviewer';
   insert into awr_team.persons(tenant_id,project_id,id,display_name,status) values ('reader-tenant','reader-project','agent','Author','active'),('reader-tenant','reader-project','reviewer','Reviewer','active') on conflict do nothing;").await.unwrap();
        for (actor, client, id, token) in [
            ("reviewer", "audit-client", "audit-test", AUDITOR),
            ("builder", "builder-client", "builder-test", MACHINE),
        ] {
            db.execute("insert into awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) values($1,$2,$3,$4,$5)",&[&TENANT,&id,&actor,&client,&workstream_credential_hash(token).unwrap()]).await.unwrap();
            db.execute("insert into awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
       select tenant_id,project_id,$1,$2,workstream_id,1,true,true from awr_team.sessions where id='session-a'",&[&actor,&client]).await.unwrap();
            db.execute("insert into awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
       select tenant_id,project_id,$1,'main','a',$2,$3,$1,'active',workstream_id,1 from awr_team.sessions where id='session-a'",&[&id,&actor,&client]).await.unwrap();
        }
        if old {
            db.batch_execute("update awr_team.workstream_modes set enabled=false")
                .await
                .unwrap();
        }
        Self {
            _guard: guard,
            db,
            cfg,
            api,
            legacy,
            contract: ch,
            old,
        }
    }
    async fn execution(
        &self,
        id: &str,
        work: &str,
        state: &str,
        result: Option<String>,
        fence: i64,
    ) {
        self.db.execute("insert into awr_team.executions(tenant_id,project_id,id,work_id,scope_id,contract_hash,input_digest,result_digest,executor_actor_id,state,coordinator_epoch,fence)
      values($1,$2,$3,$4,'main',$5,$6,$7,'builder',$8,'epoch-a',$9)",&[&TENANT,&PROJECT,&id,&work,&self.contract,&INPUT,&result,&state,&fence]).await.unwrap();
    }
    async fn seed(&self) {
        self.execution("artifact-job", "a", "succeeded", Some(hash(CONTENT)), 1)
            .await;
    }
    async fn evidence(&self, key: &str, job: Option<&str>, body: Value) -> String {
        if self.old {
            return self
                .legacy
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "builder",
                    "a",
                    &self.contract,
                    None,
                    &body,
                    Some(CONTENT.as_bytes()),
                    Some(INPUT),
                    false,
                    job,
                )
                .await
                .unwrap()
                .id;
        }
        let ev=cmd(&self.api,MACHINE,"builder-test",key,"evidence.submit",json!({"execution_id":job,"input_digest":INPUT,"payload":body,"artifact_text":CONTENT,"dirty_tree":false})).await.unwrap();
        assert_eq!(ev["trust_basis"], "trusted_executor");
        ev["evidence_id"].as_str().unwrap().into()
    }
    async fn decide(&self, key: &str, round: &str, decision: &str) -> PgResult<Value> {
        cmd(&self.api,AUDITOR,"audit-test",key,"review.decide",json!({"round_id":round,"decision":decision,"reason":"Compared the stored report and the result required by this review."})).await
    }
    async fn approve(&self, ev: &str) -> String {
        if self.old {
            let rr = self
                .legacy
                .open_review(TENANT, PROJECT, "agent", "a", ev)
                .await
                .unwrap();
            self.legacy
                .decide_review(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    &rr.id,
                    "approve",
                    "Checked the supplied report.",
                )
                .await
                .unwrap();
            return rr.id;
        }
        let rr = cmd(
            &self.api,
            A,
            "session-a",
            "start-review",
            "review.open",
            json!({"evidence_id":ev}),
        )
        .await
        .unwrap();
        let id = rr["round_id"].as_str().unwrap();
        assert_eq!(
            self.decide("vote", id, "approve").await.unwrap()["state"],
            "approved"
        );
        id.into()
    }
    async fn complete(&self, id: &str, key: &str) -> PgResult<()> {
        let r = if self.old {
            self.legacy
                .complete(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    "audit-client",
                    key,
                    "a",
                    "main",
                    id,
                    None,
                    true,
                )
                .await
                .map(|_| ())
        } else {
            cmd(
                &self.api,
                A,
                "session-a",
                key,
                "work.complete",
                json!({"evidence_id":id,"context_complete":true}),
            )
            .await
            .map(|_| ())
        };
        assert_eq!(receipts(&self.db).await, i64::from(r.is_ok()));
        r
    }
    async fn historical(&self, ev: &str, pinned: bool, bundle: Option<&str>) {
        assert_eq!(self.db.execute("insert into awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,author_person_id,state,evidence_id,execution_id,artifact_digest,execution_result_digest,author_client_id)
    select tenant_id,project_id,'imported','a',1,coalesce($3,digest),contract_hash,'agent','agent','open',case when $2 then id end,execution_id,output_digest,execution_result_digest,'cli-a' from awr_team.evidence where id=$1",&[&ev,&pinned,&bundle]).await.unwrap(),1)
    }
    async fn unpin(&self) {
        assert_eq!(
            self.db
                .execute(
                    "update awr_team.review_rounds set evidence_id=null where work_id='a'",
                    &[]
                )
                .await
                .unwrap(),
            1
        );
    }
    async fn reviewed(&self) -> String {
        self.seed().await;
        let ev = self
            .evidence("report", Some("artifact-job"), passing(CONTENT))
            .await;
        self.approve(&ev).await;
        ev
    }
}

#[tokio::test]
async fn valid_trusted_policies_and_bundles() {
    let mut c = Checks::default();
    for policy in [
        "review",
        "independent_review",
        "trusted_execution",
        "trusted_execution_and_author_self_review",
        TRUST,
    ] {
        for old in [false, true] {
            let t = Desk::create(policy, old).await;
            let id = t.reviewed().await;
            if old {
                t.unpin().await;
            }
            let p = project(&t.cfg).await;
            let r = t.complete(&id, "complete-control").await;
            c.record(
                &format!("valid-{policy}-legacy-{old}"),
                p["goal_closable"] == true && r.is_ok(),
                "closable and accepted",
                &p,
                &outcome(&r),
                receipts(&t.db).await,
            );
        }
    }
    c.done();
}
#[tokio::test]
async fn ordinary_confirmation_control() {
    let mut c = Checks::default();
    for old in [false, true] {
        let t = Desk::create("ordinary_confirm", old).await;
        let ev = t.evidence("ordinary", None, passing(CONTENT)).await;
        t.approve(&ev).await;
        let p = project(&t.cfg).await;
        let r = t.complete(&ev, "ordinary-finish").await;
        c.record(
            &format!("ordinary-legacy-{old}"),
            p["goal_closable"] == true && r.is_ok(),
            "human can close with no execution",
            &p,
            &outcome(&r),
            receipts(&t.db).await,
        );
    }
    c.done();
}
#[tokio::test]
async fn review_policy_completion_parity() {
    let mut c = Checks::default();
    for old in [false, true] {
        let t = Desk::create("review", old).await;
        let id = t.evidence("review-only", None, passing(CONTENT)).await;
        t.approve(&id).await;
        if old {
            t.unpin().await;
        }
        let p = project(&t.cfg).await;
        let r = t.complete(&id, "review-finish").await;
        c.record(
            &format!("review-event-only-legacy-{old}"),
            p["goal_closable"] == r.is_ok(),
            "closability agrees with completion for event-only review",
            &p,
            &outcome(&r),
            receipts(&t.db).await,
        );
    }
    c.done();
}
#[tokio::test]
async fn approved_row_integrity_matrix() {
    let mut c = Checks::default();
    for old in [false, true] {
        let t = Desk::create("independent_review", old).await;
        let id = t.reviewed().await;
        if old {
            t.unpin().await;
        }
        assert_eq!(project(&t.cfg).await["goal_closable"], true);
        for (key, set, undo) in [
            (
                "scope",
                "executions set scope_id='sandbox'",
                "executions set scope_id='main'",
            ),
            (
                "contract",
                "executions set contract_hash='earlier'",
                "executions set contract_hash=(select contract_hash from awr_team.review_rounds)",
            ),
            (
                "executor",
                "executions set executor_actor_id='agent'",
                "executions set executor_actor_id='builder'",
            ),
            (
                "input",
                "executions set input_digest=repeat('d',64)",
                "executions set input_digest=repeat('a',64)",
            ),
            (
                "no-result",
                "executions set result_digest=null",
                "executions set result_digest=(select output_digest from awr_team.evidence)",
            ),
            (
                "failed",
                "executions set state='failed'",
                "executions set state='succeeded'",
            ),
            (
                "trust",
                "evidence set trust_basis='caller_asserted'",
                "evidence set trust_basis='trusted_executor'",
            ),
            (
                "ev-contract",
                "evidence set contract_hash='previous'",
                "evidence set contract_hash=(select contract_hash from awr_team.review_rounds)",
            ),
            (
                "ev-result",
                "evidence set execution_result_digest=null",
                "evidence set execution_result_digest=output_digest",
            ),
            (
                "ev-work",
                "evidence set work_id='c'",
                "evidence set work_id='a'",
            ),
            (
                "artifact-missing",
                "artifacts set state='missing' where id=(select artifact_id from awr_team.evidence where work_id='a')",
                "artifacts set state='finalized' where id=(select artifact_id from awr_team.evidence where work_id='a')",
            ),
            (
                "artifact-bytes",
                "artifacts set content=decode('77726f6e67','hex') where id=(select artifact_id from awr_team.evidence where work_id='a')",
                "artifacts set content=convert_to('Reviewed package bytes','UTF8') where id=(select artifact_id from awr_team.evidence where work_id='a')",
            ),
            (
                "payload-drift",
                "evidence set payload_json=payload_json||jsonb_build_object('extra',true)",
                "evidence set payload_json=payload_json-'extra'",
            ),
            (
                "wrong-bundle",
                "review_rounds set bundle_hash=repeat('e',64)",
                "review_rounds set bundle_hash=(select digest from awr_team.evidence)",
            ),
        ] {
            assert_eq!(
                t.db.execute(&format!("update awr_team.{set}"), &[])
                    .await
                    .unwrap(),
                1
            );
            let p = project(&t.cfg).await;
            let r = t.complete(&id, &format!("check-{key}")).await;
            c.record(
                &format!("drift-{key}-legacy-{old}"),
                r.is_err() && stage(&p, "approved") && p["goal_closable"] == false,
                "invalid approval cannot close",
                &p,
                &outcome(&r),
                receipts(&t.db).await,
            );
            assert_eq!(
                t.db.execute(&format!("update awr_team.{undo}"), &[])
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                project(&t.cfg).await["goal_closable"],
                true,
                "restored {key}"
            );
        }
    }
    c.done();
}
#[tokio::test]
async fn work_reference_must_agree_on_read_and_write() {
    let mut c = Checks::default();
    for old in [false, true] {
        let t = Desk::create(TRUST, old).await;
        let id = t.reviewed().await;
        if old {
            t.unpin().await;
        }
        assert_eq!(
            t.db.execute(
                "update awr_team.executions set work_id='c' where id='artifact-job'",
                &[]
            )
            .await
            .unwrap(),
            1
        );
        let p = project(&t.cfg).await;
        let r = t.complete(&id, "wrong-work").await;
        c.record(
            &format!("execution-work-legacy-{old}"),
            stage(&p, "approved") && r.is_err(),
            "execution for another work cannot complete a",
            &p,
            &outcome(&r),
            receipts(&t.db).await,
        );
    }
    c.done();
}
#[tokio::test]
async fn legacy_review_work_binding_at_import() {
    let t = Desk::create(TRUST, true).await;
    t.execution("other-work", "c", "succeeded", Some(hash(CONTENT)), 1)
        .await;
    let id = t
        .evidence("legacy", Some("other-work"), passing(CONTENT))
        .await;
    t.approve(&id).await;
    let p = project(&t.cfg).await;
    let r = t.complete(&id, "cross-work").await;
    let mut c = Checks::default();
    c.record(
        "legacy-cross-work-no-post-edit",
        r.is_err() && stage(&p, "approved"),
        "reject c execution already at time of report",
        &p,
        &outcome(&r),
        receipts(&t.db).await,
    );
    c.done()
}
#[tokio::test]
async fn preupgrade_negative_round_approval_and_return() {
    let mut c = Checks::default();
    for pinned in [false, true] {
        let t = Desk::create(TRUST, false).await;
        t.seed().await;
        let bad=t.evidence("failed-review",Some("artifact-job"),json!({"passed":true,"failed_checks":[{"check":"report"}],"output_digest":hash(CONTENT)})).await;
        t.historical(&bad, pinned, None).await;
        let vote = t.decide("attempt-approval", "imported", "approve").await;
        let n: i64 =
            t.db.query_one("select count(*) from awr_team.review_decisions", &[])
                .await
                .unwrap()
                .get(0);
        let reject = t.decide("send-back", "imported", "reject").await;
        let p = project(&t.cfg).await;
        c.record(
            &format!("negative-open-pinned-{pinned}"),
            matches!(vote, Err(PgError::EvidenceInvalid))
                && n == 0
                && reject.as_ref().is_ok_and(|r| r["state"] == "rejected"),
            "EvidenceInvalid without a decision then reject succeeds",
            &p,
            &format!(
                "approve={} decisions={n} return={}",
                outcome(&vote),
                outcome(&reject)
            ),
            receipts(&t.db).await,
        );
    }
    c.done()
}
#[tokio::test]
async fn unpinned_round_without_matching_evidence() {
    let mut c = Checks::default();
    for (key, hash) in [
        ("empty", String::new()),
        ("missing", hash("absent evidence")),
    ] {
        let t = Desk::create(TRUST, false).await;
        t.seed().await;
        let good = t
            .evidence("green", Some("artifact-job"), passing(CONTENT))
            .await;
        t.historical(&good, false, Some(&hash)).await;
        let vote = t.decide("decide-missing", "imported", "approve").await;
        let p = project(&t.cfg).await;
        let n: i64 =
            t.db.query_one("select count(*) from awr_team.review_decisions", &[])
                .await
                .unwrap()
                .get(0);
        let r = t.complete(&good, "try-missing").await;
        c.record(
            &format!("orphan-{key}"),
            vote.is_err() && n == 0 && stage(&p, "approved") && r.is_err(),
            "no matching evidence so no decision or closability",
            &p,
            &format!(
                "vote={} decisions={n} complete={}",
                outcome(&vote),
                outcome(&r)
            ),
            receipts(&t.db).await,
        );
    }
    c.done()
}
#[tokio::test]
async fn negative_legacy_and_fresh_retry() {
    let mut c = Checks::default();
    for pinned in [false, true] {
        let t = Desk::create(TRUST, true).await;
        t.seed().await;
        let bad = t
            .evidence(
                "bad",
                Some("artifact-job"),
                json!({"check":"report","passed":false,"output_digest":hash(CONTENT)}),
            )
            .await;
        assert!(matches!(
            t.legacy
                .open_review(TENANT, PROJECT, "agent", "a", &bad)
                .await,
            Err(PgError::EvidenceInvalid)
        ));
        assert_eq!(
            t.db.execute(
                "insert into awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,author_person_id,state,evidence_id,execution_id,artifact_digest,execution_result_digest,author_client_id)
                 select tenant_id,project_id,'imported','a',1,digest,contract_hash,'agent','agent','approved',case when $2 then id end,execution_id,output_digest,execution_result_digest,'cli-a'
                 from awr_team.evidence where tenant_id=$3 and project_id=$4 and id=$1",
                &[&bad, &pinned, &TENANT, &PROJECT],
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            t.db.execute(
                "insert into awr_team.review_decisions(tenant_id,project_id,id,review_round_id,work_id,bundle_hash,reviewer_actor_id,decision,reason,reviewer_person_id,independence_kind,approval_basis)
                 select tenant_id,project_id,'imported-dec','imported','a',digest,'reviewer','approve','Checked the supplied report.','reviewer','team_independent','human_independent_review'
                 from awr_team.evidence where tenant_id=$2 and project_id=$3 and id=$1",
                &[&bad, &TENANT, &PROJECT],
            )
            .await
            .unwrap(),
            1
        );
        let good = t
            .evidence("good", Some("artifact-job"), passing(CONTENT))
            .await;
        let p = project(&t.cfg).await;
        let a = t.complete(&bad, "old").await;
        let b = t.complete(&good, "new").await;
        c.record(
            &format!("negative-approved-pinned-{pinned}"),
            p["approved"]["status"] == "satisfied"
                && p["verified"]["status"] == "satisfied"
                && p["missing_required_stages"] == json!(["approved"])
                && a.is_err()
                && b.is_err(),
            "history readable and only approval missing after retry",
            &p,
            &format!("bad={} retry={}", outcome(&a), outcome(&b)),
            receipts(&t.db).await,
        );
        t.approve(&good).await;
        let fresh = project(&t.cfg).await;
        let r = t.complete(&good, "reviewed-retry").await;
        c.record(
            &format!("freshly-approved-pinned-{pinned}"),
            fresh["goal_closable"] == true && r.is_ok(),
            "reviewed retry closes",
            &fresh,
            &outcome(&r),
            receipts(&t.db).await,
        )
    }
    c.done()
}

async fn send(
    f: &Fixture,
    key: &str,
    mut payload: Value,
    attachment: Option<&str>,
    execution: Option<&str>,
) -> Value {
    if payload.get("manifest_digest").is_none()
        && payload.get("delivery_candidate_digest").is_none()
    {
        payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    }
    cmd(&f.reads,A,"session-a",key,"evidence.submit",json!({"input_digest":INPUT,"dirty_tree":false,"payload":payload,"artifact_text":attachment,"execution_id":execution})).await.unwrap()
}
async fn admit(f: &Fixture, key: &str) -> PgResult<Value> {
    let mut r = f.request.clone();
    r.request_id = key.into();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, r)
        .await
}
async fn job(f: &Fixture) -> String {
    f.admin
        .query_one(
            "select execution_id from awr_team.evidence where id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0)
}
async fn next_job(f: &Fixture, key: &str, text: &str) -> String {
    let x = &f.selection;
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","claim_id":x.claim_id,"expected_fence":x.fence,"expected_lease_version":x.lease_version,"expected_work_version":prepare(&f.reads,A,"a").await["data"]["runtime"]["work_version"]});
    let mut request = args.clone();
    request["input_digest"] = json!(INPUT);
    request["declared_scope"] = json!(["src/api"]);
    let a = run(
        &f.reads,
        A,
        &format!("{key}-prepare"),
        "execution.prepare",
        request,
    )
    .await;
    args["execution_id"] = a["execution_id"].clone();
    args["expected_work_version"] =
        prepare(&f.reads, A, "a").await["data"]["runtime"]["work_version"].clone();
    args["expected_execution_version"] = a["execution_version"].clone();
    args["execution_mode"] = json!("caller_managed");
    let b = run(
        &f.reads,
        A,
        &format!("{key}-start"),
        "execution.start",
        args,
    )
    .await;
    let id = a["execution_id"].as_str().unwrap();
    cmd(&f.reads,A,"session-a",&format!("{key}-end"),"execution.report",json!({"execution_id":id,"expected_execution_version":b["execution_version"],"outcome":"succeeded","observed_paths":["src/api/result.json"],"output_digest":hash(text),"note":"Completed independent validation.",
 "workspace_settlement":{"workspace_id":"synthetic-workspace-a","input_digest":INPUT,"environment_digest":"b".repeat(64),"claim_id":x.claim_id,"expected_fence":x.fence,"expected_lease_version":x.lease_version,"executor_stopped":true,"no_external_effects":true}})).await.unwrap();
    id.into()
}
async fn standalone() -> SourceFixture {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let report = next_job(f, "summary", SUMMARY).await;
    let ev = send(
        f,
        "summary-evidence",
        json!({"passed":true,"output_digest":hash(SUMMARY)}),
        Some(SUMMARY),
        Some(&report),
    )
    .await;
    let rr = cmd(
        &f.reads,
        A,
        "session-a",
        "summary-round",
        "review.open",
        json!({"evidence_id":ev["evidence_id"]}),
    )
    .await
    .unwrap();
    let d=cmd(&f.reads,REVIEWER,"session-reviewer","summary-review","review.decide",json!({"round_id":rr["round_id"],"decision":"approve","reason":"Inspected the external summary, package and release instructions."})).await.unwrap();
    f.request.review_round_id = rr["round_id"].as_str().unwrap().into();
    f.request.review_decision_id = d["decision_id"].as_str().unwrap().into();
    f.request.evidence_id = ev["evidence_id"].as_str().unwrap().into();
    f.evidence = ev;
    let mut query = query("review.inspect");
    query.work_id = Some("a".into());
    query.review_round_id = Some(f.request.review_round_id.clone());
    let detail = f
        .reads
        .query(TENANT, PROJECT, REVIEWER, query)
        .await
        .unwrap();
    let sub = &detail["data"]["review"]["submission"];
    assert_eq!(sub["inspectable"], true);
    assert_eq!(sub["artifacts"].as_array().unwrap().len(), 3);
    assert_eq!(
        sub["artifacts"][0]["query"]["expected_sha256"],
        hash(SUMMARY)
    );
    assert_eq!(f.selection.candidate.manifest.entries.len(), 2);
    f.check("green-base", Outcome::Passed).await;
    assert_eq!(project(&f.config).await["approved"]["status"], "satisfied");
    s
}
#[tokio::test]
async fn standalone_manifest_matrix() {
    let mut c = Checks::default();
    let s = standalone().await;
    let f = &s.f;
    let x = job(f).await;
    let binding = &f.selection.candidate.binding;
    for (i, text) in [CONTENT, NOTES].into_iter().enumerate() {
        let alt = json!({"manifest_digest":binding.manifest_digest,"source_revision":binding.source_revision,"output_digest":hash(text),"failed_checks":[{"name":"report"}]});
        let id = send(
            f,
            &format!("entry-{i}"),
            alt,
            Some("Validation diagnostics"),
            if i == 0 { Some(&x) } else { None },
        )
        .await;
        let p = project(&f.config).await;
        let r = admit(f, &format!("hold-{i}")).await;
        c.record(
            &format!("standalone-entry-{i}"),
            p["verified"]["status"] == "failed"
                && observed(&p, id["evidence_id"].as_str().unwrap())
                && matches!(r, Err(PgError::EvidenceInvalid)),
            "manifest entry blocks prepare",
            &p,
            &outcome(&r),
            receipts(&f.admin).await,
        );
        let mixed = json!({"output_digest":hash(text),"passed":true,"verified_checks":["report"],"failed_checks":["layout"]});
        send(f, &format!("mix-{i}"), mixed, Some(text), Some(&x)).await;
        send(
            f,
            &format!("layout-{i}"),
            json!({"check":"layout","passed":true,"output_digest":hash(SUMMARY)}),
            None,
            None,
        )
        .await;
        let p = project(&f.config).await;
        c.record(
            &format!("standalone-mixed-{i}"),
            p["verified"]["failed_checks"] == json!(["report"]),
            "mixed fallback cannot recover required report",
            &p,
            "projection",
            0,
        );
        f.check(&format!("corrected-{i}"), Outcome::Passed).await;
        assert_eq!(project(&f.config).await["verified"]["status"], "satisfied");
    }
    for (i,mut body) in [json!({"candidate_id":"candidate-other","output_digest":hash(CONTENT)}),json!({"delivery_candidate_digest":hash("another"),"output_digest":hash(NOTES)}),json!({"output_digest":hash("absent from manifest")}),json!({"manifest_digest":binding.manifest_digest,"source_revision":"not-the-source","output_digest":hash(CONTENT)})].into_iter().enumerate(){
   body["failed_checks"]=json!(["report"]);
   let ev=send(f,&format!("nonmatching-{i}"),body,None,None).await;
   let p=project(&f.config).await;
   c.record(&format!("foreign-{i}"),p["verified"]["status"]=="satisfied" && !observed(&p,ev["evidence_id"].as_str().unwrap()),"foreign assertion ignored",&p,"projection",0);
 }
    assert_eq!(
        f.admin
            .query_one(
                "select count(*) from awr_team.delivery_integration_intents",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    f.integrate().await;
    send(
        f,
        "notes-red",
        json!({"failed_checks":["report"],"output_digest":hash(NOTES)}),
        Some(NOTES),
        None,
    )
    .await;
    let p = project(&f.config).await;
    let r = s.try_finalize("notes-present").await;
    c.record(
        "notes-failure-finalize",
        p["verified"]["status"] == "failed" && matches!(r, Err(PgError::EvidenceInvalid)),
        "notes failure blocks finalize",
        &p,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    s.assert_no_completion().await;
    f.check("notes-adapter-recovery", Outcome::Passed).await;
    let p = project(&f.config).await;
    let r = s.try_finalize("notes-fixed").await;
    c.record(
        "standalone-recovery",
        p["goal_closable"] == true && r.is_ok(),
        "new adapter pass allows finalize",
        &p,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    c.done();
}

#[tokio::test]
async fn exact_manifest_rerun_is_diagnostic_under_external_target() {
    let s = standalone().await;
    let f = &s.f;
    f.integrate().await;
    let x = next_job(f, "package-rebuild", CONTENT).await;
    let mut c = Checks::default();
    for (key, body) in [
        (
            "fail",
            json!({"output_digest":hash(CONTENT),"failed_checks":["report"]}),
        ),
        ("pass", passing(CONTENT)),
    ] {
        let ev = send(f, key, body, Some(CONTENT), Some(&x)).await;
        assert_eq!(
            ev["execution_consistency"]["result_binding"]["status"],
            "matches"
        );
        let p = project(&f.config).await;
        let visible = observed(&p, ev["evidence_id"].as_str().unwrap());
        let r = s.try_finalize(&format!("after-{key}")).await;
        c.record(
            &format!("member-{key}-standalone"),
            p["verified"]["status"] == "failed" && visible == (key == "fail") && r.is_err(),
            "only member negatives count under the stated fallback",
            &p,
            &format!("visible={visible} final={}", outcome(&r)),
            receipts(&f.admin).await,
        );
    }
    send(f, "primary-success", passing(SUMMARY), None, None).await;
    let p = project(&f.config).await;
    let r = s.try_finalize("after-summary").await;
    c.record(
        "primary-recovery",
        p["goal_closable"] == true && r.is_ok(),
        "pass on reviewed summary restores completion",
        &p,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    c.done()
}
#[tokio::test]
async fn diagnostics_and_execution_state_controls() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    let x = job(f).await;
    let other = next_job(f, "other", "different result").await;
    let mut c = Checks::default();
    send(
        f,
        "red",
        json!({"failed_checks":["report"],"output_digest":hash(CONTENT)}),
        None,
        None,
    )
    .await;
    for (index, (attachment, exec, declared)) in [
        (Some("only log"), None, None),
        (Some("only log"), Some(other.as_str()), Some(hash(CONTENT))),
        (Some(CONTENT), Some(other.as_str()), None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body =
            json!({"passed":true,"verified_checks":["report"],"failed_checks":["format"]});
        if let Some(d) = declared {
            body["output_digest"] = json!(d);
        }
        send(f, &format!("mixed-{index}"), body, attachment, exec).await;
        let p = project(&f.config).await;
        assert!(has(&p["verified"]["failed_checks"], "format"));
        send(
            f,
            &format!("format-{index}"),
            json!({"passed":true,"check":"format","output_digest":hash(CONTENT)}),
            None,
            None,
        )
        .await;
        let p = project(&f.config).await;
        let r = s.try_finalize(&format!("hold-{index}")).await;
        c.record(
            &format!("diagnostic-{index}"),
            p["verified"]["failed_checks"] == json!(["report"])
                && matches!(r, Err(PgError::EvidenceInvalid)),
            "format recovery must leave report failed",
            &p,
            &outcome(&r),
            receipts(&f.admin).await,
        );
    }
    send(
        f,
        "exec-recheck",
        json!({"passed":true,"check":"report"}),
        Some("report for primary execution"),
        Some(&x),
    )
    .await;
    let p = project(&f.config).await;
    let r = s.try_finalize("actual-recheck").await;
    c.record(
        "diagnostic-bound-to-approved-execution",
        p["verified"]["status"] == "satisfied" && r.is_ok(),
        "same execution can recover with an attached log",
        &p,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    c.done()
}
#[tokio::test]
async fn rerun_states_including_null_results() {
    let mut c = Checks::default();
    for (key, state, result, credit) in [
        ("failure", "failed", Some(hash(CONTENT)), false),
        ("running", "running", None, false),
        ("cancelled", "cancelled", None, false),
        ("unknown", "unknown", None, false),
        ("different", "succeeded", Some(hash(NOTES)), false),
        ("same", "succeeded", Some(hash(CONTENT)), true),
        ("null", "succeeded", None, true),
    ] {
        let t = Desk::create(TRUST, true).await;
        let id = t.reviewed().await;
        t.evidence(
            "failure",
            None,
            json!({"check":"report","passed":false,"output_digest":hash(CONTENT)}),
        )
        .await;
        assert_eq!(project(&t.cfg).await["verified"]["status"], "failed");
        t.execution("retry", "a", state, result, 2).await;
        let ev = t.evidence("retry", Some("retry"), passing(CONTENT)).await;
        let p = project(&t.cfg).await;
        let r = t.complete(&id, "rerun-finish").await;
        c.record(
            &format!("rerun-{key}"),
            r.is_ok() == credit
                && observed(&p, &ev) == credit
                && (p["verified"]["status"] == "satisfied") == credit,
            if credit {
                "noncontradictory declared output receives credit per F3"
            } else {
                "contradictory success must not recover"
            },
            &p,
            &outcome(&r),
            receipts(&t.db).await,
        );
    }
    c.done()
}

async fn connect_second(f: &Fixture) {
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                read_set: f.set.clone(),
                request_id: "route-two".into(),
                expected_connector_version: "0".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "validation".into(),
                    provider: "reference".into(),
                    resource: f.selection.candidate.binding.target.resource.clone(),
                    fact_source: FactSource::AdapterObservation,
                    enabled: true,
                    source_locator: None,
                    principal_actor_id: "integrator".into(),
                    principal_client_id: "cli-worker".into(),
                },
            },
        )
        .await
        .unwrap();
}
async fn observe(f: &Fixture, connector: &str, key: &str, check: &str, state: Outcome) {
    let inspection = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                read_set: f.set.clone(),
                request_id: format!("inspect-{key}"),
                candidate_digest: f.request.candidate_digest.clone(),
                connector_id: connector.into(),
                connector_version: "1".into(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap();
    let v = VerificationRun {
        binding: f.selection.candidate.binding.clone(),
        check: check.into(),
        run_id: key.into(),
        result_artifact: if state == Outcome::Passed {
            Some(f.selection.candidate.manifest.entries[0].clone())
        } else {
            None
        },
        outcome: state,
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://clock/{key}"),
            observed_at_unix_ms: None,
            recorded_at_unix_ms: 1,
        },
    };
    f.store
        .ingest_facts(
            TENANT,
            PROJECT,
            WORKER,
            IngestDeliveryFacts {
                request_id: format!("put-{key}"),
                event_id: key.into(),
                read_set: f.set.clone(),
                connector_id: connector.into(),
                inspection_id: inspection["data"]["inspection_id"].as_str().unwrap().into(),
                records: vec![DeliveryEnvelope {
                    protocol: DELIVERY_PROTOCOL.into(),
                    protocol_version: DELIVERY_PROTOCOL_VERSION,
                    record: DeliveryRecord::Verification(v),
                }],
            },
        )
        .await
        .unwrap();
}
async fn timing_case(
    c: &mut Checks,
    source: &str,
    check: &str,
    pending: Outcome,
    back: bool,
    fail_again: bool,
) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    connect_second(f).await;
    if source == "json" {
        send(
            f,
            "bad-check",
            json!({"failed_checks":[check],"output_digest":hash(CONTENT)}),
            None,
            None,
        )
        .await;
    } else {
        observe(f, source, "bad-check", check, Outcome::Failed).await;
    }
    assert_eq!(project(&f.config).await["verified"]["status"], "failed");
    observe(f, "git", "restored", check, Outcome::Passed).await;
    assert_eq!(project(&f.config).await["verified"]["status"], "satisfied");
    observe(f, "git", "pending", check, pending.clone()).await;
    if back {
        // Model a later generation whose database receipt is older than the already-resolved failure.
        assert_eq!(f.admin.execute("update awr_team.delivery_inbox set recorded_at=recorded_at-interval '10 minutes' where event_id='pending'",&[]).await.unwrap(),1);
    }
    if fail_again {
        observe(f, "git", "second-failure", check, Outcome::Failed).await;
    }
    let p = project(&f.config).await;
    let close = s.try_finalize("finish-clock").await;
    let expected = if fail_again {
        "failed"
    } else if check == "report" {
        "missing"
    } else {
        "satisfied"
    };
    let allow = expected == "satisfied";
    let ok = p["verified"]["status"] == expected
        && close.is_ok() == allow
        && p["goal_closable"] == allow
        && (allow || matches!(close, Err(PgError::EvidenceInvalid)));
    c.record(
        &format!("clock-{source}-{check}-{pending:?}-back-{back}-refail-{fail_again}"),
        ok,
        if fail_again {
            "new failure prevents finalization"
        } else if allow {
            "optional retry permits finalization"
        } else {
            "required retry missing, EvidenceInvalid, no receipt"
        },
        &p,
        &outcome(&close),
        receipts(&f.admin).await,
    );
    if close.is_err() {
        s.assert_no_completion().await;
        observe(f, "validation", "third-green", check, Outcome::Passed).await;
        let p = project(&f.config).await;
        let r = s.try_finalize("resolved-clock").await;
        c.record(
            &format!("clock-repair-{source}-{check}-{pending:?}-{back}-{fail_again}"),
            p["goal_closable"] == true && r.is_ok(),
            "fresh pass permits finalization",
            &p,
            &outcome(&r),
            receipts(&f.admin).await,
        );
    }
}
#[tokio::test]
async fn clock_order_and_optional_controls() {
    let mut c = Checks::default();
    for source in ["git", "validation", "json"] {
        timing_case(&mut c, source, "report", Outcome::Running, false, false).await;
        timing_case(&mut c, source, "style", Outcome::Unknown, true, false).await;
        timing_case(&mut c, source, "report", Outcome::Unknown, true, true).await;
    }
    c.done()
}
#[tokio::test]
async fn backdated_pending_after_recovery() {
    let mut c = Checks::default();
    for source in ["json", "validation"] {
        for status in [Outcome::Running, Outcome::Unknown] {
            timing_case(&mut c, source, "report", status, true, false).await;
        }
    }
    c.done()
}
#[tokio::test]
async fn pending_after_recovery_at_admission() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.check("base", Outcome::Passed).await;
    connect_second(f).await;
    send(
        f,
        "report-red",
        json!({"failed_checks":["report"],"output_digest":hash(CONTENT)}),
        None,
        None,
    )
    .await;
    observe(f, "validation", "verified-again", "report", Outcome::Passed).await;
    observe(f, "validation", "checking", "report", Outcome::Running).await;
    let mut c = Checks::default();
    for back in [false, true] {
        if back {
            assert_eq!(f.admin.execute("update awr_team.delivery_inbox set recorded_at=recorded_at-interval '10 minutes' where event_id='checking'",&[]).await.unwrap(),1);
        }
        let p = project(&f.config).await;
        let r = admit(f, &format!("prepare-clock-{back}")).await;
        let n: i64 = f
            .admin
            .query_one(
                "select count(*) from awr_team.delivery_integration_intents",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        c.record(
            &format!("prepare-clock-back-{back}"),
            n == 0
                && matches!(r, Err(PgError::EvidenceInvalid))
                && p["verified"]["missing_required_checks"] == json!(["report"]),
            "pending required check blocks integration and writes no intent",
            &p,
            &format!("prepare={} intents={n}", outcome(&r)),
            receipts(&f.admin).await,
        );
    }
    c.done()
}

#[tokio::test]
async fn selected_approval_integrity_and_recovery() {
    let s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &s.f;
    f.integrate().await;
    let mut c = Checks::default();
    assert_eq!(project(&f.config).await["goal_closable"], true);
    for (key, change, repair) in [
        (
            "primary-content",
            "artifacts set content=null where sha256=$1",
            "artifacts set content=convert_to('Reviewed package bytes','UTF8') where sha256=$1",
        ),
        (
            "notes-content",
            "artifacts set content=decode('001122','hex') where sha256=$1",
            "artifacts set content=convert_to('Round ten release instructions','UTF8') where sha256=$1",
        ),
        (
            "evidence-bytes",
            "evidence set payload_json=payload_json||jsonb_build_object('extra',true) where output_digest=$1",
            "evidence set payload_json=payload_json-'extra' where output_digest=$1",
        ),
        (
            "round-result",
            "review_rounds set execution_result_digest=repeat('f',64) where artifact_digest=$1",
            "review_rounds set execution_result_digest=$1 where artifact_digest=$1",
        ),
        (
            "round-execution",
            "review_rounds set execution_id=null where artifact_digest=$1",
            "review_rounds set execution_id=(select execution_id from awr_team.evidence where output_digest=$1) where artifact_digest=$1",
        ),
        (
            "agent-unpinned",
            "review_rounds set evidence_id=null where artifact_digest=$1",
            "review_rounds set evidence_id=(select id from awr_team.evidence where output_digest=$1) where artifact_digest=$1",
        ),
        (
            "agent-missing-input",
            "executions set input_digest=null where result_digest=$1",
            "executions set input_digest=repeat('a',64) where result_digest=$1",
        ),
        (
            "agent-untrusted",
            "evidence set trust_basis='human_review' where output_digest=$1",
            "evidence set trust_basis='caller_asserted' where output_digest=$1",
        ),
        (
            "agent-no-artifact",
            "evidence set artifact_id=null where output_digest=$1",
            "evidence set artifact_id=(select id from awr_team.artifacts where sha256=$1) where output_digest=$1",
        ),
    ] {
        let d = hash(if key == "notes-content" {
            NOTES
        } else {
            CONTENT
        });
        assert_eq!(
            f.admin
                .execute(&format!("update awr_team.{change}"), &[&d])
                .await
                .unwrap(),
            1
        );
        let p = project(&f.config).await;
        let r = s.try_finalize(&format!("complete-{key}")).await;
        c.record(
            &format!("selected-{key}"),
            r.is_err() && p["goal_closable"] == false,
            "ineligible approved submission cannot close",
            &p,
            &outcome(&r),
            receipts(&f.admin).await,
        );
        s.assert_no_completion().await;
        assert_eq!(
            f.admin
                .execute(&format!("update awr_team.{repair}"), &[&d])
                .await
                .unwrap(),
            1
        );
        assert_eq!(project(&f.config).await["goal_closable"], true);
    }
    let r = s.try_finalize("restored").await;
    c.record(
        "restored-agent",
        r.is_ok(),
        "restoring original records permits finalization",
        &project(&f.config).await,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    c.done()
}
#[tokio::test]
async fn revoked_auxiliary_manifest_evidence() {
    let s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &s.f;
    f.integrate().await;
    let id: String = f
        .admin
        .query_one(
            "select id from awr_team.evidence where output_digest=$1",
            &[&hash(NOTES)],
        )
        .await
        .unwrap()
        .get(0);
    f.admin
        .query_one(
            "select set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert_eq!(f.admin.query_one("select out_status from awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Withdraw obsolete instructions')",&[&TENANT,&PROJECT,&id]).await.unwrap().get::<_,String>(0),"revoked");
    let mut c = Checks::default();
    let p = project(&f.config).await;
    let r = s.try_finalize("withdrawn-notes").await;
    c.record(
        "revoked-notes",
        r.is_err() && p["goal_closable"] == false,
        "no active evidence for the notes entry",
        &p,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    s.assert_no_completion().await;
    send(
        f,
        "replace-notes",
        json!({"output_digest":hash(NOTES),"description":"Revalidated instructions"}),
        Some(NOTES),
        None,
    )
    .await;
    let r = s.try_finalize("current-notes").await;
    c.record(
        "replacement-notes",
        r.is_ok(),
        "current identical notes restore access",
        &project(&f.config).await,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    c.done()
}
#[tokio::test]
async fn selected_decision_error_order() {
    let mut c = Checks::default();
    for content_only in [false, true] {
        let f = integration_fixture::setup_integration().await;
        let x = job(&f).await;
        let ev = send(
            &f,
            "for-review",
            json!({"output_digest":hash(CONTENT),"passed":true,"check":"report","revision":2}),
            Some(CONTENT),
            Some(&x),
        )
        .await;
        let round = cmd(
            &f.reads,
            A,
            "session-a",
            "request-review",
            "review.open",
            json!({"evidence_id":ev["evidence_id"]}),
        )
        .await
        .unwrap();
        let id = round["round_id"].as_str().unwrap();
        assert_eq!(
            f.admin
                .execute(
                    "update awr_team.artifacts set content=decode('313233','hex') where id=$1",
                    &[&ev["artifact_id"].as_str().unwrap()]
                )
                .await
                .unwrap(),
            1
        );
        if !content_only {
            f.admin.execute("update awr_team.evidence set payload_json=payload_json||jsonb_build_object('passed',false) where id=$1",&[&ev["evidence_id"].as_str().unwrap()]).await.unwrap();
        }
        let v = cmd(
            &f.reads,
            REVIEWER,
            "session-reviewer",
            "approve-it",
            "review.decide",
            json!({"round_id":id,"decision":"approve","reason":"Reviewing the supplied bytes."}),
        )
        .await;
        let why = v.as_ref().unwrap_err().review_submission_reason();
        let expected = if content_only {
            "manifest_content_unavailable"
        } else {
            "evidence_integrity_unavailable"
        };
        let n: i64 = f
            .admin
            .query_one(
                "select count(*) from awr_team.review_decisions where review_round_id=$1",
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        let ret=cmd(&f.reads,REVIEWER,"session-reviewer","reject-it","review.decide",json!({"round_id":id,"decision":"reject","reason":"The original bytes are not available."})).await;
        c.record(
            &format!("decision-integrity-bytes-only-{content_only}"),
            why == Some(expected) && n == 0 && ret.is_ok(),
            expected,
            &project(&f.config).await,
            &format!("reason={why:?} decisions={n} reject={}", outcome(&ret)),
            receipts(&f.admin).await,
        );
    }
    c.done()
}

#[tokio::test]
async fn invalid_round_cannot_hide_latest_output() {
    let t = Desk::create(TRUST, true).await;
    let id = t.reviewed().await;
    t.execution("new-job", "a", "succeeded", Some(hash(NOTES)), 2)
        .await;
    let fail = t
        .evidence(
            "new-report",
            Some("new-job"),
            json!({"output_digest":hash(NOTES),"failed_checks":["report"]}),
        )
        .await;
    let base = project(&t.cfg).await;
    assert_eq!(base["implemented"]["execution_id"], "new-job");
    assert!(!observed(&base, &fail));
    let mut c = Checks::default();
    for (key, mutation, restore) in [
        (
            "executor",
            "executions set executor_actor_id='agent' where id='artifact-job'",
            "executions set executor_actor_id='builder' where id='artifact-job'",
        ),
        (
            "artifact",
            "artifacts set state='missing' where id=(select artifact_id from awr_team.evidence where execution_id='artifact-job')",
            "artifacts set state='finalized' where id=(select artifact_id from awr_team.evidence where execution_id='artifact-job')",
        ),
        (
            "bundle",
            "review_rounds set bundle_hash='other'",
            "review_rounds set bundle_hash=(select digest from awr_team.evidence where execution_id='artifact-job')",
        ),
    ] {
        assert_eq!(
            t.db.execute(&format!("update awr_team.{mutation}"), &[])
                .await
                .unwrap(),
            1
        );
        let p = project(&t.cfg).await;
        let r = t.complete(&id, &format!("close-{key}")).await;
        c.record(
            &format!("retarget-{key}"),
            p["verified"]["status"] == "failed"
                && observed(&p, &fail)
                && p["goal_closable"] == false
                && r.is_err(),
            "invalid old approval exposes failed newer output",
            &p,
            &format!(
                "new-failure-visible={} old-complete={}",
                observed(&p, &fail),
                outcome(&r)
            ),
            receipts(&t.db).await,
        );
        t.db.batch_execute(&format!("update awr_team.{restore}"))
            .await
            .unwrap();
    }
    c.done()
}
#[tokio::test]
async fn simulated_and_literal_policy_controls() {
    let mut c = Checks::default();
    for name in ["agent_execution_and_independent_review", "simulated_member"] {
        let t = Desk::create(name, false).await;
        let id = t.reviewed().await;
        let p = project(&t.cfg).await;
        let r = t.complete(&id, "literal-name").await;
        c.record(
            &format!("literal-{name}"),
            r.is_ok() == (p["goal_closable"] == true),
            "literal unrecognized name uses default trusted path",
            &p,
            &outcome(&r),
            receipts(&t.db).await,
        );
    }
    for simulated in [false, true] {
        let s = SourceFixture::new(simulated).await;
        let f = &s.f;
        f.check("valid", Outcome::Passed).await;
        let before = project(&f.config).await;
        let expected = if simulated {
            "simulated_only"
        } else {
            "satisfied"
        };
        assert_eq!(before["approved"]["status"], expected);
        f.admin
            .execute(
                "update awr_team.executions set result_digest=null where work_id='a'",
                &[],
            )
            .await
            .unwrap();
        let p = project(&f.config).await;
        let r = admit(f, "missing-result").await;
        c.record(
            &format!("missing-recorded-result-simulated-{simulated}"),
            p["approved"]["status"] == "invalidated" && r.is_err(),
            "no execution digest means invalid approval",
            &p,
            &outcome(&r),
            receipts(&f.admin).await,
        );
        f.admin
            .execute(
                "update awr_team.executions set result_digest=$1 where work_id='a'",
                &[&hash(CONTENT)],
            )
            .await
            .unwrap();
        f.integrate().await;
        let p = project(&f.config).await;
        let r = s.try_finalize("valid-policy").await;
        c.record(
            &format!("active-policy-simulated-{simulated}"),
            r.is_ok() && p["approved"]["status"] == expected && p["goal_closable"] == (!simulated),
            "record actual policy basis without uplifting simulated review",
            &p,
            &outcome(&r),
            receipts(&f.admin).await,
        )
    }
    c.done()
}

async fn delivery_desk(policy: &str) -> Fixture {
    use awr_team::delivery::{ArtifactEntry, ArtifactManifest, IntegrationOperation};
    let t = Desk::create(policy, false).await;
    let stream = awr_core::Id::from(1).to_string();
    t.db.batch_execute("update awr_team.workstream_grants set can_manage=true where client_id='cli-a';
 insert into awr_team.actors(tenant_id,id,kind,display_name,status) values ('reader-tenant','integrator','system','Build system','active'),('reader-tenant','supervisor','human','Release team','active');
 insert into awr_team.project_memberships(tenant_id,project_id,actor_id,role,business_roles) values ('reader-tenant','reader-project','integrator','admin',null),('reader-tenant','reader-project','supervisor','maintainer','[\"deliverer\"]');").await.unwrap();
    for (actor, client, id, token) in [
        ("integrator", "cli-worker", "integration-worker", WORKER),
        (
            "supervisor",
            "cli-supervisor",
            "integration-supervisor",
            SUPERVISOR,
        ),
    ] {
        t.db.execute("insert into awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) values($1,$2,$3,$4,$5)",&[&TENANT,&id,&actor,&client,&workstream_credential_hash(token).unwrap()]).await.unwrap();
        t.db.execute("insert into awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_manage) values($1,$2,$3,$4,$5,1,true,true,$6)",&[&TENANT,&PROJECT,&actor,&client,&stream,&(actor=="integrator")]).await.unwrap();
    }
    t.db.execute("insert into awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version) values ($1,$2,'publish','main','a','supervisor','cli-supervisor','handover','active',$3,1)",&[&TENANT,&PROJECT,&stream]).await.unwrap();
    let prep = prepare(&t.api, A, "a").await;
    let claim=cmd(&t.api,A,"session-a","take-release","task.claim_available",json!({"expected_responsibility_version":prep["data"]["responsibility"]["version"],"expected_work_version":prep["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":3600})).await.unwrap();
    let set = integration_fixture::set(&prepare(&t.api, A, "a").await);
    let m = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "published".into(),
            sha256: hash(CONTENT),
            byte_length: CONTENT.len().to_string(),
            locator: "git-path:src/output.txt".into(),
        }],
    };
    let resource = "fixture://round10-repo";
    let selection=SelectDeliveryCandidate{
   request_id:"set-intended-build".into(),read_set:set.clone(),session_id:"session-a".into(),claim_id:claim["claim_id"].as_str().unwrap().into(),fence:claim["fence"].as_str().unwrap().into(),lease_version:claim["lease_version"].as_str().unwrap().into(),expected_selected_digest:None,
   candidate:serde_json::from_value(json!({"binding":{"tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":stream,"work_id":"a","candidate_id":"proposed","candidate_version":"1","contract_hash":t.contract,"manifest_digest":m.digest().unwrap(),"source_revision":{"resource":resource,"format":"git_sha256","value":"f".repeat(64)},"required_checks":["report"],"target":{"resource":resource,"reference":"main","precondition":{"kind":"missing"}}},"manifest":m})).unwrap()
 };
    let store = DeliverySyncStore::from_config(t.cfg.clone());
    store
        .select_candidate(TENANT, PROJECT, A, selection.clone())
        .await
        .unwrap();
    let digest = selection.candidate.binding.digest().unwrap();
    store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                read_set: set.clone(),
                request_id: "add-connector".into(),
                expected_connector_version: "0".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "git".into(),
                    provider: "reference".into(),
                    resource: resource.into(),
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
    t.seed().await;
    let mut payload = passing(CONTENT);
    payload["delivery_candidate_digest"] = json!(digest);
    let id = t
        .evidence("submit-trusted", Some("artifact-job"), payload)
        .await;
    let rr = t.approve(&id).await;
    let decision: String =
        t.db.query_one(
            "select id from awr_team.review_decisions where review_round_id=$1",
            &[&rr],
        )
        .await
        .unwrap()
        .get(0);
    let evidence = json!({"evidence_id":id});
    let request = PrepareDeliveryIntegration {
        request_id: "admit-trusted".into(),
        read_set: set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        selection_version: "1".into(),
        candidate_digest: digest,
        evidence_id: id,
        review_round_id: rr,
        review_decision_id: decision,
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
    f.check("observed-success", Outcome::Passed).await;
    f
}
#[tokio::test]
async fn repository_policy_boundaries() {
    let mut c = Checks::default();
    for policy in [
        TRUST,
        "independent_review",
        "trusted_execution_and_author_self_review",
        "review",
        "trusted_execution",
        "ordinary_confirm",
    ] {
        let f = delivery_desk(policy).await;
        let integrates = !matches!(policy, "trusted_execution" | "ordinary_confirm");
        let p = project(&f.config).await;
        let result = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await;
        c.record(
            &format!("integration-{policy}"),
            p["approved"]["status"] == "satisfied"
                && if integrates {
                    result.is_ok()
                } else {
                    matches!(result, Err(PgError::ReviewRequired))
                },
            "respect integration policy allowlist",
            &p,
            &outcome(&result),
            receipts(&f.admin).await,
        );
        if integrates && result.is_ok() {
            f.integrate().await;
        }
        let finish = cmd(
            &f.reads,
            SUPERVISOR,
            "publish",
            "finish-release",
            "delivery.finalize",
            json!({"context_complete":true,"evidence_id":f.request.evidence_id}),
        )
        .await;
        c.record(
            &format!("finalize-{policy}"),
            finish.is_ok(),
            "valid delivery finalizes on supported route",
            &project(&f.config).await,
            &outcome(&finish),
            receipts(&f.admin).await,
        );
    }
    c.done()
}

#[tokio::test]
async fn foreign_execution_cannot_recover_primary_check() {
    let mut c = Checks::default();
    for field in [
        "work-and-contract",
        "scope",
        "input",
        "contract",
        "matching",
    ] {
        let t = Desk::create(TRUST, true).await;
        let id = t.reviewed().await;
        t.evidence(
            "red",
            None,
            json!({"check":"report","passed":false,"output_digest":hash(CONTENT)}),
        )
        .await;
        let start = t.complete(&id, "before-foreign").await;
        assert!(matches!(start, Err(PgError::EvidenceInvalid)));
        let work = if field == "work-and-contract" {
            "c"
        } else {
            "a"
        };
        let input = if field == "input" {
            hash("other inputs")
        } else {
            INPUT.into()
        };
        let scope = if field == "scope" {
            "elsewhere"
        } else {
            "main"
        };
        let from = if field.contains("contract") { "c" } else { "a" };
        assert_eq!(t.db.execute("insert into awr_team.executions(tenant_id,project_id,id,work_id,scope_id,contract_hash,input_digest,result_digest,executor_actor_id,state,coordinator_epoch,fence)
    select tenant_id,project_id,'check-job',$1,$2,contract_hash,$3,$4,'builder','succeeded','epoch-a',2 from awr_team.work_contracts where work_id=$5",&[&work,&scope,&input,&hash(CONTENT),&from]).await.unwrap(),1);
        let rerun = t
            .evidence("retry", Some("check-job"), passing(CONTENT))
            .await;
        let p = project(&t.cfg).await;
        let end = t.complete(&id, "after-foreign").await;
        let valid = field == "matching";
        c.record(
            &format!("retry-binding-{field}"),
            end.is_ok() == valid && (p["verified"]["status"] == "satisfied") == valid,
            if valid {
                "matching retry recovers"
            } else {
                "contradictory execution identity cannot clear the failure"
            },
            &p,
            &format!(
                "before={} visible={} after={}",
                outcome(&start),
                observed(&p, &rerun),
                outcome(&end)
            ),
            receipts(&t.db).await,
        );
    }
    c.done()
}
#[tokio::test]
async fn selected_trusted_approval_vs_delivery() {
    let mut c = Checks::default();
    let f = delivery_desk("independent_review").await;
    for (key, stmt, undo) in [
        (
            "wrong-work",
            "executions set work_id='c'",
            "executions set work_id='a'",
        ),
        (
            "wrong-scope",
            "executions set scope_id='other'",
            "executions set scope_id='main'",
        ),
        (
            "missing-result",
            "executions set result_digest=null",
            "executions set result_digest=(select execution_result_digest from awr_team.evidence)",
        ),
        (
            "tampered-round",
            "review_rounds set execution_id=null",
            "review_rounds set execution_id='artifact-job'",
        ),
        (
            "missing-bytes",
            "artifacts set state='missing' where id=(select artifact_id from awr_team.evidence where work_id='a')",
            "artifacts set state='finalized' where id=(select artifact_id from awr_team.evidence where work_id='a')",
        ),
        (
            "bundle-only",
            "review_rounds set evidence_id=null",
            "review_rounds set evidence_id=(select id from awr_team.evidence)",
        ),
    ] {
        assert_eq!(
            f.admin
                .execute(&format!("update awr_team.{stmt}"), &[])
                .await
                .unwrap(),
            1
        );
        let p = project(&f.config).await;
        let r = admit(&f, key).await;
        c.record(
            &format!("selected-trusted-{key}"),
            r.is_err() && stage(&p, "approved"),
            "unusable selected round cannot satisfy required approval",
            &p,
            &outcome(&r),
            receipts(&f.admin).await,
        );
        assert_eq!(
            f.admin
                .execute(&format!("update awr_team.{undo}"), &[])
                .await
                .unwrap(),
            1
        );
    }
    f.integrate().await;
    f.admin
        .execute("update awr_team.executions set work_id='c'", &[])
        .await
        .unwrap();
    let p = project(&f.config).await;
    let r = cmd(
        &f.reads,
        SUPERVISOR,
        "publish",
        "complete-other-work",
        "delivery.finalize",
        json!({"context_complete":true,"evidence_id":f.request.evidence_id}),
    )
    .await;
    c.record(
        "selected-trusted-finalize-work",
        stage(&p, "approved") && r.is_err(),
        "same wrong-work check at finalization",
        &p,
        &outcome(&r),
        receipts(&f.admin).await,
    );
    c.done()
}

// Integration controls distinguishing imported report history from command-side validation.
#[tokio::test]
async fn confirm_foreign_execution_submission_control() {
    let mut c = Checks::default();
    for mode in ["prepare", "finalize", "complete"] {
        let f = delivery_desk(TRUST).await;
        if mode != "prepare" {
            f.integrate().await;
        }
        // Distinct published contract for c. Only the output bytes happen to be identical.
        let affected = f.admin.execute(
            "insert into awr_team.executions(tenant_id,project_id,id,work_id,scope_id,contract_hash,input_digest,result_digest,executor_actor_id,state,coordinator_epoch,fence)
             select tenant_id,project_id,'other-task','c','main',contract_hash,$1,$2,'builder','succeeded','epoch-a',1 from awr_team.work_contracts where work_id='c'",
            &[&INPUT,&hash(CONTENT)]).await.unwrap();
        assert_eq!(affected, 1);
        let different: bool=f.admin.query_one("select x.contract_hash<>y.contract_hash from awr_team.executions x join awr_team.executions y on y.id='artifact-job' where x.id='other-task'",&[]).await.unwrap().get(0);
        assert!(different);
        send(
            &f,
            "report-red",
            json!({"failed_checks":["report"],"output_digest":hash(CONTENT)}),
            None,
            None,
        )
        .await;
        let mut body = passing(CONTENT);
        body["delivery_candidate_digest"] = json!(f.request.candidate_digest);
        let direct=cmd(&f.reads,MACHINE,"builder-test","other-submission","evidence.submit",
            json!({"execution_id":"other-task","input_digest":INPUT,"payload":body,"artifact_text":CONTENT,"dirty_tree":false})).await;
        assert!(matches!(direct, Err(PgError::EvidenceInvalid)));
        let p = project(&f.config).await;
        assert_eq!(p["verified"]["status"], "failed");
        let run =
            |key: &'static str| {
                let f = &f;
                async move {
                    match mode {
                        "prepare" => admit(f, key).await,
                        "finalize" => cmd(
                            &f.reads,
                            SUPERVISOR,
                            "publish",
                            key,
                            "delivery.finalize",
                            json!({"context_complete":true,"evidence_id":f.request.evidence_id}),
                        )
                        .await,
                        _ => cmd(
                            &f.reads,
                            A,
                            "session-a",
                            key,
                            "work.complete",
                            json!({"context_complete":true,"evidence_id":f.request.evidence_id}),
                        )
                        .await,
                    }
                }
            };
        let pre = run("before-import").await;
        assert!(
            matches!(pre, Err(PgError::EvidenceInvalid)),
            "unexpected precondition {pre:?}"
        );
        let imported = ReviewStore::from_config(f.config.clone())
            .record_evidence(
                TENANT,
                PROJECT,
                "builder",
                "a",
                &f.set.contract_hash,
                None,
                &body,
                Some(CONTENT.as_bytes()),
                Some(INPUT),
                false,
                Some("other-task"),
            )
            .await;
        assert!(matches!(imported, Err(PgError::Unsupported(_))));
        let p = project(&f.config).await;
        let r = run("after-import").await;
        let intents: i64 = f
            .admin
            .query_one(
                "select count(*) from awr_team.delivery_integration_intents where work_id='a'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        c.record(
            &format!("direct-submission-{mode}"),
            r.is_err() && p["verified"]["status"] == "failed",
            "a report contradicted by its execution cannot recover report",
            &p,
            &format!(
                "direct={} before={} legacy-refused={} after={} intents={intents}",
                outcome(&direct),
                outcome(&pre),
                imported.is_err(),
                outcome(&r)
            ),
            receipts(&f.admin).await,
        );
    }
    c.done()
}

#[tokio::test]
async fn confirm_review_target_from_event_only_report() {
    let mut c = Checks::default();
    let t = Desk::create("review", false).await;
    t.seed().await;
    let bad = t
        .evidence(
            "actual",
            Some("artifact-job"),
            json!({"output_digest":hash(CONTENT),"failed_checks":["report"]}),
        )
        .await;
    let before = project(&t.cfg).await;
    assert!(observed(&before, &bad) && before["verified"]["status"] == "failed");
    let other=cmd(&t.api,MACHINE,"builder-test","other","evidence.submit",json!({"input_digest":INPUT,"payload":passing(NOTES),"artifact_text":NOTES,"dirty_tree":false})).await.unwrap();
    let id = other["evidence_id"].as_str().unwrap();
    let pre = project(&t.cfg).await;
    assert_eq!(pre["verified"]["status"], "failed");
    t.approve(id).await;
    let p = project(&t.cfg).await;
    let r = t.complete(id, "event-only-close").await;
    c.record(
        "review-event-retarget",
        p["verified"]["status"] == "failed"
            && observed(&p, &bad)
            && p["goal_closable"] == false
            && r.is_err(),
        "review with no execution cannot hide failed output",
        &p,
        &format!(
            "before=failed actual-visible={} complete={}",
            observed(&p, &bad),
            outcome(&r)
        ),
        receipts(&t.db).await,
    );
    c.done()
}

#[tokio::test]
async fn confirm_bundle_controls_and_missing_pin_constraint() {
    let mut c = Checks::default();
    for pinned in [false, true] {
        let t = Desk::create(TRUST, false).await;
        t.seed().await;
        let good = t
            .evidence("report", Some("artifact-job"), passing(CONTENT))
            .await;
        t.historical(&good, pinned, None).await;
        if pinned {
            let err=t.db.execute("update awr_team.review_rounds set evidence_id='missing-pin' where id='imported'",&[]).await.unwrap_err();
            assert_eq!(
                err.code(),
                Some(&tokio_postgres::error::SqlState::FOREIGN_KEY_VIOLATION)
            );
        }
        let vote = t.decide("approve-valid", "imported", "approve").await;
        let p = project(&t.cfg).await;
        let complete = t.complete(&good, "close-valid").await;
        c.record(
            &format!("matching-bundle-pinned-{pinned}"),
            vote.is_ok() && p["goal_closable"] == true && complete.is_ok(),
            "matching positive round can be approved and used",
            &p,
            &format!("vote={} complete={}", outcome(&vote), outcome(&complete)),
            receipts(&t.db).await,
        );
    }
    c.done()
}

#[tokio::test]
async fn confirm_verification_digest_drift() {
    let mut c = Checks::default();
    for old in [true, false] {
        let t = Desk::create(TRUST, old).await;
        let reviewed = t.reviewed().await;
        let failed = t
            .evidence(
                "failed",
                None,
                json!({"passed":false,"check":"report","output_digest":hash(CONTENT)}),
            )
            .await;
        let other = t
            .evidence(
                "independent",
                None,
                json!({"passed":true,"check":"style","output_digest":hash(CONTENT)}),
            )
            .await;
        let before = project(&t.cfg).await;
        assert!(observed(&before, &failed));
        assert_eq!(before["verified"]["status"], "failed");
        assert!(matches!(
            t.complete(&reviewed, "before").await,
            Err(PgError::EvidenceInvalid)
        ));
        assert_eq!(t.db.execute("update awr_team.evidence set payload_json=jsonb_set(payload_json,'{check}',to_jsonb('report'::text)) where id=$1",&[&other]).await.unwrap(),1);
        let p = project(&t.cfg).await;
        assert!(observed(&p, &failed) && observed(&p, &other));
        let r = t.complete(&reviewed, "after").await;
        c.record(
            &format!("altered-retry-legacy-{old}"),
            r.is_err() && p["goal_closable"] == false,
            "integrity failure in verification cannot turn red into accepted",
            &p,
            &format!("before=EvidenceInvalid after={}", outcome(&r)),
            receipts(&t.db).await,
        );
    }
    c.done()
}
