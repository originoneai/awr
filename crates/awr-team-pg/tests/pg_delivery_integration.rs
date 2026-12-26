#![cfg(feature = "pg-tests")]
//! Synthetic mechanism regressions; no repository effects or native acceptance.
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;

use awr_team::delivery::*;
use awr_team_pg::*;
use fixture::*;
use integration_fixture::*;
use serde_json::{Value, json};

struct IntegrationPlanningSource {
    root: std::path::PathBuf,
}

impl Drop for IntegrationPlanningSource {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// Register the physical contract before execution, evidence or business review.
// The normal source and member APIs create every journal and integration fact.
async fn integration_planning_fixture() -> (IntegrationPlanningSource, Fixture) {
    use sha2::{Digest, Sha256};
    let root =
        std::env::temp_dir().join(format!("awr-integration-writeback-{}", ulid::Ulid::new()));
    std::fs::create_dir(&root).unwrap();
    let bound = IntegrationPlanningSource {
        root: std::fs::canonicalize(root).unwrap(),
    };
    let definitions: Vec<_> = [(1, "alpha"), (2, "private-beta")]
        .into_iter()
        .map(|(id, key)| json!({"id":awr_core::Id::from(id),"external_key":key,
            "title":key,"state":"active","authority_version":2,"goal_keys":[key],"acceptance_contracts":[]}))
        .collect();
    let tasks: Vec<_> = [("a", "alpha", vec![]), ("b-private", "private-beta", vec![]),
        ("c", "alpha", vec!["b-private"])]
        .into_iter().map(|(id, stream, dependencies)| {
            let mut task=json!({"id":id,"title":id,"status":"planned","workstream":stream,
                "goals":[stream],"paths":["src/api"],"acceptance":["verified"],"depends_on":dependencies,
                "hard_rules":["preserve compatibility"],"verification_requirements":["report"],"completion_policy":"review"});
            if id=="a" {
                task["completion_policy"]=json!(POLICY);
                task["execution_settlement"]=json!({"mode":"independent_workspace_v1","workspace_id":"synthetic-workspace-a"});
            }
            task
        }).collect();
    std::fs::write(
        bound.root.join("ledger.yaml"),
        serde_json::to_vec(&json!({
        "workstreams":{"version":1,"definitions":definitions},
        "goals":[{"id":"alpha","title":"Alpha","status":"active"},
            {"id":"private-beta","title":"Private","status":"active"}],"work_items":tasks}))
        .unwrap(),
    )
    .unwrap();
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "package".into(),
            sha256: format!("{:x}", Sha256::digest(CONTENT)),
            byte_length: CONTENT.len().to_string(),
            locator: "git-path:src/api/result.json".into(),
        }],
    };
    // Synthetic repository-neutral candidate; this regression performs no Git effects.
    let candidate:DeliveryCandidate=serde_json::from_value(json!({"binding":{
        "tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":awr_core::Id::from(1),"work_id":"a",
        "candidate_id":"candidate-a","candidate_version":"1","contract_hash":"a".repeat(64),
        "manifest_digest":manifest.digest().unwrap(),"source_revision":{"resource":RESOURCE,"format":"git_sha256","value":"a".repeat(64)},
        "required_checks":["report"],"target":{"resource":RESOURCE,"reference":"main","precondition":{"kind":"missing"}}},"manifest":manifest})).unwrap();
    let mut fixture = Box::pin(setup_source_integration_with_checks(
        candidate,
        &bound.root,
        &["report".into()],
    ))
    .await;
    fixture
        .check("initial-physical-check", VerificationOutcome::Passed)
        .await;
    fixture.approve_source_review().await;
    // Explicit operator scope is fixture identity infrastructure, not a source
    // contract, approval, journal or settlement supplied through SQL.
    fixture.admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_manage)
        VALUES($1,$2,'integrator','cli-worker',$3,2,true,true,true)",
        &[&TENANT,&PROJECT,&awr_core::Id::from(2).to_string()]).await.unwrap();
    (bound, fixture)
}

async fn stage_integration_source_change(
    f: &Fixture,
    bound: &IntegrationPlanningSource,
    work: &str,
    key: &str,
) -> (SourceStore, WritebackActivateRequest) {
    let source = SourceStore::from_config(f.config.clone());
    let contract: awr_team::WorkContract = serde_json::from_value(
        f.admin
            .query_one(
                "SELECT c.contract_json FROM awr_team.work_contracts c JOIN awr_team.projects p
         ON p.tenant_id=c.tenant_id AND p.id=c.project_id AND p.active_snapshot_id=c.snapshot_id
         WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.work_id=$3",
                &[&TENANT, &PROJECT, &work],
            )
            .await
            .unwrap()
            .get(0),
    )
    .unwrap();
    let before = awr_team::TaskDraft {
        work_id: work.into(),
        external_key: work.into(),
        title: work.into(),
        goals: contract.goals,
        scope_paths: contract.scope_paths,
        acceptance: contract.acceptance,
        required_dependencies: contract.required_dependencies,
        completion_policy: contract.completion_policy,
        dependency_acceptance: None,
        hard_rules: Some(contract.hard_rules),
        verification_requirements: Some(contract.verification_requirements),
        execution_settlement: contract.execution_settlement,
        examples: None,
        definition_state: awr_team::DraftDefinitionState::Enabled,
        workstream: Some(if work == "a" { "alpha" } else { "private-beta" }.into()),
        split_from: None,
        split_children: vec![],
    };
    let mut after = before.clone();
    after.scope_paths = vec!["src/revised".into()];
    let created = source
        .create_planning_candidate(
            TENANT,
            PROJECT,
            WORKER,
            &DraftCandidateCreate {
                changes: vec![awr_team::DraftChange {
                    op: awr_team::DraftOpKind::EditFields,
                    before: Some(before),
                    after,
                }],
                suggestion_ids: vec![],
                allowed_spec_roots: vec!["src".into()],
                project_goal_keys: vec!["alpha".into(), "private-beta".into()],
                self_approve_policy: Some(
                    awr_team::OrdinaryPlanningSelfApprovePolicy::ordinary_default(),
                ),
                author_person_id: Some("integrator".into()),
                predetermined_candidate_id: None,
            },
        )
        .await
        .unwrap();
    let id = created["candidate_id"].as_str().unwrap();
    let digest = created["candidate_digest"].as_str().unwrap();
    source
        .approve_planning_candidate(TENANT, PROJECT, WORKER, id, digest, Some("integrator"))
        .await
        .unwrap();
    let published = source
        .publish_planning_candidate(TENANT, PROJECT, WORKER, id, digest)
        .await
        .unwrap();
    (
        source,
        WritebackActivateRequest {
            request_id: key.into(),
            publish_receipt_id: published["receipt_id"].as_str().unwrap().into(),
            source_root: bound.root.clone(),
            ledger_relative_path: "ledger.yaml".into(),
            impact_proven: true,
            stopped_work_ids: vec![],
        },
    )
}

#[tokio::test]
async fn actual_pending_source_intent_fences_related_integration_and_preserves_unrelated_dispatch()
{
    Box::pin(pending_source_integration_cases()).await;
}

async fn pending_source_integration_cases() {
    for boundary in [
        "after_intent",
        "after_source_written",
        "after_pg_activating",
    ] {
        for changed_work in ["a", "b-private"] {
            let (bound, f) = Box::pin(integration_planning_fixture()).await;
            let (source, request) = Box::pin(stage_integration_source_change(
                &f,
                &bound,
                changed_work,
                boundary,
            ))
            .await;
            let error = Box::pin(source.activate_planning_writeback_abort_for_test(
                TENANT, PROJECT, WORKER, &request, boundary,
            ))
            .await
            .unwrap_err();
            assert!(
                matches!(error,PgError::Protocol(ref text) if text.contains("injected")),
                "{boundary}/{changed_work}: {error:?}"
            );
            let intent:Value=f.admin.query_one("SELECT intent_json FROM awr_team.planning_writeback_journals WHERE request_id=$1",
                &[&request.request_id]).await.unwrap().get(0);
            let affected = intent["affected_work_ids"].as_array().unwrap();
            assert_eq!(affected.contains(&json!("a")), changed_work == "a");
            let prepared = f
                .store
                .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
                .await;
            if changed_work == "a" {
                assert!(
                    matches!(prepared,Err(PgError::ActionBlockedByInvalidation(ref id)) if id==&format!("source_writeback:{boundary}")),
                    "{prepared:?}"
                );
                assert_eq!(f.guards().await, 0);
            } else {
                let prepared = prepared.unwrap();
                let id = prepared["data"]["integration_id"].as_str().unwrap();
                let lease = f.leased(id).await;
                assert!(
                    f.dispatched(id, lease["lease_id"].as_str().unwrap())
                        .await
                        .permit
                        .is_some()
                );
                assert_eq!(f.guards().await, 1);
            }
            Box::pin(source.activate_planning_writeback(TENANT, PROJECT, WORKER, &request))
                .await
                .unwrap();
            let outcome = source
                .get_planning_writeback_status(TENANT, PROJECT, WORKER, &request.request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(outcome["applied"], true);
            assert_eq!(f.guards().await, if changed_work == "a" { 0 } else { 1 });
        }
    }
}

#[tokio::test]
async fn actual_unsettled_repository_integration_refuses_source_write_before_first_byte() {
    Box::pin(unsettled_source_integration_cases()).await;
}

async fn unsettled_source_integration_cases() {
    for state in ["prepared", "leased", "dispatched", "unknown"] {
        let (bound, f) = Box::pin(integration_planning_fixture()).await;
        let prepared = f.prepared().await;
        let id = prepared["integration_id"].as_str().unwrap();
        if state != "prepared" {
            let lease = f.leased(id).await;
            if state != "leased" {
                assert!(
                    f.dispatched(id, lease["lease_id"].as_str().unwrap())
                        .await
                        .permit
                        .is_some()
                );
                if state == "unknown" {
                    let fact = f
                        .ingest_record(
                            "unknown-before-source",
                            f.observation(id, IntegrationOutcome::Unknown),
                        )
                        .await;
                    f.store
                        .confirm_integration(
                            TENANT,
                            PROJECT,
                            WORKER,
                            f.confirm_request("confirm-before-source", id, &fact),
                        )
                        .await
                        .unwrap();
                }
            }
        }
        let (source, request) =
            Box::pin(stage_integration_source_change(&f, &bound, "a", state)).await;
        let before = std::fs::read(bound.root.join("ledger.yaml")).unwrap();
        let result =
            Box::pin(source.activate_planning_writeback(TENANT, PROJECT, WORKER, &request)).await;
        assert!(
            matches!(result, Err(PgError::RecoveryBlocked)),
            "{state}: {result:?}"
        );
        assert_eq!(
            std::fs::read(bound.root.join("ledger.yaml")).unwrap(),
            before
        );
        assert_eq!(f.guards().await, 1);
        let retained: String = f
            .admin
            .query_one(
                "SELECT state FROM awr_team.delivery_integration_intents WHERE id=$1",
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(retained, state);
        let count: i64 = f
            .admin
            .query_one(
                "SELECT count(*) FROM awr_team.planning_writeback_journals",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(count, 0);
    }
}

#[tokio::test]
async fn applied_different_revision_requires_complete_content_proof() {
    let f = setup_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let mut record = f.observation(id, IntegrationOutcome::Applied);
    let DeliveryRecord::IntegrationObservation(observation) = &mut record else {
        unreachable!()
    };
    observation.result_revision.as_mut().unwrap().value = "e".repeat(64);
    let fact = f.ingest_record("subset-only", record).await;
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("confirm-subset-only", id, &fact),
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn complete_same_batch_proof_resolves_unknown_attempt_once_and_preserves_approval() {
    let f = setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let unknown = f
        .ingest_record(
            "unknown-content",
            f.observation(id, IntegrationOutcome::Unknown),
        )
        .await;
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-unknown-content", id, &unknown),
        )
        .await
        .unwrap();
    assert_eq!(f.guards().await, 1);
    assert!(
        f.dispatched(id, lease["lease_id"].as_str().unwrap())
            .await
            .permit
            .is_none()
    );
    let facts = f
        .ingest_records("complete-content", f.rewritten_records(id))
        .await;
    let request = f.confirm_request("confirm-complete-content", id, &facts[0]);
    let rebuilt = DeliverySyncStore::from_config(f.config.clone());
    let (a, b) = tokio::join!(
        f.store
            .confirm_integration(TENANT, PROJECT, WORKER, request.clone()),
        rebuilt.confirm_integration(TENANT, PROJECT, WORKER, request),
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a["data"], b["data"]);
    assert_eq!(a["data"]["state"], "confirmed");
    assert_eq!(a["data"]["current"], true);
    assert_eq!(
        a["data"]["content_proof"],
        json!({"basis":"matching_complete_snapshots","fact_id":facts[1]})
    );
    assert_eq!(
        usize::from(a["replayed"] == true) + usize::from(b["replayed"] == true),
        1
    );
    assert_eq!(f.guards().await, 0);
    let view = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
        .unwrap();
    assert_eq!(
        view["integration_request"]["review_decision_id"],
        f.request.review_decision_id
    );
    assert_eq!(
        view["confirmation"]["content_proof_facts"][0]["fact_id"],
        facts[1]
    );
    assert_eq!(
        view["confirmation"]["content_proof_facts"][0]["envelope"]["record"]["data"]["witness"]["kind"],
        "matching_complete_snapshots"
    );
    assert_eq!(view["acceptance_ready"], false);
    let completions: i64 = f
        .admin
        .query_one("SELECT count(*) FROM awr_team.completion_receipts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(completions, 0);
}

#[tokio::test]
async fn separate_proof_batch_and_unavailable_head_cannot_be_borrowed() {
    let f = setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let before = f.store.inspect(TENANT, PROJECT, WORKER, "a").await.unwrap();
    let check = before["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|fact| fact["observation"]["kind"] == "verification")
        .unwrap()["fact_id"]
        .clone();
    let mut records = f.rewritten_records(id);
    f.ingest_record("separate-proof", records[1].clone()).await;
    let fact = f.ingest_record("without-proof", records[0].clone()).await;
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("confirm-without-proof", id, &fact)
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    let DeliveryRecord::IntegrationContentProof(proof) = &mut records[1] else {
        unreachable!()
    };
    proof.witness = IntegrationContentWitness::Unavailable {
        reason: ContentProofUnavailableReason::HistoryUnavailable,
    };
    let unavailable = f.ingest_records("unavailable-proof", records).await;
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("confirm-unavailable", id, &unavailable[0])
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    let after = f.store.inspect(TENANT, PROJECT, WORKER, "a").await.unwrap();
    let current = after["facts"].as_array().unwrap();
    assert!(
        current
            .iter()
            .any(|fact| fact["current"] == true && fact["fact_id"] == check)
    );
    let head = current
        .iter()
        .find(|fact| fact["current"] == true && fact["fact_id"] == unavailable[1])
        .unwrap();
    assert_eq!(head["observation"]["witness_kind"], "unavailable");
    assert!(head["observation"].get("witness").is_none());
    assert!(serde_json::to_vec(&head["observation"]).unwrap().len() < 4096);
    assert!(
        head["observation"]["provenance"]["recorded_at_unix_ms"]
            .as_u64()
            .unwrap()
            > 1
    );
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn wrong_original_request_result_reference_and_origin_cannot_confirm_content() {
    let f = setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    for (index, (pointer, value)) in [
        ("/request_id", json!("different-original-request")),
        ("/result_revision/value", json!("d".repeat(64))),
        (
            "/observation_reference",
            json!("fixture://different-target"),
        ),
        ("/provenance/reference", json!("fixture://different-report")),
        ("/provenance/observed_at_unix_ms", json!(2000)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut records = f.rewritten_records(id);
        let DeliveryRecord::IntegrationContentProof(proof) = &records[1] else {
            unreachable!()
        };
        let mut changed = serde_json::to_value(proof).unwrap();
        *changed.pointer_mut(pointer).unwrap() = value;
        records[1] =
            DeliveryRecord::IntegrationContentProof(serde_json::from_value(changed).unwrap());
        let key = format!("wrong-content-{index}");
        let facts = f.ingest_records(&key, records).await;
        assert!(matches!(
            f.store
                .confirm_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.confirm_request(&format!("confirm-{key}"), id, &facts[0])
                )
                .await,
            Err(PgError::EvidenceInvalid)
        ));
        assert_eq!(f.guards().await, 1);
    }
    let mut declared = f.rewritten_records(id);
    let DeliveryRecord::IntegrationContentProof(proof) = &mut declared[1] else {
        unreachable!()
    };
    proof.provenance.source = FactSource::CallerDeclared;
    // The configured observer principal cannot normalize a caller's assertion
    // into adapter provenance. Use the actual reserved inspection for the refusal.
    let inspection = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                request_id: "reserve-declared-content".into(),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                connector_version: "1".into(),
                candidate_digest: f.request.candidate_digest.clone(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap();
    let result = f
        .store
        .ingest_facts(
            TENANT,
            PROJECT,
            WORKER,
            IngestDeliveryFacts {
                request_id: "ingest-declared-content".into(),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                inspection_id: inspection["data"]["inspection_id"].as_str().unwrap().into(),
                event_id: "declared-content".into(),
                records: declared
                    .into_iter()
                    .map(|record| DeliveryEnvelope {
                        protocol: DELIVERY_PROTOCOL.into(),
                        protocol_version: DELIVERY_PROTOCOL_VERSION,
                        record,
                    })
                    .collect(),
            },
        )
        .await;
    assert!(matches!(result, Err(PgError::Forbidden)));
    let count: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_inbox WHERE event_id='declared-content'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn early_and_wrong_connector_version_proofs_leave_original_guard_held() {
    let f = setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let early = f
        .ingest_records("early-complete-content", f.rewritten_records(id))
        .await;
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("confirm-early-content", id, &early[0])
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    let facts = f
        .ingest_records("version-drift-content", f.rewritten_records(id))
        .await;
    f.admin.execute("UPDATE awr_team.delivery_inspections SET connector_version=2 WHERE id=(SELECT i.inspection_id
        FROM awr_team.delivery_inbox i JOIN awr_team.delivery_facts f ON f.inbox_id=i.id WHERE f.id=$1)", &[&facts[0]]).await.unwrap();
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("confirm-version-drift-content", id, &facts[0])
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn rewritten_content_remains_historical_after_issuer_revocation_and_worker_is_current() {
    let f = setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let facts = f
        .ingest_records("historical-content", f.rewritten_records(id))
        .await;
    f.admin.batch_execute("UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-supervisor'").await.unwrap();
    let receipt = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-historical-content", id, &facts[0]),
        )
        .await
        .unwrap();
    assert_eq!(receipt["data"]["state"], "confirmed");
    assert_eq!(receipt["data"]["current"], false);
    assert_eq!(receipt["data"]["content_proof"]["fact_id"], facts[1]);
    assert_eq!(f.guards().await, 0);
    f.admin.batch_execute("UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id<>'integration-supervisor'").await.unwrap();
    assert!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("confirm-historical-content", id, &facts[0])
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn ambiguous_original_batch_proof_cannot_release_the_unknown_effect_guard() {
    let f = setup_content_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let facts = f
        .ingest_records("ambiguous-content", f.rewritten_records(id))
        .await;
    // Fault injection models malformed historical data. Normal ingestion rejects
    // duplicate stable slots before writing any facts or notification.
    f.admin.execute("INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json)
        SELECT tenant_id,project_id,'ambiguous-proof',inbox_id,'other-slot',envelope_json
        FROM awr_team.delivery_facts WHERE id=$1", &[&facts[1]]).await.unwrap();
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("confirm-ambiguous-content", id, &facts[0])
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(f.guards().await, 1);
    let view = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
        .unwrap();
    assert_eq!(view["state"], "dispatched");
    assert!(view["confirmation"].is_null());
}

#[tokio::test]
async fn simulated_members_keep_original_review_basis_with_complete_content_confirmation() {
    let f = setup_simulated_content_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let facts = f
        .ingest_records("simulated-complete-content", f.rewritten_records(id))
        .await;
    let receipt = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-simulated-content", id, &facts[0]),
        )
        .await
        .unwrap();
    assert_eq!(receipt["data"]["state"], "confirmed");
    assert_eq!(receipt["data"]["current"], true);
    let decisions: Vec<Value> = f
        .admin
        .query("SELECT to_jsonb(d) FROM awr_team.review_decisions d", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["id"], f.request.review_decision_id);
    assert_eq!(
        decisions[0]["approval_basis"],
        "simulated_member_independent_review"
    );
    assert_eq!(
        decisions[0]["independence_kind"],
        "simulated_member_independent"
    );
    assert_eq!(f.guards().await, 0);
}

#[tokio::test]
async fn actual_member_review_and_checks_allow_one_dispatch_without_completing_work() {
    let f = setup_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let dispatch = f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let permit = dispatch.permit.unwrap();
    assert_eq!(permit.candidate(), &f.selection.candidate);
    assert_eq!(permit.request().request_id.as_str(), id);
    assert_eq!(permit.connector_id(), "git");
    assert_eq!(permit.connector_version(), "1");
    assert_eq!(permit.eligibility_digest(), prepared["eligibility_digest"]);
    assert_eq!(permit.request().verified_checks[0].run_id, "initial-check");
    let fact = f
        .ingest_record("applied", f.observation(id, IntegrationOutcome::Applied))
        .await;
    let confirmation = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm", id, &fact),
        )
        .await
        .unwrap();
    assert_eq!(confirmation["data"]["state"], "confirmed");
    assert_eq!(confirmation["data"]["current"], true);
    assert_eq!(confirmation["acceptance_ready"], false);
    assert_eq!(f.guards().await, 0);
    let count: i64 = f
        .admin
        .query_one("SELECT count(*) FROM awr_team.completion_receipts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    let approval: Value = f
        .admin
        .query_one("SELECT to_jsonb(d) FROM awr_team.review_decisions d", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(approval["approval_basis"], "agent_review");
    assert_eq!(approval["reviewer_person_id"], "member-b");
}

#[tokio::test]
async fn prepare_replay_conflict_and_same_target_contention_preserve_original_intent() {
    let f = setup_integration().await;
    let original = f.prepared().await;
    let replay = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await
        .unwrap();
    assert_eq!(replay["data"], original);
    assert_eq!(replay["replayed"], true);
    let mut changed = f.request.clone();
    changed.review_decision_id = "different".into();
    assert!(matches!(
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, changed)
            .await,
        Err(PgError::IdempotencyConflict)
    ));
    let mut second = f.request.clone();
    second.request_id = "second".into();
    assert!(matches!(
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, second)
            .await,
        Err(PgError::RecoveryBlocked)
    ));
    assert_eq!(f.guards().await, 1);
    let count: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
}

#[tokio::test]
async fn concurrent_prepare_and_dispatch_have_one_target_and_one_permit() {
    let f = setup_integration().await;
    let mut second = f.request.clone();
    second.request_id = "competing".into();
    let (a, b) = tokio::join!(
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone()),
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, second)
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let prepared = a.or(b).unwrap();
    let id = prepared["data"]["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let fence = lease["lease_id"].as_str().unwrap();
    let (a, b) = tokio::join!(
        f.store.dispatch_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.dispatch_request("effect-a", id, fence)
        ),
        f.store.dispatch_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.dispatch_request("effect-b", id, fence)
        )
    );
    assert_eq!(
        usize::from(a.unwrap().permit.is_some()) + usize::from(b.unwrap().permit.is_some()),
        1
    );
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn stale_and_expired_leases_cannot_dispatch_but_pre_dispatch_expiry_can_recover() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let first = f.leased(id).await;
    assert!(matches!(
        f.store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request("parallel-lease", id)
            )
            .await,
        Err(PgError::ClaimHeld)
    ));
    f.admin.execute("UPDATE awr_team.delivery_integration_intents SET lease_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",&[&id]).await.unwrap();
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("expired", id, first["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::LeaseExpired)
    ));
    let second = f
        .store
        .lease_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.lease_request("replacement-lease", id),
        )
        .await
        .unwrap();
    assert_ne!(first["lease_id"], second["data"]["lease_id"]);
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("stale", id, first["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::StaleFence)
    ));
    assert!(
        f.dispatched(id, second["data"]["lease_id"].as_str().unwrap())
            .await
            .permit
            .is_some()
    );
}

#[tokio::test]
async fn reconstructed_store_and_lost_dispatch_reply_never_return_another_permit() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let fence = lease["lease_id"].as_str().unwrap();
    let original = f.dispatched(id, fence).await;
    assert!(original.permit.is_some());
    drop(original.permit);
    let rebuilt = DeliverySyncStore::from_config(f.config.clone());
    let same = rebuilt
        .dispatch_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.dispatch_request("dispatch", id, fence),
        )
        .await
        .unwrap();
    assert!(same.permit.is_none());
    assert_eq!(same.receipt["replayed"], true);
    let new_key = rebuilt
        .dispatch_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.dispatch_request("new-key", id, fence),
        )
        .await
        .unwrap();
    assert!(new_key.permit.is_none());
    assert_eq!(new_key.receipt, original.receipt);
    f.admin.execute("UPDATE awr_team.delivery_integration_intents SET lease_expires_at=clock_timestamp()-interval '1 hour' WHERE id=$1",&[&id]).await.unwrap();
    assert!(matches!(
        rebuilt
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request("retry-after-dispatch", id)
            )
            .await,
        Err(PgError::RecoveryBlocked)
    ));
    let view = rebuilt
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
        .unwrap();
    assert_eq!(view["state"], "dispatched");
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn unknown_observation_retains_guard_until_bound_terminal_fact_and_replays_confirmation() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let unknown = f
        .ingest_record("unknown", f.observation(id, IntegrationOutcome::Unknown))
        .await;
    let receipt = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("unknown-confirm", id, &unknown),
        )
        .await
        .unwrap();
    assert_eq!(receipt["data"]["state"], "unknown");
    assert_eq!(f.guards().await, 1);
    assert!(matches!(
        f.store
            .reject_prepared_integration(
                TENANT,
                PROJECT,
                SUPERVISOR,
                RejectPreparedDeliveryIntegration {
                    request_id: "unsafe-cancel".into(),
                    read_set: f.set.clone(),
                    integration_id: id.into(),
                    reason: "No target change was observed.".into()
                }
            )
            .await,
        Err(PgError::RecoveryBlocked)
    ));
    let fact = f
        .ingest_record(
            "later-applied",
            f.observation(id, IntegrationOutcome::Applied),
        )
        .await;
    let request = f.confirm_request("resolved", id, &fact);
    let receipt = f
        .store
        .confirm_integration(TENANT, PROJECT, WORKER, request.clone())
        .await
        .unwrap();
    let replay = DeliverySyncStore::from_config(f.config.clone())
        .confirm_integration(TENANT, PROJECT, WORKER, request)
        .await
        .unwrap();
    assert_eq!(receipt["data"], replay["data"]);
    assert_eq!(replay["replayed"], true);
    assert_eq!(f.guards().await, 0);
}

#[tokio::test]
async fn original_issuer_and_worker_credentials_are_live_at_dispatch() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let changes = [
        (
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-supervisor'",
            "UPDATE awr_team.credentials SET revoked_at=NULL WHERE id='integration-supervisor'",
        ),
        (
            "UPDATE awr_team.credentials SET expires_at=clock_timestamp()-interval '1 second' WHERE id='integration-supervisor'",
            "UPDATE awr_team.credentials SET expires_at=NULL WHERE id='integration-supervisor'",
        ),
        (
            "UPDATE awr_team.credentials SET secret_hash='sha256:rotated' WHERE id='integration-supervisor'",
            "",
        ),
        (
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-worker'",
            "UPDATE awr_team.credentials SET revoked_at=NULL WHERE id='integration-worker'",
        ),
        (
            "UPDATE awr_team.credentials SET expires_at=clock_timestamp()-interval '1 second' WHERE id='integration-worker'",
            "UPDATE awr_team.credentials SET expires_at=NULL WHERE id='integration-worker'",
        ),
        (
            "UPDATE awr_team.credentials SET secret_hash='sha256:rotated' WHERE id='integration-worker'",
            "",
        ),
    ];
    for (i, (change, restore)) in changes.iter().enumerate() {
        f.admin.batch_execute(change).await.unwrap();
        assert!(matches!(
            f.store
                .dispatch_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.dispatch_request(
                        &format!("revoked-{i}"),
                        id,
                        lease["lease_id"].as_str().unwrap()
                    )
                )
                .await,
            Err(PgError::Forbidden)
        ));
        if restore.is_empty() {
            let (credential, token) = if i == 2 {
                ("integration-supervisor", SUPERVISOR)
            } else {
                ("integration-worker", WORKER)
            };
            f.admin
                .execute(
                    "UPDATE awr_team.credentials SET secret_hash=$1 WHERE id=$2",
                    &[&workstream_credential_hash(token).unwrap(), &credential],
                )
                .await
                .unwrap();
        } else {
            f.admin.batch_execute(restore).await.unwrap();
        }
    }
    assert_eq!(f.guards().await, 1);
    assert!(
        f.dispatched(id, lease["lease_id"].as_str().unwrap())
            .await
            .permit
            .is_some()
    );
}

#[tokio::test]
async fn issuer_delegation_membership_and_worker_grant_version_changes_fence_dispatch() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let changes = [
        (
            "UPDATE awr_team.project_memberships SET role='developer' WHERE actor_id='supervisor'",
            "UPDATE awr_team.project_memberships SET role='maintainer' WHERE actor_id='supervisor'",
        ),
        (
            "UPDATE awr_team.project_memberships SET membership_version=membership_version+1 WHERE actor_id='supervisor'",
            "UPDATE awr_team.project_memberships SET membership_version=membership_version-1 WHERE actor_id='supervisor'",
        ),
        (
            "UPDATE awr_team.workstream_grants SET can_write=false WHERE client_id='cli-supervisor'",
            "UPDATE awr_team.workstream_grants SET can_write=true WHERE client_id='cli-supervisor'",
        ),
        (
            "UPDATE awr_team.workstream_grants SET grant_version=grant_version+1 WHERE client_id='cli-worker'",
            "UPDATE awr_team.workstream_grants SET grant_version=grant_version-1 WHERE client_id='cli-worker'",
        ),
        (
            "UPDATE awr_team.agent_authorizations SET status='revoked' WHERE id='grant-supervisor'",
            "UPDATE awr_team.agent_authorizations SET status='active' WHERE id='grant-supervisor'",
        ),
    ];
    for (i, (change, restore)) in changes.iter().enumerate() {
        f.admin.batch_execute(change).await.unwrap();
        assert!(
            f.store
                .dispatch_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.dispatch_request(
                        &format!("authorization-change-{i}"),
                        id,
                        lease["lease_id"].as_str().unwrap()
                    )
                )
                .await
                .is_err()
        );
        f.admin.batch_execute(restore).await.unwrap();
    }
    assert!(
        f.dispatched(id, lease["lease_id"].as_str().unwrap())
            .await
            .permit
            .is_some()
    );
}

#[tokio::test]
async fn developer_cannot_integrate_and_caller_cannot_supply_private_authority() {
    let f = setup_integration().await;
    assert!(matches!(
        f.store
            .prepare_integration(TENANT, PROJECT, A, f.request.clone())
            .await,
        Err(PgError::Forbidden)
    ));
    assert!(
        f.store
            .prepare_integration(TENANT, PROJECT, B, f.request.clone())
            .await
            .is_err()
    );
    let mut value = json!(f.request);
    value["issuer_secret_hash"] = json!("forged");
    assert!(serde_json::from_value::<PrepareDeliveryIntegration>(value).is_err());
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    assert!(matches!(
        f.store
            .lease_integration(
                TENANT,
                PROJECT,
                SUPERVISOR,
                f.lease_request("caller-worker", id)
            )
            .await,
        Err(PgError::Forbidden)
    ));
    let view = f
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
        .unwrap()
        .to_string();
    for private in [
        "issuer_secret_hash",
        "issuer_credential_id",
        SUPERVISOR,
        WORKER,
    ] {
        assert!(!view.contains(private));
    }
    let audit:String=f.admin.query_one("SELECT COALESCE(jsonb_agg(payload_json)::text,'[]') FROM awr_team.events WHERE event_type LIKE 'delivery.integration.%'",&[]).await.unwrap().get(0);
    assert!(!audit.contains(&workstream_credential_hash(SUPERVISOR).unwrap()));
}

#[tokio::test]
async fn artifact_evidence_approval_and_check_changes_refuse_new_effects() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let artifact = f.evidence["artifact_id"].as_str().unwrap();
    f.admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$1 WHERE id=$2",
            &[&b"changed".as_slice(), &artifact],
        )
        .await
        .unwrap();
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("bytes-changed", id, lease["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    f.admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$1 WHERE id=$2",
            &[&CONTENT.as_bytes(), &artifact],
        )
        .await
        .unwrap();
    f.admin
        .execute(
            "UPDATE awr_team.review_rounds SET state='invalidated' WHERE id=$1",
            &[&f.request.review_round_id],
        )
        .await
        .unwrap();
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("approval-invalid", id, lease["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::ReviewRequired)
    ));
    f.admin
        .execute(
            "UPDATE awr_team.review_rounds SET state='approved' WHERE id=$1",
            &[&f.request.review_round_id],
        )
        .await
        .unwrap();
    f.check("failed-after-approval", VerificationOutcome::Failed)
        .await;
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("check-failed", id, lease["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    f.check("passed-new-version", VerificationOutcome::Passed)
        .await;
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("checks-changed", id, lease["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::PreconditionsChanged)
    ));
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn changed_selection_connector_source_and_epoch_fence_prepared_approval() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let changes = [
        (
            "UPDATE awr_team.delivery_selections SET selection_version=selection_version+1",
            "UPDATE awr_team.delivery_selections SET selection_version=selection_version-1",
        ),
        (
            "UPDATE awr_team.delivery_connectors SET version=version+1",
            "UPDATE awr_team.delivery_connectors SET version=version-1",
        ),
        (
            "UPDATE awr_team.delivery_connectors SET enabled=false",
            "UPDATE awr_team.delivery_connectors SET enabled=true",
        ),
        (
            "UPDATE awr_team.projects SET coordinator_epoch='different' WHERE tenant_id='reader-tenant'",
            "UPDATE awr_team.projects SET coordinator_epoch='epoch-a' WHERE tenant_id='reader-tenant'",
        ),
        (
            "UPDATE awr_team.delivery_selections SET source_snapshot_id='historical'",
            "",
        ),
    ];
    for (i, (change, restore)) in changes.iter().enumerate() {
        f.admin.batch_execute(change).await.unwrap();
        assert!(
            f.store
                .dispatch_integration(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.dispatch_request(
                        &format!("drift-{i}"),
                        id,
                        lease["lease_id"].as_str().unwrap()
                    )
                )
                .await
                .is_err()
        );
        if !restore.is_empty() {
            f.admin.batch_execute(restore).await.unwrap();
        }
    }
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn only_authenticated_failed_checks_can_settle_a_dispatched_effect_as_history() {
    let f = setup_integration().await;
    let prepared = f.prepared().await;
    let id = prepared["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let fact = f
        .ingest_record("effect", f.observation(id, IntegrationOutcome::Applied))
        .await;
    let confirm = || {
        f.store.confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("confirm-effect", id, &fact),
        )
    };
    for (key, outcome) in [
        ("started", VerificationOutcome::Running),
        ("unavailable", VerificationOutcome::Unknown),
    ] {
        f.check(key, outcome).await;
        assert!(matches!(confirm().await, Err(PgError::EvidenceInvalid)));
        assert_eq!(f.guards().await, 1);
    }

    let failed = f.check("failed", VerificationOutcome::Failed).await;
    // Damage only the failed check's inspection. Its outcome cannot be
    // trusted until the original connector binding is restored.
    let set_version = "UPDATE awr_team.delivery_inspections SET connector_version=$2
        WHERE id=(SELECT i.inspection_id FROM awr_team.delivery_inbox i
        JOIN awr_team.delivery_facts f ON f.inbox_id=i.id WHERE f.id=$1)";
    assert_eq!(
        f.admin
            .execute(set_version, &[&failed, &2_i64])
            .await
            .unwrap(),
        1
    );
    assert!(matches!(confirm().await, Err(PgError::EvidenceInvalid)));
    assert_eq!(f.guards().await, 1);
    assert_eq!(
        f.admin
            .execute(set_version, &[&failed, &1_i64])
            .await
            .unwrap(),
        1
    );

    let historical = confirm().await.unwrap();
    assert_eq!(historical["data"]["state"], "confirmed");
    assert_eq!(historical["data"]["current"], false);
    assert_eq!(historical["data"]["fact_id"], fact);
    assert_eq!(f.guards().await, 0);
    f.check("recovered", VerificationOutcome::Passed).await;
    let replay = confirm().await.unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["data"], historical["data"]);
}

#[tokio::test]
async fn stale_issuer_after_effect_preserves_historical_repository_fact() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let fact = f
        .ingest_record("applied", f.observation(id, IntegrationOutcome::Applied))
        .await;
    f.admin.batch_execute("UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='integration-supervisor'").await.unwrap();
    let receipt = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("historical", id, &fact),
        )
        .await
        .unwrap();
    assert_eq!(receipt["data"]["state"], "confirmed");
    assert_eq!(receipt["data"]["current"], false);
    assert_eq!(f.guards().await, 0);
    let count: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_facts WHERE id=$1",
            &[&fact],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
}

#[tokio::test]
async fn only_exact_authenticated_integration_observation_resolves_dispatch() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let check = f
        .check("unrelated-check", VerificationOutcome::Passed)
        .await;
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("not-integration", id, &check)
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    let wrong = f
        .ingest_record(
            "other-request",
            f.observation("unrelated-request", IntegrationOutcome::Applied),
        )
        .await;
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("wrong-binding", id, &wrong)
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn cancelling_a_pre_dispatch_intent_releases_target_without_authorizing_effect() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let request = RejectPreparedDeliveryIntegration {
        request_id: "cancel".into(),
        read_set: f.set.clone(),
        integration_id: id.into(),
        reason: "Review requires a replacement.".into(),
    };
    let receipt = f
        .store
        .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, request.clone())
        .await
        .unwrap();
    assert_eq!(receipt["data"]["before_dispatch"], true);
    assert_eq!(f.guards().await, 0);
    assert_eq!(
        f.store
            .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, request)
            .await
            .unwrap()["replayed"],
        true
    );
    let mut replacement = f.request.clone();
    replacement.request_id = "replacement".into();
    assert!(
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, replacement)
            .await
            .is_ok()
    );
    assert!(matches!(
        f.store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request("cancelled-retry", id)
            )
            .await,
        Err(PgError::RecoveryBlocked)
    ));
}

// A round whose evidence cannot bind to the settled execution result (opened before the early check existed, or whose
// execution record drifted) is refused at integration prepare with the failing digest relations and the repair, not with
// the generic EvidenceInvalid (AWR-TFQ-015).
#[tokio::test]
async fn prepare_names_the_digest_relation_of_evidence_that_cannot_bind() {
    let f = setup_integration().await;
    let execution: String = f
        .admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0);
    f.admin
        .execute(
            "UPDATE awr_team.executions SET result_digest=$1 WHERE id=$2",
            &[&"f".repeat(64), &execution],
        )
        .await
        .unwrap();
    let error = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await
        .unwrap_err();
    let PgError::EvidenceResultBinding {
        stage,
        reasons,
        execution_result,
        ..
    } = &error
    else {
        panic!("expected EvidenceResultBinding, got {error:?}");
    };
    assert_eq!(*stage, awr_team_pg::BindingStage::Prepare);
    assert_eq!(
        *reasons,
        vec![
            "declared_output_digest_differs_from_execution_result",
            "artifact_digest_differs_from_execution_result"
        ]
    );
    assert_eq!(execution_result, "ffffffffffff");
    assert_eq!(
        f.guards().await,
        0,
        "a refused prepare leaves no intent or guard behind"
    );
}

// An already prepared integration holds the target guard. When its evidence stops binding to the execution result, the
// refusal says so with the revalidation guidance (reject the prepared intent first), not the prepare guidance (AWR-TFQ-016).
#[tokio::test]
async fn a_prepared_integration_whose_evidence_stops_binding_gets_the_revalidation_guidance() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let execution: String = f
        .admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0);
    f.admin
        .execute(
            "UPDATE awr_team.executions SET result_digest=$1 WHERE id=$2",
            &[&"f".repeat(64), &execution],
        )
        .await
        .unwrap();
    let error = f
        .store
        .lease_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.lease_request("lease-after-drift", id),
        )
        .await
        .unwrap_err();
    let PgError::EvidenceResultBinding { stage, .. } = &error else {
        panic!("expected EvidenceResultBinding, got {error:?}");
    };
    assert_eq!(*stage, awr_team_pg::BindingStage::Revalidate);
    assert_eq!(
        f.guards().await,
        1,
        "the prepared intent keeps its target guard until it is rejected"
    );
}

// Integration prepare names only the output digest relations. An input digest that differs between the execution and
// the evidence (the early input check judged it at open and at approval, so this means the execution record changed
// afterwards) still ends in the generic EvidenceInvalid there, as the settlement reference says (AWR-TFQ-016).
#[tokio::test]
async fn prepare_ends_an_input_digest_mismatch_in_the_generic_refusal() {
    let f = setup_integration().await;
    let execution: String = f
        .admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0);
    f.admin
        .execute(
            "UPDATE awr_team.executions SET input_digest=$1 WHERE id=$2",
            &[&"d".repeat(64), &execution],
        )
        .await
        .unwrap();
    let error = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(error, PgError::EvidenceInvalid),
        "an input mismatch is not named at prepare: {error:?}"
    );
    assert_eq!(
        f.guards().await,
        0,
        "a refused prepare leaves no intent or guard behind"
    );
}

#[tokio::test]
async fn forged_missing_or_caller_declared_eligibility_never_creates_an_intent() {
    let f = setup_integration().await;
    for (i, field) in [
        "evidence_id",
        "review_round_id",
        "review_decision_id",
        "candidate_digest",
        "selection_version",
    ]
    .iter()
    .enumerate()
    {
        let mut value = json!(f.request);
        value["request_id"] = json!(format!("forged-{i}"));
        value[*field] = json!(if *field == "candidate_digest" {
            "f".repeat(64)
        } else if *field == "selection_version" {
            "2".into()
        } else {
            "absent".into()
        });
        assert!(
            f.store
                .prepare_integration(
                    TENANT,
                    PROJECT,
                    SUPERVISOR,
                    serde_json::from_value(value).unwrap()
                )
                .await
                .is_err()
        );
        assert_eq!(f.guards().await, 0);
    }
    let original: Value = f
        .admin
        .query_one(
            "SELECT payload_json FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0);
    f.admin.execute("UPDATE awr_team.evidence SET payload_json=payload_json-'delivery_candidate_digest' WHERE id=$1",&[&f.request.evidence_id]).await.unwrap();
    assert!(matches!(
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    f.admin
        .execute(
            "UPDATE awr_team.evidence SET payload_json=$1 WHERE id=$2",
            &[&original, &f.request.evidence_id],
        )
        .await
        .unwrap();
    f.admin.batch_execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,provenance,source}','\"caller_declared\"')").await.unwrap();
    assert!(matches!(
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    f.admin
        .batch_execute("DELETE FROM awr_team.delivery_fact_heads")
        .await
        .unwrap();
    assert!(matches!(
        f.store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(f.guards().await, 0);
    let mut value = json!(f.request);
    value["approved"] = json!(true);
    assert!(serde_json::from_value::<PrepareDeliveryIntegration>(value).is_err());
}

#[tokio::test]
async fn delegation_record_changes_and_rotated_worker_identity_refuse_old_lease() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let original: Value = f
        .admin
        .query_one(
            "SELECT body_json FROM awr_team.agent_authorizations WHERE id='grant-supervisor'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    f.admin.batch_execute("UPDATE awr_team.agent_authorizations SET body_json=jsonb_set(body_json,'{expires_at_ms}','9007199254740991') WHERE id='grant-supervisor'").await.unwrap();
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request(
                    "changed-delegation",
                    id,
                    lease["lease_id"].as_str().unwrap()
                )
            )
            .await,
        Err(PgError::Forbidden)
    ));
    f.admin
        .execute(
            "UPDATE awr_team.agent_authorizations SET body_json=$1 WHERE id='grant-supervisor'",
            &[&original],
        )
        .await
        .unwrap();
    let rotated =
        "awr1.integration-worker.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    f.admin
        .execute(
            "UPDATE awr_team.credentials SET secret_hash=$1 WHERE id='integration-worker'",
            &[&workstream_credential_hash(rotated).unwrap()],
        )
        .await
        .unwrap();
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                rotated,
                f.dispatch_request("rotated-worker", id, lease["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::Forbidden)
    ));
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn target_guard_is_tenant_wide_while_other_project_intents_remain_hidden() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    // Seed only persistence preconditions in a second synthetic project. Its
    // ownership conflict is checked through the real non-owner RLS role.
    f.admin.batch_execute("INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('reader-tenant','other-project','other','team','epoch-other','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES('reader-tenant','other-project','other-work','other-work');
        INSERT INTO awr_team.delivery_connectors(tenant_id,project_id,id,scope_id,work_id,workstream_id,provider,resource,principal_actor_id,principal_client_id,
            fact_source,version,coordinator_epoch,enabled,configured_by_actor_id)
        SELECT tenant_id,'other-project',id,scope_id,'other-work',workstream_id,provider,resource,principal_actor_id,principal_client_id,
            fact_source,version,'epoch-other',enabled,configured_by_actor_id FROM awr_team.delivery_connectors;
        INSERT INTO awr_team.delivery_integration_intents(tenant_id,project_id,id,work_id,connector_id,request_json,eligibility_json,eligibility_digest,
            issuer_credential_id,issuer_secret_hash,issuer_authority_binding,state)
        SELECT tenant_id,'other-project','other-intent','other-work',connector_id,request_json,eligibility_json,eligibility_digest,
            issuer_credential_id,issuer_secret_hash,issuer_authority_binding,'prepared' FROM awr_team.delivery_integration_intents;").await.unwrap();
    let (mut client, connection) = f.config.connect(tokio_postgres::NoTls).await.unwrap();
    let driver = tokio::spawn(async move { connection.await.unwrap() });
    let tx = client.transaction().await.unwrap();
    tx.execute(
        "SELECT set_config('awr.tenant_id',$1,true),set_config('awr.project_id',$2,true)",
        &[&TENANT, &"other-project"],
    )
    .await
    .unwrap();
    let visible: i64 = tx
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_integration_target_guards",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(visible, 0);
    let acquired=tx.execute("INSERT INTO awr_team.delivery_integration_target_guards(tenant_id,resource,reference,project_id,intent_id)
        VALUES($1,$2,'main','other-project','other-intent') ON CONFLICT(tenant_id,resource,reference) DO NOTHING",&[&TENANT,&RESOURCE]).await.unwrap();
    assert_eq!(acquired, 0);
    tx.commit().await.unwrap();
    drop(client);
    driver.await.unwrap();
    let original: String = f
        .admin
        .query_one(
            "SELECT intent_id FROM awr_team.delivery_integration_target_guards",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(original, id);
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn pre_dispatch_observation_and_task_recovery_block_cannot_authorize_an_effect() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let before = f
        .ingest_record(
            "before-dispatch",
            f.observation(id, IntegrationOutcome::Applied),
        )
        .await;
    let lease = f.leased(id).await;
    f.admin
        .batch_execute("UPDATE awr_team.work_runtime SET recovery_blocked=true WHERE work_id='a'")
        .await
        .unwrap();
    assert!(matches!(
        f.store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request("blocked", id, lease["lease_id"].as_str().unwrap())
            )
            .await,
        Err(PgError::RecoveryBlocked)
    ));
    f.admin
        .batch_execute("UPDATE awr_team.work_runtime SET recovery_blocked=false WHERE work_id='a'")
        .await
        .unwrap();
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    assert!(matches!(
        f.store
            .confirm_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.confirm_request("old-observation", id, &before)
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(f.guards().await, 1);
}

#[tokio::test]
async fn a_bound_post_dispatch_rejection_resolves_only_the_original_effect() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.dispatched(id, lease["lease_id"].as_str().unwrap()).await;
    let fact = f
        .ingest_record("rejected", f.observation(id, IntegrationOutcome::Rejected))
        .await;
    let receipt = f
        .store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("rejection", id, &fact),
        )
        .await
        .unwrap();
    assert_eq!(receipt["data"]["state"], "rejected");
    assert_eq!(f.guards().await, 0);
    assert!(matches!(
        f.store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request("retry-rejected", id)
            )
            .await,
        Err(PgError::RecoveryBlocked)
    ));
    let mut new = f.request.clone();
    new.request_id = "separate-request".into();
    let next = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, new)
        .await
        .unwrap();
    assert_ne!(next["data"]["integration_id"], id);
}

#[tokio::test]
async fn expiry_during_dispatch_rolls_back_receipt_audit_and_permit() {
    let f = setup_integration().await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    f.admin.batch_execute("CREATE FUNCTION awr_team.delay_integration_dispatch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
        IF NEW.event_type='delivery.integration.dispatch' THEN PERFORM pg_sleep(0.15); END IF; RETURN NEW; END $$;
        CREATE TRIGGER delay_integration_dispatch BEFORE INSERT ON awr_team.events FOR EACH ROW EXECUTE FUNCTION awr_team.delay_integration_dispatch();").await.unwrap();
    for (i, credential) in [
        Some("integration-supervisor"),
        Some("integration-worker"),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(credential) = credential {
            f.admin.execute("UPDATE awr_team.credentials SET expires_at=clock_timestamp()+interval '0.1 second' WHERE id=$1",&[&credential]).await.unwrap();
        } else {
            f.admin.execute("UPDATE awr_team.delivery_integration_intents SET lease_expires_at=clock_timestamp()+interval '0.1 second' WHERE id=$1",&[&id]).await.unwrap();
        }
        let result = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request(
                    &format!("expiry-boundary-{i}"),
                    id,
                    lease["lease_id"].as_str().unwrap(),
                ),
            )
            .await;
        assert!(matches!(
            result,
            Err(PgError::Forbidden) | Err(PgError::LeaseExpired)
        ));
        f.admin
            .batch_execute("UPDATE awr_team.credentials SET expires_at=NULL")
            .await
            .unwrap();
        let state: String = f
            .admin
            .query_one(
                "SELECT state FROM awr_team.delivery_integration_intents WHERE id=$1",
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(state, "leased");
        let recorded: i64 = f
            .admin
            .query_one(
                "SELECT count(*) FROM awr_team.delivery_sync_requests WHERE request_id=$1",
                &[&format!("expiry-boundary-{i}")],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(recorded, 0);
        let events:i64=f.admin.query_one("SELECT count(*) FROM awr_team.events WHERE event_type='delivery.integration.dispatch'",&[]).await.unwrap().get(0);
        assert_eq!(events, 0);
        assert_eq!(f.guards().await, 1);
    }
}
