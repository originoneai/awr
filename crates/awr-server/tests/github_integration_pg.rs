#![cfg(feature = "pg-tests")]
//! Actual Git effects/PG authority; provider API metadata is synthetic.
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod access;
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "fixtures/local_git.rs"]
mod git;
#[path = "fixtures/github.rs"]
mod github;
#[path = "../../awr-team-pg/tests/fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/github_receive.rs"]
mod receive;

use access::*;
use awr_server::delivery_adapter::{github_integration::GitHubAttemptOutcome, *};
use awr_team::delivery::*;
use awr_team_pg::*;
use integration_fixture::WORKER;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

async fn setup_github() -> (
    receive::Fixture,
    integration_fixture::Fixture,
    GitHubIntegrator,
) {
    let repo = receive::Fixture::new();
    let f = integration_fixture::setup_integration_with_candidate(Some(repo.candidate())).await;
    configure_github(repo, f).await
}

async fn configure_github(
    repo: receive::Fixture,
    mut f: integration_fixture::Fixture,
) -> (
    receive::Fixture,
    integration_fixture::Fixture,
    GitHubIntegrator,
) {
    // Identity infrastructure maps the existing worker through the public
    // authenticated domain command. No approval or check is fabricated here.
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                request_id: "github-mapping".into(),
                read_set: f.set.clone(),
                expected_connector_version: "1".into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "git".into(),
                    provider: "github".into(),
                    resource: repo.config.repository.resource.clone(),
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
    GitHubAdapter::from_transport(repo.config.repository.clone(), repo.api.clone())
        .unwrap()
        .reconcile(
            &f.store,
            WORKER,
            GitHubPollRequest {
                request_id: "github-current-checks".into(),
                read_set: f.set.clone(),
                connector_version: "2".into(),
            },
        )
        .await
        .unwrap();
    let integrator = repo.integrator();
    (repo, f, integrator)
}

async fn source_review(
    simulated: bool,
) -> (
    receive::Fixture,
    integration_fixture::Fixture,
    GitHubIntegrator,
) {
    let repo = receive::Fixture::new();
    repo.repo.bare(&["config", "core.logAllRefUpdates", "true"]);
    let root = repo.repo.source_contract();
    let path = root.join("ledger.yaml");
    let original = std::fs::read_to_string(&path).unwrap();
    assert!(original.contains("local_git.manifest"));
    let mut source = original.replace("local_git.manifest", "github.manifest");
    if simulated {
        assert!(source.contains(integration_fixture::POLICY));
        source = source.replace(
            integration_fixture::POLICY,
            awr_team::ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY,
        );
    }
    std::fs::write(path, source).unwrap();
    let checks = vec!["github.manifest".into()];
    let f = if simulated {
        integration_fixture::setup_source_simulated_member_integration(
            repo.candidate(),
            &root,
            &checks,
        )
        .await
    } else {
        integration_fixture::setup_source_integration_with_checks(repo.candidate(), &root, &checks)
            .await
    };
    let (repo, mut f, integrator) = configure_github(repo, f).await;
    f.approve_source_review().await;
    (repo, f, integrator)
}

#[tokio::test]
async fn actual_source_member_review_and_rewritten_history_confirm_only_the_original_effect() {
    for simulated in [false, true] {
        let (repo, f, integrator) = source_review(simulated).await;
        let before = f.store.inspect(TENANT, PROJECT, WORKER, "a").await.unwrap();
        let verifications: Vec<_> = before["facts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["observation"]["kind"] == "verification")
            .cloned()
            .collect();
        let reviews: Value = f
            .admin
            .query_one(
                "SELECT jsonb_agg(to_jsonb(d) ORDER BY id) FROM awr_team.review_decisions d",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            reviews[0]["approval_basis"],
            if simulated {
                "simulated_member_independent_review"
            } else {
                "agent_review"
            }
        );
        let (id, lease) = ready(&f).await;
        integrator
            .execute(
                &f.store,
                WORKER,
                f.dispatch_request("before-rewrite", &id, &lease),
            )
            .await
            .unwrap();
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
        let rewritten = repo.repo.rewrite_main(Some(&repo.repo.base));
        let effects = repo
            .repo
            .bare(&["reflog", "show", "--format=%H", "refs/heads/main"]);
        let recovered = repo
            .integrator()
            .reconcile_original_current(&f.store, WORKER, &id)
            .await
            .unwrap();
        assert_eq!(recovered["integration"]["data"]["state"], "confirmed");
        assert_eq!(
            recovered["integration"]["data"]["content_proof"]["basis"],
            "matching_complete_snapshots"
        );
        assert_eq!(f.guards().await, 0);
        let view = f
            .store
            .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
            .await
            .unwrap();
        let confirmation = &view["confirmation"];
        assert_eq!(
            confirmation["receipt"]["fact_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            confirmation["content_proof_facts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let observed: DeliveryEnvelope =
            serde_json::from_value(confirmation["envelope"].clone()).unwrap();
        let proven: DeliveryEnvelope =
            serde_json::from_value(confirmation["content_proof_facts"][0]["envelope"].clone())
                .unwrap();
        let (
            DeliveryRecord::IntegrationObservation(observed),
            DeliveryRecord::IntegrationContentProof(proven),
        ) = (observed.record, proven.record)
        else {
            panic!("wrong original fact kinds")
        };
        assert!(proven.proves_observation(&observed).unwrap());
        assert_eq!(proven.request_id.as_ref().unwrap().as_str(), id);
        assert_eq!(proven.result_revision.as_ref().unwrap().value, rewritten);
        let after = f.store.inspect(TENANT, PROJECT, WORKER, "a").await.unwrap();
        let current_verifications: Vec<_> = after["facts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["observation"]["kind"] == "verification")
            .cloned()
            .collect();
        assert_eq!(verifications, current_verifications);
        let current_reviews: Value = f
            .admin
            .query_one(
                "SELECT jsonb_agg(to_jsonb(d) ORDER BY id) FROM awr_team.review_decisions d",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(reviews, current_reviews);
        assert_eq!(
            repo.integrator()
                .reconcile_original_current(&f.store, WORKER, &id)
                .await
                .unwrap()["terminal"],
            true
        );
        let replay = repo
            .integrator()
            .execute(
                &f.store,
                WORKER,
                f.dispatch_request("query-original-again", &id, &lease),
            )
            .await
            .unwrap();
        assert_eq!(replay.report.integration_id, id);
        assert_eq!(replay.report.outcome, IntegrationOutcome::Applied);
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
        assert_eq!(
            repo.repo
                .bare(&["reflog", "show", "--format=%H", "refs/heads/main"]),
            effects
        );
        no_completion(&f).await;
    }
}

#[tokio::test]
async fn nonmanifest_changes_retain_unknown_guard_until_complete_content_recovers() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("partial-effect", &id, &lease),
        )
        .await
        .unwrap();
    repo.repo
        .commit("outside.txt", b"Changed outside the selected manifest\n");
    repo.repo.push_main();
    let result = repo
        .integrator()
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(result["integration"]["data"]["state"], "unknown");
    assert_eq!(f.guards().await, 1);
    let stable = repo
        .integrator()
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(stable["unchanged"], true);
    repo.repo.rewrite_main(Some(&repo.repo.base));
    let result = repo
        .integrator()
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(result["integration"]["data"]["state"], "confirmed");
    assert_eq!(f.guards().await, 0);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

#[tokio::test]
async fn legacy_original_report_stays_immutable_until_a_fresh_rewrite_observation() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    let first = integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("legacy-effect", &id, &lease),
        )
        .await
        .unwrap();
    let (hash, bytes) = repo.legacy_integration_report(&first.report_artifact);
    let cached = repo
        .integrator()
        .query(&f.store, WORKER, &id, &first.report.inspection_id)
        .await
        .unwrap();
    assert_eq!(cached.records.len(), 1);
    assert!(cached.report.content_witness.is_none());
    assert!(
        cached
            .report
            .observation
            .as_ref()
            .unwrap()
            .content_witness
            .is_none()
    );
    assert_eq!(repo.integrator().report_bytes(&hash).unwrap(), bytes);
    repo.repo.rewrite_main(Some(&repo.repo.base));
    let fresh = repo
        .integrator()
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(fresh["integration"]["data"]["state"], "confirmed");
    assert_eq!(
        fresh["integration"]["data"]["content_proof"]["basis"],
        "matching_complete_snapshots"
    );
    assert_eq!(repo.integrator().report_bytes(&hash).unwrap(), bytes);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

async fn ready(f: &integration_fixture::Fixture) -> (String, String) {
    let value = f.prepared().await;
    let id = value["integration_id"].as_str().unwrap().to_owned();
    let value = f.leased(&id).await;
    (id, value["lease_id"].as_str().unwrap().into())
}
fn poll(f: &integration_fixture::Fixture, id: &str, key: &str) -> GitHubIntegrationPollRequest {
    GitHubIntegrationPollRequest {
        request_id: key.into(),
        integration_id: id.into(),
        read_set: f.set.clone(),
        connector_version: "2".into(),
    }
}
async fn no_completion(f: &integration_fixture::Fixture) {
    let count: i64 = f
        .admin
        .query_one("SELECT count(*) FROM awr_team.completion_receipts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
}

async fn delivery_audit(f: &integration_fixture::Fixture) -> Value {
    f.admin
        .query_one(
            "SELECT jsonb_build_object(
        'inspections',(SELECT count(*) FROM awr_team.delivery_inspections),
        'inbox',(SELECT count(*) FROM awr_team.delivery_inbox),
        'facts',(SELECT count(*) FROM awr_team.delivery_facts),
        'notifications',(SELECT count(*) FROM awr_team.delivery_notifications),
        'reviews',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.review_rounds r),
        'decisions',(SELECT jsonb_agg(to_jsonb(d) ORDER BY id) FROM awr_team.review_decisions d))",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn stable_current_queries_preserve_approved_integration_eligibility() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    let audit = delivery_audit(&f).await;
    let facts = f.store.inspect(TENANT, PROJECT, WORKER, "a").await.unwrap()["facts"].clone();
    for _ in 0..2 {
        let adapter =
            GitHubAdapter::from_transport(repo.config.repository.clone(), repo.api.clone())
                .unwrap();
        let result = adapter.reconcile_current(&f.store, WORKER).await.unwrap();
        assert_eq!(result["unchanged"], true);
        assert_eq!(delivery_audit(&f).await, audit);
        assert_eq!(
            f.store.inspect(TENANT, PROJECT, WORKER, "a").await.unwrap()["facts"],
            facts
        );
    }
    let result = integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("stable-approved", &id, &lease),
        )
        .await
        .unwrap();
    assert_eq!(result.report.outcome, IntegrationOutcome::Applied);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

#[tokio::test]
async fn a_new_passing_check_run_refuses_stale_approved_integration() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    let run = json!({"id":2,"head_sha":repo.repo.source,"name":"CI","app":{"id":9},"status":"completed","conclusion":"success"});
    repo.api.overrides.set(
        &format!(
            "/commits/{}/check-runs?filter=latest&per_page=100&page=1",
            repo.repo.source
        ),
        json!({"total_count":1,"check_runs":[run.clone()]}),
    );
    repo.api.overrides.set("/check-runs/2", run);
    let adapter =
        GitHubAdapter::from_transport(repo.config.repository.clone(), repo.api.clone()).unwrap();
    let result = adapter.reconcile_current(&f.store, WORKER).await.unwrap();
    assert_eq!(
        result["changed_slots"],
        json!([format!(
            "verification:{}",
            repo.config.repository.checks[0].check
        )])
    );
    assert!(
        integrator
            .execute(
                &f.store,
                WORKER,
                f.dispatch_request("changed-check", &id, &lease)
            )
            .await
            .is_err()
    );
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    no_completion(&f).await;
}

#[tokio::test]
async fn stable_unknown_original_queries_preserve_proof_and_never_repost() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    drop(f.dispatched(&id, &lease).await);
    integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("missing-permit", &id, &lease),
        )
        .await
        .unwrap();
    let first = integrator
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(first["integration"]["data"]["state"], "unknown");
    let original = f
        .store
        .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
        .await
        .unwrap();
    let audit = delivery_audit(&f).await;
    for _ in 0..3 {
        let calls = repo.api.calls.lock().unwrap().len();
        let store = DeliverySyncStore::from_config(f.config.clone());
        let result = repo
            .integrator()
            .reconcile_original_current(&store, WORKER, &id)
            .await
            .unwrap();
        assert_eq!(result["unchanged"], true);
        assert_eq!(result["terminal"], false);
        assert_eq!(
            result["integration"]["confirmation"],
            original["confirmation"]
        );
        assert!(repo.api.calls.lock().unwrap().len() > calls);
        assert_eq!(delivery_audit(&f).await, audit);
    }
    assert_eq!(f.guards().await, 1);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    no_completion(&f).await;
}

#[tokio::test]
async fn concurrent_original_queries_converge_without_duplicate_confirmation() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    drop(f.dispatched(&id, &lease).await);
    integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("missing-permit", &id, &lease),
        )
        .await
        .unwrap();
    let before = delivery_audit(&f).await;
    let (a, b) = tokio::join!(
        integrator.reconcile_original_current(&f.store, WORKER, &id),
        integrator.reconcile_original_current(&f.store, WORKER, &id)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    if a["unchanged"] == false && b["unchanged"] == false {
        assert_eq!(a["observation"]["receipt"], b["observation"]["receipt"]);
        assert_eq!(a["integration"]["receipt"], b["integration"]["receipt"]);
    }
    let after = delivery_audit(&f).await;
    for field in ["inspections", "inbox", "facts"] {
        assert_eq!(
            after[field].as_i64().unwrap(),
            before[field].as_i64().unwrap() + if field == "facts" { 2 } else { 1 }
        );
    }
    assert_eq!(after["reviews"], before["reviews"]);
    assert_eq!(after["decisions"], before["decisions"]);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    no_completion(&f).await;
}

#[tokio::test]
async fn superseded_original_for_the_current_candidate_requires_fresh_observation() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    integrator
        .execute(&f.store, WORKER, f.dispatch_request("send", &id, &lease))
        .await
        .unwrap();

    // Pause the same scheduled call at its two committed reservation boundaries.
    // The API delay leaves the observer time to see each reservation before ingest.
    repo.api.overrides.set(
        "",
        json!({"id":7,"full_name":"acme/demo","archived":false,"permissions":{"push":true}}),
    );
    repo.api.overrides.0.lock().unwrap().delay_ms = 30;
    let before = delivery_audit(&f).await;
    async fn reservation(f: &integration_fixture::Fixture, pattern: &str) -> (String, Value) {
        let query = "SELECT request_id,result_json->'data' FROM awr_team.delivery_sync_requests
                     WHERE result_json->>'op'='delivery.integration.inspection.reserve'
                       AND request_id LIKE $1";
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(row) = f.admin.query_opt(query, &[&pattern]).await.unwrap() {
                    return (row.get(0), row.get(1));
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }
    let scheduled = integrator.reconcile_original_current(&f.store, WORKER, &id);
    tokio::pin!(scheduled);
    let (request_id, original) = tokio::select! {
        ticket = reservation(&f, "original:%:reserve") => ticket,
        _ = &mut scheduled => panic!("missing initial observation reservation"),
    };
    let ticket = ReserveDeliveryInspection {
        request_id,
        read_set: f.set.clone(),
        connector_id: f.request.connector_id.clone(),
        connector_version: f.request.connector_version.clone(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 120,
    };
    f.store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                request_id: "observe-current".into(),
                ..ticket.clone()
            },
        )
        .await
        .unwrap();
    let (_, renewed) = tokio::select! {
        ticket = reservation(&f, "renew:%:reserve") => ticket,
        _ = &mut scheduled => panic!("superseded observation was not renewed"),
    };
    let pending = f
        .store
        .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
        .await
        .unwrap();
    assert_eq!(pending["state"], "dispatched");
    assert!(pending["confirmation_fact_id"].is_null());
    assert_eq!(f.guards().await, 1);
    let replay = f
        .store
        .reserve_integration_inspection(TENANT, PROJECT, WORKER, &id, ticket)
        .await
        .unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["data"], original);
    assert_eq!(replay["inspection_lease"]["live"], false);

    let fresh = scheduled.await.unwrap();
    assert_eq!(fresh["integration"]["data"]["state"], "confirmed");
    assert_eq!(fresh["integration"]["data"]["current"], true);
    let receipt = &fresh["observation"]["data"]["observation_receipt"];
    assert_eq!(receipt["state"], "applied");
    assert_eq!(receipt["inspection_id"], renewed["inspection_id"]);
    assert_ne!(receipt["inspection_id"], original["inspection_id"]);
    let after = delivery_audit(&f).await;
    assert_eq!(
        after["inspections"],
        before["inspections"].as_i64().unwrap() + 3
    );
    assert_eq!(after["inbox"], before["inbox"].as_i64().unwrap() + 2);
    assert_eq!(f.guards().await, 0);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    assert_eq!(
        repo.repo.bare(&["rev-parse", "refs/heads/main"]),
        repo.repo.source
    );
    no_completion(&f).await;
}

#[tokio::test]
async fn original_confirmation_keeps_guard_until_wait_and_evidence_errors_clear() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    integrator
        .execute(&f.store, WORKER, f.dispatch_request("send", &id, &lease))
        .await
        .unwrap();
    f.admin.execute(
        "INSERT INTO awr_team.wait_items(tenant_id,project_id,id,session_id,work_id,question,state)
         VALUES($1,$2,'pending-review',$3,$4,'Confirm deployment window','open')",
        &[&TENANT, &PROJECT, &f.selection.session_id, &f.set.work_id],
    ).await.unwrap();

    assert!(
        integrator
            .reconcile_original_current(&f.store, WORKER, &id)
            .await
            .is_err()
    );
    let fact: String = f
        .admin
        .query_one(
            "SELECT receipt_json#>>'{fact_ids,0}' FROM awr_team.delivery_inbox
         WHERE event_id LIKE 'original:%:observation' AND state='applied'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let confirm = || {
        f.store.confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("check-observation", &id, &fact),
        )
    };
    assert!(matches!(confirm().await, Err(PgError::WaitOpen)));
    assert_eq!(f.guards().await, 1);
    f.admin.batch_execute(
        "UPDATE awr_team.wait_items SET state='replied',reply='Window confirmed' WHERE id='pending-review'",
    ).await.unwrap();

    // Fail closed on a damaged evidence binding, then recover the same observation.
    let evidence = &f.request.evidence_id;
    let digest: String = f
        .admin
        .query_one(
            "SELECT digest FROM awr_team.evidence WHERE id=$1",
            &[evidence],
        )
        .await
        .unwrap()
        .get(0);
    f.admin
        .execute(
            "UPDATE awr_team.evidence SET digest=repeat('f',64) WHERE id=$1",
            &[evidence],
        )
        .await
        .unwrap();
    assert!(matches!(confirm().await, Err(PgError::EvidenceInvalid)));
    assert_eq!(f.guards().await, 1);
    f.admin
        .execute(
            "UPDATE awr_team.evidence SET digest=$2 WHERE id=$1",
            &[evidence, &digest],
        )
        .await
        .unwrap();
    let result = integrator
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(result["integration"]["data"]["state"], "confirmed");
    assert_eq!(result["integration"]["data"]["current"], true);
    assert_eq!(result["integration"]["data"]["fact_id"], fact);
    assert_eq!(f.guards().await, 0);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

#[tokio::test]
async fn failed_original_admission_recovers_only_expired_observation_and_never_reposts() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    drop(f.dispatched(&id, &lease).await);
    integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("missing-permit", &id, &lease),
        )
        .await
        .unwrap();
    let baseline = delivery_audit(&f).await;
    repo.api.overrides.set(
        "",
        json!({"id":7,"full_name":"acme/demo","archived":false,"permissions":{"push":true}}),
    );
    repo.api.overrides.0.lock().unwrap().delay_ms = 30;
    let revoke = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while delivery_audit(&f).await["inspections"] == baseline["inspections"] {
                tokio::task::yield_now().await;
            }
            f.admin.batch_execute("UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-worker'").await.unwrap();
        }).await.unwrap();
    };
    let (result, ()) = tokio::join!(
        integrator.reconcile_original_current(&f.store, WORKER, &id),
        revoke
    );
    assert_eq!(result.unwrap_err(), GitHubError::AuthorizationUnavailable);
    let failed = delivery_audit(&f).await;
    assert_eq!(failed["inbox"], baseline["inbox"]);
    assert_eq!(failed["facts"], baseline["facts"]);
    f.admin
        .batch_execute(
            "UPDATE awr_team.credentials SET revoked_at=NULL WHERE id='integration-worker';
        UPDATE awr_team.delivery_inspections SET expires_at=clock_timestamp()-interval '1 second'",
        )
        .await
        .unwrap();
    repo.api.overrides.0.lock().unwrap().delay_ms = 0;
    let result = repo
        .integrator()
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(result["integration"]["data"]["state"], "unknown");
    let after = delivery_audit(&f).await;
    assert_eq!(
        after["inspections"].as_i64().unwrap(),
        baseline["inspections"].as_i64().unwrap() + 2
    );
    assert_eq!(
        after["facts"].as_i64().unwrap(),
        baseline["facts"].as_i64().unwrap() + 2
    );
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    no_completion(&f).await;
}

#[tokio::test]
async fn scheduled_original_recovers_exact_effect_despite_later_candidate_pr_and_check() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("original-effect", &id, &lease),
        )
        .await
        .unwrap();
    repo.repo
        .commit("src/api/result.json", b"temporary downstream drift");
    repo.repo.push_main();
    let unknown = integrator
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(unknown["integration"]["data"]["state"], "unknown");
    let stable = integrator
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(stable["unchanged"], true);

    let mut selection = f.selection.clone();
    selection.request_id = "later-selection".into();
    selection.expected_selected_digest = Some(f.request.candidate_digest.clone());
    selection.candidate.binding.candidate_version = "2".into();
    f.store
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    repo.repo
        .bare(&["update-ref", "refs/heads/main", &repo.repo.source]);
    repo.api
        .overrides
        .set("/pulls/11", json!({"head":{"sha":"e".repeat(40)}}));
    repo.api.overrides.raw(
        &format!(
            "/commits/{}/check-runs?filter=latest&per_page=100&page=1",
            repo.repo.source
        ),
        500,
        b"synthetic unavailable later checks".to_vec(),
    );
    let calls = repo.api.calls.lock().unwrap().len();
    let result = repo
        .integrator()
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(result["integration"]["data"]["state"], "confirmed");
    assert_eq!(result["integration"]["data"]["current"], false);
    assert!(
        repo.api.calls.lock().unwrap()[calls..]
            .iter()
            .all(|s| !s.contains("pulls") && !s.contains("check-runs"))
    );
    let view = f
        .store
        .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
        .await
        .unwrap();
    assert_eq!(view["candidate"]["binding"]["candidate_version"], "1");
    assert_eq!(result["source_synchronized"], false);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

#[tokio::test]
async fn historical_terminal_stays_bound_while_current_query_reports_target_drift() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("terminal-effect", &id, &lease),
        )
        .await
        .unwrap();
    integrator
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    let terminal = f
        .store
        .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
        .await
        .unwrap();
    let audit = delivery_audit(&f).await;
    repo.repo
        .commit("src/api/result.json", b"later target bytes");
    repo.repo.push_main();
    let result = repo
        .integrator()
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(result["unchanged"], true);
    assert_eq!(result["terminal"], true);
    assert_eq!(
        result["integration"]["confirmation"],
        terminal["confirmation"]
    );
    assert_eq!(delivery_audit(&f).await, audit);
    let adapter =
        GitHubAdapter::from_transport(repo.config.repository.clone(), repo.api.clone()).unwrap();
    let current = adapter.reconcile_current(&f.store, WORKER).await.unwrap();
    assert_eq!(current["unchanged"], false);
    let view = f.store.inspect(TENANT, PROJECT, WORKER, "a").await.unwrap();
    let target = view["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| {
            v["observation"]["kind"] == "integration_observation"
                && v["observation"]["external_reference"] == "github-target:7:main"
        })
        .unwrap();
    assert_eq!(target["observation"]["outcome"], "unknown");
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

#[tokio::test]
async fn scheduled_original_rejects_corrupt_proof_without_overwriting_or_redispatch() {
    for damage in ["report", "index", "envelope", "content-envelope"] {
        let (repo, f, integrator) = setup_github().await;
        let (id, lease) = ready(&f).await;
        drop(f.dispatched(&id, &lease).await);
        integrator
            .execute(
                &f.store,
                WORKER,
                f.dispatch_request("missing-permit", &id, &lease),
            )
            .await
            .unwrap();
        integrator
            .reconcile_original_current(&f.store, WORKER, &id)
            .await
            .unwrap();
        let view = f
            .store
            .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
            .await
            .unwrap();
        let proof = &view["confirmation"];
        let hash = proof["envelope"]["record"]["data"]["provenance"]["reference"]
            .as_str()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap();
        let report = repo
            .config
            .repository
            .report_directory
            .join(format!("github-integration-report-{hash}.json"));
        let inspection = proof["inspection_id"].as_str().unwrap();
        let key = github::hash(
            &serde_json::to_vec(&(id.as_str(), inspection, &repo.config.repository.adapter_id))
                .unwrap(),
        );
        let index = repo
            .config
            .repository
            .report_directory
            .join(format!("github-integration-inspection-{key}.json"));
        match damage {
            "report" => {
                std::fs::write(&report, b"synthetic corrupted original proof").unwrap();
            }
            "index" => {
                std::fs::remove_file(&index).unwrap();
            }
            "envelope" => {
                f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,
                '{record,data,external_reference}','\"inconsistent-original-reference\"') WHERE id=$1",
                &[&proof["fact_id"].as_str().unwrap()]).await.unwrap();
            }
            "content-envelope" => {
                f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,
                '{record,data,observation_reference}','\"inconsistent-content-reference\"') WHERE id=$1",
                &[&proof["content_proof_facts"][0]["fact_id"].as_str().unwrap()]).await.unwrap();
            }
            _ => unreachable!(),
        }
        let calls = repo.api.calls.lock().unwrap().len();
        let audit = delivery_audit(&f).await;
        let result = repo
            .integrator()
            .reconcile_original_current(&f.store, WORKER, &id)
            .await;
        if matches!(damage, "envelope" | "content-envelope") {
            // The stored reference determines the fact slot. A mismatched slot
            // invalidates the original observation before any provider query.
            assert_eq!(
                result.unwrap_err(),
                GitHubError::PreconditionsChanged,
                "{damage}"
            );
            assert!(
                matches!(
                    f.store
                        .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
                        .await,
                    Err(PgError::SourceDivergence)
                ),
                "{damage}"
            );
            let stored = f
                .admin
                .query_one(
                    "SELECT confirmation_fact_id, state, confirmation_current
                     FROM awr_team.delivery_integration_intents
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&TENANT, &PROJECT, &id],
                )
                .await
                .unwrap();
            assert_eq!(view["confirmation_fact_id"], stored.get::<_, String>(0));
            assert_eq!(view["state"], stored.get::<_, String>(1));
            assert_eq!(view["confirmation_current"], stored.get::<_, bool>(2));
            assert_eq!(delivery_audit(&f).await, audit);
            assert_eq!(repo.api.calls.lock().unwrap().len(), calls);
        } else {
            let result = result.unwrap_or_else(|error| panic!("{damage}: {error:?}"));
            assert_eq!(
                result["unchanged"], false,
                "corrupt proof accepted: {damage}"
            );
            assert!(repo.api.calls.lock().unwrap().len() > calls);
            let refreshed = f
                .store
                .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
                .await
                .unwrap();
            assert_ne!(
                refreshed["confirmation_fact_id"],
                view["confirmation_fact_id"]
            );
            if damage == "report" {
                assert_eq!(
                    std::fs::read(report).unwrap(),
                    b"synthetic corrupted original proof"
                );
            } else {
                assert!(!index.exists());
            }
        }
        assert_eq!(f.guards().await, 1);
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
        no_completion(&f).await;
    }
}

#[tokio::test]
async fn scheduled_original_cannot_reuse_revoked_or_disabled_mapping() {
    for change in ["revoked", "disabled", "wrong-resource"] {
        let (repo, f, integrator) = setup_github().await;
        let (id, lease) = ready(&f).await;
        drop(f.dispatched(&id, &lease).await);
        integrator
            .execute(
                &f.store,
                WORKER,
                f.dispatch_request("missing-permit", &id, &lease),
            )
            .await
            .unwrap();
        integrator
            .reconcile_original_current(&f.store, WORKER, &id)
            .await
            .unwrap();
        let audit = delivery_audit(&f).await;
        let calls = repo.api.calls.lock().unwrap().len();
        let sql = match change {
            "revoked" => {
                "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-worker'"
            }
            "disabled" => "UPDATE awr_team.delivery_connectors SET enabled=false WHERE id='git'",
            "wrong-resource" => {
                "UPDATE awr_team.delivery_connectors SET resource='fixture://other' WHERE id='git'"
            }
            _ => unreachable!(),
        };
        f.admin.batch_execute(sql).await.unwrap();
        assert!(
            integrator
                .reconcile_original_current(&f.store, WORKER, &id)
                .await
                .is_err()
        );
        assert_eq!(repo.api.calls.lock().unwrap().len(), calls);
        assert_eq!(delivery_audit(&f).await, audit);
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn real_guarded_receive_pack_is_version_bound_and_confirmed_separately_from_acceptance() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    let snapshot = integrator
        .execute(&f.store, WORKER, f.dispatch_request("effect", &id, &lease))
        .await
        .unwrap();
    assert_eq!(
        repo.repo.bare(&["rev-parse", "refs/heads/main"]),
        repo.repo.source
    );
    assert_eq!(
        repo.repo
            .bare(&["show", "refs/heads/main:src/api/result.json"]),
        integration_fixture::CONTENT
    );
    assert!(matches!(
        snapshot.report.command_outcome,
        Some(GitHubAttemptOutcome::Accepted)
    ));
    assert_eq!(snapshot.report.outcome, IntegrationOutcome::Applied);
    assert_eq!(
        git::sha(
            &integrator
                .report_bytes(&snapshot.report_artifact.sha256)
                .unwrap()
        ),
        snapshot.report_artifact.sha256
    );
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    let receipt = integrator
        .reconcile(&f.store, WORKER, poll(&f, &id, "confirm"))
        .await
        .unwrap();
    assert_eq!(receipt["integration"]["data"]["state"], "confirmed");
    assert_eq!(receipt["integration"]["data"]["current"], true);
    assert_eq!(receipt["source_synchronized"], false);
    assert_eq!(receipt["acceptance_ready"], false);
    assert_eq!(f.guards().await, 0);
    no_completion(&f).await;
}

#[tokio::test]
async fn target_race_is_rejected_by_real_receive_pack_old_id_cas() {
    let (repo, f, integrator) = setup_github().await;
    repo.repo.git(&["switch", "--detach", &repo.repo.base]);
    repo.repo
        .commit("other.txt", b"independent target movement");
    let changed = repo.repo.git(&["rev-parse", "HEAD"]);
    repo.repo.git(&[
        "push",
        repo.repo.config.repository.to_str().unwrap(),
        "HEAD:refs/heads/other",
    ]);
    *repo.receive.drift_on_post.lock().unwrap() = Some(changed.clone());
    let (id, lease) = ready(&f).await;
    let result = integrator
        .execute(&f.store, WORKER, f.dispatch_request("race", &id, &lease))
        .await
        .unwrap();
    assert!(matches!(
        result.report.command_outcome,
        Some(GitHubAttemptOutcome::Rejected)
    ));
    assert_eq!(repo.repo.bare(&["rev-parse", "refs/heads/main"]), changed);
    assert_eq!(result.report.outcome, IntegrationOutcome::Rejected);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

#[tokio::test]
async fn concurrent_dispatch_and_reconstructed_replay_execute_one_actual_post() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    let (a, b) = tokio::join!(
        integrator.execute(&f.store, WORKER, f.dispatch_request("a", &id, &lease)),
        integrator.execute(&f.store, WORKER, f.dispatch_request("b", &id, &lease))
    );
    a.unwrap();
    b.unwrap();
    let store = DeliverySyncStore::from_config(f.config.clone());
    repo.integrator()
        .execute(&store, WORKER, f.dispatch_request("restart", &id, &lease))
        .await
        .unwrap();
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_dir(&repo.config.repository.report_directory)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|p| p.file_name().to_string_lossy().ends_with("-attempt.json"))
            .count(),
        1
    );
}

#[tokio::test]
async fn lost_reply_and_malformed_acknowledgement_recover_actual_original_effect_without_repost() {
    for malformed in [false, true] {
        let (repo, f, integrator) = setup_github().await;
        repo.receive.lose_reply.store(!malformed, Ordering::SeqCst);
        repo.receive
            .malformed_reply
            .store(malformed, Ordering::SeqCst);
        let (id, lease) = ready(&f).await;
        let result = integrator
            .execute(&f.store, WORKER, f.dispatch_request("lost", &id, &lease))
            .await
            .unwrap();
        assert!(matches!(
            result.report.command_outcome,
            Some(GitHubAttemptOutcome::Uncertain { .. })
        ));
        assert_eq!(result.report.outcome, IntegrationOutcome::Applied);
        let restarted = repo.integrator();
        assert_eq!(
            restarted
                .query(&f.store, WORKER, &id, "fresh-recovery")
                .await
                .unwrap()
                .report
                .outcome,
            IntegrationOutcome::Applied
        );
        let receipt = restarted
            .reconcile(&f.store, WORKER, poll(&f, &id, "recovery-confirm"))
            .await
            .unwrap();
        assert_eq!(receipt["integration"]["data"]["state"], "confirmed");
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
        no_completion(&f).await;
    }
}

#[tokio::test]
async fn missing_permit_reply_never_creates_a_later_effect_and_keeps_unknown_guard() {
    let (repo, f, _) = setup_github().await;
    let (id, lease) = ready(&f).await;
    drop(f.dispatched(&id, &lease).await);
    let integrator = repo.integrator();
    let result = integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("lost-permit", &id, &lease),
        )
        .await
        .unwrap();
    assert!(!result.report.attempt_recorded);
    assert_eq!(result.report.outcome, IntegrationOutcome::Unknown);
    let confirmed = integrator
        .reconcile(&f.store, WORKER, poll(&f, &id, "unknown"))
        .await
        .unwrap();
    assert_eq!(confirmed["integration"]["data"]["state"], "unknown");
    assert_eq!(f.guards().await, 1);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn fresh_policy_permission_and_ancestry_refuse_before_any_post() {
    for (route, value, diagnostic) in [
        (
            "",
            json!({"id":7,"full_name":"acme/demo","archived":false,"permissions":{"push":false}}),
            GitHubError::ProviderAuthorizationUnavailable,
        ),
        (
            "",
            json!({"id":7,"full_name":"acme/demo","archived":true,"permissions":{"push":true}}),
            GitHubError::ProviderPolicyUnsupported,
        ),
        (
            "/rules/branches/main",
            json!([{"type":"required_pull_request"}]),
            GitHubError::ProviderPolicyUnsupported,
        ),
    ] {
        let (repo, f, integrator) = setup_github().await;
        repo.api.overrides.set(route, value);
        let (id, lease) = ready(&f).await;
        let result = integrator
            .execute(&f.store, WORKER, f.dispatch_request("policy", &id, &lease))
            .await
            .unwrap();
        assert!(
            matches!(result.report.command_outcome, Some(GitHubAttemptOutcome::NotStarted { diagnostic:d }) if d==diagnostic)
        );
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
        assert_eq!(
            repo.repo.bare(&["rev-parse", "refs/heads/main"]),
            repo.repo.base
        );
    }
    let (repo, f, integrator) = setup_github().await;
    repo.api.overrides.set(
        "/branches/main",
        json!({"name":"main","protected":true,"commit":{"sha":repo.repo.base}}),
    );
    let (id, lease) = ready(&f).await;
    let result = integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("protected", &id, &lease),
        )
        .await
        .unwrap();
    assert!(matches!(
        result.report.command_outcome,
        Some(GitHubAttemptOutcome::NotStarted {
            diagnostic: GitHubError::ProviderPolicyUnsupported
        })
    ));
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sealed_permit_rechecks_revoked_issuer_and_changed_review_checks() {
    for revoke in [true, false] {
        let (repo, f, integrator) = setup_github().await;
        let (id, lease) = ready(&f).await;
        let permit = f.dispatched(&id, &lease).await.permit.unwrap();
        if revoke {
            f.admin.batch_execute("UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-supervisor'").await.unwrap();
        } else {
            // A new current check head invalidates the old bound approval.
            let reserved = f
                .store
                .reserve_inspection(
                    TENANT,
                    PROJECT,
                    WORKER,
                    ReserveDeliveryInspection {
                        request_id: "failed-reserve".into(),
                        read_set: f.set.clone(),
                        connector_id: "git".into(),
                        connector_version: "2".into(),
                        candidate_digest: f.request.candidate_digest.clone(),
                        lease_seconds: 60,
                    },
                )
                .await
                .unwrap();
            f.store
                .ingest_facts(
                    TENANT,
                    PROJECT,
                    WORKER,
                    IngestDeliveryFacts {
                        request_id: "failed-ingest".into(),
                        read_set: f.set.clone(),
                        connector_id: "git".into(),
                        inspection_id: reserved["data"]["inspection_id"].as_str().unwrap().into(),
                        event_id: "failed-check".into(),
                        records: vec![DeliveryEnvelope {
                            protocol: DELIVERY_PROTOCOL.into(),
                            protocol_version: DELIVERY_PROTOCOL_VERSION,
                            record: DeliveryRecord::Verification(VerificationRun {
                                binding: f.selection.candidate.binding.clone(),
                                run_id: "failed".into(),
                                check: "report".into(),
                                result_artifact: None,
                                outcome: VerificationOutcome::Failed,
                                provenance: FactProvenance {
                                    source: FactSource::AdapterObservation,
                                    reference: "fixture://changed-check".into(),
                                    observed_at_unix_ms: None,
                                    recorded_at_unix_ms: 2,
                                },
                            }),
                        }],
                    },
                )
                .await
                .unwrap();
        }
        let result = integrator
            .execute_permit(&f.store, WORKER, permit, "recheck")
            .await
            .unwrap();
        assert!(matches!(
            result.report.command_outcome,
            Some(GitHubAttemptOutcome::NotStarted { .. })
        ));
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
        assert_eq!(
            repo.repo.bare(&["rev-parse", "refs/heads/main"]),
            repo.repo.base
        );
    }
}

#[tokio::test]
async fn original_recovery_ignores_new_pr_head_and_check_but_keeps_original_candidate() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    integrator
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("original", &id, &lease),
        )
        .await
        .unwrap();
    let mut selection = f.selection.clone();
    selection.request_id = "new-candidate".into();
    selection.expected_selected_digest = Some(f.request.candidate_digest.clone());
    selection.candidate.binding.candidate_version = "2".into();
    f.store
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    repo.api
        .overrides
        .set("/pulls/11", json!({"head":{"sha":"e".repeat(40)}}));
    repo.api.overrides.raw(
        &format!(
            "/commits/{}/check-runs?filter=latest&per_page=100&page=1",
            repo.repo.source
        ),
        500,
        b"unavailable current checks".to_vec(),
    );
    let calls = repo.api.calls.lock().unwrap().len();
    let result = repo
        .integrator()
        .query(&f.store, WORKER, &id, "historical")
        .await
        .unwrap();
    assert_eq!(result.report.candidate_digest, f.request.candidate_digest);
    assert_eq!(result.report.outcome, IntegrationOutcome::Applied);
    assert!(
        repo.api.calls.lock().unwrap()[calls..]
            .iter()
            .all(|s| !s.contains("pulls") && !s.contains("check-runs"))
    );
    let value = repo
        .integrator()
        .reconcile(&f.store, WORKER, poll(&f, &id, "historical-confirm"))
        .await
        .unwrap();
    assert_eq!(value["integration"]["data"]["current"], false);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    no_completion(&f).await;
}

#[tokio::test]
async fn wrong_current_mapping_and_revoked_worker_refuse_even_cached_reports() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    let mut config = repo.config.clone();
    config.repository.resource = "fixture://other".into();
    let wrong =
        GitHubIntegrator::from_transports(config, repo.api.clone(), repo.receive.clone()).unwrap();
    assert_eq!(
        wrong
            .execute(&f.store, WORKER, f.dispatch_request("wrong", &id, &lease))
            .await
            .err(),
        Some(GitHubError::BindingMismatch)
    );
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    integrator
        .execute(&f.store, WORKER, f.dispatch_request("valid", &id, &lease))
        .await
        .unwrap();
    let calls = repo.api.calls.lock().unwrap().len();
    f.admin.batch_execute("UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-worker'").await.unwrap();
    assert_eq!(
        integrator
            .query(&f.store, WORKER, &id, "after-revoke")
            .await
            .err(),
        Some(GitHubError::AuthorizationUnavailable)
    );
    assert_eq!(calls, repo.api.calls.lock().unwrap().len());
}

#[tokio::test]
async fn cancelled_preflight_blocks_late_launch_and_restart_never_reposts() {
    let (repo, f, integrator) = setup_github().await;
    repo.api.overrides.set(
        "",
        json!({"id":7,"full_name":"acme/demo","archived":false,"permissions":{"push":true}}),
    );
    repo.api.overrides.0.lock().unwrap().delay_ms = 150;
    let (id, lease) = ready(&f).await;
    let request = f.dispatch_request("cancel", &id, &lease);
    {
        let pending = integrator.execute(&f.store, WORKER, request);
        tokio::pin!(pending);
        tokio::select! {
            _ = &mut pending => panic!("expected cancellation during slow preflight"),
            _ = async {
                loop {
                    let marked = std::fs::read_dir(&repo.config.repository.report_directory).unwrap().filter_map(Result::ok)
                        .any(|p| p.file_name().to_string_lossy().ends_with("-attempt.json"));
                    if marked && !repo.api.calls.lock().unwrap().is_empty() { break; }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            } => {}
        }
    }
    repo.api.overrides.0.lock().unwrap().delay_ms = 0;
    let snapshot = repo
        .integrator()
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("after-cancel", &id, &lease),
        )
        .await
        .unwrap();
    assert_eq!(snapshot.report.outcome, IntegrationOutcome::Unknown);
    assert!(snapshot.report.attempt_recorded);
    assert!(snapshot.report.command_outcome.is_none());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    assert_eq!(
        repo.repo.bare(&["rev-parse", "refs/heads/main"]),
        repo.repo.base
    );
}

#[tokio::test]
async fn actual_server_policy_and_unrecognized_or_missing_policy_refuse_effects() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let (repo, f, integrator) = setup_github().await;
        let hook = repo.repo.config.repository.join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (id, lease) = ready(&f).await;
        let snapshot = integrator
            .execute(
                &f.store,
                WORKER,
                f.dispatch_request("live-policy", &id, &lease),
            )
            .await
            .unwrap();
        assert!(matches!(
            snapshot.report.command_outcome,
            Some(GitHubAttemptOutcome::Rejected)
        ));
        assert_eq!(snapshot.report.outcome, IntegrationOutcome::Rejected);
        assert_eq!(
            repo.repo.bare(&["rev-parse", "refs/heads/main"]),
            repo.repo.base
        );
    }
    for status in [404, 403, 500] {
        let (repo, f, integrator) = setup_github().await;
        repo.api.overrides.raw(
            "/rules/branches/main",
            status,
            b"private policy error".to_vec(),
        );
        let (id, lease) = ready(&f).await;
        let snapshot = integrator
            .execute(
                &f.store,
                WORKER,
                f.dispatch_request("missing-policy", &id, &lease),
            )
            .await
            .unwrap();
        assert!(matches!(
            snapshot.report.command_outcome,
            Some(GitHubAttemptOutcome::NotStarted { .. })
        ));
        assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn cancelled_launched_post_is_recovered_from_target_bytes_without_second_effect() {
    let (repo, f, integrator) = setup_github().await;
    repo.receive.post_delay_ms.store(200, Ordering::SeqCst);
    let (id, lease) = ready(&f).await;
    {
        let pending = integrator.execute(
            &f.store,
            WORKER,
            f.dispatch_request("cancel-launched", &id, &lease),
        );
        tokio::pin!(pending);
        tokio::select! {
            _ = &mut pending => panic!("expected cancellation during launched receive-pack"),
            _ = async {
                loop {
                    if repo.receive.posts.load(Ordering::SeqCst) == 1 { break; }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            } => {}
        }
    }
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let result = repo
        .integrator()
        .execute(
            &f.store,
            WORKER,
            f.dispatch_request("cancel-recovery", &id, &lease),
        )
        .await
        .unwrap();
    assert!(result.report.command_outcome.is_none());
    assert_eq!(result.report.outcome, IntegrationOutcome::Applied);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn original_source_inclusion_with_changed_target_artifact_stays_unknown() {
    let (repo, f, integrator) = setup_github().await;
    let (id, lease) = ready(&f).await;
    integrator
        .execute(&f.store, WORKER, f.dispatch_request("effect", &id, &lease))
        .await
        .unwrap();
    repo.repo
        .commit("src/api/result.json", b"modified downstream bytes");
    repo.repo.push_main();
    let result = integrator
        .query(&f.store, WORKER, &id, "changed-bytes")
        .await
        .unwrap();
    assert_eq!(
        result
            .report
            .observation
            .as_ref()
            .unwrap()
            .graph_contains_source,
        Some(true)
    );
    assert_eq!(result.report.outcome, IntegrationOutcome::Unknown);
    assert_eq!(repo.receive.posts.load(Ordering::SeqCst), 1);
    let receipt = integrator
        .reconcile(&f.store, WORKER, poll(&f, &id, "changed-confirm"))
        .await
        .unwrap();
    assert_eq!(receipt["integration"]["data"]["state"], "unknown");
    assert_eq!(f.guards().await, 1);
    no_completion(&f).await;
}
