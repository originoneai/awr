// Check 9. Setup and transport helpers only from the supplied codex_r8_boundaries.rs.
#![allow(dead_code)]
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
    ArtifactEntry, DELIVERY_PROTOCOL, DELIVERY_PROTOCOL_VERSION, DeliveryEnvelope, DeliveryRecord,
    FactProvenance, FactSource, VerificationOutcome as O, VerificationRun,
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{CONTENT, Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER, run, set};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

async fn projection(f: &Fixture) -> Value {
    json!(
        DeliveryReleaseStore::from_config(f.config.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}
async fn persisted(f: &Fixture) -> (i64, i64, i64) {
    let r=f.admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.delivery_sync_intents WHERE origin='domain_acceptance')",&[]).await.unwrap();
    (r.get(0), r.get(1), r.get(2))
}
async fn submit(f: &Fixture, key: &str, mut payload: Value) -> Value {
    payload["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
    payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    run(&f.reads,A,key,"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"dirty_tree":false,"payload":payload})).await
}
fn verification(f: &Fixture, key: &str, check: &str, outcome: O) -> DeliveryRecord {
    DeliveryRecord::Verification(VerificationRun {
        binding: f.selection.candidate.binding.clone(),
        check: check.to_owned(),
        run_id: key.to_owned(),
        result_artifact: (outcome == O::Passed)
            .then(|| f.selection.candidate.manifest.entries[0].clone()),
        outcome,
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://r7/{key}"),
            observed_at_unix_ms: Some(1),
            recorded_at_unix_ms: 1,
        },
    })
}
async fn reserve(f: &Fixture, k: &str) -> String {
    f.store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                request_id: format!("reserve-{k}"),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                connector_version: f.request.connector_version.clone(),
                candidate_digest: f.request.candidate_digest.clone(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap()["data"]["inspection_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn batch(
    f: &Fixture,
    inspection_id: String,
    key: &str,
    objs: Vec<DeliveryRecord>,
) -> IngestDeliveryFacts {
    IngestDeliveryFacts {
        request_id: format!("ingest-{key}"),
        event_id: key.into(),
        connector_id: "git".into(),
        read_set: f.set.clone(),
        inspection_id,
        records: objs
            .into_iter()
            .map(|record| DeliveryEnvelope {
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                record,
            })
            .collect(),
    }
}
async fn ingest(f: &Fixture, req: IngestDeliveryFacts) -> PgResult<Value> {
    f.store.ingest_facts(TENANT, PROJECT, WORKER, req).await
}
async fn admit(f: &Fixture, k: &str) -> PgResult<Value> {
    let mut req = f.request.clone();
    req.request_id = k.into();
    f.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
        .await
}
const NOTES: &str = "Deployment notes for the verified build";
async fn attached(f: &Fixture, tag: &str, text: &str, extra: Value, exec: Option<&str>) -> Value {
    let mut body = json!({"output_digest":format!("{:x}",Sha256::digest(text)),"delivery_candidate_digest":f.request.candidate_digest,"passed":true});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"artifact_text":text,"input_digest":INPUT,"payload":body});
    if let Some(x) = exec {
        args["execution_id"] = json!(x);
    }
    run(&f.reads, A, tag, "evidence.submit", args).await
}
async fn revoke(f: &Fixture, id: &str) {
    f.admin
        .query_one(
            "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let out:String=f.admin.query_one("SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Superseded attachment')",&[&TENANT,&PROJECT,&id]).await.unwrap().get(0);
    assert_eq!(out, "revoked");
}
async fn original_attachment(f: &Fixture) -> (String, String, String) {
    let r = f
        .admin
        .query_one(
            "SELECT id,artifact_id,execution_id FROM awr_team.evidence WHERE output_digest=$1",
            &[&f.selection.candidate.manifest.entries[1].sha256],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2))
}
async fn chosen_notes(f: &Fixture) -> Option<String> {
    f.admin.query_opt("SELECT row->>'stored_artifact_id' FROM awr_team.delivery_integration_intents d CROSS JOIN LATERAL jsonb_array_elements(d.eligibility_json->'artifacts') row WHERE row->>'manifest_artifact_id'='notes'",&[]).await.unwrap().map(|r|r.get(0))
}
async fn renew_selection(f: &mut Fixture) {
    let old = &f.selection;
    run(&f.reads,A,"end-old","claim.release",json!({"session_id":"session-a","expected_session_version":"1","claim_id":old.claim_id,"expected_fence":old.fence,"expected_lease_version":old.lease_version})).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.projects SET coordinator_epoch='epoch-r7' WHERE tenant_id=$1 AND id=$2",&[&TENANT,&PROJECT]).await.unwrap(),1);
    let p = prepare(&f.reads, A, "a").await;
    let new=run(&f.reads,A,"take-new","claim.acquire",json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":3600})).await;
    f.set = set(&prepare(&f.reads, A, "a").await);
    let mut next = old.clone();
    next.request_id = "select-again".into();
    next.expected_selected_digest = Some(f.request.candidate_digest.clone());
    next.read_set = f.set.clone();
    next.claim_id = new["claim_id"].as_str().unwrap().into();
    next.fence = new["fence"].as_str().unwrap().into();
    next.lease_version = new["lease_version"].as_str().unwrap().into();
    let v = f
        .store
        .select_candidate(TENANT, PROJECT, A, next.clone())
        .await
        .unwrap();
    assert_eq!(v["data"]["selection_version"], "2");
    f.selection = next;
    f.request.selection_version = "2".into();
    f.request.read_set = f.set.clone();
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                request_id: "new-route".into(),
                read_set: f.set.clone(),
                expected_connector_version: "1".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "git".into(),
                    provider: "local_git".into(),
                    resource: f.selection.candidate.binding.target.resource.clone(),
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
    f.request.connector_version = "2".into();
}
async fn execute_again(f: &Fixture, result: &str) -> String {
    let c = &f.selection;
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","claim_id":c.claim_id,"expected_fence":c.fence,"expected_lease_version":c.lease_version,"expected_work_version":prepare(&f.reads,A,"a").await["data"]["runtime"]["work_version"],"input_digest":INPUT,"declared_scope":["src/api"]});
    let prepared = run(&f.reads, A, "r7-a", "execution.prepare", args.clone()).await;
    let x = prepared["execution_id"].as_str().unwrap();
    args.as_object_mut().unwrap().remove("input_digest");
    args.as_object_mut().unwrap().remove("declared_scope");
    args["expected_work_version"] =
        prepare(&f.reads, A, "a").await["data"]["runtime"]["work_version"].clone();
    args["execution_id"] = json!(x);
    args["expected_execution_version"] = prepared["execution_version"].clone();
    args["execution_mode"] = json!("caller_managed");
    let started = run(&f.reads, A, "r7-b", "execution.start", args).await;
    run(&f.reads,A,"r7-c","execution.report",json!({"session_id":"session-a","expected_session_version":"1","execution_id":x,"expected_execution_version":started["execution_version"],"outcome":"succeeded","output_digest":result,"observed_paths":["src/api/result.json"],"note":"Rebuilt package after rotation.","workspace_settlement":{"workspace_id":"synthetic-workspace-a","input_digest":INPUT,"environment_digest":"c".repeat(64),"claim_id":c.claim_id,"expected_fence":c.fence,"expected_lease_version":c.lease_version,"executor_stopped":true,"no_external_effects":true}})).await;
    x.to_owned()
}
struct Legacy {
    _guard: std::sync::MutexGuard<'static, ()>,
    admin: tokio_postgres::Client,
    store: ReviewStore,
    facts: DeliveryReleaseStore,
    hash: String,
    output: String,
    selected: Option<String>,
}
impl Legacy {
    async fn new(selected: bool) -> Self {
        let (guard, admin, db, reads) = setup().await;
        enable_writes(&admin).await;
        admin.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES ('reader-tenant','r7-worker','system','R7 runner','active');
        UPDATE awr_team.project_memberships SET independent_review=true,role='developer' WHERE actor_id='reviewer';
        UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a';").await.unwrap();
        let cfg = common::with_app_role(&common::test_config(), &db);
        let mut c: awr_team::WorkContract = serde_json::from_value(
            prepare(&reads, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        c.completion_policy = "trusted_execution_and_review".into();
        c.required_completion_stages = vec![
            awr_team::CompletionStage::Verified,
            awr_team::CompletionStage::Approved,
        ];
        c.validate().unwrap();
        let hash = c.hash().unwrap();
        let output = format!("{:x}", Sha256::digest(CONTENT));
        assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(c),&hash]).await.unwrap(),1);
        let digest = if selected {
            let p = prepare(&reads, A, "a").await;
            let claim=run(&reads,A,"claim-r7","task.claim_available",json!({"session_id":"session-a","expected_session_version":"1","expected_responsibility_version":p["data"]["responsibility"]["version"],"expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":3600})).await;
            let rs = set(&prepare(&reads, A, "a").await);
            let m = awr_team::delivery::ArtifactManifest {
                entries: vec![ArtifactEntry {
                    artifact_id: "package".into(),
                    sha256: output.clone(),
                    byte_length: CONTENT.len().to_string(),
                    locator: "artifact:package".into(),
                }],
            };
            let cand=serde_json::from_value(json!({"binding":{"tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":rs.workstream_id,"work_id":"a","candidate_id":"r7-build","candidate_version":"1","contract_hash":hash,"manifest_digest":m.digest().unwrap(),"required_checks":["report"],"source_revision":{"resource":"fixture://r7","format":"git_sha256","value":"a".repeat(64)},"target":{"resource":"fixture://r7","reference":"main","precondition":{"kind":"missing"}}},"manifest":m})).unwrap();
            let resp = DeliverySyncStore::from_config(cfg.clone())
                .select_candidate(
                    TENANT,
                    PROJECT,
                    A,
                    SelectDeliveryCandidate {
                        request_id: "choose-r7".into(),
                        read_set: rs,
                        candidate: cand,
                        claim_id: claim["claim_id"].as_str().unwrap().into(),
                        fence: claim["fence"].as_str().unwrap().into(),
                        lease_version: claim["lease_version"].as_str().unwrap().into(),
                        session_id: "session-a".into(),
                        expected_selected_digest: None,
                    },
                )
                .await
                .unwrap();
            Some(
                resp["data"]["candidate_digest"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        } else {
            None
        };
        admin
            .batch_execute("UPDATE awr_team.workstream_modes SET enabled=false")
            .await
            .unwrap();
        Self {
            _guard: guard,
            admin,
            store: ReviewStore::from_config(cfg.clone()),
            facts: DeliveryReleaseStore::from_config(cfg),
            hash,
            output,
            selected: digest,
        }
    }
    async fn execution(&self, id: &str, ep: Option<&str>, fence: i64, out: &str) {
        self.admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,effect_key,fencing_class,declared_scope_json,scope_id,result_digest,coordinator_epoch)
        VALUES($1,$2,$3,'a',$4,$5,$6,'r7-worker','succeeded',$3,'hard_fence','[]','main',$7,$8)",&[&TENANT,&PROJECT,&id,&fence,&self.hash,&INPUT,&out,&ep]).await.unwrap();
    }
    fn payload(&self, mut extra: Value) -> Value {
        if let Some(d) = &self.selected {
            extra["delivery_candidate_digest"] = json!(d);
        }
        extra["output_digest"] = json!(self.output);
        extra
    }
    async fn evidence(&self, x: Option<&str>, extra: Value) -> String {
        self.store
            .record_evidence(
                TENANT,
                PROJECT,
                "r7-worker",
                "a",
                &self.hash,
                None,
                &self.payload(extra),
                Some(CONTENT.as_bytes()),
                Some(INPUT),
                false,
                x,
            )
            .await
            .unwrap()
            .id
    }
    async fn reviewed(&self, id: &str) {
        let round = self
            .store
            .open_review(TENANT, PROJECT, "agent", "a", id)
            .await
            .unwrap();
        self.store
            .decide_review(
                TENANT,
                PROJECT,
                "reviewer",
                &round.id,
                "approve",
                "Reviewed the submitted build and its checks.",
            )
            .await
            .unwrap();
    }
    async fn historical_approved(&self, id: &str) {
        assert!(matches!(
            self.store
                .open_review(TENANT, PROJECT, "agent", "a", id)
                .await,
            Err(PgError::EvidenceInvalid)
        ));
        self.admin
            .execute(
                "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                 SELECT tenant_id, $2, id, COALESCE(NULLIF(trim(display_name),''), id), 'active'
                 FROM awr_team.actors WHERE tenant_id=$1 AND id='reviewer'
                 ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        self.admin
            .execute(
                "INSERT INTO awr_team.review_rounds(
                     tenant_id, project_id, id, work_id, round_index, bundle_hash,
                     contract_hash, author_actor_id, state, evidence_id)
                 SELECT e.tenant_id, e.project_id, 'hist-' || e.id, e.work_id,
                        (SELECT COALESCE(max(round_index),0)+1 FROM awr_team.review_rounds
                         WHERE tenant_id=e.tenant_id AND project_id=e.project_id AND work_id=e.work_id),
                        e.digest, e.contract_hash, 'agent', 'approved', e.id
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &id],
            )
            .await
            .unwrap();
        self.admin
            .execute(
                "INSERT INTO awr_team.review_decisions(
                     tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                     reviewer_actor_id, decision, reason, reviewer_person_id,
                     independence_kind, approval_basis)
                 SELECT e.tenant_id, e.project_id, 'hist-dec-' || e.id, 'hist-' || e.id, e.work_id,
                        e.digest, 'reviewer', 'approve', 'Reviewed the submitted build and its checks.',
                        'reviewer', 'team_independent', 'human_independent_review'
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &id],
            )
            .await
            .unwrap();
    }
    async fn inspect(&self) -> Value {
        json!(
            self.facts
                .five_fact_projection(TENANT, PROJECT, "a")
                .await
                .unwrap()
        )
    }
    async fn close(&self, id: &str, key: &str) -> (bool, (i64, i64, i64)) {
        let v = self.inspect().await;
        let end = self
            .store
            .complete(
                TENANT,
                PROJECT,
                "reviewer",
                "r7-client",
                key,
                "a",
                "main",
                id,
                None,
                true,
            )
            .await;
        let r=self.admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.completion_evidence WHERE evidence_id=$1)",&[&id]).await.unwrap();
        let counts = (r.get(0), r.get(1), r.get(2));
        eprintln!(
            "{key} selected={} verified={} approved={} goal_closable={} complete={:?} (receipts,completed,mappings)={counts:?}",
            self.selected.is_some(),
            v["verified"]["status"],
            v["approved"]["status"],
            v["goal_closable"],
            end.as_ref().map(|_| "accepted")
        );
        assert_eq!(counts, if end.is_ok() { (1, 1, 1) } else { (0, 0, 0) });
        (end.is_ok(), counts)
    }
    // Model historical evidence at import time, including pre-epoch events and absent event history.
    async fn imported(&self, x: Option<&str>, event: &str) -> String {
        let p = self.payload(json!({"passed":true,"check":"report"}));
        let canonical=awr_team::canonical_json(&json!({"work_id":"a","contract_hash":self.hash,"input_digest":INPUT,"output_digest":self.output,"execution_result_digest":self.output,"payload":p})).unwrap();
        let digest = format!("{:x}", Sha256::digest(canonical));
        self.admin.execute("INSERT INTO awr_team.artifacts(tenant_id,project_id,id,object_key,sha256,byte_length,media_type,state,created_by,content) VALUES($1,$2,'r7-art','r7/item',$3,$4,'text/plain','finalized','r7-worker',$5)",&[&TENANT,&PROJECT,&self.output,&(CONTENT.len() as i64),&CONTENT.as_bytes()]).await.unwrap();
        self.admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,execution_id,artifact_id,contract_hash,input_digest,output_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by) VALUES($1,$2,'r7-ev','a',$3,'r7-art',$4,$5,$6,$6,'report','trusted_executor',$7,$8,'r7-worker')",&[&TENANT,&PROJECT,&x,&self.hash,&INPUT,&self.output,&digest,&p]).await.unwrap();
        if event != "absent" {
            let mut ev =
                json!({"evidence_id":"r7-ev","digest":digest,"trust_basis":"trusted_executor"});
            if event != "untagged" {
                ev["coordinator_epoch"] = json!(event);
            }
            self.admin.execute("WITH bump AS (UPDATE awr_team.projects SET project_revision=project_revision+1 WHERE tenant_id=$1 AND id=$2 RETURNING project_revision)
            INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json)
            SELECT $1,$2,'r7-origin',project_revision,0,'evidence.recorded','r7-worker','a',$3 FROM bump",&[&TENANT,&PROJECT,&ev]).await.unwrap();
        }
        "r7-ev".into()
    }
}

// Non-agent identity setup from pg_workstream_reviews.rs.
use tokio_postgres::Client;
const RUNNER: &str =
    "awr1.runner-sys.dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const REVIEWER_TOKEN: &str =
    "awr1.reviewer-h.eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
async fn seed_review_actors(admin: &Client) {
    admin
        .batch_execute(
            "INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
                ('reader-tenant','runner','system','Runner','active')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
                ('reader-tenant','reader-project','runner','worker')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES
                ('reader-tenant','reader-project','person-author','Author','active'),
                ('reader-tenant','reader-project','reviewer','Reviewer','active')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
                ('reader-tenant','reader-project','bind-agent','person-author','agent','active')
             ON CONFLICT DO NOTHING;",
        )
        .await
        .unwrap();
    for (id, actor, client, token) in [
        ("runner-sys", "runner", "cli-runner", RUNNER),
        ("reviewer-h", "reviewer", "cli-reviewer", REVIEWER_TOKEN),
    ] {
        let hash = workstream_credential_hash(token).unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
                 VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
                &[&TENANT, &id, &actor, &client, &hash],
            )
            .await
            .unwrap();
    }
    let stream: String = admin
        .query_one(
            "SELECT workstream_id FROM awr_team.sessions WHERE id='session-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    for (client, actor) in [("cli-runner", "runner"), ("cli-reviewer", "reviewer")] {
        admin
            .execute(
                "INSERT INTO awr_team.workstream_grants(
                    tenant_id,project_id,actor_id,client_id,workstream_id,
                    authority_version,can_read,can_write)
                 VALUES($1,$2,$3,$4,$5,1,true,true)
                 ON CONFLICT DO NOTHING",
                &[&TENANT, &PROJECT, &actor, &client, &stream],
            )
            .await
            .unwrap();
    }
    for (session, actor, client) in [
        ("session-runner", "runner", "cli-runner"),
        ("session-reviewer", "reviewer", "cli-reviewer"),
    ] {
        admin
            .execute(
                "INSERT INTO awr_team.sessions(
                    tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,
                    conversation_id,state,workstream_id,ownership_version)
                 VALUES($1,$2,$3,'main','a',$4,$5,$3,'active',$6,1)
                 ON CONFLICT DO NOTHING",
                &[&TENANT, &PROJECT, &session, &actor, &client, &stream],
            )
            .await
            .unwrap();
    }
    enable_writes(admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships
             SET role='developer', independent_review=true,
                 membership_version=membership_version+1
             WHERE tenant_id='reader-tenant' AND project_id='reader-project'
               AND actor_id='reviewer';
             UPDATE awr_team.workstream_grants
             SET can_write=true, grant_version=grant_version+1
             WHERE client_id IN ('cli-runner','cli-reviewer')",
        )
        .await
        .unwrap();
}
fn hex8(s: &str) -> String {
    format!("{:x}", Sha256::digest(s))
}
async fn typed8(
    f: &Fixture,
    key: &str,
    mut body: Value,
    file: Option<&str>,
    job: Option<&str>,
) -> Value {
    if body.get("delivery_candidate_digest").is_none() && body.get("manifest_digest").is_none() {
        body["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    }
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,
                       "input_digest":INPUT,"delivery_payload":body});
    if let Some(a) = file {
        args["artifact_text"] = json!(a);
    }
    if let Some(x) = job {
        args["execution_id"] = json!(x);
    }
    run(&f.reads, A, key, "delivery.evidence.submit", args).await
}
async fn open8(f: &Fixture, k: &str, eid: &Value) -> PgResult<Value> {
    let p = prepare(&f.reads, A, "a").await;
    f.reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                k,
                "review.open",
                json!({
                   "session_id":"session-a","expected_session_version":"1","evidence_id":eid
                }),
            ),
        )
        .await
}
async fn job8(f: &Fixture) -> String {
    f.admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0)
}
fn shown8(p: &Value, id: &Value) -> bool {
    p["verified"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["run_id"] == *id)
}
async fn second_connector8(f: &Fixture) {
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                request_id: "extra-route".into(),
                read_set: f.set.clone(),
                expected_connector_version: "0".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "extra".into(),
                    provider: "reference".into(),
                    resource: f.selection.candidate.binding.target.resource.clone(),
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
}
async fn on_second8(f: &Fixture, k: &str, outcome: O) {
    let r = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                request_id: format!("inspect-{k}"),
                read_set: f.set.clone(),
                connector_id: "extra".into(),
                connector_version: "1".into(),
                candidate_digest: f.request.candidate_digest.clone(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap();
    let mut b = batch(
        f,
        r["data"]["inspection_id"].as_str().unwrap().into(),
        k,
        vec![verification(f, k, "report", outcome)],
    );
    b.connector_id = "extra".into();
    ingest(f, b).await.unwrap();
}
async fn submission8(f: &Fixture, round: &str) -> Value {
    let mut q = query("review.inspect");
    q.work_id = Some("a".into());
    q.review_round_id = Some(round.to_owned());
    f.reads.query(TENANT, PROJECT, REVIEWER, q).await.unwrap()["data"]["review"]["submission"]
        .clone()
}
async fn readable8(f: &Fixture, sub: &Value) {
    assert_eq!(sub["inspectable"], true);
    let refs = sub["artifacts"].as_array().unwrap();
    assert_eq!(refs.len(), 2);
    for item in refs {
        let q = serde_json::from_value(item["query"].clone()).unwrap();
        let data = f.reads.query(TENANT, PROJECT, REVIEWER, q).await.unwrap();
        assert_eq!(
            data["data"]["text"],
            if item["manifest_artifact_id"] == "notes" {
                NOTES
            } else {
                CONTENT
            }
        );
    }
}
// Independent assertions below exercise both actual store commands and write-side receipts.
async fn final9(f: &Fixture, key: &str) -> PgResult<Value> {
    let p = prepare(&f.reads, SUPERVISOR, "a").await;
    f.reads.commands().execute(TENANT,PROJECT,SUPERVISOR,command(&p,key,"delivery.finalize",
        json!({"session_id":"session-supervisor","expected_session_version":"1","evidence_id":f.evidence["evidence_id"],"context_complete":true}))).await
}
async fn intents9(f: &Fixture) -> i64 {
    f.admin
        .query_one(
            "select count(*) from awr_team.delivery_integration_intents where work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

fn green9(text: &str) -> Value {
    json!({"passed":true,"check":"report","output_digest":hex8(text)})
}
// Additional comparisons on fresh loopback databases. These checks do not
// require any manual changes to evidence rows, executions, or review rounds.
async fn fully_bound_manifest9(package: bool) {
    let f = integration_fixture::setup_simulated_report_integration(
        "Standalone record of the executed checks.",
    )
    .await;
    let content = if package {
        CONTENT
    } else {
        "unrelated data outside the selected manifest"
    };
    let digest = hex8(content);
    let candidate = &f.selection.candidate;
    assert_ne!(f.evidence["artifact_digest"], digest);
    assert_eq!(
        candidate
            .manifest
            .entries
            .iter()
            .any(|e| e.sha256 == digest),
        package
    );
    f.integrate().await;
    let job = execute_again(&f, &digest).await;
    let ev = typed8(
        &f,
        "validated-package",
        json!({"failed_checks":["report"],"output_digest":digest}),
        Some(content),
        Some(&job),
    )
    .await;
    let binding = &ev["execution_consistency"]["result_binding"]["status"];
    let expected_id = ev["evidence_id"].as_str().unwrap();
    let r=f.admin.query_one("SELECT e.status='active',e.execution_result_digest=$2,e.output_digest=$2,x.result_digest=$2,x.coordinator_epoch=$3,e.payload_json->>'delivery_candidate_digest'=$4,x.state='succeeded' FROM awr_team.evidence e JOIN awr_team.executions x ON x.id=e.execution_id WHERE e.id=$1",&[&expected_id,&digest,&f.set.coordinator_epoch,&f.request.candidate_digest]).await.unwrap();
    assert!((0..7).all(|i| r.get::<_, bool>(i)));
    let p = projection(&f).await;
    let result = final9(&f, "fully-bound-recheck").await;
    let effects = persisted(&f).await;
    eprintln!(
        "selected manifest member={package}, declared=artifact=settled result, binding={binding}, visible={} verified={} finalize={:?} writes={effects:?}",
        shown8(&p, &ev["evidence_id"]),
        p["verified"]["status"],
        result.as_ref().map(|_| "accepted")
    );
    if package {
        assert!(
            matches!(result, Err(PgError::EvidenceInvalid))
                && effects == (0, 0, 0)
                && p["verified"]["status"] == "failed"
        );
    } else {
        assert!(
            result.is_ok()
                && !shown8(&p, &ev["evidence_id"])
                && p["verified"]["status"] == "satisfied"
        );
    }
}
#[tokio::test]
async fn r9_confirm_manifest_exact_bytes() {
    fully_bound_manifest9(true).await;
}
#[tokio::test]
async fn r9_confirm_manifest_foreign_control() {
    fully_bound_manifest9(false).await;
}
#[tokio::test]
async fn r9_confirm_mixed_exact_binding_control() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    submit(f, "first-red", json!({"failed_checks":["report"]})).await;
    let ev=typed8(f,"mixed-bound",json!({"output_digest":hex8(CONTENT),"passed":true,"verified_checks":["report"],"failed_checks":["format"]}),Some("diagnostic log"),None).await;
    let mid = projection(f).await;
    assert!(shown8(&mid, &ev["evidence_id"]));
    assert_eq!(mid["verified"]["failed_checks"], json!(["format"]));
    submit(
        f,
        "repaired-format",
        json!({"passed":true,"check":"format"}),
    )
    .await;
    let p = projection(f).await;
    let result = s.try_finalize("finish-bound").await;
    eprintln!(
        "bound mixed report then format repair, verified={} finalize={:?}",
        p["verified"]["status"],
        result.as_ref().map(|_| "accepted")
    );
    assert!(result.is_ok() && p["goal_closable"] == true);
}
#[tokio::test]
async fn r9_confirm_contradiction_write_without_projection_precondition() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    submit(f, "failure-on-a", json!({"failed_checks":["report"]})).await;
    let other = "actual B unrelated to A";
    let job = execute_again(f, &hex8(other)).await;
    let initial = s.try_finalize("refuse-before").await;
    assert!(matches!(initial, Err(PgError::EvidenceInvalid)));
    s.assert_no_completion().await;
    let e = typed8(
        f,
        "passes-a-but-executed-b",
        green9(CONTENT),
        Some(other),
        Some(&job),
    )
    .await;
    assert_eq!(
        e["execution_consistency"]["result_binding"]["status"],
        "differs"
    );
    let result = s.try_finalize("finish-after-inconsistent-report").await;
    let writes = persisted(f).await;
    eprintln!(
        "no projection prerequisite, before={:?}, only additional row is a mismatching receipt, after={:?} writes={writes:?}",
        initial.as_ref().map(|_| "accepted"),
        result.as_ref().map(|_| "accepted")
    );
    assert!(matches!(result, Err(PgError::EvidenceInvalid)) && writes == (0, 0, 0));
}
#[tokio::test]
async fn r9_confirm_legacy_pinned_failure_and_fresh_unreviewed_retry() {
    let l = Legacy::new(false).await;
    l.execution("settled", Some("epoch-a"), 1, &l.output).await;
    let bad = l
        .evidence(
            Some("settled"),
            json!({"passed":true,"check":"report","failed_checks":false}),
        )
        .await;
    l.historical_approved(&bad).await;
    assert_eq!(l.inspect().await["verified"]["status"], "failed");
    let good = l
        .evidence(Some("settled"), json!({"passed":true,"check":"report"}))
        .await;
    let p = l.inspect().await;
    // Legacy decisions remain independently visible, as in codex_r4_legacy.
    assert_eq!(p["approved"]["status"], "satisfied");
    let a = l.close(&bad, "invalid-original").await;
    let b = l.close(&good, "different-report").await;
    assert!(!a.0 && !b.0);
    assert_eq!(
        p["goal_closable"], false,
        "no report is both usable and approved"
    );
}
#[tokio::test]
async fn r9_confirm_stale_event_cannot_be_approved() {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let e = attached(
        f,
        "event-primary",
        CONTENT,
        json!({"note":"Report from the original epoch"}),
        None,
    )
    .await;
    assert!(matches!(
        open8(f, "old-round", &e["evidence_id"]).await,
        Err(PgError::EvidenceInvalid)
    ));
    let hist_round_id = "hist-stale-event-round";
    assert_eq!(
        f.admin
            .execute(
                "INSERT INTO awr_team.review_rounds(
                     tenant_id, project_id, id, work_id, round_index, bundle_hash,
                     contract_hash, author_actor_id, state, author_person_id, evidence_id,
                     execution_id, artifact_digest, execution_result_digest, author_client_id)
                 SELECT e.tenant_id, e.project_id, $4, e.work_id,
                        (SELECT COALESCE(MAX(round_index), 0) + 1 FROM awr_team.review_rounds
                         WHERE tenant_id=e.tenant_id AND project_id=e.project_id AND work_id=e.work_id),
                        e.digest, e.contract_hash, 'agent', 'open',
                        (SELECT person_id FROM awr_team.person_agent_bindings
                         WHERE tenant_id=e.tenant_id AND project_id=e.project_id
                           AND agent_id='agent' AND status='active' LIMIT 1),
                        e.id, e.execution_id, e.output_digest, e.execution_result_digest, 'cli-a'
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &e["evidence_id"].as_str().unwrap(), &hist_round_id],
            )
            .await
            .unwrap(),
        1
    );
    let id = json!(hist_round_id);
    renew_selection(f).await;
    let p = prepare(&f.reads, REVIEWER, "a").await;
    let result=f.reads.commands().execute(TENANT,PROJECT,REVIEWER,command(&p,"after-rotate","review.decide",json!({"session_id":"session-reviewer","expected_session_version":"1","round_id":id,"decision":"approve","reason":"Checked the original submission."}))).await;
    let decisions: i64 = f
        .admin
        .query_one(
            "select count(*) from awr_team.review_decisions where review_round_id=$1",
            &[&id.as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "after epoch rotation review.decide={:?}, new decisions={decisions}",
        result.as_ref().map(|_| "accepted")
    );
    assert!(result.is_err() && decisions == 0);
}
