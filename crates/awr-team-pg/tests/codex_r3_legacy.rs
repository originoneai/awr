#![allow(dead_code)]
#![cfg(feature = "pg-tests")]
//! TEAM-P8 evidence/review/completion tests on real PostgreSQL.
//! Fixture isolation comes from tests/common (CR #42 P2-11).

use awr_team_pg::ReviewStore;
use serde_json::json;
use std::sync::MutexGuard;
use tokio_postgres::Client;

mod common;
use common::{fresh_team_schema, test_config, with_app_role};

const TENANT: &str = "tenant-a";
const PROJECT: &str = "project-a";
const AUTHOR: &str = "actor-a";
const REVIEWER: &str = "actor-b";
const REVIEWER_C: &str = "actor-c";
const RUNNER: &str = "runner-a";
/// The execution RESULT digest shared by the fixture executions and the
/// `evidence()` helper's declaration. It is deliberately NOT the sha256 of
/// any artifact bytes used here: result digests and artifact digests are
/// different contracts (CR #59 r3 P2-2).
const RESULT_DIGEST: &str = "exec-result-digest-1";
const DISABLED: &str = "actor-d";
const READER: &str = "actor-e";

async fn setup(policy: &str) -> (MutexGuard<'static, ()>, Client, ReviewStore) {
    let (guard, admin, db) = fresh_team_schema().await;
    admin
        .batch_execute(&format!(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES ('tenant-a','A','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
                ('tenant-a','actor-a','agent','A','active'),
                ('tenant-a','actor-b','human','B','active'),
                ('tenant-a','actor-c','human','C','active'),
                ('tenant-a','actor-d','human','D','disabled'),
                ('tenant-a','actor-e','human','E','active'),
                ('tenant-a','runner-a','system','Runner','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
                VALUES ('tenant-a','project-a','alpha','team','epoch-1','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role,independent_review) VALUES
                ('tenant-a','project-a','actor-b','developer',true),
                ('tenant-a','project-a','actor-c','developer',true),
                ('tenant-a','project-a','actor-d','developer',true),
                ('tenant-a','project-a','actor-e','reader',false);
             INSERT INTO awr_team.source_snapshots(
                tenant_id, project_id, id, manifest_digest, source_ref_json, parser_version, created_by)
                VALUES ('tenant-a','project-a','snap-1','digest','{{}}','p1','actor-a');
             UPDATE awr_team.projects SET active_snapshot_id='snap-1' WHERE id='project-a';
             INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status)
                VALUES ('tenant-a','project-a','main','main','active');
             INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES
                
                ('tenant-a','project-a','work-b','X');
             INSERT INTO awr_team.work_contracts(
                tenant_id, project_id, snapshot_id, scope_id, work_id, contract_hash,
                definition_state, title, contract_json)
             VALUES
                ('tenant-a','project-a','snap-1','main','work-b','hash-b','enabled','X','{{\"completion_policy\":\"{policy}\",\"acceptance\":[\"b\"]}}');",
        ))
        .await
        .unwrap();
    let c = make_contract(
        "work-a",
        vec!["report".into()],
        vec![CompletionStage::Approved],
        None,
    );
    let h = c.hash().unwrap();
    admin.execute("INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES ('tenant-a','project-a','work-a','WORK-A')",&[]).await.unwrap();
    admin.execute("INSERT INTO awr_team.work_contracts(tenant_id,project_id,snapshot_id,scope_id,work_id,contract_hash,definition_state,title,contract_json) VALUES ('tenant-a','project-a','snap-1','main','work-a',$1,'enabled','W',$2)",&[&h,&json!(c)]).await.unwrap();
    let store = ReviewStore::from_config(with_app_role(&test_config(), &db));
    (guard, admin, store)
}

/// Trusted-grade evidence is recorded by the system runner (an agent's
/// record stays caller_asserted and can never satisfy the strict policy).
async fn evidence(
    store: &ReviewStore,
    hash: &str,
    payload: serde_json::Value,
    bytes: Option<&[u8]>,
    exec: Option<&str>,
) -> awr_team_pg::EvidenceRecord {
    // Positive-path evidence declares the execution result digest it binds;
    // the fixture executions record the same value (CR #59 r3 P2-1).
    let mut payload = payload;
    payload
        .as_object_mut()
        .expect("evidence payload object")
        .entry("output_digest")
        .or_insert_with(|| json!(RESULT_DIGEST));
    store
        .record_evidence(
            TENANT,
            PROJECT,
            RUNNER,
            "work-a",
            hash,
            None,
            &payload,
            bytes,
            Some("in-1"),
            false,
            exec,
        )
        .await
        .unwrap()
}

use awr_team::{CompletionStage, ManualAttestationPolicy, WorkContract, WorkId};
use std::collections::BTreeMap;
fn make_contract(
    work_id: &str,
    verification_requirements: Vec<String>,
    required_completion_stages: Vec<CompletionStage>,
    manual_attestation_policy: Option<ManualAttestationPolicy>,
) -> WorkContract {
    WorkContract {
        codec: WorkContract::CODEC.into(),
        work_id: WorkId::new(work_id).unwrap(),
        external_key: work_id.to_uppercase(),
        goals: vec!["deliver reliably".into()],
        hard_rules: vec!["never conflate merge with release".into()],
        scope_paths: vec!["src/service.rs".into()],
        acceptance: vec!["verified and delivered".into()],
        required_dependencies: vec![],
        completion_policy: "review".into(),
        verification_requirements,
        dependency_acceptance: BTreeMap::new(),
        execution_settlement: None,
        examples: None,
        logical_resources: vec![],
        required_completion_stages,
        manual_attestation_policy,
    }
}
#[tokio::test]
async fn r3_legacy_projection_after_row_revocation() {
    let (_g, mut admin, store) = setup("review").await;
    let db: String = admin
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    let proj = awr_team_pg::DeliveryReleaseStore::from_config(with_app_role(&test_config(), &db));
    let hash: String = admin
        .query_one(
            "SELECT contract_hash FROM awr_team.work_contracts WHERE work_id='work-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ev = evidence(
        &store,
        &hash,
        json!({"passed":true,"verified_checks":["report"]}),
        Some(b"verified artifact"),
        None,
    )
    .await;
    let round = store
        .open_review(TENANT, PROJECT, AUTHOR, "work-a", &ev.id)
        .await
        .unwrap();
    store
        .decide_review(TENANT, PROJECT, REVIEWER, &round.id, "approve", "Confirmed")
        .await
        .unwrap();
    let before = proj
        .five_fact_projection(TENANT, PROJECT, "work-a")
        .await
        .unwrap();
    assert_eq!(json!(before.approved.status), "satisfied");
    let tx = admin.transaction().await.unwrap();
    tx.query_one(
        "SELECT set_config('awr.tenant_id',$1,true),set_config('awr.project_id',$2,true)",
        &[&TENANT, &PROJECT],
    )
    .await
    .unwrap();
    let revoked: String = tx
        .query_one(
            "SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,$4,$5)",
            &[
                &TENANT,
                &PROJECT,
                &ev.id,
                &REVIEWER,
                &"Source report was withdrawn",
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(revoked, "revoked");
    tx.commit().await.unwrap();
    let after = proj
        .five_fact_projection(TENANT, PROJECT, "work-a")
        .await
        .unwrap();
    eprintln!(
        "after legacy approval: evidence={revoked} approved={:?} goal_closable={}",
        after.approved.status, after.goal_closable
    );
    assert_ne!(json!(after.approved.status), "satisfied");
}
