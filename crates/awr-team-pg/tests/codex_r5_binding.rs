#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
use awr_team::{
    CompletionStage, WorkContract,
    delivery::{ArtifactEntry, ArtifactManifest, DeliveryCandidate},
};
use awr_team_pg::*;
use fixture::*;
use serde_json::json;
use sha2::{Digest, Sha256};

// The work has a selected candidate but no repository connector, so this comparison isolates
// the receipt's evidence binding from a repository-integration prerequisite.
async fn legacy_binding(wrong_base: bool) {
    let (_lock, admin, db, reads) = setup().await;
    enable_writes(&admin).await;
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_manage=TRUE WHERE client_id='cli-a';
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES ('reader-tenant','runner','system','Verification runner','active');
        UPDATE awr_team.project_memberships SET role='developer',independent_review=true WHERE actor_id='reviewer'").await.unwrap();
    let mut contract: WorkContract =
        serde_json::from_value(prepare(&reads, A, "a").await["data"]["published_contract"].clone())
            .unwrap();
    contract.completion_policy = "trusted_execution_and_review".to_string();
    contract.required_completion_stages =
        vec![CompletionStage::Verified, CompletionStage::Approved];
    let h = contract.hash().unwrap();
    assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'", &[&json!(contract),&h]).await.unwrap(),1);
    let p = prepare(&reads, A, "a").await;
    let claim=reads.commands().execute(TENANT,PROJECT,A,command(&p,"claim-pkg","task.claim_available",json!({
       "session_id":"session-a","expected_session_version":"1","expected_responsibility_version":p["data"]["responsibility"]["version"],
       "expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":3600
    }))).await.unwrap()["receipt"]["data"].clone();
    let p = prepare(&reads, A, "a").await;
    let read_set:DeliveryReadSet=serde_json::from_value(json!({"work_id":"a","workstream_id":p["workstream_id"],
        "coordinator_epoch":p["coordinator_epoch"],"source_snapshot_id":p["source_snapshot_id"],
        "authority_version":p["authority_version"],"ownership_version":p["data"]["ownership_version"],
        "contract_hash":p["data"]["contract_hash"]})).unwrap();
    assert_eq!(read_set.contract_hash, h);
    let bytes = b"Release under review";
    let output = format!("{:x}", Sha256::digest(bytes));
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "package".into(),
            sha256: output.clone(),
            byte_length: bytes.len().to_string(),
            locator: "fixture://package".into(),
        }],
    };
    let rev = |value: &str| json!({"resource":"fixture://packages","format":"git_sha256","value":value.repeat(64)});
    let target = json!({"resource":"fixture://packages","reference":"main","precondition":{"kind":"exact","revision":rev("b")}});
    let candidate:DeliveryCandidate=serde_json::from_value(json!({"binding":{
        "tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":read_set.workstream_id,
        "work_id":"a","candidate_id":"release","candidate_version":"1","contract_hash":h,
        "manifest_digest":manifest.digest().unwrap(),"source_revision":rev("a"),"required_checks":["report"],"target":target
    },"manifest":manifest})).unwrap();
    let digest = candidate.binding.digest().unwrap();
    let cfg = common::with_app_role(&common::test_config(), &db);
    let selected = DeliverySyncStore::from_config(cfg.clone())
        .select_candidate(
            TENANT,
            PROJECT,
            A,
            SelectDeliveryCandidate {
                request_id: "select-release".into(),
                read_set,
                expected_selected_digest: None,
                session_id: "session-a".into(),
                claim_id: claim["claim_id"].as_str().unwrap().into(),
                fence: claim["fence"].as_str().unwrap().into(),
                lease_version: claim["lease_version"].as_str().unwrap().into(),
                candidate,
            },
        )
        .await
        .unwrap();
    assert_eq!(selected["data"]["candidate_digest"], digest);
    let input = "1".repeat(64);
    admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,effect_key,fencing_class,declared_scope_json,scope_id,result_digest,coordinator_epoch)
          VALUES($1,$2,'release-job','a',1,$3,$4,'runner','succeeded','release-job','hard_fence','[]','main',$5,'epoch-a')",&[&TENANT,&PROJECT,&h,&input,&output]).await.unwrap();
    let store = ReviewStore::from_config(cfg.clone());
    // Disable workstream mode to exercise the legacy ReviewStore path with a real
    // selected candidate and no repository connector.
    admin
        .execute(
            "UPDATE awr_team.workstream_modes SET enabled=FALSE WHERE tenant_id=$1 AND project_id=$2",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let mut payload = json!({"delivery_candidate_digest":digest,"output_digest":output,"target":target,"passed":true,"check":"report"});
    if wrong_base {
        payload["target"]["precondition"] = json!({"kind":"missing"});
    }
    let ev = store
        .record_evidence(
            TENANT,
            PROJECT,
            "runner",
            "a",
            &h,
            None,
            &payload,
            Some(bytes),
            Some(&input),
            false,
            Some("release-job"),
        )
        .await
        .unwrap();
    if wrong_base {
        assert!(matches!(
            store
                .open_review(TENANT, PROJECT, "agent", "a", &ev.id)
                .await,
            Err(PgError::EvidenceInvalid)
        ));
        admin
            .execute(
                "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                 SELECT tenant_id, $2, id, COALESCE(NULLIF(trim(display_name),''), id), 'active'
                 FROM awr_team.actors WHERE tenant_id=$1 AND id='reviewer'
                 ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        admin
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
                &[&TENANT, &PROJECT, &ev.id],
            )
            .await
            .unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.review_decisions(
                     tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                     reviewer_actor_id, decision, reason, reviewer_person_id,
                     independence_kind, approval_basis)
                 SELECT e.tenant_id, e.project_id, 'hist-dec-' || e.id, 'hist-' || e.id, e.work_id,
                        e.digest, 'reviewer', 'approve', 'Reviewed release package', 'reviewer',
                        'team_independent', 'human_independent_review'
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &ev.id],
            )
            .await
            .unwrap();
    } else {
        let round = store
            .open_review(TENANT, PROJECT, "agent", "a", &ev.id)
            .await
            .unwrap();
        store
            .decide_review(
                TENANT,
                PROJECT,
                "reviewer",
                &round.id,
                "approve",
                "Reviewed release package",
            )
            .await
            .unwrap();
    }
    let facts = DeliveryReleaseStore::from_config(cfg)
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    let result = store
        .complete(
            TENANT,
            PROJECT,
            "reviewer",
            "review-app",
            "finish-release",
            "a",
            "main",
            &ev.id,
            None,
            true,
        )
        .await;
    let r=admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.completion_evidence WHERE evidence_id=$1)", &[&ev.id]).await.unwrap();
    let counts = (r.get::<_, i64>(0), r.get::<_, i64>(1), r.get::<_, i64>(2));
    eprintln!(
        "exact target, declared={} verified={:?} approved={:?} goal_closable={} complete={:?} (receipts,completed,mappings)={counts:?}",
        payload["target"]["precondition"]["kind"],
        facts.verified.status,
        facts.approved.status,
        facts.goal_closable,
        result.as_ref().map(|_| "accepted")
    );
    if wrong_base {
        assert_eq!(json!(facts.approved.status), "invalidated");
        assert!(!facts.goal_closable);
        assert!(
            result.is_err() && counts == (0, 0, 0),
            "wrong target still produced a completed delivery"
        );
    } else {
        assert_eq!(json!(facts.approved.status), "satisfied");
        assert!(facts.goal_closable && result.is_ok() && counts == (1, 1, 1));
    }
}
#[tokio::test]
async fn r5_legacy_selected_wrong_base() {
    legacy_binding(true).await;
}
#[tokio::test]
async fn r5_legacy_selected_matching_base() {
    legacy_binding(false).await;
}
