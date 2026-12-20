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
use integration_fixture::{
    CONTENT, Fixture, INPUT, REVIEWER, SUPERVISOR, WORKER, run, set, setup_integration,
};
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
async fn standalone9(phase: &str, target: &str) {
    let f = integration_fixture::setup_simulated_report_integration(
        "Run summary stored outside the repository.",
    )
    .await;
    let entry = &f.selection.candidate.manifest.entries[0].sha256;
    let report = f.evidence["artifact_digest"].as_str().unwrap();
    assert_ne!(entry, report);
    let sub = submission8(&f, &f.request.review_round_id).await;
    assert_eq!(sub["artifacts"].as_array().unwrap().len(), 2);
    assert_eq!(sub["artifacts"][1]["query"]["expected_sha256"], *entry);
    let job = job8(&f).await;
    if phase == "finalize" {
        f.integrate().await;
    }
    let mut body =
        json!({"failed_checks":[{"check":"report","reason":"package validation failed"}]});
    match target {
        "package" => body["output_digest"] = json!(entry),
        "report" => body["output_digest"] = json!(report),
        "unrelated" => body["output_digest"] = json!(hex8("unrelated package")),
        "omitted" => (),
        _ => unreachable!(),
    }
    let ev = typed8(
        &f,
        "verify-package",
        body,
        Some("Package validation diagnostics"),
        Some(&job),
    )
    .await;
    let id = ev["evidence_id"].as_str().unwrap();
    let row=f.admin.query_one("SELECT e.status,e.execution_id=$2,e.payload_json->>'delivery_candidate_digest'=$3,ex.coordinator_epoch=$4,e.execution_result_digest=$5 FROM awr_team.evidence e JOIN awr_team.executions ex ON ex.id=e.execution_id WHERE e.id=$1",&[&id,&job,&f.request.candidate_digest,&f.set.coordinator_epoch,entry]).await.unwrap();
    assert_eq!(row.get::<_, String>(0), "active");
    assert!(row.get::<_, bool>(1) && row.get::<_, bool>(2) && row.get::<_, bool>(3));
    assert_eq!(
        row.get::<_, Option<bool>>(4) == Some(true),
        target == "package"
    );
    let p = projection(&f).await;
    let result = if phase == "finalize" {
        final9(&f, "attempt-close").await
    } else {
        admit(&f, "attempt-admit").await
    };
    let n = intents9(&f).await;
    let counts = persisted(&f).await;
    eprintln!(
        "standalone-report phase={phase} declared={target} same_candidate=true same_execution=true epoch=current visible={} verified={} result={:?} intents={n} writes={counts:?}",
        shown8(&p, &ev["evidence_id"]),
        p["verified"]["status"],
        result.as_ref().map(|_| "accepted")
    );
    if target == "unrelated" {
        assert!(result.is_ok());
        assert_eq!(p["verified"]["status"], "satisfied");
    } else {
        assert!(
            matches!(result, Err(PgError::EvidenceInvalid))
                && p["verified"]["status"] == "failed"
                && counts == (0, 0, 0)
                && (phase == "finalize" || n == 0),
            "an active failed check on the selected package must block the operation"
        );
    }
}
#[tokio::test]
async fn r9_manifest_package_failure_at_prepare() {
    standalone9("prepare", "package").await
}
#[tokio::test]
async fn r9_manifest_package_failure_at_finalize() {
    standalone9("finalize", "package").await
}
#[tokio::test]
async fn r9_manifest_standalone_controls() {
    for key in ["report", "omitted", "unrelated"] {
        standalone9("prepare", key).await
    }
}

// The log is unrelated to the result bytes. A separate check failing in that
// same log must not give the otherwise ineligible pass credit for "report".
async fn log_recovery9(mixed: bool, admission: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    if admission {
        f.check("initial", O::Passed).await;
    } else {
        f.integrate().await;
    }
    submit(f, "broken", json!({"check":"report","passed":false})).await;
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    let mut payload = json!({"passed":true,"verified_checks":["report"]});
    if mixed {
        payload["failed_checks"] = json!(["format"]);
    }
    let ev = typed8(
        f,
        "diagnostics",
        payload,
        Some("Diagnostics only. No package or execution."),
        None,
    )
    .await;
    let mid = projection(f).await;
    submit(f, "fixed-format", json!({"check":"format","passed":true})).await;
    let p = projection(f).await;
    let result = if admission {
        admit(f, "admit-without-repair").await
    } else {
        s.try_finalize("close-without-repair").await
    };
    let writes = persisted(f).await;
    eprintln!(
        "log mixed={mixed} admission={admission} visible={} mid_failures={} after_format_only={} closable={} result={:?} writes={writes:?} intents={}",
        shown8(&mid, &ev["evidence_id"]),
        mid["verified"]["failed_checks"],
        p["verified"]["status"],
        p["goal_closable"],
        result.as_ref().map(|_| "accepted"),
        intents9(f).await
    );
    assert!(
        matches!(result, Err(PgError::EvidenceInvalid))
            && p["verified"]["status"] == "failed"
            && writes == (0, 0, 0),
        "diagnostic-only pass erased report failure"
    );
}
#[tokio::test]
async fn r9_log_without_result_cannot_recover_control() {
    log_recovery9(false, false).await
}
#[tokio::test]
async fn r9_log_mixed_cannot_recover_at_prepare() {
    log_recovery9(true, true).await
}
#[tokio::test]
async fn r9_log_mixed_cannot_recover_at_finalize() {
    log_recovery9(true, false).await
}

#[tokio::test]
async fn r9_negative_alternate_candidate_identity() {
    let f = setup_integration().await;
    let binding = &f.selection.candidate.binding;
    for (i, attach) in [false, true].into_iter().enumerate() {
        let body = json!({"manifest_digest":binding.manifest_digest,"source_revision":binding.source_revision,"failed_checks":[{"id":"report"}]});
        let mut args = json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"payload":body,"input_digest":INPUT});
        if attach {
            args["artifact_text"] = json!("test output only");
        }
        let ev = run(
            &f.reads,
            A,
            &format!("negative-{i}"),
            "evidence.submit",
            args,
        )
        .await;
        let p = projection(&f).await;
        assert!(shown8(&p, &ev["evidence_id"]) && p["verified"]["status"] == "failed");
        assert!(matches!(
            admit(&f, &format!("hold-{i}")).await,
            Err(PgError::EvidenceInvalid)
        ));
        assert_eq!(intents9(&f).await, 0);
        submit(
            &f,
            &format!("rerun-{i}"),
            json!({"passed":true,"check":"report"}),
        )
        .await;
        assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
    }
    admit(&f, "valid-alternate").await.unwrap();
}

#[tokio::test]
async fn r9_approved_a_vs_new_b_and_revocation() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    let job = job8(f).await;
    let bad = typed8(
        f,
        "a-fail",
        json!({"failed_checks":["report"]}),
        Some("a diagnostics"),
        Some(&job),
    )
    .await;
    let b = execute_again(f, &hex8("new build")).await;
    let foreign = typed8(
        f,
        "b-report",
        json!({"passed":true,"check":"report","output_digest":hex8("new build")}),
        Some("new build"),
        Some(&b),
    )
    .await;
    let unreviewed = projection(f).await;
    assert_eq!(unreviewed["implemented"]["execution_id"], b);
    assert!(
        shown8(&unreviewed, &bad["evidence_id"]) && !shown8(&unreviewed, &foreign["evidence_id"])
    );
    let repair = submit(f, "a-repair", json!({"passed":true,"check":"report"})).await;
    assert_eq!(projection(f).await["goal_closable"], true);
    revoke(f, repair["evidence_id"].as_str().unwrap()).await;
    let p = projection(f).await;
    assert_eq!(p["verified"]["status"], "failed");
    assert_eq!(p["goal_closable"], false);
    assert!(matches!(
        s.try_finalize("recheck").await,
        Err(PgError::EvidenceInvalid)
    ));
    s.assert_no_completion().await;
    submit(
        f,
        "a-repaired-again",
        json!({"passed":true,"check":"report"}),
    )
    .await;
    s.try_finalize("done-after-repair").await.unwrap();
}

// Use real commands for verification, approval and completion. Only the
// published contract, identities and initial execution are fixture setup.
struct Trusted9 {
    _guard: std::sync::MutexGuard<'static, ()>,
    db: Client,
    reads: WorkstreamReadStore,
    facts: DeliveryReleaseStore,
    hash: String,
}
impl Trusted9 {
    async fn new(policy: &str, exec: bool) -> Self {
        let (guard, db, db_name, reads) = setup().await;
        seed_review_actors(&db).await;
        let facts = DeliveryReleaseStore::from_config(common::with_app_role(
            &common::test_config(),
            &db_name,
        ));
        let mut contract: awr_team::WorkContract = serde_json::from_value(
            prepare(&reads, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        contract.completion_policy = policy.to_owned();
        contract.required_completion_stages = vec![
            awr_team::CompletionStage::Verified,
            awr_team::CompletionStage::Approved,
        ];
        let hash = contract.hash().unwrap();
        assert_eq!(db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",&[&json!(contract),&hash]).await.unwrap(),1);
        if exec {
            db.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,result_digest,scope_id,coordinator_epoch) VALUES($1,$2,'settled','a',1,$3,$4,'runner','succeeded',$5,'main','epoch-a')",&[&TENANT,&PROJECT,&hash,&INPUT,&hex8(CONTENT)]).await.unwrap();
        }
        Self {
            _guard: guard,
            db,
            reads,
            facts,
            hash,
        }
    }
    async fn report(&self, key: &str, exec: bool, payload: Value, text: &str) -> Value {
        let mut args = json!({"session_id":"session-runner","expected_session_version":"1","input_digest":INPUT,"dirty_tree":false,"artifact_text":text,"payload":payload});
        if exec {
            args["execution_id"] = json!("settled");
        }
        let ev = run(&self.reads, RUNNER, key, "evidence.submit", args).await;
        assert_eq!(ev["trust_basis"], "trusted_executor");
        ev["evidence_id"].clone()
    }
    async fn call(
        &self,
        who: &str,
        session: &str,
        key: &str,
        op: &str,
        mut args: Value,
    ) -> PgResult<Value> {
        args["session_id"] = json!(session);
        args["expected_session_version"] = json!("1");
        let p = prepare(&self.reads, who, "a").await;
        self.reads
            .commands()
            .execute(TENANT, PROJECT, who, command(&p, key, op, args))
            .await
            .map(|v| v["receipt"]["data"].clone())
    }
    async fn open(&self, key: &str, id: &Value) -> PgResult<Value> {
        self.call(
            A,
            "session-a",
            key,
            "review.open",
            json!({"evidence_id":id}),
        )
        .await
    }
    async fn approve(&self, round: &Value) -> PgResult<Value> {
        self.call(REVIEWER_TOKEN,"session-reviewer","approve9","review.accept",json!({"round_id":round,"reason":"Checked the reported build and verification results."})).await
    }
    async fn review(&self, id: &Value) {
        let r = self.open("open9", id).await.unwrap();
        let d = self.approve(&r["round_id"]).await.unwrap();
        assert_eq!(d["state"], "approved");
    }
    async fn inspect(&self) -> Value {
        json!(
            self.facts
                .five_fact_projection(TENANT, PROJECT, "a")
                .await
                .unwrap()
        )
    }
    async fn finish(&self, key: &str, id: &Value) -> PgResult<Value> {
        let r = self
            .call(
                A,
                "session-a",
                key,
                "work.complete",
                json!({"evidence_id":id,"context_complete":true}),
            )
            .await;
        let count: i64 = self
            .db
            .query_one(
                "SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(count, i64::from(r.is_ok()));
        eprintln!(
            "work.complete {key} -> {:?}, receipts={count}",
            r.as_ref().map(|_| "accepted")
        );
        r
    }
}
fn green9(text: &str) -> Value {
    json!({"passed":true,"check":"report","output_digest":hex8(text)})
}
async fn policy9(policy: &str, exec: bool) {
    let t = Trusted9::new(policy, exec).await;
    let ev = t
        .report("policy-report", exec, green9(CONTENT), CONTENT)
        .await;
    t.review(&ev).await;
    let p = t.inspect().await;
    eprintln!(
        "policy={policy} execution={exec} verified={} approved={} closable={}",
        p["verified"]["status"], p["approved"]["status"], p["goal_closable"]
    );
    let r = t.finish("policy-close", &ev).await;
    assert_eq!(p["verified"]["status"], "satisfied");
    if exec {
        assert!(r.is_ok());
    } else {
        assert!(matches!(r, Err(PgError::EvidenceInvalid)));
    }
    assert_eq!(
        p["approved"]["status"] == "satisfied",
        exec,
        "{policy}: event-only approval"
    );
    assert_eq!(p["goal_closable"], exec);
}
#[tokio::test]
async fn r9_policy_trusted_matrix() {
    for policy in [
        "trusted_execution",
        "trusted_execution_and_review",
        "trusted_execution_and_author_self_review",
    ] {
        for exec in [false, true] {
            policy9(policy, exec).await;
        }
    }
}
#[tokio::test]
async fn r9_policy_independent_with_execution() {
    policy9("independent_review", true).await
}
#[tokio::test]
async fn r9_policy_independent_event_only() {
    policy9("independent_review", false).await
}

#[tokio::test]
async fn r9_review_wrong_success_result_must_not_retarget() {
    let t = Trusted9::new("trusted_execution_and_review", true).await;
    let actual = hex8(CONTENT);
    let other = "other build never produced by this execution";
    let error = t
        .report(
            "red-actual",
            true,
            json!({"check":"report","failed_checks":["report"],"output_digest":actual}),
            "test log",
        )
        .await;
    let wrong = t.report("green-other", true, green9(other), other).await;
    let p0 = t.inspect().await;
    assert_eq!(p0["verified"]["status"], "failed");
    assert!(shown8(&p0, &error));
    let opened = t.open("open-wrong", &wrong).await;
    if matches!(opened, Err(PgError::EvidenceInvalid)) {
        return;
    }
    let r = opened.unwrap();
    let accepted = t.approve(&r["round_id"]).await;
    if matches!(accepted, Err(PgError::EvidenceInvalid)) {
        return;
    }
    assert_eq!(accepted.unwrap()["state"], "approved");
    let p = t.inspect().await;
    let outcome = t.finish("mismatch", &wrong).await;
    assert!(matches!(outcome, Err(PgError::EvidenceInvalid)));
    eprintln!(
        "one succeeded execution, declared B != actual A: before={} after={} approved={} closable={} red_A_visible={} green_B_visible={}",
        p0["verified"]["status"],
        p["verified"]["status"],
        p["approved"]["status"],
        p["goal_closable"],
        shown8(&p, &error),
        shown8(&p, &wrong)
    );
    assert!(
        p["verified"]["status"] == "failed" && p["goal_closable"] == false,
        "an ineligible approval retargeted verification away from the failed execution result"
    );
}
#[tokio::test]
async fn r9_review_missing_declared_result() {
    let t = Trusted9::new("trusted_execution_and_review", true).await;
    let ev = t
        .report(
            "missing-declaration",
            true,
            json!({"passed":true,"check":"report"}),
            "summary, not the executed package",
        )
        .await;
    t.review(&ev).await;
    let p = t.inspect().await;
    eprintln!(
        "no declared result: implemented={} verified={} approved={} closable={}",
        p["implemented"]["status"],
        p["verified"]["status"],
        p["approved"]["status"],
        p["goal_closable"]
    );
    assert!(matches!(
        t.finish("missing-digest", &ev).await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_ne!(p["goal_closable"], true);
}
#[tokio::test]
async fn r9_review_legacy_bundle_wrong_result() {
    let l = Legacy::new(false).await;
    let real = hex8("execution's actual output");
    l.execution("run", Some("epoch-a"), 1, &real).await;
    let fail = l
        .store
        .record_evidence(
            TENANT,
            PROJECT,
            "r7-worker",
            "a",
            &l.hash,
            None,
            &json!({"output_digest":real,"check":"report","passed":false}),
            None,
            Some(INPUT),
            false,
            Some("run"),
        )
        .await
        .unwrap();
    let id = l
        .evidence(Some("run"), json!({"check":"report","passed":true}))
        .await;
    assert_eq!(l.inspect().await["verified"]["status"], "failed");
    l.reviewed(&id).await;
    assert_eq!(
        l.admin
            .execute(
                "UPDATE awr_team.review_rounds SET evidence_id=NULL WHERE evidence_id=$1",
                &[&id]
            )
            .await
            .unwrap(),
        1
    );
    let p = l.inspect().await;
    assert!(!l.close(&id, "bad-bundle").await.0);
    eprintln!(
        "historical bundle: actual failure visible={} approved={} verified={} closable={}",
        shown8(&p, &json!(fail.id)),
        p["approved"]["status"],
        p["verified"]["status"],
        p["goal_closable"]
    );
    assert_eq!(p["goal_closable"], false);
}
#[tokio::test]
async fn r9_unselected_rejects_before_superseding() {
    let t = Trusted9::new("trusted_execution_and_review", true).await;
    let ok = t.report("clean", true, green9(CONTENT), CONTENT).await;
    t.review(&ok).await;
    for (i, bad) in [
        json!({"failed_checks":[[]]}),
        json!({"failed_checks":{"name":"build"}}),
        json!({"passed":false}),
        json!({"failed_checks":0.5}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut payload = green9(CONTENT);
        payload
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        let id = t
            .report(
                &format!("bad-{i}"),
                payload["passed"] != false,
                payload,
                CONTENT,
            )
            .await;
        assert!(matches!(
            t.open(&format!("bad-open-{i}"), &id).await,
            Err(PgError::EvidenceInvalid)
        ));
        let states: Vec<String> =
            t.db.query(
                "select state from awr_team.review_rounds where work_id='a'",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(states, vec!["approved"]);
    }
    let mut valid = green9(CONTENT);
    valid["verified_checks"] = json!(["report", "build"]);
    t.report("clean-rerun", true, valid, CONTENT).await;
    t.finish("still-approved", &ok).await.unwrap();
}
#[tokio::test]
async fn r9_preupgrade_open_negative_round() {
    let t = Trusted9::new("trusted_execution_and_review", true).await;
    let mut b = green9(CONTENT);
    b["failed_checks"] = json!(false);
    let bad = t.report("malformed", true, b, CONTENT).await;
    // Recreate a persisted open round, using the original evidence and the exact fields in open().
    let inserted=t.db.execute("INSERT INTO awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,state,author_person_id,evidence_id,execution_id,artifact_digest,execution_result_digest,author_client_id)
       SELECT tenant_id,project_id,'older-round',work_id,1,digest,contract_hash,'agent','open','person-author',id,execution_id,output_digest,execution_result_digest,'cli-a' FROM awr_team.evidence WHERE id=$1",&[&bad.as_str().unwrap()]).await.unwrap();
    assert_eq!(inserted, 1);
    let approved = t.approve(&json!("older-round")).await;
    eprintln!(
        "previously open malformed round: approval={:?}",
        approved.as_ref().map(|v| &v["state"])
    );
    if matches!(approved, Err(PgError::EvidenceInvalid)) {
        return;
    }
    assert_eq!(approved.unwrap()["state"], "approved");
    let good = t
        .report("independent-retry", true, green9(CONTENT), CONTENT)
        .await;
    let p = t.inspect().await;
    let a = t.finish("unusable-bad", &bad).await;
    let b = t.finish("unreviewed-clean", &good).await;
    assert!(a.is_err() && b.is_err());
    eprintln!(
        "distinct clean retry: verified={} approved={} closable={}",
        p["verified"]["status"], p["approved"]["status"], p["goal_closable"]
    );
    assert_ne!(
        p["goal_closable"], true,
        "original failed and retry unreviewed"
    );
}
#[tokio::test]
async fn r9_null_empty_epoch_matrix() {
    for selected in [false, true] {
        for origin in ["absent", "epoch-a", "prior"] {
            let mut outcomes = Vec::new();
            for epoch in [None, Some("")] {
                let l = Legacy::new(selected).await;
                l.execution("j", epoch, 1, &l.output).await;
                let id = l.imported(Some("j"), origin).await;
                if selected {
                    l.historical_approved(&id).await;
                } else {
                    l.reviewed(&id).await;
                }
                let p = l.inspect().await;
                let complete = l.close(&id, &format!("epoch-{origin}")).await.0;
                let ver = origin == "epoch-a" || (!selected && origin == "absent");
                let ok = !selected && ver;
                assert_eq!(p["verified"]["status"] == "satisfied", ver);
                assert_eq!(p["approved"]["status"] == "satisfied", ok);
                assert_eq!(p["goal_closable"], ok);
                assert_eq!(complete, ok);
                outcomes.push((
                    p["verified"]["status"].clone(),
                    p["approved"]["status"].clone(),
                    complete,
                ));
            }
            assert_eq!(outcomes[0], outcomes[1]);
        }
    }
}
#[tokio::test]
async fn r9_current_and_historical_discovery() {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let old = f.request.review_round_id.clone();
    let prev = submission8(f, &old).await;
    assert_eq!(prev["candidate_current"], true);
    let old_primary = f.evidence["evidence_id"].clone();
    renew_selection(f).await;
    let stale = submission8(f, &old).await;
    assert_eq!(stale["candidate_current"], false);
    assert_eq!(stale["artifacts"], prev["artifacts"]);
    readable8(f, &stale).await;
    assert!(open8(f, "no-old-primary", &old_primary).await.is_err());
    let job = execute_again(f, &hex8(CONTENT)).await;
    let primary = attached(
        f,
        "renewed",
        CONTENT,
        json!({"note":"regenerated"}),
        Some(&job),
    )
    .await;
    let r = open8(f, "without-notes", &primary["evidence_id"])
        .await
        .unwrap_err();
    assert_eq!(
        r.review_submission_reason(),
        Some("manifest_content_unavailable")
    );
    let note = attached(f, "new-note", NOTES, json!({"note":"current notes"}), None).await;
    let op = open8(f, "with-notes", &primary["evidence_id"])
        .await
        .unwrap();
    let new_id = op["receipt"]["data"]["round_id"].as_str().unwrap();
    let new = submission8(f, new_id).await;
    readable8(f, &new).await;
    assert_eq!(new["candidate_current"], true);
    assert_eq!(
        new["artifacts"][1]["query"]["artifact_id"],
        note["artifact_id"]
    );
    let history = submission8(f, &old).await;
    assert_eq!(history["candidate_current"], false);
    assert_eq!(history["artifacts"], prev["artifacts"]);
    readable8(f, &history).await;
}
#[tokio::test]
async fn r9_event_only_historical_primary() {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let event = attached(
        f,
        "event-report",
        CONTENT,
        json!({"note":"physical bytes, event origin"}),
        None,
    )
    .await;
    assert!(matches!(
        open8(f, "open-event", &event["evidence_id"]).await,
        Err(PgError::EvidenceInvalid)
    ));
    let id = "hist-event-only-primary";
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
                &[&TENANT, &PROJECT, &event["evidence_id"].as_str().unwrap(), &id],
            )
            .await
            .unwrap(),
        1
    );
    let before = submission8(f, id).await;
    assert_eq!(before["candidate_current"], true);
    renew_selection(f).await;
    let after = submission8(f, id).await;
    assert_eq!(after["candidate_current"], false);
    assert_eq!(after["artifacts"], before["artifacts"]);
    readable8(f, &after).await;
    assert!(
        open8(f, "new-open-on-old-event", &event["evidence_id"])
            .await
            .is_err()
    );
}
async fn observed9(f: &Fixture, key: &str, check: &str, state: O) {
    f.ingest_record(key, verification(f, key, check, state))
        .await;
}
#[tokio::test]
async fn r9_two_connectors_json_backward_clock() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    second_connector8(f).await;
    f.check("git-old-pass", O::Passed).await;
    f.check("git-red", O::Failed).await;
    on_second8(f, "other-pass", O::Passed).await;
    let red = submit(f, "json-red", json!({"failed_checks":["report"]})).await;
    f.check("git-retry", O::Passed).await;
    observed9(f, "unrelated", "lint", O::Passed).await;
    let eid = red["evidence_id"].as_str().unwrap();
    let n=f.admin.execute("UPDATE awr_team.delivery_inbox i SET recorded_at=e.created_at+interval '1 microsecond'*(CASE i.event_id WHEN 'git-old-pass' THEN 200 WHEN 'git-red' THEN 90 WHEN 'other-pass' THEN -1 WHEN 'git-retry' THEN -2 WHEN 'unrelated' THEN 500 END) FROM awr_team.evidence e WHERE e.id=$1 AND i.event_id IN ('git-old-pass','git-red','other-pass','git-retry','unrelated')",&[&eid]).await.unwrap();
    assert_eq!(n, 5);
    let p = projection(f).await;
    assert_eq!(p["verified"]["failed_checks"], json!(["report"]));
    assert!(matches!(
        s.try_finalize("hold-for-json").await,
        Err(PgError::EvidenceInvalid)
    ));
    s.assert_no_completion().await;
    on_second8(f, "other-recovery", O::Passed).await;
    assert_eq!(projection(f).await["verified"]["status"], "satisfied");
    s.try_finalize("allow-fresh-adapter").await.unwrap();
}
#[tokio::test]
async fn r9_backstep_failure_pending_vs_json() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    let green = submit(f, "json-pass", json!({"check":"report","passed":true})).await;
    f.check("later-red", O::Failed).await;
    f.check("retry-started", O::Running).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox i SET recorded_at=e.created_at+(CASE i.event_id WHEN 'later-red' THEN interval '1 microsecond' ELSE -interval '5 minutes' END) FROM awr_team.evidence e WHERE e.id=$1 AND i.event_id IN ('later-red','retry-started')",&[&green["evidence_id"].as_str().unwrap()]).await.unwrap(),2);
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("block-pending").await,
        Err(PgError::EvidenceInvalid)
    ));
    f.check("recovered", O::Passed).await;
    s.try_finalize("after-recovery").await.unwrap();
}
async fn recovered9(source: &str, check: &str, pending: O) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    match source {
        "json" => {
            submit(f, "reported", json!({"failed_checks":[check]})).await;
        }
        "extra" => {
            second_connector8(f).await;
            on_second8(f, "failed-extra", O::Failed).await;
        }
        "same" => {
            observed9(f, "failed-same", check, O::Failed).await;
        }
        _ => unreachable!(),
    }
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    observed9(f, "recovery", check, O::Passed).await;
    assert_eq!(projection(f).await["verified"]["status"], "satisfied");
    observed9(f, "pending-rerun", check, pending).await;
    let p = projection(f).await;
    let close = s.try_finalize("after-new-rerun").await;
    let ok = check != "report";
    eprintln!(
        "fail source={source} -> git pass -> git pending check={check} verified={} failures={} missing={} final={:?} writes={:?}",
        p["verified"]["status"],
        p["verified"]["failed_checks"],
        p["verified"]["missing_required_checks"],
        close.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert_eq!(
        close.is_ok(),
        ok,
        "a recovered optional failure came back after a pending rerun"
    );
    assert_eq!(
        p["verified"]["status"],
        if ok { "satisfied" } else { "missing" },
        "a previously recovered error has returned without a new failure"
    );
}
#[tokio::test]
async fn r9_pending_same_source_controls() {
    recovered9("same", "format", O::Unknown).await;
    recovered9("same", "report", O::Running).await;
}
#[tokio::test]
async fn r9_pending_after_json_recovery_optional() {
    recovered9("json", "format", O::Unknown).await;
}
#[tokio::test]
async fn r9_pending_after_cross_connector_recovery_required() {
    recovered9("extra", "report", O::Running).await;
}
#[tokio::test]
async fn r9_agent_event_only_and_simulated_execution() {
    {
        let f = setup_integration().await;
        let event = attached(
            &f,
            "review-copy",
            CONTENT,
            json!({"check":"report","note":"event origin only"}),
            None,
        )
        .await;
        assert!(matches!(
            open8(&f, "new-review", &event["evidence_id"]).await,
            Err(PgError::EvidenceInvalid)
        ));
        let hist_round_id = "hist-event-only-round";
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
                    &[
                        &TENANT,
                        &PROJECT,
                        &event["evidence_id"].as_str().unwrap(),
                        &hist_round_id,
                    ],
                )
                .await
                .unwrap(),
            1
        );
        let id = json!(hist_round_id);
        let prep_rev = prepare(&f.reads, REVIEWER, "a").await;
        let denied = f
            .reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                REVIEWER,
                command(
                    &prep_rev,
                    "approve-event",
                    "review.decide",
                    json!({"session_id":"session-reviewer","expected_session_version":"1","round_id":id,"decision":"approve","reason":"Inspected event-bound copy."}),
                ),
            )
            .await;
        assert!(matches!(denied, Err(PgError::EvidenceInvalid)));
        let hist_dec_id = format!("hist-dec-{}", id.as_str().unwrap());
        assert_eq!(
            f.admin
                .execute(
                    "INSERT INTO awr_team.review_decisions(
                         tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                         reviewer_actor_id, decision, reason, reviewer_person_id,
                         independence_kind, approval_basis, reviewer_client_id)
                     SELECT r.tenant_id, r.project_id, $4, r.id, r.work_id, r.bundle_hash,
                            'reviewer', 'approve', 'Inspected event-bound copy.',
                            (SELECT person_id FROM awr_team.person_agent_bindings
                             WHERE tenant_id=r.tenant_id AND project_id=r.project_id
                               AND agent_id='reviewer' AND status='active' LIMIT 1),
                            'agent_review', 'agent_review', 'cli-reviewer'
                     FROM awr_team.review_rounds r
                     WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.id=$3",
                    &[&TENANT, &PROJECT, &id.as_str().unwrap(), &hist_dec_id],
                )
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.review_rounds SET state='approved'
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&TENANT, &PROJECT, &id.as_str().unwrap()],
                )
                .await
                .unwrap(),
            1
        );
        let p = projection(&f).await;
        assert_eq!(p["verified"]["status"], "satisfied");
        assert_eq!(p["approved"]["status"], "invalidated");
        assert_eq!(p["goal_closable"], false);
        let mut req = f.request.clone();
        req.review_round_id = id.as_str().unwrap().to_owned();
        req.review_decision_id = hist_dec_id;
        req.evidence_id = event["evidence_id"].as_str().unwrap().to_owned();
        assert!(matches!(
            f.store
                .prepare_integration(TENANT, PROJECT, SUPERVISOR, req)
                .await,
            Err(PgError::EvidenceInvalid)
        ));
        assert_eq!(intents9(&f).await, 0);
    }
    let f = integration_fixture::setup_simulated_member_integration().await;
    let p = projection(&f).await;
    assert_eq!(p["approved"]["status"], "simulated_only");
    let prepared = prepare(&f.reads, A, "a").await;
    let args = json!({"session_id":"session-a","expected_session_version":"1","dirty_tree":false,"artifact_text":CONTENT,"input_digest":INPUT,"payload":{"passed":true,"output_digest":hex8(CONTENT),"delivery_candidate_digest":f.request.candidate_digest}});
    let submission = f
        .reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(&prepared, "sim-event", "evidence.submit", args),
        )
        .await;
    assert!(submission.is_err());
    admit(&f, "simulated-still-valid").await.unwrap();
}
#[tokio::test]
async fn r9_legacy_review_policy_compatibility() {
    let mut l = Legacy::new(false).await;
    let mut contract: awr_team::WorkContract = serde_json::from_value(
        l.admin
            .query_one(
                "select contract_json from awr_team.work_contracts where work_id='a'",
                &[],
            )
            .await
            .unwrap()
            .get(0),
    )
    .unwrap();
    contract.completion_policy = "review".into();
    l.hash = contract.hash().unwrap();
    assert_eq!(l.admin.execute("update awr_team.work_contracts set contract_json=$1,contract_hash=$2 where work_id='a'",&[&json!(contract),&l.hash]).await.unwrap(),1);
    let id = l
        .evidence(None, json!({"check":"report","passed":true}))
        .await;
    l.reviewed(&id).await;
    let p = l.inspect().await;
    assert_eq!(p["approved"]["status"], "satisfied");
    assert_eq!(p["verified"]["status"], "satisfied");
}
#[tokio::test]
async fn r9_pinned_stale_vs_identical_current_duplicate() {
    let l = Legacy::new(true).await;
    l.execution("before", Some("previous"), 1, &l.output).await;
    let old = l
        .evidence(Some("before"), json!({"check":"report","passed":true}))
        .await;
    l.historical_approved(&old).await;
    l.execution("after", Some("epoch-a"), 2, &l.output).await;
    let dup = l
        .evidence(Some("after"), json!({"check":"report","passed":true}))
        .await;
    assert_eq!(
        l.admin
            .query_one(
                "select count(distinct digest) from awr_team.evidence where work_id='a'",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        1
    );
    let p = l.inspect().await;
    assert_eq!(p["verified"]["status"], "satisfied");
    assert_eq!(p["approved"]["status"], "invalidated");
    assert_eq!(p["goal_closable"], false);
    assert!(!l.close(&old, "stale").await.0);
    assert!(!l.close(&dup, "not-pinned").await.0);
    l.reviewed(&dup).await;
    assert!(l.close(&dup, "fresh-review").await.0);
}
#[tokio::test]
async fn r9_unsuccessful_execution_never_approves() {
    for historical in [false, true] {
        let l = Legacy::new(false).await;
        l.admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,effect_key,fencing_class,declared_scope_json,scope_id,coordinator_epoch) VALUES($1,$2,'failed-job','a',1,$3,$4,'r7-worker','failed','failed-job','hard_fence','[]','main','epoch-a')",&[&TENANT,&PROJECT,&l.hash,&INPUT]).await.unwrap();
        let id = l
            .evidence(Some("failed-job"), json!({"check":"report","passed":true}))
            .await;
        l.reviewed(&id).await;
        if historical {
            l.admin
                .execute(
                    "update awr_team.review_rounds set evidence_id=NULL where evidence_id=$1",
                    &[&id],
                )
                .await
                .unwrap();
        }
        let p = l.inspect().await;
        assert_eq!(p["approved"]["status"], "invalidated");
        assert_eq!(p["goal_closable"], false);
        assert!(!l.close(&id, "failed-job").await.0);
    }
}

async fn contradictory_repair9(admission: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    if admission {
        f.check("initial", O::Passed).await;
    } else {
        f.integrate().await;
    }
    let original = job8(f).await;
    let red = submit(f, "red-real", json!({"failed_checks":["report"]})).await;
    let other = "unreviewed content B";
    let job = execute_again(f, &hex8(other)).await;
    assert_ne!(job, original);
    let foreign = typed8(f, "real-b", green9(other), Some(other), Some(&job)).await;
    let before = projection(f).await;
    assert_eq!(before["verified"]["status"], "failed");
    assert!(shown8(&before, &red["evidence_id"]) && !shown8(&before, &foreign["evidence_id"]));
    let retry = typed8(
        f,
        "contradictory-b",
        green9(CONTENT),
        Some(other),
        Some(&job),
    )
    .await;
    let binding = &retry["execution_consistency"]["result_binding"];
    assert_eq!(binding["status"], "differs");
    let row=f.admin.query_one("SELECT e.execution_result_digest=$1, e.output_digest=$2, ex.result_digest=$2, e.execution_id=$3 FROM awr_team.evidence e JOIN awr_team.executions ex ON ex.id=e.execution_id WHERE e.id=$4",&[&hex8(CONTENT),&hex8(other),&job,&retry["evidence_id"].as_str().unwrap()]).await.unwrap();
    assert!((0..4).all(|i| row.get::<_, bool>(i)));
    let after = projection(f).await;
    let write = if admission {
        admit(f, "admit-mismatched-rerun").await
    } else {
        s.try_finalize("finalize-mismatched-rerun").await
    };
    eprintln!(
        "actual execution B, receipt B, claims A: binding={} reasons={} admission={admission} before={} after={} retry_visible={} closable={} write={:?} writes={:?} intents={}",
        binding["status"],
        binding["reasons"],
        before["verified"]["status"],
        after["verified"]["status"],
        shown8(&after, &retry["evidence_id"]),
        after["goal_closable"],
        write.as_ref().map(|_| "accepted"),
        persisted(f).await,
        intents9(f).await
    );
    assert!(
        matches!(write, Err(PgError::EvidenceInvalid)) && after["verified"]["status"] == "failed",
        "a rerun explicitly contradicted by its execution and its stored bytes cleared the failure"
    );
}
#[tokio::test]
async fn r9_contradictory_execution_recovery_admit() {
    contradictory_repair9(true).await
}
#[tokio::test]
async fn r9_contradictory_execution_recovery_finalize() {
    contradictory_repair9(false).await
}

#[tokio::test]
async fn r9_trusted_review_of_non_executor_note() {
    let t = Trusted9::new("trusted_execution_and_review", true).await;
    let event=run(&t.reads,A,"human-note","evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"dirty_tree":false,"execution_id":"settled","payload":green9(CONTENT),"artifact_text":CONTENT})).await;
    let id = &event["evidence_id"];
    assert_ne!(event["trust_basis"], "trusted_executor");
    t.review(id).await;
    let p = t.inspect().await;
    eprintln!(
        "trusted policy with valid execution but non-executor submitter: basis={} verified={} approved={} closable={}",
        event["trust_basis"], p["verified"]["status"], p["approved"]["status"], p["goal_closable"]
    );
    assert!(matches!(
        t.finish("not-a-receipt", id).await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(
        p["goal_closable"], false,
        "a non-executor note was credited as approved trusted evidence"
    );
}
