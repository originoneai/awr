#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance_fixture;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use acceptance_fixture::SourceFixture;
use awr_team::delivery::VerificationOutcome;
use awr_team_pg::*;
use fixture::*;
use integration_fixture::{Fixture, INPUT, SUPERVISOR, WORKER, run, setup_integration};
use serde_json::{Value, json};

async fn projection(f: &Fixture) -> Value {
    let v = DeliveryReleaseStore::from_config(f.config.clone())
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    json!(v)
}
fn states(v: &Value) -> Value {
    json!([
        v["verified"]["status"],
        v["approved"]["status"],
        v["merged"]["status"]
    ])
}
async fn submit(f: &Fixture, key: &str, mut payload: Value) -> Value {
    payload["output_digest"] = json!(f.selection.candidate.manifest.entries[0].sha256);
    payload["delivery_candidate_digest"] = json!(f.request.candidate_digest);
    run(&f.reads,A,key,"evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"dirty_tree":false,"payload":payload})).await
}
async fn rotate(f: &Fixture) {
    assert_eq!(f.admin.execute("UPDATE awr_team.projects SET coordinator_epoch='r4-next' WHERE tenant_id=$1 AND id=$2",&[&TENANT,&PROJECT]).await.unwrap(),1);
}
#[tokio::test]
async fn r4_epoch_confirmed_and_execution_bound() {
    let f = setup_integration().await;
    f.integrate().await;
    let before = projection(&f).await;
    assert_eq!(
        states(&before),
        json!(["satisfied", "satisfied", "satisfied"])
    );
    rotate(&f).await;
    let after = projection(&f).await;
    eprintln!(
        "rotated after confirmed integration: before={} after={}",
        states(&before),
        states(&after)
    );
    assert_ne!(after["verified"]["status"], "satisfied");
    assert_ne!(after["merged"]["status"], "satisfied");
    assert_eq!(after["goal_closable"], false);
}

#[tokio::test]
async fn r4_epoch_report_without_execution() {
    let f = setup_integration().await;
    let r = submit(
        &f,
        "check-before-rotation",
        json!({"passed":true,"verified_checks":["report"]}),
    )
    .await;
    let eid = r["evidence_id"].as_str().unwrap();
    let is_unbound: bool = f
        .admin
        .query_one(
            "SELECT execution_id IS NULL FROM awr_team.evidence WHERE id=$1",
            &[&eid],
        )
        .await
        .unwrap()
        .get(0);
    assert!(is_unbound);
    f.check("failed-later", VerificationOutcome::Failed).await;
    let before = projection(&f).await;
    assert_eq!(before["verified"]["status"], "failed");
    rotate(&f).await;
    let neutral = f
        .store
        .inspect(TENANT, PROJECT, SUPERVISOR, "a")
        .await
        .unwrap();
    let current = neutral["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["current"] == true)
        .count();
    assert_eq!(current, 0);
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    let after =
        f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await.unwrap()["data"]["five_facts"].clone();
    let runs = after["verified"]["runs"].as_array().unwrap();
    eprintln!(
        "before=failed current_facts={current} old_report={eid} execution_id=NULL after={} credited_old_report={}",
        after["verified"]["status"],
        runs.iter().any(|r| r["run_id"] == eid)
    );
    assert_ne!(
        after["verified"]["status"], "satisfied",
        "epoch rotation alone resurrected the older pass"
    );
}

#[tokio::test]
async fn r4_exact_target_nested_revision() {
    let f = integration_fixture::setup_content_integration().await;
    f.check("hold", VerificationOutcome::Failed).await;
    let t = json!(f.selection.candidate.binding.target);
    assert_eq!(t["precondition"]["kind"], "exact");
    for (idx, bad) in [
        Value::Null,
        json!({"kind":"missing"}),
        json!({"kind":"exact","revision":f.selection.candidate.binding.source_revision}),
        json!({"kind":"exact","revision":{"value":t["precondition"]["revision"]["value"]}}),
    ]
    .into_iter()
    .enumerate()
    {
        submit(
            &f,
            &format!("bad-base-{idx}"),
            json!({"target":{"precondition":bad},"passed":true,"verified_checks":["report"]}),
        )
        .await;
        assert_eq!(projection(&f).await["verified"]["status"], "failed");
    }
    submit(
        &f,
        "exact-base",
        json!({"target":t,"passed":true,"verified_checks":["report"]}),
    )
    .await;
    assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
}
#[tokio::test]
async fn r4_explicit_failures_and_partial_reruns() {
    let f = setup_integration().await;
    submit(&f,"multi-failed",json!({"passed":null,"failed_checks":[" report ","report","lint"," "],"verified_checks":["report","lint"]})).await;
    let first = projection(&f).await;
    assert_eq!(first["verified"]["status"], "failed");
    assert_eq!(
        first["verified"]["failed_checks"].as_array().unwrap().len(),
        2
    );
    submit(&f, "rerun-one", json!({"passed":true,"check":"report"})).await;
    let next = projection(&f).await;
    assert_eq!(next["verified"]["status"], "failed");
    assert_eq!(next["verified"]["failed_checks"], json!(["lint"]));
    submit(&f, "rerun-two", json!({"passed":true,"check":"lint"})).await;
    assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
}
#[tokio::test]
async fn r4_old_failure_over_many_active_rows() {
    let f = setup_integration().await;
    submit(&f, "boundary", json!({"failed_checks":["report"]})).await;
    let added=f.admin.execute("INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,contract_hash,input_digest,execution_result_digest,evidence_kind,trust_basis,digest,payload_json,created_by)
      SELECT tenant_id,project_id,'r4-noise-'||i,work_id,contract_hash,input_digest,execution_result_digest,'report',trust_basis,digest,
      jsonb_build_object('passed',true,'check','noise','output_digest',execution_result_digest,'delivery_candidate_digest',payload_json->>'delivery_candidate_digest'),created_by
      FROM awr_team.evidence CROSS JOIN generate_series(1,160) i WHERE id=$1",&[&f.request.evidence_id]).await.unwrap();
    assert_eq!(added, 160);
    let v = projection(&f).await;
    eprintln!(
        "active noise rows={added} runs={} status={}",
        v["verified"]["runs"].as_array().unwrap().len(),
        v["verified"]["status"]
    );
    assert_eq!(v["verified"]["status"], "failed");
    submit(
        &f,
        "rerun-after-history",
        json!({"passed":true,"verified_checks":["report"]}),
    )
    .await;
    assert_eq!(projection(&f).await["verified"]["status"], "satisfied");
}
async fn clear_legacy_id(f: &Fixture) {
    let row=f.admin.query_one("UPDATE awr_team.review_rounds SET evidence_id=NULL WHERE id=$1 RETURNING bundle_hash=(SELECT digest FROM awr_team.evidence WHERE id=$2)",&[&f.request.review_round_id,&f.request.evidence_id]).await.unwrap();
    assert!(row.get::<_, bool>(0));
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
}
async fn revoke(f: &Fixture, eid: &str) {
    let admin = &f.admin;
    admin
        .query_one(
            "SELECT set_config('awr.tenant_id',$1,false),set_config('awr.project_id',$2,false)",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let result:String=admin.query_one("SELECT out_status FROM awr_team.revoke_evidence_row($1,$2,$3,'reviewer','Independent withdrawal')",&[&TENANT,&PROJECT,&eid]).await.unwrap().get(0);
    assert_eq!(result, "revoked");
}
#[tokio::test]
async fn r4_historical_review_selected_mixed_bundle() {
    let f = setup_integration().await;
    clear_legacy_id(&f).await;
    let e = f
        .admin
        .query_one(
            "SELECT payload_json,execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap();
    let payload: Value = e.get(0);
    let execution: String = e.get(1);
    let duplicate=run(&f.reads,A,"matching-duplicate","evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"execution_id":execution,"artifact_text":integration_fixture::CONTENT,"dirty_tree":false,"payload":payload})).await;
    assert_eq!(duplicate["digest"], f.evidence["digest"]);
    assert_ne!(duplicate["evidence_id"], f.evidence["evidence_id"]);
    assert_eq!(projection(&f).await["approved"]["status"], "satisfied");
    revoke(&f, &f.request.evidence_id).await;
    let v = projection(&f).await;
    eprintln!(
        "legacy review with selected candidate and active + revoked rows: {}",
        v["approved"]["status"]
    );
    assert_eq!(v["approved"]["status"], "invalidated");
}
#[tokio::test]
async fn r4_historical_review_candidate_replaced() {
    let f = setup_integration().await;
    clear_legacy_id(&f).await;
    let mut s = f.selection.clone();
    s.request_id = "r4-replacement".into();
    s.expected_selected_digest = Some(f.request.candidate_digest.clone());
    s.candidate.binding.candidate_version = "2".into();
    f.store
        .select_candidate(TENANT, PROJECT, A, s)
        .await
        .unwrap();
    assert_eq!(projection(&f).await["approved"]["status"], "invalidated");
}
#[tokio::test]
async fn r4_historical_review_revoked_only() {
    let f = setup_integration().await;
    clear_legacy_id(&f).await;
    revoke(&f, &f.request.evidence_id).await;
    assert_eq!(projection(&f).await["approved"]["status"], "invalidated");
}
#[tokio::test]
async fn r4_ownership_lost_after_carryover() {
    let fixture = SourceFixture::new(false).await;
    fixture.finalize("end").await;
    let lease = fixture.take("write-source", "source").await;
    let sync = fixture
        .f
        .store
        .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
        .await
        .unwrap();
    assert_eq!(sync["data"]["phase"], "confirmed");
    fixture.publish_successor(Some("c")).await;
    fixture.activate_successor(None).await;
    let f = &fixture.f;
    let carried = projection(f).await;
    assert_eq!(
        states(&carried),
        json!(["satisfied", "satisfied", "satisfied"])
    );
    let n=f.admin.execute("DELETE FROM awr_team.workstream_snapshot_ownership WHERE work_id='a' AND tenant_id=$2 AND project_id=$1 AND snapshot_id=(SELECT active_snapshot_id FROM awr_team.projects WHERE id=$1 AND tenant_id=$2)",&[&PROJECT,&TENANT]).await.unwrap();
    assert_eq!(n, 1);
    let lost = projection(f).await;
    eprintln!(
        "two activations: carried={} current ownership removed={}",
        states(&carried),
        states(&lost)
    );
    assert!(
        states(&lost)
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s != "satisfied")
    );
}
#[tokio::test]
async fn r4_changed_completed_contract() {
    let fixture = SourceFixture::new(false).await;
    fixture.finalize("finish").await;
    let lease = fixture.take("write-source", "source").await;
    fixture
        .f
        .store
        .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
        .await
        .unwrap();
    fixture.publish_successor(Some("a")).await;
    let after = projection(&fixture.f).await;
    eprintln!("changed completed contract: {}", states(&after));
    assert!(
        states(&after)
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s != "satisfied")
    );
}
#[tokio::test]
async fn r4_rollback_receipt_matrix() {
    let f = setup_integration().await;
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    f.admin.batch_execute("INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json)
      SELECT tenant_id,project_id,'completion-'||work_id,work_id,scope_id,contract_hash,repeat('c',64),repeat('e',64),repeat('f',64),'review','[]'::jsonb FROM awr_team.work_contracts WHERE work_id IN ('a','b-private')").await.unwrap();
    for (env, receipt, want) in [
        ("same", Some("completion-a"), Some("completion-a")),
        ("foreign", Some("completion-b-private"), None),
        ("none", None, None),
    ] {
        f.admin.execute("INSERT INTO awr_team.delivery_releases (tenant_id,project_id,release_id,work_id,completion_receipt_id,target_environment,release_version,artifact_digest,delivery_receipt_ref,post_release_check_status,trust_level,automatically_verified,is_current_effective,recorded_by_actor_id)
           VALUES($1,$2,$3,'a',$4,$3,'v1',repeat('a',64),'fixture://release','passed','adapter_observation',true,true,'supervisor')",&[&TENANT,&PROJECT,&env,&receipt]).await.unwrap();
        let req = RecordRollbackRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "a".into(),
            rollback_of_release_id: env.into(),
            restored_release_version: "v0".into(),
            restored_artifact_digest: "b".repeat(64),
            delivery_receipt_ref: "fixture://revert".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "supervisor".into(),
            reason: "Restore previous version".into(),
        };
        let r = store.record_rollback(&req).await.unwrap();
        eprintln!("rollback {env} -> receipt={:?}", r.completion_receipt_id);
        assert_eq!(r.completion_receipt_id.as_deref(), want);
        assert_eq!(r.target_environment, env);
        assert!(matches!(
            store.record_rollback(&req).await,
            Err(PgError::PreconditionsChanged)
        ));
        let history = store
            .list_releases(TENANT, PROJECT, "a", Some(env))
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].completion_receipt_id.as_deref(), receipt);
        assert!(!history[0].is_current_effective && history[1].is_current_effective);
        assert_eq!(history[1].completion_receipt_id.as_deref(), want);
    }
}

#[tokio::test]
async fn r4_persisted_permit_scope_shapes() {
    let f = setup_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    // Read-side historical fixtures only. No modified intent is ever dispatched.
    let inspect = || {
        f.store
            .inspect_integration(TENANT, PROJECT, WORKER, "a", id)
    };
    assert_eq!(inspect().await.unwrap()["scope_paths"], json!(["src"]));
    let original: Value = f
        .admin
        .query_one(
            "SELECT eligibility_json FROM awr_team.delivery_integration_intents
             WHERE id=$1 AND state='prepared'",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    let update = "UPDATE awr_team.delivery_integration_intents
                  SET eligibility_json=$2, eligibility_digest=$3
                  WHERE id=$1 AND state='prepared'";

    // A valid scope list still fails inspection with the previous digest.
    let mut stale = original.clone();
    stale["scope_paths"] = json!([]);
    let previous_digest = prepared["eligibility_digest"].as_str().unwrap();
    assert_eq!(
        f.admin
            .execute(update, &[&id, &stale, &previous_digest])
            .await
            .unwrap(),
        1
    );
    assert!(matches!(inspect().await, Err(PgError::SourceDivergence)));

    // Give each historical shape a matching digest so inspection reaches scope decoding.
    for (scope, expected) in [
        (
            Some(json!(["src/z", "src/api"])),
            Some(json!(["src/z", "src/api"])),
        ),
        (Some(json!([])), Some(json!([]))),
        (Some(Value::Null), Some(json!(["src"]))),
        (None, Some(json!(["src"]))),
        (Some(json!([false])), None),
    ] {
        let mut eligibility = original.clone();
        if let Some(paths) = scope {
            eligibility["scope_paths"] = paths;
        } else {
            eligibility.as_object_mut().unwrap().remove("scope_paths");
        }
        let digest = awr_team::request_hash(&eligibility).unwrap();
        assert_eq!(
            f.admin
                .execute(update, &[&id, &eligibility, &digest])
                .await
                .unwrap(),
            1
        );
        let response = inspect().await;
        if let Some(paths) = expected {
            assert_eq!(response.unwrap()["scope_paths"], paths);
        } else {
            assert!(matches!(response, Err(PgError::SourceDivergence)));
        }
    }
}

#[tokio::test]
async fn r4_many_reports_preserve_observation() {
    let f = setup_integration().await;
    // Only supported commands. Each invocation reports the same check on the same output.
    submit(&f, "prior-failure", json!({"failed_checks":["report"]})).await;
    let name = "daily_regression::configuration::synchronization::revalidates_existing_customer_settings_after_the_first_successful_import";
    let mut accepted = 0;
    for total in [64, 256, 1024] {
        while accepted < total {
            let response = submit(
                &f,
                &format!("daily-check-{accepted}"),
                json!({"passed":true,"check":name}),
            )
            .await;
            assert!(response["evidence_id"].is_string());
            accepted += 1;
        }
        let facts = projection(&f).await;
        assert_eq!(facts["verified"]["status"], "failed");
        let runs = facts["verified"]["runs"].as_array().unwrap();
        let bytes = serde_json::to_vec(&runs).unwrap().len();
        let mut available = true;
        for (op, budget) in [
            ("work.observe", None),
            ("work.observe", Some(262144)),
            ("work.snapshot", Some(262144)),
        ] {
            let mut q = query(op);
            q.work_id = Some("a".into());
            q.max_context_bytes = budget;
            let answer = f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await;
            eprintln!(
                "reports={total} runs={} runs_bytes={bytes} {op} budget={budget:?} result={:?}",
                runs.len(),
                answer
                    .as_ref()
                    .map(|v| serde_json::to_vec(v).unwrap().len())
            );
            if total == 64 || budget.is_some() {
                available &= answer.is_ok();
            }
        }
        if total == 64 || total == 1024 {
            assert!(
                available,
                "existing work history made the observation unavailable"
            );
        }
    }
}
