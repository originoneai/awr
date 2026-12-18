//! End-to-end verification for moved-target squash/rebase proofs (`LocalGitAdapter`
//! and `GitHubAdapter`), target-branch CI check enforcement, the provider-neutral
//! `DeliveryAdapter` trait (including pull-only / webhook-disabled refresh), and
//! out-of-order / duplicate / restart-durable webhook deduplication.

#[path = "fixtures/github.rs"]
mod github_fixture;
#[path = "fixtures/local_git.rs"]
mod local_git_fixture;

use awr_server::{
    config::GitHubWorkerConfig,
    delivery_adapter::{
        AdapterContentRequest, AdapterInspectRequest, AdapterRefreshTrigger, DeliveryAdapter,
        DeliveryAdapterError, GitHubAdapter, LocalGitAdapter,
        github::MANIFEST_CHECK as GITHUB_MANIFEST_CHECK,
        local_git::{ArtifactState, MANIFEST_CHECK as LOCAL_MANIFEST_CHECK},
    },
    service::{
        ProjectBinding, ServiceConfig,
        github_webhook::{GitHubWebhookConfig, GitHubWebhookRuntime, GitHubWebhookSpec},
        github_worker::GitHubWakeScope,
    },
};
use awr_team::delivery::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::hmac;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn extract_observation_and_proof(
    records: &[DeliveryEnvelope],
) -> (&IntegrationObservation, &IntegrationContentProof) {
    let obs = records
        .iter()
        .find_map(|e| match &e.record {
            DeliveryRecord::IntegrationObservation(o) => Some(o),
            _ => None,
        })
        .expect("missing IntegrationObservation record");
    let proof = records
        .iter()
        .find_map(|e| match &e.record {
            DeliveryRecord::IntegrationContentProof(p) => Some(p),
            _ => None,
        })
        .expect("missing IntegrationContentProof record");
    (obs, proof)
}

fn manifest_only_local_candidate(f: &local_git_fixture::GitFixture) -> DeliveryCandidate {
    let mut c = f.candidate();
    c.binding.required_checks = vec![LOCAL_MANIFEST_CHECK.into()];
    local_git_fixture::rebind(&mut c);
    c
}

/// Polymorphic pull-only verification runner operating solely through the
/// provider-neutral `DeliveryAdapter` trait (with webhooks completely disabled).
async fn verify_pull_only_via_trait(
    adapter: &dyn DeliveryAdapter,
    candidate: &DeliveryCandidate,
    expected_provider: &str,
    expected_result_revision: &RevisionRef,
) -> IntegrationContentProof {
    assert_eq!(adapter.provider_id(), expected_provider);
    let caps = adapter.capabilities();
    assert!(caps.polling);
    assert!(caps.inspection);
    assert!(caps.integration_observations);

    let batch = adapter
        .poll_on_demand_refresh(&AdapterInspectRequest {
            candidate: candidate.clone(),
            inspection_id: "pull-only-refresh".into(),
            trigger: Some(AdapterRefreshTrigger::Resume),
        })
        .await
        .expect("pull-only refresh must succeed without webhooks");
    assert_eq!(batch.provider_id, expected_provider);
    assert_eq!(batch.integration_outcome, IntegrationOutcome::Applied);

    let proof = adapter
        .verify_integration_content(&AdapterContentRequest {
            candidate: candidate.clone(),
            inspection_id: batch.inspection_id.clone(),
            expected_result_revision: Some(expected_result_revision.clone()),
        })
        .await
        .expect("content verification must succeed");
    let (obs, _) = extract_observation_and_proof(&batch.records);
    assert!(proof.proves_observation(obs).unwrap());
    proof
}

#[tokio::test]
async fn local_git_moved_target_squash_merge_is_verified_for_sha1_and_sha256() {
    for sha256 in [false, true] {
        let mut f = local_git_fixture::GitFixture::new(sha256);
        // Feature branch A has 2 commits above base (manifest file + non-manifest helper).
        f.commit("helper.txt", b"reviewed helper\n");
        f.source = f.git(&["rev-parse", "HEAD"]);
        f.git(&[
            "push",
            "--force",
            f.config.repository.to_str().unwrap(),
            "HEAD:refs/heads/candidate",
        ]);
        let candidate = manifest_only_local_candidate(&f);

        // Unrelated commit C lands on main, moving main past base.
        f.git(&["checkout", "-b", "moved-main", &f.base]);
        f.commit("unrelated.txt", b"landed concurrently on main\n");
        let moved_main = f.git(&["rev-parse", "HEAD"]);
        f.push_main();

        // Squash-merge feature branch A onto moved main -> single commit R with parent = C.
        f.git(&["merge", "--squash", &f.source]);
        f.git(&["commit", "-m", "Squash-merge feature A onto moved main"]);
        let squashed = f.git(&["rev-parse", "HEAD"]);
        f.push_main();

        let adapter = f.adapter().await;
        let snapshot = adapter
            .inspect(&candidate, "moved-target-squash")
            .await
            .unwrap();
        assert_eq!(snapshot.report.graph_contains_source, Some(false));
        assert_eq!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        assert_eq!(
            snapshot.report.target_artifacts[0].state,
            ArtifactState::Passed
        );
        let (obs, proof) = extract_observation_and_proof(&snapshot.records);
        match &proof.witness {
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                base_revision,
                target_parent_revision,
                result_snapshot,
                expected_merged_tree,
                target_checks_verified,
                ..
            } => {
                assert_eq!(base_revision, &f.base);
                assert_eq!(target_parent_revision, &moved_main);
                assert_eq!(result_snapshot, expected_merged_tree);
                assert!(*target_checks_verified);
            }
            other => panic!("expected EquivalentMovedTargetDiff, got {other:?}"),
        }
        assert!(proof.proves_observation(obs).unwrap());

        // Polymorphic trait check against the exact squashed revision.
        let expected_rev = RevisionRef {
            resource: f.config.resource.clone(),
            format: f.format.clone(),
            value: squashed,
        };
        let trait_proof =
            verify_pull_only_via_trait(&adapter, &candidate, "local_git", &expected_rev).await;
        assert_eq!(trait_proof.witness.kind(), "equivalent_moved_target_diff");

        // Unsupported external required check must NOT be marked target_checks_verified.
        let mut with_ext_check = candidate.clone();
        with_ext_check.binding.required_checks =
            vec![LOCAL_MANIFEST_CHECK.into(), "external.ci".into()];
        local_git_fixture::rebind(&mut with_ext_check);
        let blocked = adapter
            .inspect(&with_ext_check, "moved-target-ext-check")
            .await
            .unwrap();
        assert_ne!(
            blocked.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        let (blocked_obs, blocked_proof) = extract_observation_and_proof(&blocked.records);
        assert!(matches!(
            blocked_proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_checks_verified: false,
                ..
            }
        ));
        assert!(!blocked_proof.proves_observation(blocked_obs).unwrap());
    }
}

#[tokio::test]
async fn local_git_tampered_extra_line_during_squash_merge_fails_closed() {
    for tamper_kind in ["extra_line_nonmanifest", "extra_file", "chmod_nonmanifest"] {
        let mut f = local_git_fixture::GitFixture::new(false);
        f.commit("helper.txt", b"reviewed helper\n");
        f.source = f.git(&["rev-parse", "HEAD"]);
        f.git(&[
            "push",
            "--force",
            f.config.repository.to_str().unwrap(),
            "HEAD:refs/heads/candidate",
        ]);
        let candidate = manifest_only_local_candidate(&f);

        // Move main with unrelated commit C.
        f.git(&["checkout", "-b", "moved-main", &f.base]);
        f.commit("unrelated.txt", b"concurrent main commit\n");
        f.push_main();

        // Squash-merge feature A, then sneak an unreviewed edit before committing!
        f.git(&["merge", "--squash", &f.source]);
        match tamper_kind {
            "extra_line_nonmanifest" => {
                std::fs::write(
                    f.work.join("helper.txt"),
                    b"reviewed helper\nunreviewed sneaky line\n",
                )
                .unwrap();
                f.git(&["add", "helper.txt"]);
            }
            "extra_file" => {
                std::fs::write(f.work.join("backdoor.txt"), b"sneaky\n").unwrap();
                f.git(&["add", "backdoor.txt"]);
            }
            _ => {
                f.git(&["update-index", "--chmod=+x", "helper.txt"]);
            }
        }
        f.git(&["commit", "-m", "Tampered squash commit"]);
        f.push_main();

        let adapter = f.adapter().await;
        let snapshot = adapter
            .inspect(&candidate, &format!("tampered-{tamper_kind}"))
            .await
            .unwrap();
        assert_ne!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied,
            "tampered squash ({tamper_kind}) must never be observed as Applied"
        );
        let (_, proof) = extract_observation_and_proof(&snapshot.records);
        assert_eq!(
            proof.witness,
            IntegrationContentWitness::Unavailable {
                reason: ContentProofUnavailableReason::ContentChanged,
            }
        );
    }
}

#[tokio::test]
async fn local_git_rebased_single_and_multi_commit_branch_onto_moved_main_verifies_and_rejects_tamper()
 {
    // 1. Single-commit rebase onto moved main.
    {
        let f = local_git_fixture::GitFixture::new(false);
        let candidate = manifest_only_local_candidate(&f);

        f.git(&["checkout", "-b", "moved-main", &f.base]);
        f.commit("unrelated.txt", b"main moved forward\n");
        let moved_main = f.git(&["rev-parse", "HEAD"]);
        f.push_main();

        f.git(&["checkout", "-b", "rebased-feature", &f.source]);
        f.git(&["rebase", "moved-main"]);
        f.push_main();

        let adapter = f.adapter().await;
        let snapshot = adapter
            .inspect(&candidate, "single-commit-rebase")
            .await
            .unwrap();
        assert_eq!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        let (obs, proof) = extract_observation_and_proof(&snapshot.records);
        assert!(matches!(
            &proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_parent_revision,
                target_checks_verified: true,
                ..
            } if target_parent_revision == &moved_main
        ));
        assert!(proof.proves_observation(obs).unwrap());
    }

    // 2. Multi-commit rebase (2 commits touching the same file!) onto moved main.
    {
        let mut f = local_git_fixture::GitFixture::new(false);
        f.commit("deliverable.txt", b"approved content\nsecond commit line\n");
        f.source = f.git(&["rev-parse", "HEAD"]);
        f.git(&[
            "push",
            "--force",
            f.config.repository.to_str().unwrap(),
            "HEAD:refs/heads/candidate",
        ]);
        let mut candidate = manifest_only_local_candidate(&f);
        candidate.manifest.entries[0].sha256 =
            local_git_fixture::sha(b"approved content\nsecond commit line\n");
        candidate.manifest.entries[0].byte_length =
            b"approved content\nsecond commit line\n".len().to_string();
        local_git_fixture::rebind(&mut candidate);

        f.git(&["checkout", "-b", "moved-main", &f.base]);
        f.commit("unrelated.txt", b"main moved forward\n");
        let moved_main = f.git(&["rev-parse", "HEAD"]);
        f.push_main();

        f.git(&["checkout", "-b", "rebased-multi", &f.source]);
        f.git(&["rebase", "moved-main"]);
        f.push_main();

        let adapter = f.adapter().await;
        let snapshot = adapter
            .inspect(&candidate, "multi-commit-rebase")
            .await
            .unwrap();
        assert_eq!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        let (obs, proof) = extract_observation_and_proof(&snapshot.records);
        assert!(matches!(
            &proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_parent_revision,
                target_checks_verified: true,
                ..
            } if target_parent_revision == &moved_main
        ));
        assert!(proof.proves_observation(obs).unwrap());

        // Now tamper with 1 extra unreviewed commit on top of the rebased branch -> FAILS CLOSED!
        f.commit("sneaky.txt", b"unreviewed extra commit\n");
        f.push_main();
        let tampered = adapter
            .inspect(&candidate, "multi-commit-rebase-tampered")
            .await
            .unwrap();
        assert_ne!(
            tampered.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        let (_, tampered_proof) = extract_observation_and_proof(&tampered.records);
        assert_eq!(
            tampered_proof.witness,
            IntegrationContentWitness::Unavailable {
                reason: ContentProofUnavailableReason::ContentChanged,
            }
        );
    }
}

#[tokio::test]
async fn github_moved_target_squash_enforces_target_branch_ci_checks_and_tree_equivalence() {
    const MOVED_PARENT: &str = "4444444444444444444444444444444444444444";
    const MOVED_PARENT_TREE: &str = "5555555555555555555555555555555555555555";
    const SQUASH_COMMIT: &str = "6666666666666666666666666666666666666666";
    const SQUASH_TREE: &str = "7777777777777777777777777777777777777777";
    const UNRELATED_BLOB: &str = "8888888888888888888888888888888888888888";

    let setup_moved_target = |f: &github_fixture::Fixture| {
        f.api.set(
            "/git/ref/heads/main",
            github_fixture::reference(SQUASH_COMMIT),
        );
        f.api.set(
            &format!("/git/commits/{MOVED_PARENT}"),
            json!({
                "sha": MOVED_PARENT,
                "tree": {"sha": MOVED_PARENT_TREE},
                "parents": [{"sha": github_fixture::TARGET}]
            }),
        );
        f.api.set(
            &format!("/git/trees/{MOVED_PARENT_TREE}"),
            json!({
                "sha": MOVED_PARENT_TREE,
                "truncated": false,
                "tree": [
                    {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
                ]
            }),
        );
        f.api.set(
            &format!("/git/commits/{SQUASH_COMMIT}"),
            json!({
                "sha": SQUASH_COMMIT,
                "tree": {"sha": SQUASH_TREE},
                "parents": [{"sha": MOVED_PARENT}]
            }),
        );
        f.api.set(
            &format!("/git/trees/{SQUASH_TREE}"),
            json!({
                "sha": SQUASH_TREE,
                "truncated": false,
                "tree": [
                    {"path": "result.txt", "type": "blob", "mode": "100644", "sha": github_fixture::BLOB, "size": github_fixture::BYTES.len()},
                    {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
                ]
            }),
        );
        f.api.set(
            &format!("/compare/{}...{SQUASH_COMMIT}", github_fixture::SOURCE),
            github_fixture::comparison(
                github_fixture::SOURCE,
                SQUASH_COMMIT,
                github_fixture::TARGET,
                "diverged",
            ),
        );
        f.api.set(
            &format!("/compare/{}...{SQUASH_COMMIT}", github_fixture::TARGET),
            github_fixture::comparison(
                github_fixture::TARGET,
                SQUASH_COMMIT,
                github_fixture::TARGET,
                "ahead",
            ),
        );
        f.api.set(
            &format!("/compare/{}...{MOVED_PARENT}", github_fixture::TARGET),
            github_fixture::comparison(
                github_fixture::TARGET,
                MOVED_PARENT,
                github_fixture::TARGET,
                "ahead",
            ),
        );
    };

    // Case 1: Target-branch CI check on SQUASH_COMMIT is MISSING (404) -> BLOCKS confirmation!
    {
        let f = github_fixture::Fixture::new();
        setup_moved_target(&f);
        let snapshot = f
            .adapter()
            .inspect(&f.candidate(), "missing-target-ci")
            .await
            .unwrap();
        assert_ne!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        let (obs, proof) = extract_observation_and_proof(&snapshot.records);
        assert!(matches!(
            proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_checks_verified: false,
                ..
            }
        ));
        assert!(!proof.proves_observation(obs).unwrap());
    }

    // Case 2: Target-branch CI check on SQUASH_COMMIT FAILS -> BLOCKS confirmation!
    {
        let f = github_fixture::Fixture::new();
        setup_moved_target(&f);
        let failed_run = json!({
            "id": 99,
            "head_sha": SQUASH_COMMIT,
            "name": "CI",
            "app": {"id": 9},
            "status": "completed",
            "conclusion": "failure"
        });
        f.api.set(
            &format!("/commits/{SQUASH_COMMIT}/check-runs?filter=latest&per_page=100&page=1"),
            json!({"total_count": 1, "check_runs": [failed_run.clone()]}),
        );
        f.api.set("/check-runs/99", failed_run);
        let snapshot = f
            .adapter()
            .inspect(&f.candidate(), "failed-target-ci")
            .await
            .unwrap();
        assert_ne!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        assert_eq!(snapshot.report.target_checks.len(), 1);
        assert_eq!(
            snapshot.report.target_checks[0].outcome,
            VerificationOutcome::Failed
        );
        let (obs, proof) = extract_observation_and_proof(&snapshot.records);
        assert!(matches!(
            proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_checks_verified: false,
                ..
            }
        ));
        assert!(!proof.proves_observation(obs).unwrap());
    }

    // Case 3: Target-branch CI check on SQUASH_COMMIT PASSES -> VERIFIED CLEANLY!
    {
        let f = github_fixture::Fixture::new();
        setup_moved_target(&f);
        let passed_run = json!({
            "id": 100,
            "head_sha": SQUASH_COMMIT,
            "name": "CI",
            "app": {"id": 9},
            "status": "completed",
            "conclusion": "success"
        });
        f.api.set(
            &format!("/commits/{SQUASH_COMMIT}/check-runs?filter=latest&per_page=100&page=1"),
            json!({"total_count": 1, "check_runs": [passed_run.clone()]}),
        );
        f.api.set("/check-runs/100", passed_run);

        let adapter = f.adapter();
        let candidate = f.candidate();
        let snapshot = adapter
            .inspect(&candidate, "passed-target-ci")
            .await
            .unwrap();
        assert_eq!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        assert_eq!(snapshot.report.target_checks.len(), 1);
        assert_eq!(
            snapshot.report.target_checks[0].outcome,
            VerificationOutcome::Passed
        );
        let (obs, proof) = extract_observation_and_proof(&snapshot.records);
        assert!(matches!(
            &proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_parent_revision,
                target_checks_verified: true,
                ..
            } if target_parent_revision == MOVED_PARENT
        ));
        assert!(proof.proves_observation(obs).unwrap());

        // Polymorphic pull-only verification via DeliveryAdapter trait!
        let expected_rev = RevisionRef {
            resource: f.config.resource.clone(),
            format: RevisionFormat::GitSha1,
            value: SQUASH_COMMIT.into(),
        };
        let trait_proof =
            verify_pull_only_via_trait(&adapter, &candidate, "github", &expected_rev).await;
        assert_eq!(trait_proof.witness.kind(), "equivalent_moved_target_diff");

        // Mismatched expected_result_revision fails closed with PreconditionsChanged.
        let wrong_rev = RevisionRef {
            resource: f.config.resource.clone(),
            format: RevisionFormat::GitSha1,
            value: MOVED_PARENT.into(),
        };
        let err = adapter
            .verify_integration_content(&AdapterContentRequest {
                candidate: candidate.clone(),
                inspection_id: "wrong-expected-rev".into(),
                expected_result_revision: Some(wrong_rev),
            })
            .await
            .unwrap_err();
        assert_eq!(err, DeliveryAdapterError::PreconditionsChanged);
    }

    // Case 4: Extra unreviewed file in SQUASH_TREE fails closed EVEN WHEN target CI passes!
    {
        let f = github_fixture::Fixture::new();
        setup_moved_target(&f);
        let passed_run = json!({
            "id": 101,
            "head_sha": SQUASH_COMMIT,
            "name": "CI",
            "app": {"id": 9},
            "status": "completed",
            "conclusion": "success"
        });
        f.api.set(
            &format!("/commits/{SQUASH_COMMIT}/check-runs?filter=latest&per_page=100&page=1"),
            json!({"total_count": 1, "check_runs": [passed_run.clone()]}),
        );
        f.api.set("/check-runs/101", passed_run);
        f.api.set(
            &format!("/git/trees/{SQUASH_TREE}"),
            json!({
                "sha": SQUASH_TREE,
                "truncated": false,
                "tree": [
                    {"path": "result.txt", "type": "blob", "mode": "100644", "sha": github_fixture::BLOB, "size": github_fixture::BYTES.len()},
                    {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5},
                    {"path": "sneaky.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
                ]
            }),
        );
        let snapshot = f
            .adapter()
            .inspect(&f.candidate(), "tampered-github-squash")
            .await
            .unwrap();
        assert_ne!(
            snapshot.report.integration_outcome,
            IntegrationOutcome::Applied
        );
        let (_, proof) = extract_observation_and_proof(&snapshot.records);
        assert_eq!(
            proof.witness,
            IntegrationContentWitness::Unavailable {
                reason: ContentProofUnavailableReason::ContentChanged,
            }
        );
    }
}

#[tokio::test]
async fn webhook_disabled_pull_only_on_demand_refresh_recovers_missed_merge_on_both_adapters() {
    // 1. LocalGitAdapter: poll before merge (Pending), merge externally with zero webhooks,
    //    re-invoke poll_on_demand_refresh with the SAME base inspection_id -> fresh Applied!
    {
        let f = local_git_fixture::GitFixture::new(false);
        let candidate = manifest_only_local_candidate(&f);
        let adapter: LocalGitAdapter = f.adapter().await;
        let dyn_adapter: &dyn DeliveryAdapter = &adapter;

        let req = AdapterInspectRequest {
            candidate: candidate.clone(),
            inspection_id: "resume-poll".into(),
            trigger: Some(AdapterRefreshTrigger::Resume),
        };
        let before = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
        assert_eq!(before.integration_outcome, IntegrationOutcome::Pending);

        f.push_main(); // External merge happens while webhooks are disabled!

        let after = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
        assert_eq!(after.integration_outcome, IntegrationOutcome::Applied);
        assert_ne!(
            before.inspection_id, after.inspection_id,
            "fresh refresh must not mutate the earlier immutable report"
        );
    }

    // 2. GitHubAdapter: poll before merge (Pending), external PR merge on GitHub without webhooks,
    //    re-invoke poll_on_demand_refresh with PreMerge/Resume trigger -> fresh Applied!
    {
        let f = github_fixture::Fixture::new();
        let mut candidate = f.candidate();
        candidate.binding.required_checks = vec![GITHUB_MANIFEST_CHECK.into(), "report".into()];
        let candidate = DeliveryCandidate {
            binding: CandidateBinding {
                manifest_digest: candidate.manifest.digest().unwrap(),
                ..candidate.binding
            },
            manifest: candidate.manifest,
        };
        let adapter: GitHubAdapter = f.adapter();
        let dyn_adapter: &dyn DeliveryAdapter = &adapter;

        let req = AdapterInspectRequest {
            candidate: candidate.clone(),
            inspection_id: "github-resume-poll".into(),
            trigger: Some(AdapterRefreshTrigger::PreMerge),
        };
        let before = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
        assert_eq!(before.integration_outcome, IntegrationOutcome::Pending);

        // Target advances to SOURCE with zero webhooks sent.
        f.api.set(
            "/git/ref/heads/main",
            github_fixture::reference(github_fixture::SOURCE),
        );
        f.api.set(
            &format!("/git/blobs/{}", github_fixture::BLOB),
            json!({
                "sha": github_fixture::BLOB,
                "size": github_fixture::BYTES.len(),
                "encoding": "base64",
                "content": STANDARD.encode(github_fixture::BYTES)
            }),
        );

        let after = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
        assert_eq!(after.integration_outcome, IntegrationOutcome::Applied);
        assert_ne!(before.inspection_id, after.inspection_id);
    }
}

fn webhook_test_service() -> ServiceConfig {
    ServiceConfig {
        version: 1,
        listen: "127.0.0.1:0".parse().unwrap(),
        allowed_hosts: vec![],
        allowed_web_origins: vec![],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "team".into(),
            tenant_id: "example-tenant".into(),
            project_id: "example-project".into(),
        }],
    }
}

fn webhook_test_workers() -> GitHubWorkerConfig {
    let mut config: GitHubWorkerConfig = toml::from_str(include_str!(
        "../../../examples/github-delivery/worker.toml"
    ))
    .unwrap();
    config.workers[0].repository.report_directory = std::env::temp_dir();
    config
}

fn sign_webhook(body: &[u8], secret: &str) -> String {
    let digest = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()), body);
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256={hex}")
}

#[tokio::test]
async fn github_webhook_deduplicates_out_of_order_and_duplicate_deliveries_without_trusting_payloads()
 {
    let secret = "synthetic-notification-key-for-tests";
    let workers = webhook_test_workers();
    let scope = GitHubWakeScope {
        worker_id: workers.workers[0].worker_id.clone(),
        project: workers.workers[0].project.clone(),
        tenant_id: workers.workers[0].repository.tenant_id.clone(),
        project_id: workers.workers[0].repository.project_id.clone(),
        workstream_id: workers.workers[0].repository.workstream_id.clone(),
        work_id: workers.workers[0].repository.work_id.clone(),
        connector_id: workers.workers[0].repository.connector_id.clone(),
        resource: workers.workers[0].repository.resource.clone(),
        repository_id: workers.workers[0].repository.repository_id,
    };
    let hook_cfg = GitHubWebhookConfig {
        version: 1,
        max_body_bytes: 65536,
        hooks: vec![GitHubWebhookSpec {
            worker_id: scope.worker_id.clone(),
            secret_env: "SYNTHETIC_NOTIFICATION_SECRET".into(),
        }],
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let runtime = GitHubWebhookRuntime::prepare(
        &webhook_test_service(),
        addr,
        Some(hook_cfg),
        Some(&workers),
        |_| Some(secret.into()),
    )
    .unwrap();
    let wake_count = Arc::new(AtomicUsize::new(0));
    let counter = wake_count.clone();
    assert!(runtime.connect_scoped_wakeup(
        &scope,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        }),
    ));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let router = runtime.router();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await
            .unwrap();
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let url = format!("http://{addr}/v1/hooks/github/{}", scope.worker_id);
    let body = br#"{"repository":{"id":123456},"action":"completed"}"#;
    let send = |delivery_id: &str, event: &str| {
        client
            .post(&url)
            .header("content-type", "application/json")
            .header("x-github-delivery", delivery_id)
            .header("x-github-event", event)
            .header("x-hub-signature-256", sign_webhook(body, secret))
            .body(body.to_vec())
            .send()
    };

    // Out-of-order: evt-002 arrives before evt-001; both trigger fresh query wakeups.
    let r1: Value = send("evt-002", "check_run")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1["code"], "QueryWakeupRequested");
    assert_eq!(r1["authoritative_fact"], false);

    let r2: Value = send("evt-001", "push").await.unwrap().json().await.unwrap();
    assert_eq!(r2["code"], "QueryWakeupRequested");
    assert_eq!(r2["authoritative_fact"], false);

    // Duplicate evt-002 is coalesced and NEVER triggers a 3rd wakeup.
    let r3: Value = send("evt-002", "check_run")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r3["code"], "NotificationCoalesced");
    assert_eq!(r3["authoritative_fact"], false);
    assert_eq!(wake_count.load(Ordering::SeqCst), 2);

    stop_tx.send(()).unwrap();
    server.await.unwrap();
}

#[cfg(feature = "pg-tests")]
#[tokio::test]
async fn github_webhook_durable_pg_dedup_survives_runtime_restart() {
    use awr_team_pg::{Bootstrap, DeliveryReleaseStore, migrate};
    use tokio_postgres::NoTls;

    let raw_url = std::env::var("AWR_TEAM_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:awr-test@127.0.0.1:55432/postgres".into());
    let base_cfg: tokio_postgres::Config = raw_url.parse().unwrap();
    let db_name = format!(
        "awr_hook_dedup_{}",
        awr_core::Id::new().to_string().to_lowercase()
    );
    let mut maint_cfg = base_cfg.clone();
    maint_cfg.dbname("postgres");
    let (maint, conn) = maint_cfg.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    maint
        .batch_execute(&format!("CREATE DATABASE \"{db_name}\""))
        .await
        .unwrap();

    let mut admin_cfg = base_cfg.clone();
    admin_cfg.dbname(&db_name);
    let (admin, admin_conn) = admin_cfg.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = admin_conn.await;
    });
    migrate(&admin).await.unwrap();
    admin
        .batch_execute(
            "DO $$ BEGIN CREATE ROLE awr_app LOGIN PASSWORD 'app-test' NOSUPERUSER NOBYPASSRLS; EXCEPTION WHEN duplicate_object THEN NULL; END $$",
        )
        .await
        .unwrap();
    Bootstrap::grant_app(&admin, "awr_app").await.unwrap();

    let workers = webhook_test_workers();
    let tenant = &workers.workers[0].repository.tenant_id;
    let project = &workers.workers[0].repository.project_id;
    admin
        .execute(
            "INSERT INTO awr_team.tenants(id, name, status) VALUES ($1, $1, 'active')",
            &[tenant],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.projects(tenant_id, id, key, mode, coordinator_epoch, status)
             VALUES ($1, $2, $2, 'team', 'ep-1', 'active')",
            &[tenant, project],
        )
        .await
        .unwrap();

    let mut app_cfg = admin_cfg.clone();
    app_cfg.user("awr_app").password("app-test");

    let secret = "synthetic-notification-key-for-tests";
    let scope = GitHubWakeScope {
        worker_id: workers.workers[0].worker_id.clone(),
        project: workers.workers[0].project.clone(),
        tenant_id: tenant.clone(),
        project_id: project.clone(),
        workstream_id: workers.workers[0].repository.workstream_id.clone(),
        work_id: workers.workers[0].repository.work_id.clone(),
        connector_id: workers.workers[0].repository.connector_id.clone(),
        resource: workers.workers[0].repository.resource.clone(),
        repository_id: workers.workers[0].repository.repository_id,
    };
    let hook_cfg = GitHubWebhookConfig {
        version: 1,
        max_body_bytes: 65536,
        hooks: vec![GitHubWebhookSpec {
            worker_id: scope.worker_id.clone(),
            secret_env: "SYNTHETIC_NOTIFICATION_SECRET".into(),
        }],
    };
    let body = br#"{"repository":{"id":123456}}"#;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // Instance 1 receives delivery "evt-restart-1" -> Accepted + wakes worker once.
    let wakes_1 = Arc::new(AtomicUsize::new(0));
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store1 = Arc::new(DeliveryReleaseStore::from_config(app_cfg.clone()));
        let rt1 = GitHubWebhookRuntime::prepare(
            &webhook_test_service(),
            addr,
            Some(hook_cfg.clone()),
            Some(&workers),
            |_| Some(secret.into()),
        )
        .unwrap()
        .with_durable_dedup(store1);
        let c = wakes_1.clone();
        assert!(rt1.connect_scoped_wakeup(
            &scope,
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
                true
            }),
        ));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let srv = tokio::spawn(async move {
            axum::serve(listener, rt1.router())
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let resp: Value = client
            .post(format!("http://{addr}/v1/hooks/github/{}", scope.worker_id))
            .header("content-type", "application/json")
            .header("x-github-delivery", "evt-restart-1")
            .header("x-github-event", "push")
            .header("x-hub-signature-256", sign_webhook(body, secret))
            .body(body.to_vec())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["code"], "QueryWakeupRequested");
        assert_eq!(resp["authoritative_fact"], false);
        assert_eq!(wakes_1.load(Ordering::SeqCst), 1);
        tx.send(()).unwrap();
        srv.await.unwrap();
    }

    // Instance 2 (fresh empty in-memory cache after server restart) receives the SAME
    // delivery "evt-restart-1" -> deterministically coalesced by PostgreSQL, 0 wakeups!
    let wakes_2 = Arc::new(AtomicUsize::new(0));
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store2 = Arc::new(DeliveryReleaseStore::from_config(app_cfg.clone()));
        let rt2 = GitHubWebhookRuntime::prepare(
            &webhook_test_service(),
            addr,
            Some(hook_cfg),
            Some(&workers),
            |_| Some(secret.into()),
        )
        .unwrap()
        .with_durable_dedup(store2);
        let c = wakes_2.clone();
        assert!(rt2.connect_scoped_wakeup(
            &scope,
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
                true
            }),
        ));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let srv = tokio::spawn(async move {
            axum::serve(listener, rt2.router())
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let resp: Value = client
            .post(format!("http://{addr}/v1/hooks/github/{}", scope.worker_id))
            .header("content-type", "application/json")
            .header("x-github-delivery", "evt-restart-1")
            .header("x-github-event", "push")
            .header("x-hub-signature-256", sign_webhook(body, secret))
            .body(body.to_vec())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["code"], "NotificationCoalesced");
        assert_eq!(resp["authoritative_fact"], false);
        assert_eq!(wakes_2.load(Ordering::SeqCst), 0);
        tx.send(()).unwrap();
        srv.await.unwrap();
    }

    drop(admin);
    let _ = maint
        .batch_execute(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{db_name}' AND pid <> pg_backend_pid();"
        ))
        .await;
    let _ = maint
        .batch_execute(&format!("DROP DATABASE IF EXISTS \"{db_name}\""))
        .await;
}
