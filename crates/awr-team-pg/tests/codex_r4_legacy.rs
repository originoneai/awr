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
// The fixture above is the R3 legacy setup with verified+approved required.
// These tests exercise the actual legacy completion transaction as well as its projection.
async fn complete_case(case: &str) {
    let (_g, admin, store) = setup("trusted_execution_and_review").await;
    let row=admin.query_one("SELECT current_database(),contract_hash FROM awr_team.work_contracts WHERE work_id='work-a'",&[]).await.unwrap();
    let db: String = row.get(0);
    let h: String = row.get(1);
    let facts = awr_team_pg::DeliveryReleaseStore::from_config(with_app_role(&test_config(), &db));
    admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,effect_key,fencing_class,declared_scope_json,scope_id,result_digest,coordinator_epoch)
       VALUES($1,$2,'e1','work-a',1,$3,'in-1',$4,'succeeded','e1','hard_fence','[]','main',$5,'epoch-1')",&[&TENANT,&PROJECT,&h,&RUNNER,&RESULT_DIGEST]).await.unwrap();
    let payload = match case {
        "failed_checks" => json!({"failed_checks":["report"]}),
        "passed_false" => json!({"passed":false,"failed_checks":["report"]}),
        _ => json!({"passed":true,"verified_checks":["report"]}),
    };
    let record = || {
        evidence(
            &store,
            &h,
            payload.clone(),
            Some(b"same package"),
            Some("e1"),
        )
    };
    let original = record().await;
    let round_id = if case == "failed_checks" || case == "passed_false" {
        assert!(matches!(
            store
                .open_review(TENANT, PROJECT, AUTHOR, "work-a", &original.id)
                .await,
            Err(awr_team_pg::PgError::EvidenceInvalid)
        ));
        admin
            .execute(
                "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                 SELECT tenant_id, $2, id, COALESCE(NULLIF(trim(display_name),''), id), 'active'
                 FROM awr_team.actors WHERE tenant_id=$1 AND id=$3
                 ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
                &[&TENANT, &PROJECT, &REVIEWER],
            )
            .await
            .unwrap();
        let hist_id = format!("hist-{}", original.id);
        admin
            .execute(
                "INSERT INTO awr_team.review_rounds(
                     tenant_id, project_id, id, work_id, round_index, bundle_hash,
                     contract_hash, author_actor_id, state, evidence_id)
                 SELECT e.tenant_id, e.project_id, $5, e.work_id,
                        (SELECT COALESCE(max(round_index),0)+1 FROM awr_team.review_rounds
                         WHERE tenant_id=e.tenant_id AND project_id=e.project_id AND work_id=e.work_id),
                        e.digest, e.contract_hash, $4, 'approved', e.id
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &original.id, &AUTHOR, &hist_id],
            )
            .await
            .unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.review_decisions(
                     tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                     reviewer_actor_id, decision, reason, reviewer_person_id,
                     independence_kind, approval_basis)
                 SELECT e.tenant_id, e.project_id, 'hist-dec-' || e.id, $5, e.work_id,
                        e.digest, $4, 'approve', 'Independent review', $4,
                        'team_independent', 'human_independent_review'
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &original.id, &REVIEWER, &hist_id],
            )
            .await
            .unwrap();
        hist_id
    } else {
        let round = store
            .open_review(TENANT, PROJECT, AUTHOR, "work-a", &original.id)
            .await
            .unwrap();
        round.id
    };
    let pinned: String = admin
        .query_one(
            "SELECT evidence_id FROM awr_team.review_rounds WHERE id=$1",
            &[&round_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(pinned, original.id);
    if !(case == "failed_checks" || case == "passed_false") {
        if case.starts_with("historical") {
            admin
                .execute(
                    "UPDATE awr_team.review_rounds SET evidence_id=NULL WHERE id=$1",
                    &[&round_id],
                )
                .await
                .unwrap();
        }
        store
            .decide_review(
                TENANT,
                PROJECT,
                REVIEWER,
                &round_id,
                "approve",
                "Independent review",
            )
            .await
            .unwrap();
    }
    let before = facts
        .five_fact_projection(TENANT, PROJECT, "work-a")
        .await
        .unwrap();
    assert_eq!(json!(before.approved.status), "satisfied");
    let mut use_id = original.id.clone();
    if case.contains("revoked") {
        if case.contains("duplicate") {
            let second = record().await;
            assert_ne!(second.id, original.id);
            assert_eq!(second.digest, original.digest);
            use_id = second.id;
        }
        admin
            .query_one(
                "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let revoked: String = admin
            .query_one(
                "SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,$4,'Withdrawn')",
                &[&TENANT, &PROJECT, &original.id, &REVIEWER],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(revoked, "revoked");
    }
    let projected = facts
        .five_fact_projection(TENANT, PROJECT, "work-a")
        .await
        .unwrap();
    if case.contains("revoked") {
        assert_eq!(json!(projected.approved.status), "invalidated");
    }
    if case == "failed_checks" || case == "passed_false" {
        assert_eq!(json!(projected.verified.status), "failed");
    }
    let result = store
        .complete(
            TENANT, PROJECT, REVIEWER, "client-b", "r4-close", "work-a", "main", &use_id, None,
            true,
        )
        .await;
    let row = admin
        .query_one(
            "SELECT (SELECT count(*) FROM awr_team.completion_receipts),
         (SELECT count(*) FROM awr_team.work_runtime WHERE state='completed' AND work_id='work-a'),
         (SELECT count(*) FROM awr_team.completion_evidence WHERE evidence_id=$1)",
            &[&use_id],
        )
        .await
        .unwrap();
    let counts = (
        row.get::<_, i64>(0),
        row.get::<_, i64>(1),
        row.get::<_, i64>(2),
    );
    eprintln!(
        "{case} verified={:?} approved={:?} goal_closable={} complete={:?} (receipts, completed, mappings)={counts:?}",
        projected.verified.status,
        projected.approved.status,
        projected.goal_closable,
        result.as_ref().map(|r| &r.id)
    );
    if case == "valid" || case == "historical_valid" {
        assert!(projected.goal_closable);
        assert!(result.is_ok());
        assert_eq!(counts, (1, 1, 1));
    } else {
        assert!(!projected.goal_closable);
        assert!(
            result.is_err() && counts == (0, 0, 0),
            "invalidated or failed inputs produced a committed completion"
        );
    }
}
#[tokio::test]
async fn r4_pinned_revoked_duplicate() {
    complete_case("pinned_revoked_duplicate").await
}
#[tokio::test]
async fn r4_historical_revoked_duplicate() {
    complete_case("historical_revoked_duplicate").await
}
#[tokio::test]
async fn r4_historical_revoked_only() {
    complete_case("historical_revoked").await
}
#[tokio::test]
async fn r4_legacy_failed_checks() {
    complete_case("failed_checks").await
}
#[tokio::test]
async fn r4_legacy_passed_false() {
    complete_case("passed_false").await
}
#[tokio::test]
async fn r4_valid_legacy_completion() {
    complete_case("valid").await
}
#[tokio::test]
async fn r4_historical_valid() {
    complete_case("historical_valid").await
}
