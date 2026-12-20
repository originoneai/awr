// Local Check 8. Reuse the archive’s test setup and helper functions only.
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

// Independent Check 8 cases.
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
async fn other_build8(recover_reviewed: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    let first = job8(f).await;
    let red = submit(f, "red-a", json!({"check":"report","passed":false})).await;
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("hold-a").await,
        Err(PgError::EvidenceInvalid)
    ));
    let second = execute_again(f, &hex8("unreviewed package B")).await;
    let moved = projection(f).await;
    assert_eq!(moved["implemented"]["execution_id"], second);
    assert_eq!(moved["verified"]["status"], "failed");
    let (job, file) = if recover_reviewed {
        (&first, CONTENT)
    } else {
        (&second, "unreviewed package B")
    };
    let green = typed8(
        f,
        "rerun",
        json!({"check":"report","passed":true,"output_digest":hex8(file)}),
        Some(file),
        Some(job),
    )
    .await;
    let p = projection(f).await;
    let finish = s.try_finalize("close-a").await;
    eprintln!(
        "H1 pass_for={} red_visible={} green_visible={} verified={} approved={} merged={} closable={} finalize={:?} rows={:?}",
        if recover_reviewed { "A" } else { "B" },
        shown8(&p, &red["evidence_id"]),
        shown8(&p, &green["evidence_id"]),
        p["verified"]["status"],
        p["approved"]["status"],
        p["merged"]["status"],
        p["goal_closable"],
        finish.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert_eq!(finish.is_ok(), recover_reviewed);
    assert_eq!(
        p["verified"]["status"],
        if recover_reviewed {
            "satisfied"
        } else {
            "failed"
        }
    );
    assert_eq!(p["goal_closable"], recover_reviewed);
}
#[tokio::test]
async fn r8_h1_pass_on_unreviewed_b() {
    other_build8(false).await
}
#[tokio::test]
async fn r8_h1_pass_on_reviewed_a() {
    other_build8(true).await
}

#[tokio::test]
async fn r8_h1_admission_targets_a() {
    let f = setup_integration().await;
    submit(&f, "red-a", json!({"failed_checks":["report"]})).await;
    let b = execute_again(&f, &hex8("different")).await;
    typed8(
        &f,
        "green-b",
        json!({"check":"report","passed":true,"output_digest":hex8("different")}),
        Some("different"),
        Some(&b),
    )
    .await;
    let early = admit(&f, "b-only").await;
    assert!(matches!(early, Err(PgError::EvidenceInvalid)));
    submit(&f, "green-a", json!({"passed":true,"check":"report"})).await;
    let later = admit(&f, "a-again").await;
    eprintln!(
        "H1 admission after B={:?}, after A={:?}",
        early.as_ref().map(|_| "allowed"),
        later.as_ref().map(|_| "allowed")
    );
    later.unwrap();
}
#[tokio::test]
async fn r8_h1_legacy_unselected_uses_reviewed_digest() {
    let l = Legacy::new(false).await;
    l.execution("job-a", Some("epoch-a"), 1, &l.output).await;
    let id = l
        .evidence(Some("job-a"), json!({"check":"report","passed":true}))
        .await;
    l.reviewed(&id).await;
    l.evidence(Some("job-a"), json!({"check":"report","passed":false}))
        .await;
    let other = hex8("different");
    l.execution("job-b", Some("epoch-a"), 2, &other).await;
    l.store
        .record_evidence(
            TENANT,
            PROJECT,
            "r7-worker",
            "a",
            &l.hash,
            None,
            &json!({"check":"report","passed":true,"output_digest":other}),
            Some(b"different"),
            Some(INPUT),
            false,
            Some("job-b"),
        )
        .await
        .unwrap();
    assert!(!l.close(&id, "only-b").await.0);
    l.evidence(
        Some("job-a"),
        json!({"check":"report","passed":true,"rerun":true}),
    )
    .await;
    assert!(l.close(&id, "now-a").await.0);
}
#[tokio::test]
async fn r8_h3_exact_slots_and_required_check() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.ingest_record("spaced", verification(f, "spaced", " report ", O::Passed))
        .await;
    let p = projection(f).await;
    assert_eq!(p["verified"]["missing_required_checks"], json!(["report"]));
    assert!(matches!(
        admit(f, "pad-only").await,
        Err(PgError::EvidenceInvalid)
    ));
    f.check("plain", O::Passed).await;
    f.ingest_record(
        "spaced-bad",
        verification(f, "spaced-bad", " report ", O::Failed),
    )
    .await;
    submit(
        f,
        "json-pass",
        json!({"passed":true,"verified_checks":[" report "]}),
    )
    .await;
    let p = projection(f).await;
    eprintln!(
        "H3 after normalized JSON pass unresolved={}",
        p["verified"]["failed_checks"]
    );
    assert_eq!(p["verified"]["failed_checks"], json!([" report "]));
    assert!(matches!(
        admit(f, "unresolved-pad").await,
        Err(PgError::EvidenceInvalid)
    ));
    f.ingest_record("pad-ok", verification(f, "pad-ok", " report ", O::Passed))
        .await;
    submit(
        f,
        "json-red",
        json!({"failed_checks":[{"name":" report "}]}),
    )
    .await;
    assert_eq!(
        projection(f).await["verified"]["failed_checks"],
        json!(["report"])
    );
    submit(f, "json-fr", json!({"passed":true,"check":"  report "})).await;
    assert_eq!(projection(f).await["verified"]["status"], "satisfied");
    admit(f, "both-ok").await.unwrap();
}

async fn negative8(case: &str, expect_block: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    let mut body = json!({"passed":false,"check":"report","failed_checks":[{"check":"report","reason":"regression"}]});
    let job = job8(f).await;
    let mut exec = None;
    let mut attachment = None;
    match case {
        "plain" => {}
        "log" => attachment = Some("report: required assertion failed"),
        "log-output" => {
            attachment = Some("report: required assertion failed");
            body["output_digest"] = json!(hex8(CONTENT));
        }
        "log-exec" => {
            attachment = Some("report: required assertion failed");
            exec = Some(job.as_str());
            body.as_object_mut().unwrap().remove("passed");
        }
        "wrong-output" => body["output_digest"] = json!(hex8("different result")),
        "wrong-candidate" => body["delivery_candidate_digest"] = json!(hex8("different selection")),
        _ => unreachable!(),
    }
    let evidence = typed8(f, "negative8", body, attachment, exec).await;
    let id = evidence["evidence_id"].as_str().unwrap();
    let row=f.admin.query_one("SELECT e.status,e.payload_json->>'delivery_candidate_digest'=$2,e.execution_result_digest,e.output_digest,e.execution_id,ev.payload_json->>'coordinator_epoch'=$3 FROM awr_team.evidence e JOIN awr_team.events ev ON ev.payload_json->>'evidence_id'=e.id AND ev.event_type='evidence.recorded' WHERE e.id=$1",&[&id,&f.request.candidate_digest,&f.set.coordinator_epoch]).await.unwrap();
    let p = projection(f).await;
    let result = s.try_finalize("check-negative").await;
    eprintln!(
        "H4 {case} status={} candidate_match={} declared={:?} attached={} execution={} epoch_match={} visible={} verified={} closable={} finalize={:?} rows={:?}",
        row.get::<_, String>(0),
        row.get::<_, bool>(1),
        row.get::<_, Option<String>>(2)
            .as_deref()
            .map(|v| v == hex8(CONTENT)),
        row.get::<_, Option<String>>(3).is_some(),
        row.get::<_, Option<String>>(4).is_some(),
        row.get::<_, bool>(5),
        shown8(&p, &evidence["evidence_id"]),
        p["verified"]["status"],
        p["goal_closable"],
        result.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert_eq!(result.is_err(), expect_block);
    assert_eq!(p["verified"]["status"] == "failed", expect_block);
    if expect_block {
        s.assert_no_completion().await;
    }
}
#[tokio::test]
async fn r8_h4_no_output_no_attachment() {
    negative8("plain", true).await
}
#[tokio::test]
async fn r8_h4_no_output_with_log() {
    negative8("log", true).await
}
#[tokio::test]
async fn r8_h4_matching_output_with_log() {
    negative8("log-output", true).await
}
#[tokio::test]
async fn r8_h4_matching_exec_with_log() {
    negative8("log-exec", true).await
}
#[tokio::test]
async fn r8_h4_different_result() {
    negative8("wrong-output", false).await
}
#[tokio::test]
async fn r8_h4_different_candidate() {
    negative8("wrong-candidate", false).await
}

async fn trusted8(exec: &str, event: &str) -> (bool, bool, bool, bool) {
    let (_g, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let facts =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));
    let mut contract: awr_team::WorkContract =
        serde_json::from_value(prepare(&reads, A, "a").await["data"]["published_contract"].clone())
            .unwrap();
    contract.completion_policy = "trusted_execution_and_review".into();
    contract.required_completion_stages = vec![
        awr_team::CompletionStage::Verified,
        awr_team::CompletionStage::Approved,
    ];
    contract.validate().unwrap();
    let hash = contract.hash().unwrap();
    assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_hash=$1, contract_json=$2 WHERE work_id='a'",&[&hash,&json!(contract)]).await.unwrap(),1);
    let declared = hex8("trusted receipt");
    let bytes = b"trusted receipt".as_slice();
    let output = hex8("trusted receipt");
    let job = (exec != "absent").then_some("trusted-job");
    if let Some(id) = job {
        let ep = (exec != "untagged").then_some(exec);
        admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,result_digest,scope_id,coordinator_epoch)
        VALUES($1,$2,$3,'a',1,$4,$5,'runner','succeeded',$6,'main',$7)",
        &[&TENANT,&PROJECT,&id,&hash,&INPUT,&declared,&ep]).await.unwrap();
    }
    let body = json!({"output_digest":declared,"passed":true,"check":"report"});
    let evidence_id = if exec == "absent" && event == "epoch-a" {
        let ev=run(&reads,RUNNER,"event-only","evidence.submit",json!({"session_id":"session-runner","expected_session_version":"1","dirty_tree":false,"artifact_text":"trusted receipt","input_digest":INPUT,"payload":body})).await;
        assert_eq!(ev["trust_basis"], "trusted_executor");
        ev["evidence_id"].as_str().unwrap().to_owned()
    } else {
        let data=awr_team::canonical_json(&json!({"work_id":"a","contract_hash":hash,"input_digest":INPUT,"output_digest":output,"execution_result_digest":declared,"payload":body})).unwrap();
        let digest = format!("{:x}", Sha256::digest(data));
        admin.execute("INSERT INTO awr_team.artifacts(tenant_id,project_id,id,object_key,sha256,byte_length,media_type,state,created_by,content)
        VALUES($1,$2,'trusted-file','trusted/receipt',$3,$4,'text/plain','finalized','runner',$5)",&[&TENANT,&PROJECT,&output,&(bytes.len() as i64),&bytes]).await.unwrap();
        admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,execution_id,artifact_id,contract_hash,input_digest,output_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by)
        VALUES($1,$2,'trusted-report','a',$3,'trusted-file',$4,$5,$6,$7,'report','trusted_executor',$8,$9,'runner')",
        &[&TENANT,&PROJECT,&job,&hash,&INPUT,&output,&declared,&digest,&body]).await.unwrap();
        if event != "absent" {
            let mut ev = json!({"evidence_id":"trusted-report","trust_basis":"trusted_executor","digest":digest});
            if event != "untagged" {
                ev["coordinator_epoch"] = json!(event);
            }
            admin.execute("WITH rev AS (UPDATE awr_team.projects SET project_revision=project_revision+1 WHERE tenant_id=$1 AND id=$2 RETURNING project_revision)
           INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json)
           SELECT $1,$2,'trusted-origin',project_revision,0,'evidence.recorded','runner','a',$3 FROM rev",
           &[&TENANT,&PROJECT,&ev]).await.unwrap();
        }
        "trusted-report".to_owned()
    };
    let opened = run(
        &reads,
        A,
        "review-trusted",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence_id}),
    )
    .await;
    let accepted=run(&reads,REVIEWER_TOKEN,"approve-trusted","review.accept",json!({"session_id":"session-reviewer","expected_session_version":"1","round_id":opened["round_id"],"reason":"Checked the trusted receipt."})).await;
    assert_eq!(accepted["team_independent_acceptance"], true);
    let p = json!(
        facts
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    );
    let prepared = prepare(&reads, A, "a").await;
    let close=reads.commands().execute(TENANT,PROJECT,A,command(&prepared,"finish-trusted","work.complete",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence_id,"context_complete":true}))).await;
    let receipts: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "unselected WS exec={exec:?} event={event} verified={} approved={} closable={} complete={:?} receipts={receipts}",
        p["verified"]["status"],
        p["approved"]["status"],
        p["goal_closable"],
        close.as_ref().map(|_| "accepted")
    );
    assert_eq!(receipts, i64::from(close.is_ok()));
    assert!(close.is_ok() || matches!(close, Err(PgError::EvidenceInvalid)));
    (
        p["verified"]["status"] == "satisfied",
        p["approved"]["status"] == "satisfied",
        p["goal_closable"] == true,
        close.is_ok(),
    )
}
#[tokio::test]
async fn r8_h2_nonagent_unselected_16() {
    let mut bad = vec![];
    for exec in ["epoch-a", "prior", "untagged", "absent"] {
        for event in ["epoch-a", "prior", "untagged", "absent"] {
            let (_, _, _, accepted) = trusted8(exec, event).await;
            let expected = exec == "epoch-a" || (exec == "untagged" && event != "prior");
            if accepted != expected {
                bad.push((exec, event, accepted));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
#[tokio::test]
async fn r8_h2_empty_epoch_failure_has_current_origin() {
    let l = Legacy::new(false).await;
    l.execution("job", Some(""), 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"passed":true,"check":"report"}))
        .await;
    l.reviewed(&id).await;
    let fail = l
        .evidence(Some("job"), json!({"passed":false,"check":"report"}))
        .await;
    let v = l.inspect().await;
    let event:String=l.admin.query_one("SELECT payload_json->>'coordinator_epoch' FROM awr_team.events WHERE event_type='evidence.recorded' AND payload_json->>'evidence_id'=$1",&[&fail]).await.unwrap().get(0);
    assert_eq!(event, "epoch-a");
    let (ok, _) = l.close(&id, "empty-epoch-active-failure").await;
    eprintln!(
        "blank execution epoch, current failure event={event}, failure visible={}",
        shown8(&v, &json!(fail))
    );
    assert!(!ok && v["verified"]["status"] == "failed");
}
async fn event_review8(selected: bool, historical: bool) {
    let l = Legacy::new(selected).await;
    let id = l
        .evidence(None, json!({"passed":true,"check":"report"}))
        .await;
    l.reviewed(&id).await;
    if historical {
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
    }
    let v = l.inspect().await;
    assert_eq!(v["verified"]["status"], "satisfied");
    let (accepted, _) = l.close(&id, "event-only-no-execution").await;
    assert!(!accepted);
    assert_ne!(
        v["goal_closable"], true,
        "trusted review needs execution, even with current event"
    );
}
#[tokio::test]
async fn r8_m4_current_event_only_pinned() {
    event_review8(true, false).await
}
#[tokio::test]
async fn r8_m4_current_event_only_historical() {
    event_review8(true, true).await
}
#[tokio::test]
async fn r8_m4_current_event_only_unselected() {
    event_review8(false, false).await
}
#[tokio::test]
async fn r8_m4_current_unselected_workstream_event_only() {
    let (verified, _, closable, closed) = trusted8("absent", "epoch-a").await;
    assert!(verified && !closable && !closed);
}
#[tokio::test]
async fn r8_m4_stale_review_positive_control_matrix() {
    for selected in [true, false] {
        for pinned in [true, false] {
            for stale in [true, false] {
                let l = Legacy::new(selected).await;
                l.execution(
                    "old",
                    Some(if stale { "prior" } else { "epoch-a" }),
                    1,
                    &l.output,
                )
                .await;
                let id = l.imported(Some("old"), "epoch-a").await;
                if selected && stale {
                    l.historical_approved(&id).await;
                } else {
                    l.reviewed(&id).await;
                }
                if !pinned {
                    l.admin.execute("UPDATE awr_team.review_rounds SET evidence_id=NULL WHERE evidence_id=$1",&[&id]).await.unwrap();
                }
                l.execution("new", Some("epoch-a"), 2, &l.output).await;
                l.evidence(
                    Some("new"),
                    json!({"passed":true,"check":"report","run":"different evidence"}),
                )
                .await;
                let p = l.inspect().await;
                let (ok, _) = l.close(&id, "pinned-or-bundle").await;
                assert_eq!(p["verified"]["status"], "satisfied");
                assert_eq!(p["approved"]["status"] == "satisfied", !stale);
                assert_eq!(p["goal_closable"], !stale);
                assert_eq!(ok, !stale);
            }
        }
    }
}
fn malformed8() -> Vec<Value> {
    vec![
        json!(false),
        json!(true),
        json!(0),
        json!(-4),
        json!(1.25),
        json!({}),
        json!({"message":"review failed"}),
        json!({"id":" report "}),
        json!(" report "),
    ]
}
#[tokio::test]
async fn r8_m1_malformed_open_admit_and_recover() {
    let f = setup_integration().await;
    let x = job8(&f).await;
    for (i, raw) in malformed8().into_iter().enumerate() {
        let ev=typed8(&f,&format!("shape-{i}"),json!({"passed":true,"check":"report","output_digest":hex8(CONTENT),"failed_checks":raw}),Some(CONTENT),Some(&x)).await;
        let r = open8(&f, &format!("try-open-{i}"), &ev["evidence_id"]).await;
        let a = admit(&f, &format!("try-admit-{i}")).await;
        let p = projection(&f).await;
        eprintln!(
            "M1 raw={raw} verified={} open={} admit={:?}",
            p["verified"]["status"],
            r.is_ok(),
            a.as_ref().map(|_| "accepted")
        );
        assert!(
            r.is_err()
                && matches!(a, Err(PgError::EvidenceInvalid))
                && p["verified"]["status"] == "failed"
        );
        assert!(
            p["verified"]["runs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["run_id"] == ev["evidence_id"] && v["outcome"] == "failed")
        );
        submit(
            &f,
            &format!("fresh-{i}"),
            json!({"passed":true,"check":"report"}),
        )
        .await;
        assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
    }
    admit(&f, "all-recovered").await.unwrap();
}
#[tokio::test]
async fn r8_m1_malformed_finalization_and_empty_controls() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    for (i, raw) in malformed8().into_iter().enumerate() {
        let mut body = json!({"failed_checks":raw,"verified_checks":["report"]});
        if i % 2 == 0 {
            body["passed"] = json!(true);
        }
        submit(f, &format!("mixed-{i}"), body).await;
        assert_eq!(projection(f).await["verified"]["status"], "failed", "{raw}");
        assert!(
            matches!(
                s.try_finalize(&format!("deny-{i}")).await,
                Err(PgError::EvidenceInvalid)
            ),
            "{raw}"
        );
        s.assert_no_completion().await;
        submit(
            f,
            &format!("recover-{i}"),
            json!({"passed":true,"check":"report"}),
        )
        .await;
        assert_eq!(projection(f).await["verified"]["status"], "satisfied");
    }
    for (i, raw) in [
        json!(""),
        json!("  \n\t"),
        json!(null),
        json!([]),
        json!(["  ", ""]),
    ]
    .into_iter()
    .enumerate()
    {
        submit(
            f,
            &format!("red-{i}"),
            json!({"check":"report","passed":false}),
        )
        .await;
        submit(
            f,
            &format!("clean-{i}"),
            json!({"check":"report","passed":true,"failed_checks":raw}),
        )
        .await;
        assert_eq!(
            projection(f).await["verified"]["status"],
            "satisfied",
            "{raw}"
        );
    }
    s.try_finalize("after-clean").await.unwrap();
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
#[tokio::test]
async fn r8_m2_large_backsteps_single_connector() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    for (i, (state, expected)) in [
        (O::Failed, "failed"),
        (O::Running, "failed"),
        (O::Unknown, "failed"),
        (O::Passed, "satisfied"),
    ]
    .into_iter()
    .enumerate()
    {
        let k = format!("step-{i}");
        f.check(&k, state).await;
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET recorded_at=now()-$1::bigint*interval '5 years' WHERE event_id=$2",&[&(i as i64+1),&k]).await.unwrap(),1);
        let p = projection(f).await;
        assert_eq!(p["verified"]["status"], expected);
        if i < 3 {
            assert!(matches!(
                s.try_finalize(&format!("deny-{i}")).await,
                Err(PgError::EvidenceInvalid)
            ));
        }
    }
    s.try_finalize("new-generation").await.unwrap();
}
#[tokio::test]
async fn r8_m2_two_connectors_distinct_generations() {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    second_connector8(f).await;
    f.check("git-pass", O::Passed).await;
    on_second8(f, "extra-red", O::Failed).await;
    assert_eq!(projection(f).await["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("early").await,
        Err(PgError::EvidenceInvalid)
    ));
    on_second8(f, "extra-pass", O::Passed).await;
    f.admin.execute("UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at-interval '20 years' WHERE event_id='extra-pass'",&[]).await.unwrap();
    assert_eq!(projection(f).await["verified"]["status"], "satisfied");
    s.try_finalize("recover-extra").await.unwrap();
}
async fn unrelated_clock8(use_connector: bool) {
    let s = SourceFixture::new(false).await;
    let f = &s.f;
    f.integrate().await;
    if use_connector {
        second_connector8(f).await;
    }
    f.ingest_record(
        "unrelated",
        verification(f, "unrelated", "style", O::Passed),
    )
    .await;
    f.check("report-pass", O::Passed).await;
    if use_connector {
        on_second8(f, "report-fail", O::Failed).await;
    } else {
        submit(f, "report-fail", json!({"check":"report","passed":false})).await;
    }
    let before = projection(f).await;
    assert_eq!(before["verified"]["status"], "failed");
    assert!(matches!(
        s.try_finalize("hold-red").await,
        Err(PgError::EvidenceInvalid)
    ));
    // A clock step precedes both report observations. Their receipt times and relative order stay unchanged.
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at+interval '2 years' WHERE event_id='unrelated'",&[]).await.unwrap(),1);
    let p = projection(f).await;
    let result = s.try_finalize("hold-red-after-skew").await;
    eprintln!(
        "M2 failure_source={} changed only earlier style receipt +2y. before={} after={} closable={} finalize={:?} rows={:?}",
        if use_connector {
            "second adapter"
        } else {
            "JSON"
        },
        before["verified"]["status"],
        p["verified"]["status"],
        p["goal_closable"],
        result.as_ref().map(|_| "accepted"),
        persisted(f).await
    );
    assert!(matches!(result, Err(PgError::EvidenceInvalid)) && p["verified"]["status"] == "failed");
}
#[tokio::test]
async fn r8_m2_other_slot_vs_newer_connector_failure() {
    unrelated_clock8(true).await
}
#[tokio::test]
async fn r8_m2_other_slot_vs_newer_json_failure() {
    unrelated_clock8(false).await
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
#[tokio::test]
async fn r8_m3_historical_changed_selection_reads() {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let old = f.request.review_round_id.clone();
    let before = submission8(f, &old).await;
    readable8(f, &before).await;
    f.admin
        .batch_execute("UPDATE awr_team.projects SET coordinator_epoch='new-epoch'")
        .await
        .unwrap();
    let after = submission8(f, &old).await;
    eprintln!(
        "M3 rotated, stale selection: current={} inspectable={} reason={}",
        after["candidate_current"], after["inspectable"], after["reason"]
    );
    assert_eq!(after["candidate_current"], false);
    assert_eq!(after["artifacts"], before["artifacts"]);
    readable8(f, &after).await;
}
#[tokio::test]
async fn r8_m3_historical_reselected_same_digest_reads() {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let old = f.request.review_round_id.clone();
    let before = submission8(f, &old).await;
    readable8(f, &before).await;
    renew_selection(f).await;
    let after = submission8(f, &old).await;
    eprintln!(
        "M3 unchanged prior approved round, identical digest selected in new epoch: before={} after={} candidate_current={} reason={} refs={}",
        before["inspectable"],
        after["inspectable"],
        after["candidate_current"],
        after["reason"],
        after["artifacts"].as_array().unwrap().len()
    );
    // All original authorized content reads still work, even if the metadata drops them.
    readable8(f, &before).await;
    assert_eq!(
        after["artifacts"].as_array().unwrap().len(),
        before["artifacts"].as_array().unwrap().len()
    );
    readable8(f, &after).await;
}
async fn integrate8(f: &Fixture, prep: &Value) {
    let id = prep["data"]["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    assert!(
        f.dispatched(id, lease["lease_id"].as_str().unwrap())
            .await
            .permit
            .is_some()
    );
    let applied = f.observation(id, awr_team::delivery::IntegrationOutcome::Applied);
    let r = ingest(
        f,
        batch(f, reserve(f, "observer8").await, "observer8", vec![applied]),
    )
    .await
    .unwrap();
    let fact = r["data"]["observation_receipt"]["fact_ids"][0]
        .as_str()
        .unwrap();
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm8", id, fact),
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn r8_m3_cross_epoch_open_admit_finalize_repair() {
    let mut s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &mut s.f;
    let (_, old_artifact, _) = original_attachment(f).await;
    renew_selection(f).await;
    let new_job = execute_again(f, &hex8(CONTENT)).await;
    let primary = attached(
        f,
        "current-report",
        CONTENT,
        json!({"check":"report","source":"fresh"}),
        Some(&new_job),
    )
    .await;
    assert!(
        open8(f, "no-reuse", &f.evidence["evidence_id"])
            .await
            .is_err()
    );
    let denied = open8(f, "old-only", &primary["evidence_id"])
        .await
        .unwrap_err();
    assert_eq!(
        denied.review_submission_reason(),
        Some("manifest_content_unavailable")
    );
    let fresh = attached(f, "current-notes", NOTES, json!({}), None).await;
    let op = open8(f, "can-open", &primary["evidence_id"]).await.unwrap();
    let round = op["receipt"]["data"]["round_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let decision=run(&f.reads,REVIEWER,"approved-again","review.decide",json!({"session_id":"session-reviewer","expected_session_version":"1","round_id":round,"decision":"approve","reason":"Read the current output and notes."})).await;
    f.request.review_decision_id = decision["decision_id"].as_str().unwrap().into();
    f.request.review_round_id = round;
    f.request.evidence_id = primary["evidence_id"].as_str().unwrap().into();
    f.evidence = primary;
    ingest(
        f,
        batch(
            f,
            reserve(f, "check-new").await,
            "check-new",
            vec![verification(f, "check-new", "report", O::Passed)],
        ),
    )
    .await
    .unwrap();
    revoke(f, fresh["evidence_id"].as_str().unwrap()).await;
    let blocked = admit(f, "stale-notes-admission").await;
    assert!(matches!(blocked, Err(PgError::EvidenceInvalid)));
    let next = attached(f, "next-notes", NOTES, json!({"tag":"new"}), Some(&new_job)).await;
    let prep = admit(f, "fresh-notes-admission").await.unwrap();
    let chosen = chosen_notes(f).await.unwrap();
    assert_eq!(chosen, next["artifact_id"]);
    assert_ne!(chosen, old_artifact);
    integrate8(f, &prep).await;
    revoke(f, next["evidence_id"].as_str().unwrap()).await;
    assert!(matches!(
        s.try_finalize("stale-notes").await,
        Err(PgError::EvidenceInvalid)
    ));
    s.assert_no_completion().await;
    attached(&s.f, "last-notes", NOTES, json!({"tag":"last"}), None).await;
    s.try_finalize("fresh-notes").await.unwrap();
    eprintln!(
        "M3 old-only refused at open, admission and finalize. Event-only and execution-bound current repairs succeeded. rows={:?}",
        persisted(&s.f).await
    );
}
#[tokio::test]
async fn r8_h1_new_execution_targets_second_manifest_entry() {
    let s = SourceFixture::new_with_extra(false, Some(NOTES)).await;
    let f = &s.f;
    f.integrate().await;
    let red = submit(
        f,
        "red-for-package",
        json!({"passed":false,"check":"report"}),
    )
    .await;
    let before = projection(f).await;
    assert_eq!(before["verified"]["status"], "failed");
    let x = execute_again(f, &hex8(NOTES)).await;
    let p = projection(f).await;
    assert_eq!(p["implemented"]["execution_id"], x);
    let closed = s.try_finalize("close-same-primary").await;
    eprintln!(
        "H1 second manifest entry, no rerun: failure_visible={} verified={} closable={} finalize={:?}",
        shown8(&p, &red["evidence_id"]),
        p["verified"]["status"],
        p["goal_closable"],
        closed.as_ref().map(|_| "accepted")
    );
    assert!(matches!(closed, Err(PgError::EvidenceInvalid)));
    assert_eq!(p["verified"]["status"], "failed");
}
#[tokio::test]
async fn r8_m1_unselected_trusted_review_malformed_then_clean() {
    let (_g, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let facts =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));
    let mut contract: awr_team::WorkContract =
        serde_json::from_value(prepare(&reads, A, "a").await["data"]["published_contract"].clone())
            .unwrap();
    contract.completion_policy = "trusted_execution_and_review".into();
    contract.required_completion_stages = vec![
        awr_team::CompletionStage::Verified,
        awr_team::CompletionStage::Approved,
    ];
    let hash = contract.hash().unwrap();
    admin.execute("UPDATE awr_team.work_contracts SET contract_hash=$1,contract_json=$2 WHERE work_id='a'",&[&hash,&json!(contract)]).await.unwrap();
    admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,result_digest,scope_id,coordinator_epoch)
        VALUES($1,$2,'trusted', 'a',1,$3,$4,'runner','succeeded',$5,'main','epoch-a')",
        &[&TENANT,&PROJECT,&hash,&INPUT,&hex8(CONTENT)]).await.unwrap();
    let args = json!({"session_id":"session-runner","expected_session_version":"1","input_digest":INPUT,"execution_id":"trusted","dirty_tree":false,
        "artifact_text":CONTENT,"payload":{"passed":true,"output_digest":hex8(CONTENT),"check":"report","failed_checks":false}});
    let ev = run(
        &reads,
        RUNNER,
        "bad-collection",
        "evidence.submit",
        args.clone(),
    )
    .await;
    let before = json!(
        facts
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    );
    assert_eq!(before["verified"]["status"], "failed");
    let prep = prepare(&reads, A, "a").await;
    let opened=reads.commands().execute(TENANT,PROJECT,A,command(&prep,"open-malformed","review.open",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":ev["evidence_id"]}))).await;
    if opened.is_err() {
        eprintln!(
            "unselected malformed report refused: {:?}",
            opened.unwrap_err()
        );
        return;
    }
    let round = opened.unwrap()["receipt"]["data"]["round_id"].clone();
    let approved=run(&reads,REVIEWER_TOKEN,"approve-malformed","review.accept",json!({"session_id":"session-reviewer","expected_session_version":"1","round_id":round,"reason":"Read the runner report."})).await;
    assert_eq!(approved["state"], "approved");
    let mut good = args;
    good["payload"]["failed_checks"] = json!([]);
    let other = run(&reads, RUNNER, "clean-other", "evidence.submit", good).await;
    let p = json!(
        facts
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    );
    let mut ok = vec![];
    for (i, id) in [&ev["evidence_id"], &other["evidence_id"]]
        .iter()
        .enumerate()
    {
        let pp = prepare(&reads, A, "a").await;
        let close=reads.commands().execute(TENANT,PROJECT,A,command(&pp,&format!("close-{i}"),"work.complete",json!({"session_id":"session-a","expected_session_version":"1","evidence_id":id,"context_complete":true}))).await;
        ok.push(format!("{:?}", close.as_ref().map(|_| "accepted")));
    }
    eprintln!(
        "M1 unselected: opened and approved failed_checks=false, then a distinct clean rerun. verification={} approval={} closable={} complete(bad,clean)={ok:?}",
        p["verified"]["status"], p["approved"]["status"], p["goal_closable"]
    );
    assert_ne!(p["goal_closable"], true);
}
#[tokio::test]
async fn r8_h4_negative_log_at_admission() {
    let f = setup_integration().await;
    let body = json!({"passed":false,"check":"report","failed_checks":["report"]});
    let neg = typed8(
        &f,
        "red-with-log",
        body,
        Some("the required report assertion failed"),
        None,
    )
    .await;
    let a = admit(&f, "try-failed").await;
    let n: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let p = projection(&f).await;
    eprintln!(
        "H4 negative with log: visible={} verified={} prepare={:?} intents={n}",
        shown8(&p, &neg["evidence_id"]),
        p["verified"]["status"],
        a.as_ref().map(|_| "accepted")
    );
    assert!(matches!(a, Err(PgError::EvidenceInvalid)) && n == 0);
}
#[tokio::test]
async fn r8_h2_unselected_empty_epoch_current_event_control() {
    let (verified, approved, closable, complete) = trusted8("", "epoch-a").await;
    assert!(verified && approved && closable && complete);
}
#[tokio::test]
async fn r8_h2_null_epoch_failure_control() {
    let l = Legacy::new(false).await;
    l.execution("job", None, 1, &l.output).await;
    let id = l
        .evidence(Some("job"), json!({"passed":true,"check":"report"}))
        .await;
    l.reviewed(&id).await;
    let fail = l
        .evidence(Some("job"), json!({"passed":false,"check":"report"}))
        .await;
    let v = l.inspect().await;
    let (ok, _) = l.close(&id, "null-epoch-current-failure").await;
    assert!(!ok && shown8(&v, &json!(fail)) && v["verified"]["status"] == "failed");
}
#[tokio::test]
async fn r8_m2_other_slot_small_step_at_admission() {
    let f = setup_integration().await;
    f.ingest_record(
        "other-check",
        verification(&f, "other-check", "style", O::Passed),
    )
    .await;
    f.check("before-red", O::Passed).await;
    let red = submit(&f, "final-red", json!({"check":"report","passed":false})).await;
    let eid = red["evidence_id"].as_str().unwrap();
    assert!(matches!(
        admit(&f, "blocked-original").await,
        Err(PgError::EvidenceInvalid)
    ));
    let us:i64=f.admin.query_one("SELECT (extract(epoch FROM (e.created_at - i.recorded_at))*1000000)::bigint FROM awr_team.evidence e CROSS JOIN awr_team.delivery_inbox i WHERE e.id=$1 AND i.event_id='before-red'", &[&eid]).await.unwrap().get(0);
    assert!(us > 0);
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_inbox i SET recorded_at=e.created_at+interval '1 microsecond' FROM awr_team.evidence e WHERE e.id=$1 AND i.event_id='other-check'",&[&eid]).await.unwrap(),1);
    let p = projection(&f).await;
    let outcome = admit(&f, "blocked-after-step").await;
    let count: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "M2 report failure {us}us after pass, style receipt 1us ahead of failure, verified={} admission={:?} intents={count}",
        p["verified"]["status"],
        outcome.as_ref().map(|_| "accepted")
    );
    assert!(matches!(outcome, Err(PgError::EvidenceInvalid)) && count == 0);
}
