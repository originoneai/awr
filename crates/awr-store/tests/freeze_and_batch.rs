use awr_core::{Error, Id};
use awr_store::freeze_and_batch::{
    BatchState, BatchStopCondition, ClaimShardRequest, CreateBatchRequest, FreezeScopeKind,
    FreezeStatus, FreezeTriggerKind, PersonalBatchStore, PersonalFreezeStore, ReportShardRequest,
    ShardBoundarySpec, ShardOutcome, ShardState, UnfreezeRequest, VerificationReceipt,
    VerifyAggregationRequest, WriteFreezeRequest, compute_input_manifest_digest,
};
use awr_store::{SCHEMA_VERSION, Store};
use std::fs;
use std::sync::{Arc, Barrier};

#[test]
fn personal_sqlite_freezes_and_batches_preserve_schema_v14_and_doctor() {
    let dir = std::env::temp_dir().join(format!("awr-store-b2b-{}", Id::new()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");

    let mut store = Store::open(&db_path).unwrap();
    let project = store
        .register_project(&dir, "personal", "Personal")
        .unwrap();
    let project_id = project.id.to_string();

    // Scoped freezes work directly on main state.db via additive tables.
    let work_freeze = store
        .freeze_write(&WriteFreezeRequest {
            project_id: project_id.clone(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "W-1".into(),
            trigger_kind: FreezeTriggerKind::UnknownExternalEffect,
            reason: "External command timed out".into(),
            release_condition: "Verify remote side effect absent".into(),
            frozen_by_actor_id: "local-user".into(),
        })
        .unwrap();
    assert_eq!(work_freeze.status, FreezeStatus::Active);
    assert!(matches!(
        store.check_write_allowed(&project_id, None, Some("W-1"), &[]),
        Err(Error::RuleViolation(_))
    ));
    store
        .check_write_allowed(&project_id, None, Some("W-2"), &[])
        .unwrap();

    // Resource freeze blocks nested paths while allowing siblings.
    let res_freeze = store
        .freeze_write(&WriteFreezeRequest {
            project_id: project_id.clone(),
            scope_kind: FreezeScopeKind::Resource,
            target_id: "src/payments".into(),
            trigger_kind: FreezeTriggerKind::Manual,
            reason: "Ledger audit".into(),
            release_condition: "Audit sign-off recorded".into(),
            frozen_by_actor_id: "local-user".into(),
        })
        .unwrap();
    assert!(matches!(
        store.check_write_allowed(&project_id, None, Some("W-2"), &["src/payments/charge.rs"]),
        Err(Error::RuleViolation(_))
    ));
    store
        .check_write_allowed(&project_id, None, Some("W-2"), &["src/ui/button.tsx"])
        .unwrap();

    // Unfreeze rejects wrong condition and succeeds with exact receipt.
    assert!(matches!(
        store.unfreeze_write(&UnfreezeRequest {
            project_id: project_id.clone(),
            freeze_id: work_freeze.freeze_id.clone(),
            unfrozen_by_actor_id: "local-user".into(),
            verification_receipt: VerificationReceipt {
                verified_condition: "Different condition".into(),
                evidence_ref: "evidence://check-1".into(),
                verified_by_actor_id: "local-user".into(),
                summary: None,
                evidence_digest: None,
            },
        }),
        Err(Error::RuleViolation(_))
    ));
    let lifted = store
        .unfreeze_write(&UnfreezeRequest {
            project_id: project_id.clone(),
            freeze_id: work_freeze.freeze_id.clone(),
            unfrozen_by_actor_id: "local-user".into(),
            verification_receipt: VerificationReceipt {
                verified_condition: "Verify remote side effect absent".into(),
                evidence_ref: "evidence://check-1".into(),
                verified_by_actor_id: "local-user".into(),
                summary: Some("Confirmed zero side effect".into()),
                evidence_digest: None,
            },
        })
        .unwrap();
    assert_eq!(lifted.status, FreezeStatus::Unfrozen);
    assert_eq!(lifted.version, 2);
    store
        .unfreeze_write(&UnfreezeRequest {
            project_id: project_id.clone(),
            freeze_id: res_freeze.freeze_id.clone(),
            unfrozen_by_actor_id: "local-user".into(),
            verification_receipt: VerificationReceipt {
                verified_condition: "Audit sign-off recorded".into(),
                evidence_ref: "evidence://audit-1".into(),
                verified_by_actor_id: "local-user".into(),
                summary: None,
                evidence_digest: None,
            },
        })
        .unwrap();
    assert!(store.list_active_freezes(&project_id).unwrap().is_empty());

    // Schema version stays 14 and doctor reports ok == true!
    let report = store.doctor().unwrap();
    assert!(report.ok, "doctor failed after additive tables: {report:?}");
    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 14);
    assert!(report.schema_issues.is_empty());

    // Reopening with open_existing still passes strict schema v14 verification.
    drop(store);
    let reopened = Store::open_existing(&db_path).unwrap();
    assert!(reopened.doctor().unwrap().ok);
    drop(reopened);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn personal_batch_sharding_enforces_fencing_concurrency_retry_missing_and_aggregator() {
    let dir = std::env::temp_dir().join(format!("awr-batch-sqlite-{}", Id::new()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("batch.db");

    let mut store = PersonalBatchStore::open(&db_path).unwrap();
    let project_id = "proj-local";
    let keys: Vec<String> = vec!["k1".into(), "k2".into(), "k3".into(), "k4".into()];

    // Overlapping & incomplete partitions rejected at creation time.
    assert!(
        store
            .create_batch(&CreateBatchRequest {
                project_id: project_id.into(),
                parent_work_id: "W-BATCH".into(),
                input_keys: keys.clone(),
                shard_boundaries: vec![
                    ShardBoundarySpec {
                        shard_id: "s1".into(),
                        input_keys: vec!["k1".into(), "k2".into()],
                    },
                    ShardBoundarySpec {
                        shard_id: "s2".into(),
                        input_keys: vec!["k2".into(), "k3".into(), "k4".into()],
                    },
                ],
                concurrency_cap: 2,
                stop_condition: BatchStopCondition::default(),
                created_by_actor_id: "local".into(),
            })
            .is_err()
    );
    assert!(
        store
            .create_batch(&CreateBatchRequest {
                project_id: project_id.into(),
                parent_work_id: "W-BATCH".into(),
                input_keys: keys.clone(),
                shard_boundaries: vec![ShardBoundarySpec {
                    shard_id: "s1".into(),
                    input_keys: vec!["k1".into(), "k2".into()],
                }],
                concurrency_cap: 2,
                stop_condition: BatchStopCondition::default(),
                created_by_actor_id: "local".into(),
            })
            .is_err()
    );

    let batch = store
        .create_batch(&CreateBatchRequest {
            project_id: project_id.into(),
            parent_work_id: "W-BATCH".into(),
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
            concurrency_cap: 1,
            stop_condition: BatchStopCondition {
                max_failed_shards: Some(2),
                fail_fast: false,
            },
            created_by_actor_id: "local".into(),
        })
        .unwrap();
    assert_eq!(
        batch.input_manifest_digest,
        compute_input_manifest_digest(&keys)
    );
    assert!(store.require_batch_verified(project_id, "W-BATCH").is_err());

    // Concurrent multi-connection double-claim on s1: exactly one wins!
    let barrier = Arc::new(Barrier::new(2));
    let p1 = db_path.clone();
    let b1 = barrier.clone();
    let bid1 = batch.batch_id.clone();
    let h1 = std::thread::spawn(move || {
        let mut s = PersonalBatchStore::open(&p1).unwrap();
        b1.wait();
        s.claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: bid1,
            shard_id: "s1".into(),
            actor_id: "agent-1".into(),
            client_id: "cli-1".into(),
            session_id: "sess-1".into(),
        })
    });
    let p2 = db_path.clone();
    let b2 = barrier.clone();
    let bid2 = batch.batch_id.clone();
    let h2 = std::thread::spawn(move || {
        let mut s = PersonalBatchStore::open(&p2).unwrap();
        b2.wait();
        s.claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: bid2,
            shard_id: "s1".into(),
            actor_id: "agent-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-2".into(),
        })
    });
    let r1 = h1.join().unwrap();
    let r2 = h2.join().unwrap();
    let results = [r1, r2];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(Error::ClaimConflict(_))))
            .count(),
        1
    );
    let s1_claim = results.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(s1_claim.writer_generation, 1);

    // concurrency_cap = 1 blocks s2 while s1 is claimed.
    assert!(matches!(
        store.claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "agent-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-2".into(),
        }),
        Err(Error::ClaimConflict(_))
    ));

    // Complete s1; retry-missing-only forbids re-claiming s1.
    let s1_done = store
        .report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: s1_claim.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k1".into(), "k2".into()]),
            output_digest: Some("sha256:s1".into()),
            failure_reason: None,
        })
        .unwrap();
    assert_eq!(s1_done.state, ShardState::Succeeded);
    assert!(matches!(
        store.claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s1".into(),
            actor_id: "agent-1".into(),
            client_id: "cli-1".into(),
            session_id: "sess-reclaim".into(),
        }),
        Err(Error::InvalidTransition(_))
    ));

    // Claim s2, fail it at gen 1, re-claim ONLY s2 at gen 2, reject zombie gen 1 report.
    let s2_gen1 = store
        .claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "agent-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-s2-1".into(),
        })
        .unwrap();
    assert_eq!(s2_gen1.writer_generation, 1);
    store
        .report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: 1,
            outcome: ShardOutcome::Failed,
            output_keys: None,
            output_digest: None,
            failure_reason: Some("network drop".into()),
        })
        .unwrap();
    let s2_gen2 = store
        .claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "agent-2".into(),
            client_id: "cli-2".into(),
            session_id: "sess-s2-2".into(),
        })
        .unwrap();
    assert_eq!(s2_gen2.writer_generation, 2);
    assert!(matches!(
        store.report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: 1,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k3".into(), "k4".into()]),
            output_digest: Some("sha256:zombie".into()),
            failure_reason: None,
        }),
        Err(Error::MutationConflict(_))
    ));

    // Succeed s2 with valid keys; test drift failure first, then full pass unlocking parent.
    store
        .report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: 2,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k3".into(), "k4".into()]),
            output_digest: Some("sha256:s2".into()),
            failure_reason: None,
        })
        .unwrap();

    let drift = store
        .verify_aggregation(&VerifyAggregationRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            observed_input_digest: "f".repeat(64),
            verified_by_actor_id: "local".into(),
        })
        .unwrap();
    assert!(!drift.passed);
    assert!(!drift.manifest_digest_verified);
    assert_eq!(
        store
            .get_batch(project_id, &batch.batch_id)
            .unwrap()
            .unwrap()
            .state,
        BatchState::Open
    );

    let pass = store
        .verify_aggregation(&VerifyAggregationRequest {
            project_id: project_id.into(),
            batch_id: batch.batch_id.clone(),
            observed_input_digest: batch.input_manifest_digest.clone(),
            verified_by_actor_id: "local".into(),
        })
        .unwrap();
    assert!(pass.passed);
    assert!(pass.manifest_digest_verified);
    assert!(pass.omitted_keys.is_empty());
    assert!(pass.duplicate_keys.is_empty());
    assert!(pass.stale_generation_rejections.is_empty());
    assert_eq!(
        store
            .get_batch(project_id, &batch.batch_id)
            .unwrap()
            .unwrap()
            .state,
        BatchState::Verified
    );
    let verified = store.require_batch_verified(project_id, "W-BATCH").unwrap();
    assert_eq!(verified.len(), 1);

    // Standalone PersonalFreezeStore works on the same file and blocks new batch writes when frozen.
    let mut freezes = PersonalFreezeStore::open(&db_path).unwrap();
    freezes
        .freeze(&WriteFreezeRequest {
            project_id: project_id.into(),
            scope_kind: FreezeScopeKind::Project,
            target_id: project_id.into(),
            trigger_kind: FreezeTriggerKind::Manual,
            reason: "Freeze batch creation".into(),
            release_condition: "Operator approval".into(),
            frozen_by_actor_id: "local".into(),
        })
        .unwrap();
    assert!(
        store
            .create_batch(&CreateBatchRequest {
                project_id: project_id.into(),
                parent_work_id: "W-BLOCKED".into(),
                input_keys: vec!["x1".into()],
                shard_boundaries: vec![ShardBoundarySpec {
                    shard_id: "s1".into(),
                    input_keys: vec!["x1".into()],
                }],
                concurrency_cap: 1,
                stop_condition: BatchStopCondition::default(),
                created_by_actor_id: "local".into(),
            })
            .is_err()
    );

    drop(freezes);
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn personal_batch_aggregator_fails_closed_on_omission_and_duplication() {
    let mut store = PersonalBatchStore::open_in_memory().unwrap();
    let project_id = "proj-mem";
    let keys = vec!["k1".into(), "k2".into(), "k3".into(), "k4".into()];

    // Omission test: 1 omitted key ("k4").
    let b_omit = store
        .create_batch(&CreateBatchRequest {
            project_id: project_id.into(),
            parent_work_id: "W-OMIT".into(),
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
            created_by_actor_id: "local".into(),
        })
        .unwrap();
    let c1 = store
        .claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: b_omit.batch_id.clone(),
            shard_id: "s1".into(),
            actor_id: "a1".into(),
            client_id: "c1".into(),
            session_id: "s1".into(),
        })
        .unwrap();
    let c2 = store
        .claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: b_omit.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "a2".into(),
            client_id: "c2".into(),
            session_id: "s2".into(),
        })
        .unwrap();
    store
        .report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: b_omit.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: c1.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k1".into(), "k2".into()]),
            output_digest: Some("sha256:1".into()),
            failure_reason: None,
        })
        .unwrap();
    store
        .report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: b_omit.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: c2.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k3".into()]),
            output_digest: Some("sha256:2".into()),
            failure_reason: None,
        })
        .unwrap();
    let agg_omit = store
        .verify_aggregation(&VerifyAggregationRequest {
            project_id: project_id.into(),
            batch_id: b_omit.batch_id.clone(),
            observed_input_digest: b_omit.input_manifest_digest.clone(),
            verified_by_actor_id: "local".into(),
        })
        .unwrap();
    assert!(!agg_omit.passed);
    assert_eq!(agg_omit.omitted_keys, vec!["k4".to_owned()]);
    assert!(store.require_batch_verified(project_id, "W-OMIT").is_err());

    // Duplication test: 1 duplicate key ("k2").
    let b_dup = store
        .create_batch(&CreateBatchRequest {
            project_id: project_id.into(),
            parent_work_id: "W-DUP".into(),
            input_keys: keys,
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
            created_by_actor_id: "local".into(),
        })
        .unwrap();
    let d1 = store
        .claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: b_dup.batch_id.clone(),
            shard_id: "s1".into(),
            actor_id: "a1".into(),
            client_id: "c1".into(),
            session_id: "s1".into(),
        })
        .unwrap();
    let d2 = store
        .claim_shard(&ClaimShardRequest {
            project_id: project_id.into(),
            batch_id: b_dup.batch_id.clone(),
            shard_id: "s2".into(),
            actor_id: "a2".into(),
            client_id: "c2".into(),
            session_id: "s2".into(),
        })
        .unwrap();
    store
        .report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: b_dup.batch_id.clone(),
            shard_id: "s1".into(),
            expected_writer_generation: d1.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k1".into(), "k2".into()]),
            output_digest: Some("sha256:1".into()),
            failure_reason: None,
        })
        .unwrap();
    store
        .report_shard(&ReportShardRequest {
            project_id: project_id.into(),
            batch_id: b_dup.batch_id.clone(),
            shard_id: "s2".into(),
            expected_writer_generation: d2.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k2".into(), "k3".into(), "k4".into()]),
            output_digest: Some("sha256:2".into()),
            failure_reason: None,
        })
        .unwrap();
    let agg_dup = store
        .verify_aggregation(&VerifyAggregationRequest {
            project_id: project_id.into(),
            batch_id: b_dup.batch_id.clone(),
            observed_input_digest: b_dup.input_manifest_digest.clone(),
            verified_by_actor_id: "local".into(),
        })
        .unwrap();
    assert!(!agg_dup.passed);
    assert_eq!(agg_dup.duplicate_keys, vec!["k2".to_owned()]);
    assert!(store.require_batch_verified(project_id, "W-DUP").is_err());
}
