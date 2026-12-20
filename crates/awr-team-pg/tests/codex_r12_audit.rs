// Independent Round 12 checks. Install temporarily under crates/awr-team-pg/tests.
// Each entry starts at the public fixture boundary. No previous audit test is included.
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
    CompletionStage, WorkContract,
    delivery::{ArtifactEntry, ArtifactManifest, VerificationOutcome as Outcome},
};
use awr_team_pg::*;
use delivery::SourceFixture;
use fixture::*;
use integration_fixture::{Fixture, INPUT, SUPERVISOR};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, Config};

async fn view(cfg: &Config) -> Value {
    let data = DeliveryReleaseStore::from_config(cfg.clone())
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    let p = json!(data);
    assert_eq!(
        p["goal_closable"],
        p["missing_required_stages"] == json!([])
    );
    p
}
async fn send(
    api: &WorkstreamReadStore,
    token: &str,
    sid: &str,
    request: &str,
    op: &str,
    mut body: Value,
) -> PgResult<Value> {
    body["session_id"] = json!(sid);
    body["expected_session_version"] = json!("1");
    let prepared = prepare(api, token, "a").await;
    let reply = api
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(&prepared, request, op, body),
        )
        .await?;
    Ok(reply["receipt"]["data"].clone())
}
async fn writes(db: &Client) -> [i64; 3] {
    let x=db.query_one("SELECT (SELECT count(*) FROM awr_team.review_decisions),(SELECT count(*) FROM awr_team.delivery_integration_intents),(SELECT count(*) FROM awr_team.completion_receipts)",&[]).await.unwrap();
    [x.get(0), x.get(1), x.get(2)]
}
fn outcome<T>(op: &PgResult<T>) -> String {
    match op {
        Ok(_) => "accepted".into(),
        Err(e) => format!("{e:?}"),
    }
}
#[derive(Default)]
struct Log(Vec<String>);
impl Log {
    async fn note(
        &mut self,
        db: &Client,
        key: &str,
        want: &str,
        p: &Value,
        op: &str,
        detail: &str,
        ok: bool,
    ) {
        let [votes, intents, receipts] = writes(db).await;
        eprintln!(
            "\nR12\t{key}\t{}\t{want}\t{}\t{}\t{}\t{}\t{op}\t{votes}\t{intents}\t{receipts}\t{detail}",
            if ok { "PASS" } else { "FAIL" },
            p["approved"]["status"],
            p["verified"]["status"],
            p["missing_required_stages"],
            p["goal_closable"]
        );
        if !ok {
            self.0.push(key.into())
        }
    }
    fn check(self) {
        assert!(self.0.is_empty(), "Unmet invariants: {:?}", self.0);
    }
}
async fn add_report(
    f: &Fixture,
    key: &str,
    mut payload: Value,
    attachment: Option<&str>,
) -> String {
    payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    send(&f.reads,A,"session-a",key,"evidence.submit",json!({"dirty_tree":false,"input_digest":INPUT,"payload":payload,"artifact_text":attachment})).await.unwrap()["evidence_id"].as_str().unwrap().into()
}
async fn action(s: &SourceFixture, route: &str, key: &str) -> PgResult<Value> {
    let f = &s.f;
    match route {
        "prepare" => {
            let mut req = f.request.clone();
            req.request_id = key.into();
            f.store
                .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
                .await
        }
        "work" => {
            send(
                &f.reads,
                SUPERVISOR,
                "session-supervisor",
                key,
                "work.complete",
                json!({"evidence_id":f.request.evidence_id,"context_complete":true}),
            )
            .await
        }
        "finalize" => s.try_finalize(key).await,
        _ => unreachable!(),
    }
}
async fn start(route: &str) -> SourceFixture {
    let s = SourceFixture::new(false).await;
    if route == "prepare" {
        s.f.check("initial-pass", Outcome::Passed).await;
    } else {
        s.f.integrate().await;
    }
    assert_eq!(view(&s.f.config).await["verified"]["status"], "satisfied");
    s
}
#[tokio::test]
async fn current_negative_rewritten_without_fresh_rerun() {
    let mut log = Log::default();
    for (variant, route) in [
        ("diagnostic", "prepare"),
        ("diagnostic", "work"),
        ("diagnostic", "finalize"),
        ("unnamed", "finalize"),
        ("bound", "finalize"),
        ("invalid-type", "finalize"),
        ("missing-verdict", "finalize"),
        ("lost-attachment", "finalize"),
        ("restored", "finalize"),
    ] {
        let s = start(route).await;
        let f = &s.f;
        let mut body = json!({"passed":false,"check":"report"});
        if variant == "unnamed" {
            body.as_object_mut().unwrap().remove("check");
        }
        if !matches!(variant, "diagnostic" | "unnamed" | "restored") {
            body["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
        }
        let ev = add_report(
            f,
            "r12-negative",
            body,
            (variant == "lost-attachment").then_some("failure log"),
        )
        .await;
        let base = view(&f.config).await;
        assert_eq!(base["verified"]["status"], "failed");
        let before = writes(&f.admin).await;
        assert!(matches!(
            action(&s, route, "before").await,
            Err(PgError::EvidenceInvalid)
        ));
        let edit = match variant {
            "invalid-type" => {
                "UPDATE awr_team.evidence SET payload_json=jsonb_set(payload_json,'{passed}','\"true\"') WHERE id=$1"
            }
            "missing-verdict" => {
                "UPDATE awr_team.evidence SET payload_json=payload_json-'passed' WHERE id=$1"
            }
            "lost-attachment" => {
                "UPDATE awr_team.evidence SET artifact_id=NULL,payload_json=jsonb_set(payload_json,'{passed}','true') WHERE id=$1"
            }
            _ => {
                "UPDATE awr_team.evidence SET payload_json=jsonb_set(payload_json,'{passed}','true') WHERE id=$1"
            }
        };
        assert_eq!(f.admin.execute(edit, &[&ev]).await.unwrap(), 1);
        let fixed = variant == "restored";
        if fixed {
            f.check("independent-new-pass", Outcome::Passed).await;
        }
        let p = view(&f.config).await;
        let result = action(&s, route, "after").await;
        let ok = if fixed {
            p["goal_closable"] == true && result.is_ok()
        } else {
            p["verified"]["status"] == "failed"
                && result.is_err()
                && writes(&f.admin).await == before
        };
        let detail = format!(
            "before=failed/EvidenceInvalid/{before:?},row={ev},after_runs={}",
            p["verified"]["runs"]
        );
        log.note(
            &f.admin,
            &format!("rewrite-{variant}-{route}"),
            if fixed {
                "fresh retest permits completion"
            } else {
                "failed, no write"
            },
            &p,
            &outcome(&result),
            &detail,
            ok,
        )
        .await;
    }
    log.check()
}
#[tokio::test]
async fn approval_requires_the_settled_execution_not_just_a_well_formed_receipt() {
    let mut log = Log::default();
    for (name, edit, sim) in [
        ("baseline", "", false),
        (
            "execution-version",
            "UPDATE awr_team.executions SET execution_version=execution_version+1 WHERE work_id='a'",
            false,
        ),
        (
            "environment",
            "UPDATE awr_team.executions SET environment_digest=repeat('1',64) WHERE work_id='a'",
            false,
        ),
        (
            "observations",
            "UPDATE awr_team.executions SET observed_paths_json='[\"src/api/other.json\"]' WHERE work_id='a'",
            false,
        ),
        (
            "receipt-digest",
            "UPDATE awr_team.execution_receipts SET digest=repeat('2',64) WHERE receipt_kind='caller_asserted'",
            false,
        ),
        ("sim-baseline", "", true),
        (
            "sim-environment",
            "UPDATE awr_team.executions SET environment_digest=repeat('1',64) WHERE work_id='a'",
            true,
        ),
        (
            "sim-version",
            "UPDATE awr_team.executions SET execution_version=execution_version+1 WHERE work_id='a'",
            true,
        ),
    ] {
        let s = SourceFixture::new(sim).await;
        let f = &s.f;
        f.integrate().await;
        let good = view(&f.config).await;
        assert_eq!(
            good["approved"]["status"],
            if sim { "simulated_only" } else { "satisfied" }
        );
        assert_eq!(good["goal_closable"], !sim);
        if !edit.is_empty() {
            assert_eq!(f.admin.execute(edit, &[]).await.unwrap(), 1);
        }
        let row=f.admin.query_one("SELECT r.receipt_kind,r.digest,r.payload_json,x.execution_version,x.environment_digest,x.observed_paths_json FROM awr_team.executions x JOIN awr_team.execution_receipts r ON x.id=r.execution_id WHERE x.work_id='a' ORDER BY r.created_at DESC,r.id DESC LIMIT 1",&[]).await.unwrap();
        let payload: Value = row.get(2);
        let digest_valid = awr_team::request_hash(&payload).unwrap() == row.get::<_, String>(1);
        let detail = format!(
            "kind={},digest_valid={digest_valid},execution_v={},receipt_v={},environment_matches={},paths_match={}",
            row.get::<_, String>(0),
            row.get::<_, i64>(3),
            payload["execution_version"],
            payload["environment_digest"] == row.get::<_, String>(4),
            payload["observed_paths"] == row.get::<_, Value>(5)
        );
        let p = view(&f.config).await;
        let r = s.try_finalize("settle").await;
        let ok = if edit.is_empty() {
            r.is_ok() && p["goal_closable"] == !sim
        } else {
            r.is_err()
                && p["goal_closable"] == false
                && p["approved"]["status"] != "satisfied"
                && writes(&f.admin).await[2] == 0
        };
        log.note(
            &f.admin,
            &format!("settlement-{name}"),
            if edit.is_empty() {
                "valid receipt, simulation stays simulated"
            } else {
                "no satisfied approval or closure, no receipt"
            },
            &p,
            &outcome(&r),
            &detail,
            ok,
        )
        .await;
    }
    log.check()
}

// The integration fixture has one CI connector. Use actual JSON evidence as an
// independent clock. A passing generation must keep its own SQL time as a
// competing pass, while the next negative inherits everything known upstream.
#[tokio::test]
async fn clock_step_between_the_receipt_read_and_inbox_insert() {
    let mut log = Log::default();
    for (variant, state) in [
        ("failed", Outcome::Failed),
        ("running", Outcome::Running),
        ("unknown", Outcome::Unknown),
        ("normal", Outcome::Failed),
        ("recovered", Outcome::Failed),
    ] {
        let s = start("finalize").await;
        let f = &s.f;
        let ev=add_report(f,"earlier-json",json!({"check":"report","passed":true,"output_digest":f.selection.candidate.manifest.entries[0].sha256}),None).await;
        f.check("last-ci-pass", Outcome::Passed).await;
        f.check("ci-head", state.clone()).await;
        let want = if state == Outcome::Failed {
            "failed"
        } else {
            "missing"
        };
        assert_eq!(view(&f.config).await["verified"]["status"], want);
        if variant != "normal" {
            // Receipt at t2 on last-ci-pass, then the wall clock moves backwards
            // BEFORE its INSERT. Both later clock samples are on the new time base.
            assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at-interval '1 hour',receipt_json=CASE WHEN event_id='ci-head' THEN jsonb_set(receipt_json,'{recorded_at_unix_ms}',to_jsonb((receipt_json->>'recorded_at_unix_ms')::bigint-3600000)) ELSE receipt_json END WHERE event_id IN ('last-ci-pass','ci-head')",&[]).await.unwrap(),2);
            assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts f SET envelope_json=jsonb_set(f.envelope_json,'{record,data,provenance,recorded_at_unix_ms}',i.receipt_json->'recorded_at_unix_ms',false) FROM awr_team.delivery_inbox i WHERE f.inbox_id=i.id AND i.event_id='ci-head'",&[]).await.unwrap(),1);
        }
        let times:Value=f.admin.query_one("SELECT json_agg(json_build_array(i.event_id, x.generation, (extract(epoch FROM i.recorded_at)*1000000)::bigint, (i.receipt_json->>'recorded_at_unix_ms')::bigint*1000, (extract(epoch FROM e.created_at)*1000000)::bigint) ORDER BY x.generation) FROM awr_team.delivery_inbox i JOIN awr_team.delivery_inspections x ON x.id=i.inspection_id CROSS JOIN awr_team.evidence e WHERE e.id=$1 AND i.event_id IN ('last-ci-pass','ci-head')",&[&ev]).await.unwrap().get(0);
        assert!(times[0][3].as_i64().unwrap() > times[0][4].as_i64().unwrap());
        if variant == "recovered" {
            f.check("fresh-pass", Outcome::Passed).await;
        }
        let p = view(&f.config).await;
        let r = s.try_finalize("after-clock").await;
        let ok = if variant == "recovered" {
            r.is_ok() && p["goal_closable"] == true
        } else {
            p["verified"]["status"] == want
                && matches!(r, Err(PgError::EvidenceInvalid))
                && writes(&f.admin).await[2] == 0
        };
        log.note(
            &f.admin,
            &format!("clock-{variant}"),
            if variant == "recovered" {
                "fresh retry succeeds"
            } else {
                want
            },
            &p,
            &outcome(&r),
            &format!("event,generation,inbox_us,receipt_us,prior_json_us={times}"),
            ok,
        )
        .await;
    }
    log.check()
}

const DOCUMENT: &str = "R12 weekly stock movement";
const ANNEX: &str = "R12 inventory variance";
const HUMAN: &str = "ordinary_confirm";
const STRICT: &str = "independent_review";
const REVIEW_TOKEN: &str =
    "awr1.round12-v.7777777777777777777777777777777777777777777777777777777777777777";
const ROBOT_TOKEN: &str =
    "awr1.round12-x.8888888888888888888888888888888888888888888888888888888888888888";
fn sha(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
struct Desk {
    _exclusive: std::sync::MutexGuard<'static, ()>,
    db: Client,
    cfg: Config,
    api: WorkstreamReadStore,
    hash: String,
    legacy: bool,
    proof: String,
    round: String,
    sidecar: Option<String>,
}
impl Desk {
    async fn setup(
        policy: &str,
        legacy: bool,
        governed: bool,
        selected: bool,
        old_hash: bool,
    ) -> Self {
        let (_exclusive, db, name, api) = if governed {
            setup_with_specs(governance::files(&governance::candidate(
                "governed_enforce",
                governance::complete(),
            )))
            .await
        } else {
            fixture::setup().await
        };
        let cfg = common::with_app_role(&common::test_config(), &name);
        enable_writes(&db).await;
        let mut contract: WorkContract = serde_json::from_value(
            prepare(&api, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        contract.completion_policy = policy.into();
        contract.required_completion_stages =
            vec![CompletionStage::Verified, CompletionStage::Approved];
        contract.validate().unwrap();
        let hash = contract.hash().unwrap();
        assert_eq!(db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(contract),&hash]).await.unwrap(),1);
        db.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES ('reader-tenant','exporter','system','Export service','active');
  INSERT INTO awr_team.project_memberships (tenant_id,project_id,actor_id,role) VALUES ('reader-tenant','reader-project','exporter','worker');
  UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a';
  UPDATE awr_team.project_memberships SET independent_review=true, role='developer',membership_version=membership_version+1 WHERE actor_id='reviewer';
  INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) SELECT tenant_id,project_id,actor_id,actor_id,'active' FROM awr_team.project_memberships WHERE actor_id IN ('agent','reviewer') ON CONFLICT DO NOTHING;").await.unwrap();
        for (token, actor, alias) in [
            (REVIEW_TOKEN, "reviewer", "round12-v"),
            (ROBOT_TOKEN, "exporter", "round12-x"),
        ] {
            let client = format!("cli-{alias}");
            let fingerprint = workstream_credential_hash(token).unwrap();
            db.execute("INSERT INTO awr_team.credentials (tenant_id,id,actor_id,client_id,secret_hash) VALUES ($1,$2,$3,$4,$5)",&[&TENANT,&alias,&actor,&client,&fingerprint]).await.unwrap();
            db.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write) VALUES ($1,$2,$3,$4,$5,1,true,true)",&[&TENANT,&PROJECT,&actor,&client,&awr_core::Id::from(1).to_string()]).await.unwrap();
            db.execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version) VALUES ($1,$2,$3,'main','a',$4,$5,$3,'active',$6,1)",&[&TENANT,&PROJECT,&alias,&actor,&client,&awr_core::Id::from(1).to_string()]).await.unwrap();
        }
        let mut desk = Self {
            _exclusive,
            db,
            cfg,
            api,
            hash,
            legacy,
            proof: String::new(),
            round: String::new(),
            sidecar: None,
        };
        let candidate = if selected {
            Some(desk.choose().await)
        } else {
            None
        };
        if legacy {
            desk.set_mode(false).await;
        }
        let mut ev_hash = desk.hash.clone();
        if old_hash {
            contract.acceptance.push("Archived criterion".to_owned());
            ev_hash = contract.hash().unwrap();
            assert_ne!(ev_hash, desk.hash);
        }
        desk.db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,scope_id,contract_hash,executor_actor_id,fence,input_digest,result_digest,state,coordinator_epoch) VALUES($1,$2,'export','a','main',$3,'exporter',1,$4,$5,'succeeded','epoch-a')",&[&TENANT,&PROJECT,&ev_hash,&INPUT,&sha(DOCUMENT)]).await.unwrap();
        let mut payload = json!({"passed":true,"check":"report","output_digest":sha(DOCUMENT)});
        if let Some(s) = &candidate {
            payload["delivery_candidate_digest"] = json!(s);
            desk.sidecar = Some(
                desk.submit(
                    "annex",
                    &ev_hash,
                    json!({"delivery_candidate_digest":s,"output_digest":sha(ANNEX)}),
                    None,
                    Some(ANNEX),
                )
                .await,
            );
        }
        desk.proof = desk
            .submit(
                "stock-list",
                &ev_hash,
                payload,
                Some("export"),
                Some(DOCUMENT),
            )
            .await;
        desk.round = if old_hash && legacy {
            assert!(matches!(
                desk.store()
                    .open_review(TENANT, PROJECT, "agent", "a", &desk.proof)
                    .await,
                Err(PgError::EvidenceInvalid)
            ));
            let hist_id = format!("hist-{}", desk.proof);
            assert_eq!(
                desk.db
                    .execute(
                        "INSERT INTO awr_team.review_rounds(
                             tenant_id, project_id, id, work_id, round_index, bundle_hash,
                             contract_hash, author_actor_id, state, evidence_id)
                         SELECT e.tenant_id, e.project_id, $4, e.work_id,
                                (SELECT COALESCE(max(round_index),0)+1 FROM awr_team.review_rounds
                                 WHERE tenant_id=e.tenant_id AND project_id=e.project_id AND work_id=e.work_id),
                                e.digest, e.contract_hash, 'agent', 'open', e.id
                         FROM awr_team.evidence e
                         WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                        &[&TENANT, &PROJECT, &desk.proof, &hist_id],
                    )
                    .await
                    .unwrap(),
                1
            );
            let pinned: String = desk
                .db
                .query_one(
                    "SELECT evidence_id FROM awr_team.review_rounds WHERE id=$1",
                    &[&hist_id],
                )
                .await
                .unwrap()
                .get(0);
            assert_eq!(pinned, desk.proof);
            hist_id
        } else {
            desk.open("open-review").await
        };
        desk
    }
    fn store(&self) -> ReviewStore {
        ReviewStore::from_config(self.cfg.clone())
    }
    async fn set_mode(&self, enabled: bool) {
        assert_eq!(
            self.db
                .execute(
                    "UPDATE awr_team.workstream_modes SET enabled=$1 WHERE tenant_id=$2 AND project_id=$3",
                    &[&enabled, &TENANT, &PROJECT]
                )
                .await
                .unwrap(),
            1
        );
    }
    async fn choose(&self) -> String {
        let pre = prepare(&self.api, A, "a").await;
        let claim=send(&self.api,A,"session-a","take-inventory","task.claim_available",json!({"expected_work_version":pre["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"expected_responsibility_version":pre["data"]["responsibility"]["version"],"ttl_seconds":1200})).await.unwrap();
        let manifest = ArtifactManifest {
            entries: [("summary", DOCUMENT), ("annex", ANNEX)]
                .into_iter()
                .map(|(name, content)| ArtifactEntry {
                    artifact_id: name.into(),
                    locator: format!("artifact:{name}.csv"),
                    sha256: sha(content),
                    byte_length: content.len().to_string(),
                })
                .collect(),
        };
        let rs = integration_fixture::set(&prepare(&self.api, A, "a").await);
        let selection=SelectDeliveryCandidate{
   request_id:"choose-export".into(),session_id:"session-a".into(),read_set:rs.clone(),expected_selected_digest:None,
   claim_id:claim["claim_id"].as_str().unwrap().into(),lease_version:claim["lease_version"].as_str().unwrap().into(),fence:claim["fence"].as_str().unwrap().into(),
   candidate:serde_json::from_value(json!({"manifest":manifest,"binding":{"tenant_id":TENANT,"project_id":PROJECT,"work_id":"a","scope_id":"main","workstream_id":rs.workstream_id,"candidate_id":"weekly-stock","candidate_version":"1","contract_hash":self.hash,"manifest_digest":manifest.digest().unwrap(),"required_checks":["report"],"target":{"resource":"fixture://round12-export","reference":"main","precondition":{"kind":"missing"}}}})).unwrap()
  };
        let id = selection.candidate.binding.digest().unwrap();
        DeliverySyncStore::from_config(self.cfg.clone())
            .select_candidate(TENANT, PROJECT, A, selection)
            .await
            .unwrap();
        id
    }
    async fn submit(
        &self,
        key: &str,
        hash: &str,
        body: Value,
        job: Option<&str>,
        file: Option<&str>,
    ) -> String {
        if self.legacy {
            self.store()
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "exporter",
                    "a",
                    hash,
                    None,
                    &body,
                    file.map(str::as_bytes),
                    Some(INPUT),
                    false,
                    job,
                )
                .await
                .unwrap()
                .id
        } else {
            send(&self.api,ROBOT_TOKEN,"round12-x",key,"evidence.submit",json!({"execution_id":job,"payload":body,"artifact_text":file,"input_digest":INPUT,"dirty_tree":false})).await.unwrap()["evidence_id"].as_str().unwrap().into()
        }
    }
    async fn open(&self, key: &str) -> String {
        if self.legacy {
            self.store()
                .open_review(TENANT, PROJECT, "agent", "a", &self.proof)
                .await
                .unwrap()
                .id
        } else {
            send(
                &self.api,
                A,
                "session-a",
                key,
                "review.open",
                json!({"evidence_id":self.proof}),
            )
            .await
            .unwrap()["round_id"]
                .as_str()
                .unwrap()
                .into()
        }
    }
    async fn approve(&self) -> PgResult<()> {
        if self.legacy {
            self.store()
                .decide_review(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    &self.round,
                    "approve",
                    "Compared the report against the inventory.",
                )
                .await
                .map(drop)
        } else {
            send(&self.api,REVIEW_TOKEN,"round12-v","review-stock","review.decide",json!({"round_id":self.round,"decision":"approve","reason":"Compared the report against the inventory."})).await.map(drop)
        }
    }
    async fn close(&self) -> PgResult<()> {
        if self.legacy {
            self.store()
                .complete(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    "cli-round12-v",
                    "complete-archive",
                    "a",
                    "main",
                    &self.proof,
                    None,
                    true,
                )
                .await
                .map(drop)
        } else {
            send(
                &self.api,
                A,
                "session-a",
                "complete-stock",
                "work.complete",
                json!({"context_complete":true,"evidence_id":self.proof}),
            )
            .await
            .map(drop)
        }
    }
    async fn edit(&self, sql: &str) {
        assert_eq!(self.db.execute(sql, &[]).await.unwrap(), 1, "{sql}");
    }
}

#[tokio::test]
async fn legacy_admission_compares_live_contract() {
    let mut log = Log::default();
    for stale in [false, true] {
        let d = Desk::setup(STRICT, true, false, false, stale).await;
        let same:bool=d.db.query_one("SELECT r.contract_hash=c.contract_hash FROM awr_team.review_rounds r JOIN awr_team.work_contracts c ON c.work_id=r.work_id WHERE r.id=$1",&[&d.round]).await.unwrap().get(0);
        assert_eq!(same, !stale);
        let vote = d.approve().await;
        let p = view(&d.cfg).await;
        let close = d.close().await;
        let written = writes(&d.db).await;
        log.note(
            &d.db,
            &format!("legacy-vote-prior-contract-{stale}"),
            if stale {
                "refuse approval, zero votes"
            } else {
                "one valid vote and receipt"
            },
            &p,
            &outcome(&vote),
            &format!("matches_current={same},completion={}", outcome(&close)),
            vote.is_ok() == same && written[0] == i64::from(same) && close.is_ok() == same,
        )
        .await;
    }
    log.check()
}
#[tokio::test]
async fn decisions_on_broken_unselected_evidence() {
    let mut log = Log::default();
    for legacy in [false, true] {
        for (label, edit) in [
            ("baseline", ""),
            (
                "artifact-link",
                "UPDATE awr_team.evidence SET artifact_id=NULL WHERE work_id='a'",
            ),
            (
                "byte-count",
                "UPDATE awr_team.artifacts SET byte_length=byte_length+9 WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a')",
            ),
            (
                "round-result",
                "UPDATE awr_team.review_rounds SET execution_result_digest=repeat('8',64)",
            ),
            (
                "bundle-digest",
                "UPDATE awr_team.evidence SET payload_json=payload_json || '{\"comment\":\"Edited after review opened\"}'",
            ),
            (
                "unpinned-bytes",
                "UPDATE awr_team.artifacts SET content=NULL WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a')",
            ),
        ] {
            let d = Desk::setup(STRICT, legacy, false, false, false).await;
            if label == "unpinned-bytes" {
                d.edit("UPDATE awr_team.review_rounds SET evidence_id=NULL")
                    .await;
            }
            if !edit.is_empty() {
                d.edit(edit).await;
            }
            let vote = d.approve().await;
            let p = view(&d.cfg).await;
            let close = d.close().await;
            let good = edit.is_empty();
            let written = writes(&d.db).await;
            let ok = vote.is_ok() == good
                && close.is_ok() == good
                && p["goal_closable"] == good
                && written[0] == i64::from(good);
            log.note(
                &d.db,
                &format!("admit-{label}-legacy-{legacy}"),
                if good {
                    "valid review and completion"
                } else {
                    "do not persist an approval on a broken submission"
                },
                &p,
                &outcome(&vote),
                &format!("completion={}", outcome(&close)),
                ok,
            )
            .await;
        }
    }
    log.check()
}
#[tokio::test]
async fn independently_attributed_human_reviews() {
    let mut log = Log::default();
    for policy in [HUMAN, STRICT] {
        for legacy in [false, true] {
            for (label, edit) in [
                ("clean", ""),
                (
                    "same-actor",
                    "UPDATE awr_team.review_decisions SET reviewer_actor_id='agent'",
                ),
                (
                    "same-person",
                    "UPDATE awr_team.review_decisions SET reviewer_person_id='agent'",
                ),
                (
                    "unknown-reviewer",
                    "UPDATE awr_team.review_decisions SET reviewer_person_id=NULL",
                ),
                (
                    "unsupported-basis",
                    "UPDATE awr_team.review_decisions SET approval_basis='unspecified'",
                ),
                (
                    "agent-vote",
                    "UPDATE awr_team.review_decisions SET independence_kind='agent_review',approval_basis='agent_review',reviewer_client_id='cli-round12-v'",
                ),
                (
                    "wrong-bundle",
                    "UPDATE awr_team.review_decisions SET bundle_hash=repeat('5',64)",
                ),
            ] {
                let d = Desk::setup(policy, legacy, false, false, false).await;
                d.approve().await.unwrap();
                let baseline = view(&d.cfg).await;
                assert_eq!(baseline["goal_closable"], true);
                assert!(
                    baseline["required_completion_stages"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("approved"))
                );
                if !edit.is_empty() {
                    d.edit(edit).await;
                }
                let attribution:Value=d.db.query_one("SELECT json_build_array(r.author_actor_id,r.author_person_id,d.reviewer_actor_id,d.reviewer_person_id,d.independence_kind,d.approval_basis) FROM awr_team.review_rounds r JOIN awr_team.review_decisions d ON r.id=d.review_round_id",&[]).await.unwrap().get(0);
                let p = view(&d.cfg).await;
                let close = d.close().await;
                let should_vote = edit.is_empty();
                let should_close = should_vote || policy == HUMAN;
                let ok = (p["approved"]["status"] == "satisfied") == should_vote
                    && p["goal_closable"] == should_vote
                    && close.is_ok() == should_close
                    && writes(&d.db).await[2] == i64::from(should_close);
                log.note(
                    &d.db,
                    &format!("human-{policy}-{label}-legacy-{legacy}"),
                    if should_vote {
                        "valid review"
                    } else if should_close {
                        "Approved missing, separate human confirmation allowed"
                    } else {
                        "Approved missing, no receipt"
                    },
                    &p,
                    &outcome(&close),
                    &format!("author,person,reviewer,person,kind,basis={attribution}"),
                    ok,
                )
                .await;
            }
        }
    }
    log.check()
}
#[tokio::test]
async fn explicit_ordinary_approval_still_obeys_governance() {
    let mut log = Log::default();
    for policy in [STRICT, HUMAN] {
        for label in ["changed-scope", "open-finding"] {
            let mut d = Desk::setup(policy, false, true, false, false).await;
            let early = d.round.clone();
            if label == "open-finding" {
                d.round = d.open("parallel-review").await;
            }
            d.approve().await.unwrap();
            assert_eq!(view(&d.cfg).await["goal_closable"], true);
            if label == "changed-scope" {
                d.edit("UPDATE awr_team.review_rounds SET governance_binding=repeat('2',64) WHERE governance_binding IS NOT NULL").await;
            } else {
                let finding=send(&d.api,REVIEW_TOKEN,"round12-v","counterexample","review.return",json!({"round_id":early,"reason":"The annex omits inventory with zero movement.","findings":[{"finding_key":"ZeroVariance","criterion":"verified","summary":"Stock with zero movement is absent","counterexample":{"given":"One unchanged stock item","when":"Generate the report","then":"The item is missing"}}]})).await.unwrap();
                assert_eq!(
                    finding["findings"]["open_blocking"],
                    json!(["ZeroVariance"])
                );
            }
            let p = view(&d.cfg).await;
            let close = d.close().await;
            let rejects = label == "open-finding" || policy != HUMAN;
            let ok = p["goal_closable"] == false
                && p["missing_required_stages"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("approved"))
                && close.is_err() == rejects;
            log.note(
                &d.db,
                &format!("governance-{label}-{policy}"),
                "do not count the required Approved stage",
                &p,
                &outcome(&close),
                if label == "open-finding" {
                    "review.return created a real open blocker"
                } else {
                    "stored binding differs from active scope"
                },
                ok,
            )
            .await;
        }
    }
    log.check()
}
#[tokio::test]
async fn no_receipt_for_incomplete_selected_delivery() {
    let mut log = Log::default();
    for policy in [STRICT, HUMAN] {
        for route in ["workstream", "retained", "legacy-opened"] {
            for edit in ["clean", "unreadable", "wrong-length"] {
                let mut d = Desk::setup(policy, route == "legacy-opened", false, true, false).await;
                d.approve().await.unwrap();
                assert_eq!(view(&d.cfg).await["approved"]["status"], "satisfied");
                if route == "retained" {
                    d.set_mode(false).await;
                    d.legacy = true;
                }
                let annex = d.sidecar.as_deref().unwrap();
                if edit != "clean" {
                    let sql = if edit == "unreadable" {
                        "UPDATE awr_team.artifacts SET content=NULL WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE id=$1)"
                    } else {
                        "UPDATE awr_team.artifacts SET byte_length=byte_length+1 WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE id=$1)"
                    };
                    assert_eq!(d.db.execute(sql, &[&annex]).await.unwrap(), 1);
                }
                let p = view(&d.cfg).await;
                let close = d.close().await;
                let intact = edit == "clean";
                let ok = close.is_ok() == intact
                    && (p["approved"]["status"] == "satisfied") == intact
                    && writes(&d.db).await[2] == i64::from(intact);
                log.note(
                    &d.db,
                    &format!("selection-{policy}-{route}-{edit}"),
                    if intact {
                        "intact candidate can complete"
                    } else {
                        "missing required annex blocks completion"
                    },
                    &p,
                    &outcome(&close),
                    &format!("annex_evidence={annex}"),
                    ok,
                )
                .await;
            }
        }
    }
    log.check()
}

#[tokio::test]
async fn later_rejection_and_direct_confirmation_attribution() {
    let mut log = Log::default();
    for policy in [HUMAN, STRICT] {
        for reject in [true, false] {
            let d = Desk::setup(policy, true, false, false, false).await;
            d.approve().await.unwrap();
            assert_eq!(view(&d.cfg).await["goal_closable"], true);
            if reject {
                d.edit("INSERT INTO awr_team.review_decisions(tenant_id,project_id,id,review_round_id,work_id,bundle_hash,reviewer_actor_id,reviewer_person_id,decision,reason,independence_kind,approval_basis,created_at)
    SELECT tenant_id,project_id,'r12-late-vote',review_round_id,work_id,bundle_hash,reviewer_actor_id,reviewer_person_id,'reject','Correction after a second look',independence_kind,approval_basis,created_at+interval '1 second' FROM awr_team.review_decisions").await;
            }
            let p = view(&d.cfg).await;
            let op = d
                .store()
                .complete(
                    TENANT,
                    PROJECT,
                    "agent",
                    "cli-a",
                    "direct-check",
                    "a",
                    "main",
                    &d.proof,
                    None,
                    true,
                )
                .await;
            let recorded =
                d.db.query_opt(
                    "SELECT approved_by_json FROM awr_team.completion_receipts WHERE work_id='a'",
                    &[],
                )
                .await
                .unwrap()
                .map(|x| x.get::<_, Value>(0))
                .unwrap_or(Value::Null);
            let ok = p["goal_closable"] == !reject
                && op.is_ok() == (!reject || policy == HUMAN)
                && (!reject
                    || (recorded["reviewer_actor_id"].is_null()
                        && recorded["approved_by"].is_null()));
            log.note(
                &d.db,
                &format!("receipt-{policy}-reject-{reject}"),
                if reject {
                    "never attribute a superseded approval"
                } else {
                    "valid approval"
                },
                &p,
                &outcome(&op),
                &format!("receipt={recorded}"),
                ok,
            )
            .await;
        }
    }
    log.check()
}

#[tokio::test]
async fn implemented_stage_when_only_an_artifact_establishes_the_result() {
    let mut log = Log::default();
    for (label, change) in [
        ("intact", ""),
        (
            "missing",
            "UPDATE awr_team.artifacts SET content=NULL WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a')",
        ),
        (
            "wrong-length",
            "UPDATE awr_team.artifacts SET byte_length=byte_length+1 WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a')",
        ),
        (
            "changed",
            "UPDATE awr_team.artifacts SET content=decode('61','hex') WHERE id=(SELECT artifact_id FROM awr_team.evidence WHERE work_id='a')",
        ),
        (
            "digest",
            "UPDATE awr_team.evidence SET digest=repeat('b',64)",
        ),
    ] {
        let (_lock, db, n, reads) = fixture::setup().await;
        enable_writes(&db).await;
        let cfg = common::with_app_role(&common::test_config(), &n);
        let mut c: WorkContract = serde_json::from_value(
            prepare(&reads, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        c.completion_policy = HUMAN.into();
        c.required_completion_stages = vec![CompletionStage::Implemented];
        c.validate().unwrap();
        assert_eq!(db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(c),&c.hash().unwrap()]).await.unwrap(),1);
        send(&reads,A,"session-a","store-only","evidence.submit",json!({"artifact_text":DOCUMENT,"input_digest":INPUT,"dirty_tree":false,"payload":{"check":"report","passed":true}})).await.unwrap();
        let p0 = view(&cfg).await;
        assert_eq!(p0["goal_closable"], true);
        assert_eq!(p0["implemented"]["artifact_digest"], sha(DOCUMENT));
        assert_eq!(p0["implemented"]["execution_id"], Value::Null);
        if !change.is_empty() {
            assert_eq!(db.execute(change, &[]).await.unwrap(), 1);
        }
        let p = view(&cfg).await;
        log.note(
            &db,
            &format!("implemented-{label}"),
            if change.is_empty() {
                "Implemented satisfied"
            } else {
                "no credit from sole invalid artifact"
            },
            &p,
            "read",
            &format!("implemented={}", p["implemented"]),
            p["goal_closable"] == change.is_empty(),
        )
        .await;
    }
    log.check()
}

#[tokio::test]
async fn superseded_passing_receipt_does_not_break_fresh_evaluation() {
    let mut log = Log::default();
    for (name, value) in [
        ("absent", Value::Null),
        ("noninteger", json!("unavailable")),
        ("out-of-range", json!(9223372036854775807_i64)),
    ] {
        let s = start("finalize").await;
        let f = &s.f;
        f.check("old-pass", Outcome::Passed).await;
        f.check("new-pass", Outcome::Passed).await;
        let baseline = view(&f.config).await;
        assert_eq!(baseline["goal_closable"], true);
        if value.is_null() {
            assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET receipt_json=receipt_json-'recorded_at_unix_ms' WHERE event_id='old-pass'",&[]).await.unwrap(),1);
        } else {
            assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{recorded_at_unix_ms}',$1) WHERE event_id='old-pass'",&[&value]).await.unwrap(),1);
        }
        let attempt = DeliveryReleaseStore::from_config(f.config.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await;
        let p = attempt.as_ref().map(|p| json!(p)).unwrap_or(Value::Null);
        let r = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, {
                let mut req = f.request.clone();
                req.request_id = "recheck".into();
                req
            })
            .await;
        log.note(
            &f.admin,
            &format!("superseded-pass-clock-{name}"),
            "newer valid pass remains readable",
            &p,
            &outcome(&attempt),
            &format!("independent_prepare={}", outcome(&r)),
            attempt.is_ok() && p["verified"]["status"] == "satisfied",
        )
        .await;
    }
    log.check()
}
