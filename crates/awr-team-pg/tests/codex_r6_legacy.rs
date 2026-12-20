#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use awr_team::{
    CompletionStage, WorkContract,
    delivery::{ArtifactEntry, ArtifactManifest, DeliveryCandidate},
};
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{INPUT, run, set};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
const ITEM: &str = "a";
const BYTES: &[u8] = b"Round six test deliverable";
const EXEC: &str = "r6-job";
const POLICY: &str = "trusted_execution_and_review";

async fn select(
    reads: &WorkstreamReadStore,
    store: &DeliverySyncStore,
    output: &str,
) -> SelectDeliveryCandidate {
    let p = prepare(reads, A, ITEM).await;
    let claim=run(reads,A,"r6-claim","task.claim_available",json!({"session_id":"session-a","expected_session_version":"1","expected_responsibility_version":p["data"]["responsibility"]["version"],"expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":3600})).await;
    let r = set(&prepare(reads, A, ITEM).await);
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "archive".into(),
            sha256: output.into(),
            byte_length: BYTES.len().to_string(),
            locator: "fixture://archive".into(),
        }],
    };
    let candidate:DeliveryCandidate=serde_json::from_value(json!({"manifest":manifest,"binding":{
        "tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":r.workstream_id,"work_id":ITEM,
        "candidate_id":"r6-pkg","candidate_version":"1","contract_hash":r.contract_hash,
        "manifest_digest":manifest.digest().unwrap(),"required_checks":["report"],
        "source_revision":{"resource":"fixture://bundle","format":"git_sha256","value":"a".repeat(64)},
        "target":{"resource":"fixture://bundle","reference":"main","precondition":{"kind":"missing"}}
    }})).unwrap();
    let req = SelectDeliveryCandidate {
        request_id: "r6-original".into(),
        read_set: r,
        expected_selected_digest: None,
        session_id: "session-a".into(),
        claim_id: claim["claim_id"].as_str().unwrap().into(),
        fence: claim["fence"].as_str().unwrap().into(),
        lease_version: claim["lease_version"].as_str().unwrap().into(),
        candidate,
    };
    let response = store
        .select_candidate(TENANT, PROJECT, A, req.clone())
        .await
        .unwrap();
    assert_eq!(
        response["data"]["candidate_digest"],
        req.candidate.binding.digest().unwrap()
    );
    req
}

async fn rotate(admin: &tokio_postgres::Client) {
    assert_eq!(admin.execute("UPDATE awr_team.projects SET coordinator_epoch='epoch-next' WHERE tenant_id=$1 AND id=$2",&[&TENANT,&PROJECT]).await.unwrap(),1);
}
async fn reselect(
    admin: &tokio_postgres::Client,
    reads: &WorkstreamReadStore,
    store: &DeliverySyncStore,
    mut req: SelectDeliveryCandidate,
) {
    run(reads,A,"r6-release","claim.release",json!({"session_id":"session-a","expected_session_version":"1","claim_id":req.claim_id,"expected_fence":req.fence,"expected_lease_version":req.lease_version})).await;
    rotate(admin).await;
    let version: i64 = admin
        .query_one(
            "SELECT session_version FROM awr_team.sessions WHERE id='session-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let p = prepare(reads, A, ITEM).await;
    let claim=run(reads,A,"r6-acquire","claim.acquire",json!({"session_id":"session-a","expected_session_version":version.to_string(),"expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":3600})).await;
    req.read_set = set(&prepare(reads, A, ITEM).await);
    req.claim_id = claim["claim_id"].as_str().unwrap().into();
    req.fence = claim["fence"].as_str().unwrap().into();
    req.lease_version = claim["lease_version"].as_str().unwrap().into();
    req.request_id = "r6-again".into();
    let digest = req.candidate.binding.digest().unwrap();
    req.expected_selected_digest = Some(digest.clone());
    let response = store
        .select_candidate(TENANT, PROJECT, A, req)
        .await
        .unwrap();
    assert_eq!(response["data"]["selection_version"], "2");
    assert_eq!(response["data"]["candidate_digest"], digest);
}
async fn legacy(case: &str, allow: bool) {
    let (_guard, admin, db, reads) = setup().await;
    enable_writes(&admin).await;
    admin.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES ('reader-tenant','runner-r6','system','Independent verifier','active');
    UPDATE awr_team.project_memberships SET independent_review=true,role='developer' WHERE actor_id='reviewer';
    UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a';").await.unwrap();
    let cfg = common::with_app_role(&common::test_config(), &db);
    let store = ReviewStore::from_config(cfg.clone());
    let delivery = DeliverySyncStore::from_config(cfg.clone());
    let projection = DeliveryReleaseStore::from_config(cfg);
    let output = format!("{:x}", Sha256::digest(BYTES));
    let minimal = case.starts_with("minimal");
    let selected = case.starts_with("selected");
    let mut contract: WorkContract = serde_json::from_value(
        prepare(&reads, A, ITEM).await["data"]["published_contract"].clone(),
    )
    .unwrap();
    contract.completion_policy = POLICY.into();
    contract.required_completion_stages =
        vec![CompletionStage::Verified, CompletionStage::Approved];
    let mut raw = if minimal {
        json!({"completion_policy":POLICY,"acceptance":["Reviewed"]})
    } else {
        json!(contract)
    };
    if minimal && !case.contains("absent") {
        raw["verification_requirements"] = json!(["report"]);
    }
    let hash = if minimal {
        format!("{:x}", Sha256::digest(serde_json::to_vec(&raw).unwrap()))
    } else {
        contract.hash().unwrap()
    };
    assert_eq!(admin.execute("UPDATE awr_team.work_contracts SET contract_hash=$1,contract_json=$2 WHERE work_id='a'",&[&hash,&raw]).await.unwrap(),1);
    let selection = if selected {
        Some(select(&reads, &delivery, &output).await)
    } else {
        None
    };
    admin.execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,executor_actor_id,state,effect_key,fencing_class,declared_scope_json,scope_id,result_digest,coordinator_epoch)
       VALUES($1,$2,$3,'a',1,$4,$5,'runner-r6','succeeded','r6-release','hard_fence','[]','main',$6,'epoch-a')",&[&TENANT,&PROJECT,&EXEC,&hash,&INPUT,&output]).await.unwrap();
    let mut payload = json!({"passed":true,"check":"report","output_digest":output});
    if let Some(sel) = &selection {
        payload["delivery_candidate_digest"] = json!(sel.candidate.binding.digest().unwrap());
    }
    if case == "selected-wrong-version" {
        payload["candidate_version"] = json!("2");
    }
    admin.execute("UPDATE awr_team.workstream_modes SET enabled=false WHERE tenant_id=$1 AND project_id=$2",&[&TENANT,&PROJECT]).await.unwrap();
    let ev = store
        .record_evidence(
            TENANT,
            PROJECT,
            "runner-r6",
            ITEM,
            &hash,
            None,
            &payload,
            Some(BYTES),
            Some(INPUT),
            false,
            Some(EXEC),
        )
        .await
        .unwrap();
    let event:String=admin.query_one("SELECT payload_json->>'coordinator_epoch' FROM awr_team.events WHERE event_type='evidence.recorded' AND payload_json->>'evidence_id'=$1",&[&ev.id]).await.unwrap().get(0);
    assert_eq!(event, "epoch-a");
    if case == "selected-reselected" {
        admin.execute("UPDATE awr_team.workstream_modes SET enabled=true WHERE tenant_id=$1 AND project_id=$2",&[&TENANT,&PROJECT]).await.unwrap();
        reselect(&admin, &reads, &delivery, selection.unwrap()).await;
        admin.execute("UPDATE awr_team.workstream_modes SET enabled=false WHERE tenant_id=$1 AND project_id=$2",&[&TENANT,&PROJECT]).await.unwrap();
    }
    if matches!(case, "selected-reselected" | "selected-wrong-version") {
        assert!(matches!(
            store
                .open_review(TENANT, PROJECT, "agent", ITEM, &ev.id)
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
                        e.digest, 'reviewer', 'approve', 'Verified archive against acceptance criteria',
                        'reviewer', 'team_independent', 'human_independent_review'
                 FROM awr_team.evidence e
                 WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                &[&TENANT, &PROJECT, &ev.id],
            )
            .await
            .unwrap();
    } else {
        let round = store
            .open_review(TENANT, PROJECT, "agent", ITEM, &ev.id)
            .await
            .unwrap();
        store
            .decide_review(
                TENANT,
                PROJECT,
                "reviewer",
                &round.id,
                "approve",
                "Verified archive against acceptance criteria",
            )
            .await
            .unwrap();
    }
    if case == "selected-rotated" {
        rotate(&admin).await;
    }
    if case.ends_with("late") || case.ends_with("recovery") {
        let mut red = payload.clone();
        red["passed"] = json!(false);
        let failure = store
            .record_evidence(
                TENANT,
                PROJECT,
                "runner-r6",
                ITEM,
                &hash,
                None,
                &red,
                None,
                Some(INPUT),
                false,
                Some(EXEC),
            )
            .await
            .unwrap();
        assert_ne!(ev.id, failure.id);
        if case.ends_with("recovery") {
            store
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "runner-r6",
                    ITEM,
                    &hash,
                    None,
                    &payload,
                    None,
                    Some(INPUT),
                    false,
                    Some(EXEC),
                )
                .await
                .unwrap();
        }
    }
    let p = if minimal {
        Value::Null
    } else {
        json!(
            projection
                .five_fact_projection(TENANT, PROJECT, ITEM)
                .await
                .unwrap()
        )
    };
    let result = store
        .complete(
            TENANT,
            PROJECT,
            "reviewer",
            "legacy-client",
            "r6-issue",
            ITEM,
            "main",
            &ev.id,
            None,
            true,
        )
        .await;
    let r=admin.query_one("SELECT (SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'),(SELECT count(*) FROM awr_team.work_runtime WHERE work_id='a' AND state='completed'),(SELECT count(*) FROM awr_team.completion_evidence WHERE evidence_id=$1)",&[&ev.id]).await.unwrap();
    let counts = (r.get::<_, i64>(0), r.get::<_, i64>(1), r.get::<_, i64>(2));
    eprintln!(
        "case={case} event_epoch={event} verified={} approved={} closable={} complete={:?} (receipts,completed,mappings)={counts:?}",
        p["verified"]["status"],
        p["approved"]["status"],
        p["goal_closable"],
        result.as_ref().map(|_| "accepted")
    );
    if matches!(case, "selected-rotated" | "selected-reselected") {
        assert_eq!(p["verified"]["status"], "stale");
        assert_eq!(p["goal_closable"], false);
    }
    if allow {
        assert!(result.is_ok() && counts == (1, 1, 1));
    } else {
        assert!(
            result.is_err() && counts == (0, 0, 0),
            "a receipt was persisted with invalid verification"
        );
    }
}
#[tokio::test]
async fn r6_minimal_without_requirements() {
    legacy("minimal-absent", true).await;
}
#[tokio::test]
async fn r6_minimal_with_requirements() {
    legacy("minimal", true).await;
}
#[tokio::test]
async fn r6_minimal_with_later_failure() {
    legacy("minimal-late", false).await;
}
#[tokio::test]
async fn r6_minimal_recovered() {
    legacy("minimal-recovery", true).await;
}
#[tokio::test]
async fn r6_versioned_late_failure() {
    legacy("versioned-late", false).await;
}
#[tokio::test]
async fn r6_selected_current() {
    legacy("selected-healthy", true).await;
}
#[tokio::test]
async fn r6_selected_wrong_version() {
    legacy("selected-wrong-version", false).await;
}
#[tokio::test]
async fn r6_selected_legacy_late_failure() {
    legacy("selected-late", false).await;
}
#[tokio::test]
async fn r6_selected_legacy_after_rotation() {
    legacy("selected-rotated", false).await;
}
#[tokio::test]
async fn r6_selected_legacy_after_reselection() {
    legacy("selected-reselected", false).await;
}
// Characterize the deliberately retained legacy contract fallback, where the
// unversioned JSON document declares no verification requirements.
#[tokio::test]
async fn r6_minimal_absent_compatibility_later_report() {
    legacy("minimal-absent-late", true).await;
}
