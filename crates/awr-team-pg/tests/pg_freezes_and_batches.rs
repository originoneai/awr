#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;

use awr_team_pg::{
    BatchShardingStore, BatchState, BatchStopCondition, ClaimShardRequest, CreateBatchRequest,
    DEFAULT_ACTIVE_STALE_MS, DEFAULT_PROGRESS_GAP_MS, DEFAULT_WAIT_REVIEW_MS,
    FalsePositiveObservation, FreezeScopeKind, FreezeStatus, FreezeTriggerKind, HealthSignals,
    HealthThresholds, ImportStore, PgError, ReadStore, ReportShardRequest, ShardBoundarySpec,
    ShardOutcome, ShardState, TeamStore, UnfreezeRequest, VerificationReceipt,
    VerifyAggregationRequest, WriteFreezeRequest, WriteFreezeStore, compute_input_manifest_digest,
    summarize_false_positives,
};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Barrier;
use tokio_postgres::Client;

const TENANT: &str = "tenant-b2b";
const PROJECT_A: &str = "proj-b2b-a";
const PROJECT_B: &str = "proj-b2b-b";
const ACTOR: &str = "actor-op";

async fn seed_two_projects(admin: &Client) {
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES('tenant-b2b','B2B','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
               VALUES('tenant-b2b','actor-op','human','Operator','active'),
                     ('tenant-b2b','worker-1','agent','Worker 1','active'),
                     ('tenant-b2b','worker-2','agent','Worker 2','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
               VALUES('tenant-b2b','proj-b2b-a','alpha','team','ep-a','active'),
                     ('tenant-b2b','proj-b2b-b','beta','team','ep-b','active');
             INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status)
               VALUES('tenant-b2b','proj-b2b-a','main','main','active'),
                     ('tenant-b2b','proj-b2b-b','main','main','active');
             INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
               VALUES('tenant-b2b','proj-b2b-a','W-PARENT','W-PARENT'),
                     ('tenant-b2b','proj-b2b-a','W-OTHER','W-OTHER'),
                     ('tenant-b2b','proj-b2b-b','W-PARENT','W-PARENT');",
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn scoped_freezes_block_targeted_writes_allow_reads_and_require_verified_unfreeze() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_two_projects(&admin).await;
    let app_cfg = common::with_app_role(&common::test_config(), &db);
    let freezes = WriteFreezeStore::from_config(app_cfg.clone());
    let read_store = ReadStore::from_config(app_cfg.clone());

    // 1. Work-scope freeze blocks W-PARENT writes, allows W-OTHER writes and read-only queries.
    let work_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "W-PARENT".into(),
            trigger_kind: FreezeTriggerKind::UnknownExternalEffect,
            reason: "Unconfirmed billing API call".into(),
            release_condition: "Reconcile billing idempotency key #88".into(),
            frozen_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert_eq!(work_freeze.status, FreezeStatus::Active);
    assert!(matches!(
        freezes
            .check_write_allowed_pool(TENANT, PROJECT_A, Some("ws-1"), Some("W-PARENT"), &[])
            .await,
        Err(PgError::ProjectNotAvailable)
    ));
    freezes
        .check_write_allowed_pool(TENANT, PROJECT_A, Some("ws-1"), Some("W-OTHER"), &[])
        .await
        .unwrap();
    // Read-only queries remain permitted while frozen.
    assert_eq!(
        freezes
            .list_active_freezes(TENANT, PROJECT_A)
            .await
            .unwrap()
            .len(),
        1
    );
    let events = read_store
        .list_events(TENANT, PROJECT_A, None, 10)
        .await
        .unwrap();
    assert!(!events.events.is_empty());

    // 2. Resource-scope freeze blocks exact & nested resource writes while allowing siblings.
    let res_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            scope_kind: FreezeScopeKind::Resource,
            target_id: "src/auth".into(),
            trigger_kind: FreezeTriggerKind::ContractViolation,
            reason: "Auth schema mismatch".into(),
            release_condition: "Approve auth migration PR".into(),
            frozen_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert!(matches!(
        freezes
            .check_write_allowed_pool(
                TENANT,
                PROJECT_A,
                Some("ws-1"),
                Some("W-OTHER"),
                &["src/auth/login.rs"]
            )
            .await,
        Err(PgError::ProjectNotAvailable)
    ));
    freezes
        .check_write_allowed_pool(
            TENANT,
            PROJECT_A,
            Some("ws-1"),
            Some("W-OTHER"),
            &["src/billing/invoice.rs"],
        )
        .await
        .unwrap();

    // 3. Workstream-scope freeze blocks writes in ws-2, allows ws-1.
    let ws_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            scope_kind: FreezeScopeKind::Workstream,
            target_id: "ws-2".into(),
            trigger_kind: FreezeTriggerKind::AuthorityChange,
            reason: "Owner transfer in progress".into(),
            release_condition: "Confirm new workstream lead".into(),
            frozen_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert!(matches!(
        freezes
            .check_write_allowed_pool(TENANT, PROJECT_A, Some("ws-2"), Some("W-OTHER"), &[])
            .await,
        Err(PgError::ProjectNotAvailable)
    ));
    freezes
        .check_write_allowed_pool(TENANT, PROJECT_A, Some("ws-1"), Some("W-OTHER"), &[])
        .await
        .unwrap();

    // 4. Project-scope freeze blocks every scope in PROJECT_A, never PROJECT_B.
    let proj_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            scope_kind: FreezeScopeKind::Project,
            target_id: PROJECT_A.into(),
            trigger_kind: FreezeTriggerKind::Manual,
            reason: "Maintenance window".into(),
            release_condition: "Post-maintenance smoke green".into(),
            frozen_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert!(matches!(
        freezes
            .check_write_allowed_pool(TENANT, PROJECT_A, Some("ws-1"), Some("W-OTHER"), &[])
            .await,
        Err(PgError::ProjectNotAvailable)
    ));
    freezes
        .check_write_allowed_pool(TENANT, PROJECT_B, Some("ws-1"), Some("W-PARENT"), &[])
        .await
        .unwrap();

    // 5. Unfreeze MUST reject mismatched condition or missing evidence.
    assert!(matches!(
        freezes
            .unfreeze(&UnfreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                freeze_id: proj_freeze.freeze_id.clone(),
                unfrozen_by_actor_id: ACTOR.into(),
                verification_receipt: VerificationReceipt {
                    verified_condition: "Wrong condition".into(),
                    evidence_ref: "evidence://smoke-1".into(),
                    verified_by_actor_id: ACTOR.into(),
                    summary: None,
                    evidence_digest: None,
                },
            })
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert!(matches!(
        freezes
            .unfreeze(&UnfreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                freeze_id: proj_freeze.freeze_id.clone(),
                unfrozen_by_actor_id: ACTOR.into(),
                verification_receipt: VerificationReceipt {
                    verified_condition: "Post-maintenance smoke green".into(),
                    evidence_ref: "   ".into(),
                    verified_by_actor_id: ACTOR.into(),
                    summary: None,
                    evidence_digest: None,
                },
            })
            .await,
        Err(PgError::EvidenceInvalid)
    ));

    // 6. Unfreeze succeeds with matching condition + valid evidence.
    for (freeze_id, condition) in [
        (&proj_freeze.freeze_id, "Post-maintenance smoke green"),
        (&ws_freeze.freeze_id, "Confirm new workstream lead"),
        (&res_freeze.freeze_id, "Approve auth migration PR"),
        (
            &work_freeze.freeze_id,
            "Reconcile billing idempotency key #88",
        ),
    ] {
        let lifted = freezes
            .unfreeze(&UnfreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                freeze_id: freeze_id.clone(),
                unfrozen_by_actor_id: ACTOR.into(),
                verification_receipt: VerificationReceipt {
                    verified_condition: condition.into(),
                    evidence_ref: format!("evidence://{freeze_id}"),
                    verified_by_actor_id: ACTOR.into(),
                    summary: Some("Verified cleanly".into()),
                    evidence_digest: None,
                },
            })
            .await
            .unwrap();
        assert_eq!(lifted.status, FreezeStatus::Unfrozen);
        assert_eq!(lifted.version, 2);
        assert!(lifted.unfrozen_at_unix_ms.is_some());
    }

    assert!(
        freezes
            .list_active_freezes(TENANT, PROJECT_A)
            .await
            .unwrap()
            .is_empty()
    );
    freezes
        .check_write_allowed_pool(
            TENANT,
            PROJECT_A,
            Some("ws-2"),
            Some("W-PARENT"),
            &["src/auth/login.rs"],
        )
        .await
        .unwrap();

    // 7. ImportStore::freeze -> ImportStore::unfreeze requires valid receipt and emits project.unfrozen.
    let imports = ImportStore::from_config(app_cfg.clone());
    let team = TeamStore::from_config(app_cfg);
    imports.freeze(TENANT, PROJECT_A).await.unwrap();
    // Active writes fail while project is frozen.
    assert!(matches!(
        team.execute(awr_team_pg::CommandRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            actor_id: ACTOR.into(),
            client_id: "cli".into(),
            request_id: "blocked-while-frozen".into(),
            op: "work.touch".into(),
            args: json!({"work_id": "W-PARENT", "scope_id": "main"}),
        })
        .await,
        Err(PgError::ProjectNotAvailable)
    ));
    // Reject empty receipt on ImportStore::unfreeze.
    assert!(matches!(
        imports
            .unfreeze(
                TENANT,
                PROJECT_A,
                ACTOR,
                "Resume after audit",
                &VerificationReceipt {
                    verified_condition: "".into(),
                    evidence_ref: "evidence://audit".into(),
                    verified_by_actor_id: ACTOR.into(),
                    summary: None,
                    evidence_digest: None,
                },
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
    // Valid re-verification lifts project status back to active and logs project.unfrozen.
    imports
        .unfreeze(
            TENANT,
            PROJECT_A,
            ACTOR,
            "Audit passed and state verified",
            &VerificationReceipt {
                verified_condition: "All pending exports reconciled".into(),
                evidence_ref: "evidence://audit-passed".into(),
                verified_by_actor_id: ACTOR.into(),
                summary: Some("Zero divergence".into()),
                evidence_digest: None,
            },
        )
        .await
        .unwrap();
    let unfrozen_events: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.events
             WHERE tenant_id=$1 AND project_id=$2 AND event_type='project.unfrozen' AND actor_id=$3",
            &[&TENANT, &PROJECT_A, &ACTOR],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(unfrozen_events, 1);
    let status: String = admin
        .query_one(
            "SELECT status FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &PROJECT_A],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(status, "active");
}

#[tokio::test]
async fn batch_sharding_enforces_partition_concurrency_fencing_retry_missing_and_aggregator() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_two_projects(&admin).await;
    let app_cfg = common::with_app_role(&common::test_config(), &db);
    let batches = BatchShardingStore::from_config(app_cfg.clone());

    let keys: Vec<String> = (1..=6).map(|i| format!("k{i}")).collect();

    // 1. Creation rejects overlapping and incomplete shard specifications.
    assert!(
        batches
            .create_batch(&CreateBatchRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                parent_work_id: "W-PARENT".into(),
                input_keys: keys.clone(),
                shard_boundaries: vec![
                    ShardBoundarySpec {
                        shard_id: "s1".into(),
                        input_keys: vec!["k1".into(), "k2".into(), "k3".into()],
                    },
                    ShardBoundarySpec {
                        shard_id: "s2".into(),
                        input_keys: vec!["k3".into(), "k4".into(), "k5".into(), "k6".into()],
                    },
                ],
                concurrency_cap: 2,
                stop_condition: BatchStopCondition::default(),
                created_by_actor_id: ACTOR.into(),
            })
            .await
            .is_err()
    );
    assert!(
        batches
            .create_batch(&CreateBatchRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                parent_work_id: "W-PARENT".into(),
                input_keys: keys.clone(),
                shard_boundaries: vec![
                    ShardBoundarySpec {
                        shard_id: "s1".into(),
                        input_keys: vec!["k1".into(), "k2".into()],
                    },
                    ShardBoundarySpec {
                        shard_id: "s2".into(),
                        input_keys: vec!["k3".into(), "k4".into()],
                    },
                ],
                concurrency_cap: 2,
                stop_condition: BatchStopCondition::default(),
                created_by_actor_id: ACTOR.into(),
            })
            .await
            .is_err()
    );

    // 2. Valid 3-shard batch with concurrency_cap = 2 and max_failed_shards = 2.
    let manifest = batches
        .create_batch(&CreateBatchRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            parent_work_id: "W-PARENT".into(),
            input_keys: keys.clone(),
            shard_boundaries: vec![
                ShardBoundarySpec {
                    shard_id: "s1".into(),
                    input_keys: vec!["k1".into(), "k2".into()],
                },
                ShardBoundarySpec {
                    shard_id: "s2".into(),
                    input_keys: vec!["k3".into(), "k4".into()],
                },
                ShardBoundarySpec {
                    shard_id: "s3".into(),
                    input_keys: vec!["k5".into(), "k6".into()],
                },
            ],
            concurrency_cap: 2,
            stop_condition: BatchStopCondition {
                max_failed_shards: Some(2),
                fail_fast: false,
            },
            created_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert_eq!(
        manifest.input_manifest_digest,
        compute_input_manifest_digest(&keys)
    );
    // Parent work completion MUST fail before aggregation verification passes.
    assert!(matches!(
        batches
            .require_batch_verified_pool(TENANT, PROJECT_A, "W-PARENT")
            .await,
        Err(PgError::CompletionRejected)
    ));

    // 3. Concurrent double-claim on s1: exactly one succeeds, one fails with ClaimHeld.
    let barrier = Arc::new(Barrier::new(2));
    let b1 = barrier.clone();
    let cfg1 = app_cfg.clone();
    let bid1 = manifest.batch_id.clone();
    let t1 = tokio::spawn(async move {
        let store = BatchShardingStore::from_config(cfg1);
        b1.wait().await;
        store
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                batch_id: bid1,
                shard_id: "s1".into(),
                actor_id: "worker-1".into(),
                client_id: "cli-1".into(),
                session_id: "sess-1".into(),
            })
            .await
    });
    let b2 = barrier.clone();
    let cfg2 = app_cfg.clone();
    let bid2 = manifest.batch_id.clone();
    let t2 = tokio::spawn(async move {
        let store = BatchShardingStore::from_config(cfg2);
        b2.wait().await;
        store
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                batch_id: bid2,
                shard_id: "s1".into(),
                actor_id: "worker-2".into(),
                client_id: "cli-2".into(),
                session_id: "sess-2".into(),
            })
            .await
    });
    let (r1, r2) = tokio::join!(t1, t2);
    let results = [r1.unwrap(), r2.unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(PgError::ClaimHeld)))
            .count(),
        1
    );
    let s1_claim = results.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(s1_claim.writer_generation, 1);

    // 4. Concurrency cap = 2 allows s2 to be claimed, then blocks s3.
    let s2_claim_1 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "worker-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-2".into(),
        })
        .await
        .unwrap();
    assert_eq!(s2_claim_1.writer_generation, 1);
    assert!(matches!(
        batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                batch_id: manifest.batch_id.clone(),
                shard_id: "s3".into(),
                actor_id: "worker-1".into(),
                client_id: "cli-1".into(),
                session_id: "sess-3".into(),
            })
            .await,
        Err(PgError::ResourceConflict)
    ));

    // 5. Complete s1 cleanly; verify retry-missing-only forbids re-claiming succeeded s1.
    let s1_done = batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: s1_claim.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k1".into(), "k2".into()]),
            output_digest: Some("sha256:s1-ok".into()),
            failure_reason: None,
        })
        .await
        .unwrap();
    assert_eq!(s1_done.state, ShardState::Succeeded);
    assert_eq!(s1_done.result_generation, Some(1));
    assert!(matches!(
        batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                batch_id: manifest.batch_id.clone(),
                shard_id: "s1".into(),
                actor_id: "worker-1".into(),
                client_id: "cli-1".into(),
                session_id: "sess-retry-s1".into(),
            })
            .await,
        Err(PgError::PreconditionsChanged)
    ));

    // 6. Fail s2 at gen 1, then retry ONLY s2 at gen 2; stale gen 1 zombie report is rejected!
    let s2_failed = batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: s2_claim_1.writer_generation,
            outcome: ShardOutcome::Failed,
            output_keys: None,
            output_digest: None,
            failure_reason: Some("transient timeout".into()),
        })
        .await
        .unwrap();
    assert_eq!(s2_failed.state, ShardState::Failed);

    let s2_claim_2 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "worker-1".into(),
            client_id: "cli-1".into(),
            session_id: "sess-retry-s2".into(),
        })
        .await
        .unwrap();
    assert_eq!(s2_claim_2.writer_generation, 2);

    // Zombie writer from generation 1 tries to report s2 -> rejected with StaleFence!
    assert!(matches!(
        batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_A.into(),
                batch_id: manifest.batch_id.clone(),
                shard_id: "s2".into(),
                expected_writer_generation: 1,
                outcome: ShardOutcome::Succeeded,
                output_keys: Some(vec!["k3".into(), "k4".into()]),
                output_digest: Some("sha256:zombie".into()),
                failure_reason: None,
            })
            .await,
        Err(PgError::StaleFence)
    ));

    // Now test aggregator fail-closed behavior on:
    // (a) 1 omitted key (s2 reports only k3, omitting k4; s3 reports k5, k6)
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: 2,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k3".into()]),
            output_digest: Some("sha256:s2-missing-k4".into()),
            failure_reason: None,
        })
        .await
        .unwrap();
    let s3_claim = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            shard_id: "s3".into(),
            actor_id: "worker-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-s3".into(),
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            shard_id: "s3".into(),
            expected_writer_generation: s3_claim.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k5".into(), "k6".into()]),
            output_digest: Some("sha256:s3-ok".into()),
            failure_reason: None,
        })
        .await
        .unwrap();

    let omitted_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: manifest.batch_id.clone(),
            observed_input_digest: manifest.input_manifest_digest.clone(),
            verified_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert!(!omitted_agg.passed);
    assert!(omitted_agg.manifest_digest_verified);
    assert_eq!(omitted_agg.omitted_keys, vec!["k4".to_owned()]);
    assert!(omitted_agg.duplicate_keys.is_empty());
    assert_eq!(
        batches
            .get_batch(TENANT, PROJECT_A, &manifest.batch_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        BatchState::Open
    );

    // (b) 1 duplicate key in a fresh batch (s2 outputs k2, k3, k4 overlapping s1's k2).
    let dup_batch = batches
        .create_batch(&CreateBatchRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            parent_work_id: "W-OTHER".into(),
            input_keys: vec!["k1".into(), "k2".into(), "k3".into(), "k4".into()],
            shard_boundaries: vec![
                ShardBoundarySpec {
                    shard_id: "s1".into(),
                    input_keys: vec!["k1".into(), "k2".into()],
                },
                ShardBoundarySpec {
                    shard_id: "s2".into(),
                    input_keys: vec!["k3".into(), "k4".into()],
                },
            ],
            concurrency_cap: 2,
            stop_condition: BatchStopCondition::default(),
            created_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    let d1 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: dup_batch.batch_id.clone(),
            shard_id: "s1".into(),
            actor_id: "worker-1".into(),
            client_id: "cli-1".into(),
            session_id: "sess-d1".into(),
        })
        .await
        .unwrap();
    let d2 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: dup_batch.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "worker-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-d2".into(),
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: dup_batch.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: d1.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k1".into(), "k2".into()]),
            output_digest: Some("sha256:d1".into()),
            failure_reason: None,
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: dup_batch.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: d2.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k2".into(), "k3".into(), "k4".into()]),
            output_digest: Some("sha256:d2-dup".into()),
            failure_reason: None,
        })
        .await
        .unwrap();
    let dup_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: dup_batch.batch_id.clone(),
            observed_input_digest: dup_batch.input_manifest_digest.clone(),
            verified_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert!(!dup_agg.passed);
    assert_eq!(dup_agg.duplicate_keys, vec!["k2".to_owned()]);
    assert!(dup_agg.omitted_keys.is_empty());

    // (c) Clean batch: input-drift digest mismatch fails closed; matching digest passes & unlocks parent!
    let clean_keys = vec!["a1".into(), "a2".into(), "a3".into(), "a4".into()];
    let clean_batch = batches
        .create_batch(&CreateBatchRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            parent_work_id: "W-PARENT".into(),
            input_keys: clean_keys.clone(),
            shard_boundaries: vec![
                ShardBoundarySpec {
                    shard_id: "s1".into(),
                    input_keys: vec!["a1".into(), "a2".into()],
                },
                ShardBoundarySpec {
                    shard_id: "s2".into(),
                    input_keys: vec!["a3".into(), "a4".into()],
                },
            ],
            concurrency_cap: 2,
            stop_condition: BatchStopCondition {
                max_failed_shards: Some(1),
                fail_fast: true,
            },
            created_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    let c1 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: clean_batch.batch_id.clone(),
            shard_id: "s1".into(),
            actor_id: "worker-1".into(),
            client_id: "cli-1".into(),
            session_id: "sess-c1".into(),
        })
        .await
        .unwrap();
    let c2 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: clean_batch.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "worker-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-c2".into(),
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: clean_batch.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: c1.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["a1".into(), "a2".into()]),
            output_digest: Some("sha256:c1".into()),
            failure_reason: None,
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: clean_batch.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: c2.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["a3".into(), "a4".into()]),
            output_digest: Some("sha256:c2".into()),
            failure_reason: None,
        })
        .await
        .unwrap();

    // Drift digest fails closed.
    let drift_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: clean_batch.batch_id.clone(),
            observed_input_digest: "0".repeat(64),
            verified_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert!(!drift_agg.passed);
    assert!(!drift_agg.manifest_digest_verified);
    assert!(matches!(
        batches
            .require_batch_verified_pool(TENANT, PROJECT_B, "W-PARENT")
            .await,
        Err(PgError::CompletionRejected)
    ));

    // Exact manifest digest passes and unlocks parent work completion.
    let ok_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: clean_batch.batch_id.clone(),
            observed_input_digest: clean_batch.input_manifest_digest.clone(),
            verified_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    assert!(ok_agg.passed);
    assert!(ok_agg.manifest_digest_verified);
    assert!(ok_agg.omitted_keys.is_empty());
    assert!(ok_agg.duplicate_keys.is_empty());
    assert!(ok_agg.stale_generation_rejections.is_empty());
    assert_eq!(ok_agg.receipt_digest.len(), 64);

    let verified_receipts = batches
        .require_batch_verified_pool(TENANT, PROJECT_B, "W-PARENT")
        .await
        .unwrap();
    assert_eq!(verified_receipts.len(), 1);
    assert_eq!(verified_receipts[0].aggregation_id, ok_agg.aggregation_id);

    // Immutable aggregation receipts cannot be modified or deleted.
    assert!(
        admin
            .execute(
                "UPDATE awr_team.batch_aggregations SET passed=false WHERE aggregation_id=$1",
                &[&ok_agg.aggregation_id],
            )
            .await
            .is_err()
    );
    assert!(
        admin
            .execute(
                "DELETE FROM awr_team.batch_aggregations WHERE aggregation_id=$1",
                &[&ok_agg.aggregation_id],
            )
            .await
            .is_err()
    );

    // 7. Stop condition (max_failed_shards = 1) halts new shard claims immediately after 1 failure.
    let stop_batch = batches
        .create_batch(&CreateBatchRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            parent_work_id: "W-PARENT".into(),
            input_keys: vec!["z1".into(), "z2".into()],
            shard_boundaries: vec![
                ShardBoundarySpec {
                    shard_id: "s1".into(),
                    input_keys: vec!["z1".into()],
                },
                ShardBoundarySpec {
                    shard_id: "s2".into(),
                    input_keys: vec!["z2".into()],
                },
            ],
            concurrency_cap: 2,
            stop_condition: BatchStopCondition {
                max_failed_shards: Some(1),
                fail_fast: false,
            },
            created_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    let sc1 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: stop_batch.batch_id.clone(),
            shard_id: "s1".into(),
            actor_id: "worker-1".into(),
            client_id: "cli-1".into(),
            session_id: "sess-sc1".into(),
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_B.into(),
            batch_id: stop_batch.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: sc1.writer_generation,
            outcome: ShardOutcome::Failed,
            output_keys: None,
            output_digest: None,
            failure_reason: Some("fatal error".into()),
        })
        .await
        .unwrap();
    assert!(matches!(
        batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT_B.into(),
                batch_id: stop_batch.batch_id.clone(),
                shard_id: "s2".into(),
                actor_id: "worker-2".into(),
                client_id: "cli-2".into(),
                session_id: "sess-sc2".into(),
            })
            .await,
        Err(PgError::PreconditionsChanged)
    ));
}

#[tokio::test]
async fn rls_cross_project_isolation_covers_all_v73_tables() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_two_projects(&admin).await;
    let app_cfg = common::with_app_role(&common::test_config(), &db);
    let freezes = WriteFreezeStore::from_config(app_cfg.clone());
    let batches = BatchShardingStore::from_config(app_cfg.clone());

    let frz = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "W-PARENT".into(),
            trigger_kind: FreezeTriggerKind::Manual,
            reason: "Project A only".into(),
            release_condition: "Verify A".into(),
            frozen_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    let batch = batches
        .create_batch(&CreateBatchRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            parent_work_id: "W-OTHER".into(),
            input_keys: vec!["x1".into()],
            shard_boundaries: vec![ShardBoundarySpec {
                shard_id: "s1".into(),
                input_keys: vec!["x1".into()],
            }],
            concurrency_cap: 1,
            stop_condition: BatchStopCondition::default(),
            created_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();
    let claim = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s1".into(),
            actor_id: "worker-1".into(),
            client_id: "cli-1".into(),
            session_id: "sess-1".into(),
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: claim.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["x1".into()]),
            output_digest: Some("sha256:x1".into()),
            failure_reason: None,
        })
        .await
        .unwrap();
    batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT_A.into(),
            batch_id: batch.batch_id.clone(),
            observed_input_digest: batch.input_manifest_digest.clone(),
            verified_by_actor_id: ACTOR.into(),
        })
        .await
        .unwrap();

    // Scoped as PROJECT_B under awr_app, ZERO rows from PROJECT_A are visible across all 4 tables.
    let mut app = common::connect_config(&app_cfg).await;
    let tx = app.transaction().await.unwrap();
    tx.execute(
        "SELECT set_config('awr.tenant_id',$1,true), set_config('awr.project_id',$2,true)",
        &[&TENANT, &PROJECT_B],
    )
    .await
    .unwrap();
    for table in [
        "write_freezes",
        "batch_manifests",
        "batch_shards",
        "batch_aggregations",
    ] {
        let count: i64 = tx
            .query_one(&format!("SELECT count(*) FROM awr_team.{table}"), &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(count, 0, "PROJECT_B leaked rows from awr_team.{table}");
    }
    tx.commit().await.unwrap();

    // High-level stores scoped to PROJECT_B also see nothing from PROJECT_A.
    assert!(
        freezes
            .get_freeze(TENANT, PROJECT_B, &frz.freeze_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        batches
            .get_batch(TENANT, PROJECT_B, &batch.batch_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn work_list_history_filter_pagination_and_decision_linked_deprecation() {
    let (_guard, admin, _db, store) = fixture::setup().await;
    // Add 3 extra works to stream alpha: one active, one archived, one cancelled.
    admin
        .batch_execute(
            "INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
             SELECT tenant_id,project_id,w.id,w.id
             FROM awr_team.work_items, (VALUES ('a2'),('a-arch'),('a-canc')) AS w(id)
             WHERE awr_team.work_items.id='a';
             INSERT INTO awr_team.work_contracts(tenant_id,project_id,snapshot_id,scope_id,work_id,contract_hash,definition_state,title,contract_json)
             SELECT tenant_id,project_id,snapshot_id,scope_id,w.id,contract_hash,w.state,w.title,contract_json
             FROM awr_team.work_contracts,
               (VALUES ('a2','enabled','Second active task'),
                       ('a-arch','archived','Archived legacy task'),
                       ('a-canc','cancelled','Cancelled legacy task')) AS w(id,state,title)
             WHERE work_id='a';
             INSERT INTO awr_team.workstream_snapshot_ownership(tenant_id,project_id,snapshot_id,scope_id,work_id,workstream_id,ownership_version)
             SELECT tenant_id,project_id,snapshot_id,scope_id,w.id,workstream_id,ownership_version
             FROM awr_team.workstream_snapshot_ownership, (VALUES ('a2'),('a-arch'),('a-canc')) AS w(id)
             WHERE work_id='a';",
        )
        .await
        .unwrap();

    // Recording deprecation on an active work fails closed.
    let active_dep_err = store
        .record_work_deprecation(
            fixture::TENANT,
            fixture::PROJECT,
            "a",
            "DEC-001",
            Some("a2"),
        )
        .await;
    assert!(
        matches!(active_dep_err, Err(PgError::PreconditionsChanged)),
        "expected PreconditionsChanged for active work deprecation, got: {active_dep_err:?}"
    );

    // Recording deprecation on retired works succeeds and ties them to their governing decisions.
    let dep_arch = store
        .record_work_deprecation(
            fixture::TENANT,
            fixture::PROJECT,
            "a-arch",
            "DEC-042",
            Some("a2"),
        )
        .await
        .unwrap();
    assert_eq!(dep_arch.deprecation_decision_id, "DEC-042");
    assert_eq!(dep_arch.superseded_by_work_id.as_deref(), Some("a2"));

    let dep_canc = store
        .record_work_deprecation(fixture::TENANT, fixture::PROJECT, "a-canc", "DEC-043", None)
        .await
        .unwrap();
    assert_eq!(dep_canc.deprecation_decision_id, "DEC-043");
    assert_eq!(dep_canc.superseded_by_work_id, None);

    // include_history = false excludes archived and cancelled from BOTH items and total!
    // Stream alpha has active works: a, a2, c (3 active); plus archived a-arch and cancelled a-canc (total 5).
    let mut active_q = fixture::query("work.list");
    active_q.limit = Some(2);
    let page1 = store
        .list_work_with_history(
            fixture::TENANT,
            fixture::PROJECT,
            fixture::A,
            active_q,
            false,
        )
        .await
        .unwrap();
    assert_eq!(page1["include_history"], false);
    assert_eq!(page1["data"]["total"], 3);
    assert_eq!(page1["data"]["items"].as_array().unwrap().len(), 2);
    let cursor1 = page1["data"]["next_cursor"].as_str().unwrap().to_owned();

    // Replaying an active-only cursor with include_history = true must fail (CursorExpired).
    let mut cross_mode = fixture::query("work.list");
    cross_mode.limit = Some(2);
    cross_mode.cursor = Some(cursor1.clone());
    assert!(matches!(
        store
            .list_work_with_history(
                fixture::TENANT,
                fixture::PROJECT,
                fixture::A,
                cross_mode,
                true
            )
            .await,
        Err(PgError::CursorExpired)
    ));

    // Page 2 with include_history = false completes active items with no archived/cancelled rows.
    let mut page2_q = fixture::query("work.list");
    page2_q.limit = Some(2);
    page2_q.cursor = Some(cursor1);
    let page2 = store
        .list_work_with_history(
            fixture::TENANT,
            fixture::PROJECT,
            fixture::A,
            page2_q,
            false,
        )
        .await
        .unwrap();
    assert_eq!(page2["data"]["total"], 3);
    assert!(page2["data"]["next_cursor"].is_null());
    let active_ids: Vec<&str> = page1["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2["data"]["items"].as_array().unwrap().iter())
        .map(|item| item["work_id"].as_str().unwrap())
        .collect();
    assert_eq!(active_ids, vec!["a", "a2", "c"]);
    assert!(
        page1["data"]["items"][0]
            .get("deprecation_decision_id")
            .is_none()
    );

    // include_history = true returns all 5 items (including archived + cancelled) with deprecation metadata!
    let mut all_q = fixture::query("work.list");
    all_q.limit = Some(20);
    let all = store
        .list_work_with_history(fixture::TENANT, fixture::PROJECT, fixture::A, all_q, true)
        .await
        .unwrap();
    assert_eq!(all["include_history"], true);
    assert_eq!(all["data"]["total"], 5);
    let all_items = all["data"]["items"].as_array().unwrap();
    assert_eq!(all_items.len(), 5);
    let arch = all_items.iter().find(|i| i["work_id"] == "a-arch").unwrap();
    assert_eq!(arch["deprecation_decision_id"], "DEC-042");
    assert_eq!(arch["superseded_by_work_id"], "a2");
    let canc = all_items.iter().find(|i| i["work_id"] == "a-canc").unwrap();
    assert_eq!(canc["deprecation_decision_id"], "DEC-043");
    assert!(canc.get("superseded_by_work_id").is_none());
}

#[tokio::test]
async fn team_stale_threshold_boundaries_and_false_positive_tracking_never_mutate_claims() {
    let (_guard, admin, _db, store) = fixture::setup().await;
    fixture::enable_writes(&admin).await;

    // Acquire a real claim so we can assert zero claim/runtime mutation across observations.
    let prepared = fixture::prepare(&store, fixture::A, "a").await;
    let take = fixture::command(
        &prepared,
        "claim-for-health",
        "claim.acquire",
        json!({
            "session_id": "session-a",
            "expected_session_version": "1",
            "ttl_seconds": 3600,
            "expected_work_version": prepared["data"]["runtime"]["work_version"].as_str().unwrap_or("0")
        }),
    );
    store
        .commands()
        .execute(fixture::TENANT, fixture::PROJECT, fixture::A, take)
        .await
        .unwrap();

    let rev_before: i64 = admin
        .query_one(
            "SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
            &[&fixture::TENANT, &fixture::PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    let active_claims_before: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.claims WHERE work_id='a' AND state='active'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(active_claims_before, 1);

    let defaults = HealthThresholds::default();
    assert_eq!(defaults.active_stale_ms, 15 * 60 * 1000);
    assert_eq!(defaults.progress_gap_ms, 30 * 60 * 1000);
    assert_eq!(defaults.wait_review_ms, 24 * 60 * 60 * 1000);
    assert_eq!(defaults.active_stale_ms, DEFAULT_ACTIVE_STALE_MS);
    assert_eq!(defaults.progress_gap_ms, DEFAULT_PROGRESS_GAP_MS);
    assert_eq!(defaults.wait_review_ms, DEFAULT_WAIT_REVIEW_MS);

    let now: i64 = 10 * DEFAULT_WAIT_REVIEW_MS;
    let base_active = HealthSignals {
        session: Some("active".into()),
        lease_live: Some(true),
        claimed: Some(now - 60 * 60 * 1000),
        ..HealthSignals::default()
    };

    // Boundary 1: 14m59s vs 15m01s activity threshold.
    let mut act_14m59s = base_active.clone();
    act_14m59s.activity = Some(now - (14 * 60 + 59) * 1000);
    act_14m59s.report = Some(now - (14 * 60 + 59) * 1000);
    let eval_14m59s = act_14m59s
        .evaluate_with_thresholds(now, "enabled", &defaults, None)
        .unwrap();
    assert_eq!(eval_14m59s["state"], "activity_without_progress");
    assert_eq!(eval_14m59s["report_stale"], false);
    assert_eq!(eval_14m59s["automatic_release"], false);
    assert_eq!(eval_14m59s["automatic_resume"], false);
    assert_eq!(eval_14m59s["execution_authorized"], false);

    let mut act_15m01s = base_active.clone();
    act_15m01s.activity = Some(now - (15 * 60 + 1) * 1000);
    act_15m01s.report = Some(now - (15 * 60 + 1) * 1000);
    let eval_15m01s = act_15m01s
        .evaluate_with_thresholds(now, "enabled", &defaults, None)
        .unwrap();
    assert_eq!(eval_15m01s["state"], "silent");
    assert_eq!(eval_15m01s["report_stale"], true);
    assert_eq!(eval_15m01s["needs_attention"], true);
    assert_eq!(eval_15m01s["automatic_release"], false);

    // Boundary 2: 29m59s vs 30m01s progress gap threshold.
    let mut prog_29m59s = base_active.clone();
    prog_29m59s.progress = Some(now - (29 * 60 + 59) * 1000);
    prog_29m59s.activity = Some(now - (29 * 60 + 59) * 1000);
    let eval_29m59s = prog_29m59s
        .evaluate_with_thresholds(now, "enabled", &defaults, None)
        .unwrap();
    assert_eq!(eval_29m59s["state"], "progressing");
    assert_eq!(eval_29m59s["needs_attention"], false);

    let mut prog_30m01s = base_active.clone();
    prog_30m01s.progress = Some(now - (30 * 60 + 1) * 1000);
    prog_30m01s.activity = Some(now - (30 * 60 + 1) * 1000);
    let eval_30m01s = prog_30m01s
        .evaluate_with_thresholds(now, "enabled", &defaults, None)
        .unwrap();
    assert_eq!(eval_30m01s["state"], "silent");
    assert_eq!(eval_30m01s["needs_attention"], true);

    // Boundary 3: 23h59m vs 24h01m wait review threshold.
    let mut wait_23h59m = base_active.clone();
    wait_23h59m.open_wait = Some(now - (23 * 60 + 59) * 60 * 1000);
    let eval_23h59m = wait_23h59m
        .evaluate_with_thresholds(now, "enabled", &defaults, None)
        .unwrap();
    assert_eq!(eval_23h59m["state"], "waiting");
    assert_eq!(eval_23h59m["wait_review_due"], false);
    assert_eq!(eval_23h59m["needs_attention"], false);

    let mut wait_24h01m = base_active.clone();
    wait_24h01m.open_wait = Some(now - (24 * 60 + 1) * 60 * 1000);
    let eval_24h01m = wait_24h01m
        .evaluate_with_thresholds(now, "enabled", &defaults, None)
        .unwrap();
    assert_eq!(eval_24h01m["state"], "waiting");
    assert_eq!(eval_24h01m["wait_review_due"], true);
    assert_eq!(eval_24h01m["needs_attention"], true);

    // Custom relaxed thresholds re-classify 30m01s progress as progressing.
    let custom = HealthThresholds {
        active_stale_ms: 20 * 60 * 1000,
        progress_gap_ms: 45 * 60 * 1000,
        wait_review_ms: 48 * 60 * 60 * 1000,
    };
    let eval_custom = prog_30m01s
        .evaluate_with_thresholds(now, "enabled", &custom, None)
        .unwrap();
    assert_eq!(eval_custom["state"], "progressing");
    assert_eq!(eval_custom["thresholds_ms"]["progress"], 45 * 60 * 1000);

    // Invalid thresholds (progress < activity) fail cleanly.
    let invalid = HealthThresholds {
        active_stale_ms: 30 * 60 * 1000,
        progress_gap_ms: 10 * 60 * 1000,
        wait_review_ms: 60 * 1000,
    };
    assert!(
        prog_30m01s
            .evaluate_with_thresholds(now, "enabled", &invalid, None)
            .is_err()
    );

    // False-positive confirmation & dismissal tracking.
    let fp_healthy = FalsePositiveObservation {
        work_id: "a".into(),
        observed_state: "silent".into(),
        confirmed_healthy: true,
        dismissed_at_ms: Some(now),
        confirmed_by_actor_id: Some("operator-1".into()),
        note: Some("Long-running compile still healthy".into()),
    };
    let fp_real_stall = FalsePositiveObservation {
        work_id: "b".into(),
        observed_state: "silent".into(),
        confirmed_healthy: false,
        dismissed_at_ms: None,
        confirmed_by_actor_id: Some("operator-1".into()),
        note: Some("Worker crashed".into()),
    };
    let with_fp = act_15m01s
        .evaluate_with_thresholds(now, "enabled", &defaults, Some(&fp_healthy))
        .unwrap();
    assert_eq!(with_fp["dismissed_as_healthy"], true);
    assert_eq!(with_fp["automatic_release"], false);

    let summary = summarize_false_positives(&[fp_healthy, fp_real_stall]);
    assert_eq!(summary.total, 2);
    assert_eq!(summary.confirmed_healthy, 1);
    assert_eq!(summary.dismissed, 1);
    assert!((summary.false_positive_rate - 0.5).abs() < f64::EPSILON);

    // Verify ZERO mutation on claims or project revision in PostgreSQL!
    let rev_after: i64 = admin
        .query_one(
            "SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
            &[&fixture::TENANT, &fixture::PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    let active_claims_after: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.claims WHERE work_id='a' AND state='active'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(rev_after, rev_before);
    assert_eq!(active_claims_after, active_claims_before);
}
