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
        vec![CompletionStage::Verified, CompletionStage::Approved],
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
        completion_policy: "trusted_execution_and_review".into(),
        verification_requirements,
        dependency_acceptance: BTreeMap::new(),
        execution_settlement: None,
        examples: None,
        logical_resources: vec![],
        required_completion_stages,
        manual_attestation_policy,
    }
}
// R5 reuses the in-tree legacy database setup above. Each scenario below starts fresh.
async fn legacy_sequence(label: &str, failure: Option<serde_json::Value>, rerun: bool) {
    let (_guard, admin, store) = setup("trusted_execution_and_review").await;
    let row = admin.query_one("SELECT current_database(),contract_hash,contract_json FROM awr_team.work_contracts WHERE work_id='work-a'", &[]).await.unwrap();
    let db: String = row.get(0);
    let h: String = row.get(1);
    let mut document: serde_json::Value = row.get(2);
    let parsed = serde_json::from_value::<WorkContract>(document.clone()).unwrap();
    assert_eq!(parsed.hash().unwrap(), h);
    document["contract_hash"] = json!(h);
    let augmented_error = serde_json::from_value::<WorkContract>(document).err();
    let facts = awr_team_pg::DeliveryReleaseStore::from_config(with_app_role(&test_config(), &db));
    admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,effect_key,fencing_class,declared_scope_json,scope_id,result_digest,coordinator_epoch)
        VALUES($1,$2,'job','work-a',1,$3,'in-1',$4,'succeeded','job','hard_fence','[]','main',$5,'epoch-1')",&[&TENANT,&PROJECT,&h,&RUNNER,&RESULT_DIGEST]).await.unwrap();
    let pass = json!({"passed":true,"check":"report"});
    let original = evidence(
        &store,
        &h,
        pass.clone(),
        Some(b"release payload"),
        Some("job"),
    )
    .await;
    let round = store
        .open_review(TENANT, PROJECT, AUTHOR, "work-a", &original.id)
        .await
        .unwrap();
    store
        .decide_review(
            TENANT,
            PROJECT,
            REVIEWER,
            &round.id,
            "approve",
            "Checked the package against the report",
        )
        .await
        .unwrap();
    let should_fail = failure.is_some() && !rerun;
    if let Some(failed) = failure {
        let latest = evidence(&store, &h, failed, None, Some("job")).await;
        assert_ne!(latest.id, original.id);
        let p = facts
            .five_fact_projection(TENANT, PROJECT, "work-a")
            .await
            .unwrap();
        assert_eq!(json!(p.verified.status), "failed");
        assert!(!p.goal_closable);
    }
    if rerun {
        evidence(&store, &h, pass.clone(), None, Some("job")).await;
    }
    let use_id = if label == "unpinned" {
        let duplicate = evidence(&store, &h, pass, Some(b"release payload"), Some("job")).await;
        assert_ne!(original.id, duplicate.id);
        assert_eq!(original.digest, duplicate.digest);
        duplicate.id
    } else {
        original.id.clone()
    };
    let p = facts
        .five_fact_projection(TENANT, PROJECT, "work-a")
        .await
        .unwrap();
    assert_eq!(json!(p.approved.status), "satisfied");
    let closed = store
        .complete(
            TENANT,
            PROJECT,
            REVIEWER,
            "client-b",
            "r5-receipt",
            "work-a",
            "main",
            &use_id,
            None,
            true,
        )
        .await;
    let r=admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='work-a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='work-a' AND state='completed'),(SELECT count(*) FROM awr_team.completion_evidence WHERE evidence_id=$1)", &[&use_id]).await.unwrap();
    let counts = (r.get::<_, i64>(0), r.get::<_, i64>(1), r.get::<_, i64>(2));
    eprintln!(
        "{label}: verified={:?} failed={:?} approved={:?} goal_closable={} complete={:?} (receipts,completed,mappings)={counts:?} augmented_parse={augmented_error:?}",
        p.verified.status,
        p.verified.failed_checks,
        p.approved.status,
        p.goal_closable,
        closed.as_ref().map(|_| "accepted")
    );
    if should_fail || label == "unpinned" {
        assert!(
            closed.is_err() && counts == (0, 0, 0),
            "completion must leave no receipt, completed state, or mapping"
        );
    } else {
        assert!(p.goal_closable && closed.is_ok() && counts == (1, 1, 1));
    }
}
#[tokio::test]
async fn r5_later_failure() {
    legacy_sequence(
        "separate failure",
        Some(json!({"failed_checks":["report"]})),
        false,
    )
    .await;
}
#[tokio::test]
async fn r5_later_false() {
    legacy_sequence(
        "aggregate false",
        Some(json!({"passed":false,"check":"report"})),
        false,
    )
    .await;
}
#[tokio::test]
async fn r5_matching_rerun() {
    legacy_sequence("recovered", Some(json!({"failed_checks":["report"]})), true).await;
}
#[tokio::test]
async fn r5_active_duplicate_not_pinned() {
    legacy_sequence("unpinned", None, false).await;
}
