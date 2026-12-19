//! Configuration conformance; real effects require the PG-issued sealed permit.
#[path = "fixtures/local_git.rs"]
mod git;
use awr_server::delivery_adapter::{LocalGitError, LocalGitIntegrationConfig, LocalGitIntegrator};
use awr_team::delivery::{IntegrationContentWitness, IntegrationOutcome};

#[tokio::test]
async fn observed_history_rewrite_adds_no_repository_effect_capability() {
    let f = git::GitFixture::new(false);
    let target = f.rewrite_main(Some(&f.base));
    let observer = f.adapter().await;
    let observed = observer
        .inspect(&f.candidate(), "external-rewrite")
        .await
        .unwrap();
    assert_eq!(
        observed.report.integration_outcome,
        IntegrationOutcome::Applied
    );
    assert!(matches!(
        observed.report.content_witness,
        Some(IntegrationContentWitness::MatchingCompleteSnapshots { .. })
    ));
    assert!(!observer.capabilities().integration_requests);
    assert!(!observer.capabilities().change_requests);
    assert_eq!(f.bare(&["rev-parse", "refs/heads/main"]), target);
    assert!(!f.config.report_directory.join("attempts").exists());
}

#[tokio::test]
async fn integration_is_explicitly_enabled_and_observer_remains_read_only() {
    let f = git::GitFixture::new(false);
    let before = f.bare(&["rev-parse", "refs/heads/main"]);
    assert!(matches!(
        LocalGitIntegrator::open(LocalGitIntegrationConfig {
            enabled: false,
            repository: f.config.clone(),
        })
        .await,
        Err(LocalGitError::InvalidConfiguration)
    ));
    assert!(!f.adapter().await.capabilities().integration_requests);
    let integrator = LocalGitIntegrator::open(LocalGitIntegrationConfig {
        enabled: true,
        repository: f.config.clone(),
    })
    .await
    .unwrap();
    assert!(integrator.capabilities().integration_requests);
    assert!(!integrator.capabilities().change_requests);
    assert_eq!(f.bare(&["rev-parse", "refs/heads/main"]), before);
    assert_eq!(
        std::fs::read_dir(&f.config.report_directory)
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn configured_paths_and_refs_cannot_expand_the_effect_boundary() {
    let f = git::GitFixture::new(false);
    for change in ["reference", "reports", "repository"] {
        let mut config = f.config.clone();
        match change {
            "reference" => config.target_reference = "refs/heads/main..other".into(),
            "reports" => config.report_directory = config.repository.clone(),
            _ => config.repository = f.work.clone(),
        }
        assert!(matches!(
            LocalGitIntegrator::open(LocalGitIntegrationConfig {
                enabled: true,
                repository: config,
            })
            .await,
            Err(LocalGitError::InvalidConfiguration)
        ));
    }
    assert_eq!(f.bare(&["rev-parse", "refs/heads/main"]), f.base);
}

#[cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod access;
#[cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/fixtures/delivery_integration.rs"]
mod integration_fixture;
#[cfg(feature = "pg-tests")]
use access::*;
#[cfg(feature = "pg-tests")]
use awr_team_pg::*;
#[cfg(feature = "pg-tests")]
use serde_json::{Value, json};

#[cfg(feature = "pg-tests")]
mod worker_scope_enforcement_pg {
    use super::{access::*, git, integration_fixture};
    use awr_server::{
        config::{LocalGitWorkerConfig, LocalGitWorkerSpec},
        delivery_adapter::{
            LocalGitError, LocalGitIntegrationConfig, LocalGitIntegrationReport,
            LocalGitIntegrator, local_git_integration::LocalGitAttemptOutcome,
        },
        service::{ProjectBinding, ServiceConfig, local_git_worker::LocalGitWorkerRuntime},
    };
    use awr_team::{WorkContract, delivery::*};
    use awr_team_pg::*;
    use integration_fixture::{INPUT, REVIEWER, SUPERVISOR, WORKER};
    use serde_json::{Value, json};
    use std::{fs, io::Write, process::Command, time::Duration};

    const EXPORT_RETRY_CONTENT: &[u8] = b"pub fn retry_export() -> bool { true }\n";

    fn service() -> ServiceConfig {
        ServiceConfig {
            version: 1,
            listen: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: vec![],
            allowed_web_origins: vec![],
            oauth: None,
            web_sso: None,
            projects: vec![ProjectBinding {
                key: "team".into(),
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
            }],
        }
    }

    fn worker_config(
        repo: &git::GitFixture,
        name: &str,
        follow_resource_mappings: bool,
    ) -> LocalGitWorkerConfig {
        let mut repository = repo.config.clone();
        repository.inspection_timeout_ms = 5000;
        if follow_resource_mappings {
            // Confirm resource_mappings discovers the real binding and work scope_paths from PG.
            repository.work_id = "unmapped-configuration-label".into();
            repository.connector_id = "unmapped-configuration-label".into();
        }
        LocalGitWorkerConfig {
            version: 1,
            workers: vec![LocalGitWorkerSpec {
                project: "team".into(),
                worker_id: name.into(),
                credential_env: "AWR_SYNTHETIC_GIT_WORKER".into(),
                integration_enabled: true,
                follow_resource_mappings,
                repository,
                poll_interval_ms: 100,
                lease_seconds: 10,
                operation_timeout_ms: 5000,
                max_backoff_ms: 1000,
                page_size: 4,
                max_pages_per_poll: 2,
                max_jobs_per_poll: 4,
            }],
        }
    }

    fn build_candidate(
        repo: &git::GitFixture,
        set: &DeliveryReadSet,
        candidate_version: &str,
        source_rev: &str,
    ) -> DeliveryCandidate {
        let manifest = ArtifactManifest {
            entries: vec![ArtifactEntry {
                artifact_id: "export-retry".into(),
                sha256: git::sha(EXPORT_RETRY_CONTENT),
                byte_length: EXPORT_RETRY_CONTENT.len().to_string(),
                locator: "git-blob:src/export/retry.rs".into(),
            }],
        };
        serde_json::from_value(json!({
            "binding": {
                "tenant_id": TENANT,
                "project_id": PROJECT,
                "scope_id": "main",
                "workstream_id": set.workstream_id,
                "work_id": "a",
                "candidate_id": "export-candidate",
                "candidate_version": candidate_version,
                "contract_hash": set.contract_hash,
                "manifest_digest": manifest.digest().unwrap(),
                "source_revision": {
                    "resource": repo.config.resource,
                    "format": repo.format,
                    "value": source_rev
                },
                "required_checks": ["report"],
                "target": {
                    "resource": repo.config.resource,
                    "reference": repo.config.target_reference,
                    "precondition": {
                        "kind": "exact",
                        "revision": {
                            "resource": repo.config.resource,
                            "format": repo.format,
                            "value": repo.base
                        }
                    }
                }
            },
            "manifest": manifest
        }))
        .unwrap()
    }

    fn commit_tree_with_files_and_optional_symlink(
        repo: &git::GitFixture,
        files: &[(&str, &[u8])],
        symlink: Option<(&str, &str)>,
        branch_ref: &str,
    ) -> String {
        repo.git(&["checkout", "--detach", &repo.base]);
        repo.git(&["reset", "--hard", &repo.base]);
        for (rel, bytes) in files {
            let full = repo.work.join(rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, bytes).unwrap();
            repo.git(&["add", "--", rel]);
        }
        if let Some((link_path, target)) = symlink {
            let mut child = Command::new(&repo.config.git_executable)
                .arg("-C")
                .arg(&repo.work)
                .args(["hash-object", "-w", "--stdin"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(target.as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            let oid = String::from_utf8(output.stdout).unwrap().trim().to_owned();
            repo.git(&[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{oid},{link_path}"),
            ]);
        }
        let tree = repo.git(&["write-tree"]);
        let commit = repo.git(&[
            "commit-tree",
            &tree,
            "-p",
            &repo.base,
            "-m",
            "Candidate commit for scope check",
        ]);
        repo.git(&[
            "push",
            "--force",
            repo.config.repository.to_str().unwrap(),
            &format!("{commit}:{branch_ref}"),
        ]);
        commit
    }

    async fn prepare_approved_intent_for_commit(
        f: &integration_fixture::Fixture,
        repo: &git::GitFixture,
        set: &DeliveryReadSet,
        claim_id: &str,
        fence: &str,
        lease_version: &str,
        stage_tag: &str,
        candidate_version: &str,
        selection_version: &str,
        expected_selected_digest: Option<String>,
        source_rev: &str,
    ) -> (String, String) {
        let candidate = build_candidate(repo, set, candidate_version, source_rev);
        let candidate_digest = candidate.binding.digest().unwrap();
        f.store
            .select_candidate(
                TENANT,
                PROJECT,
                A,
                SelectDeliveryCandidate {
                    request_id: format!("select-{stage_tag}"),
                    read_set: set.clone(),
                    expected_selected_digest,
                    session_id: "session-a".into(),
                    claim_id: claim_id.into(),
                    fence: fence.into(),
                    lease_version: lease_version.into(),
                    candidate: candidate.clone(),
                },
            )
            .await
            .unwrap();
        let execution = integration_fixture::run(
            &f.reads,
            A,
            &format!("exec-prep-{stage_tag}"),
            "execution.prepare",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "claim_id": claim_id,
                "expected_fence": fence,
                "expected_lease_version": lease_version,
                "expected_work_version": prepare(&f.reads, A, "a").await["data"]["runtime"]["work_version"],
                "input_digest": INPUT,
                "declared_scope": ["src/export"]
            }),
        )
        .await;
        let started = integration_fixture::run(
            &f.reads,
            A,
            &format!("exec-start-{stage_tag}"),
            "execution.start",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "execution_id": execution["execution_id"],
                "expected_execution_version": execution["execution_version"],
                "claim_id": claim_id,
                "expected_fence": fence,
                "expected_lease_version": lease_version,
                "expected_work_version": prepare(&f.reads, A, "a").await["data"]["runtime"]["work_version"],
                "execution_mode": "caller_managed"
            }),
        )
        .await;
        let artifact_sha = git::sha(EXPORT_RETRY_CONTENT);
        integration_fixture::run(
            &f.reads,
            A,
            &format!("exec-report-{stage_tag}"),
            "execution.report",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "execution_id": execution["execution_id"],
                "expected_execution_version": started["execution_version"],
                "outcome": "succeeded",
                "output_digest": artifact_sha,
                "observed_paths": ["src/export/retry.rs"],
                "note": "Reported only in-scope export file.",
                "workspace_settlement": {
                    "workspace_id": "synthetic-workspace-a",
                    "input_digest": INPUT,
                    "environment_digest": "c".repeat(64),
                    "claim_id": claim_id,
                    "expected_fence": fence,
                    "expected_lease_version": lease_version,
                    "executor_stopped": true,
                    "no_external_effects": true
                }
            }),
        )
        .await;
        let evidence = integration_fixture::run(
            &f.reads,
            A,
            &format!("evidence-{stage_tag}"),
            "evidence.submit",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "artifact_text": std::str::from_utf8(EXPORT_RETRY_CONTENT).unwrap(),
                "input_digest": INPUT,
                "execution_id": execution["execution_id"],
                "dirty_tree": false,
                "payload": {
                    "passed": true,
                    "output_digest": artifact_sha,
                    "delivery_candidate_digest": candidate_digest
                }
            }),
        )
        .await;
        let round = integration_fixture::run(
            &f.reads,
            A,
            &format!("review-open-{stage_tag}"),
            "review.open",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "evidence_id": evidence["evidence_id"]
            }),
        )
        .await;
        let decision = integration_fixture::run(
            &f.reads,
            REVIEWER,
            &format!("review-approve-{stage_tag}"),
            "review.decide",
            json!({
                "session_id": "session-reviewer",
                "expected_session_version": "1",
                "round_id": round["round_id"],
                "decision": "approve",
                "reason": "Approved candidate manifest; merge-time diff recheck still applies."
            }),
        )
        .await;
        // The live LocalGitWorker observer polls the same connector concurrently and can advance
        // inspection_generation between reserve_inspection and ingest_facts; retry until applied.
        let mut applied = false;
        for attempt in 0..10 {
            let inspection = f
                .store
                .reserve_inspection(
                    TENANT,
                    PROJECT,
                    WORKER,
                    ReserveDeliveryInspection {
                        request_id: format!("reserve-check-{stage_tag}-{attempt}"),
                        read_set: set.clone(),
                        connector_id: "git".into(),
                        connector_version: "2".into(),
                        candidate_digest: candidate_digest.clone(),
                        lease_seconds: 60,
                    },
                )
                .await
                .unwrap();
            let ingested = f
                .store
                .ingest_facts(
                    TENANT,
                    PROJECT,
                    WORKER,
                    IngestDeliveryFacts {
                        request_id: format!("ingest-check-{stage_tag}-{attempt}"),
                        read_set: set.clone(),
                        connector_id: "git".into(),
                        inspection_id: inspection["data"]["inspection_id"].as_str().unwrap().into(),
                        event_id: format!("check-{stage_tag}-{attempt}"),
                        records: vec![DeliveryEnvelope {
                            protocol: DELIVERY_PROTOCOL.into(),
                            protocol_version: DELIVERY_PROTOCOL_VERSION,
                            record: DeliveryRecord::Verification(VerificationRun {
                                binding: candidate.binding.clone(),
                                run_id: format!("run-{stage_tag}-{attempt}"),
                                check: "report".into(),
                                outcome: VerificationOutcome::Passed,
                                result_artifact: Some(candidate.manifest.entries[0].clone()),
                                provenance: FactProvenance {
                                    source: FactSource::AdapterObservation,
                                    reference: format!("fixture://check/{stage_tag}"),
                                    observed_at_unix_ms: None,
                                    recorded_at_unix_ms: 1,
                                },
                            }),
                        }],
                    },
                )
                .await
                .unwrap();
            if ingested["data"]["observation_receipt"]["state"] == "applied" {
                applied = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(
            applied,
            "verification fact for {stage_tag} was repeatedly superseded by concurrent worker polling"
        );
        let prepared = f
            .store
            .prepare_integration(
                TENANT,
                PROJECT,
                SUPERVISOR,
                PrepareDeliveryIntegration {
                    request_id: format!("prepare-{stage_tag}"),
                    read_set: set.clone(),
                    connector_id: "git".into(),
                    connector_version: "2".into(),
                    candidate_digest: candidate_digest.clone(),
                    selection_version: selection_version.into(),
                    evidence_id: evidence["evidence_id"].as_str().unwrap().into(),
                    review_round_id: round["round_id"].as_str().unwrap().into(),
                    review_decision_id: decision["decision_id"].as_str().unwrap().into(),
                    operation: IntegrationOperation::FastForward,
                },
            )
            .await
            .unwrap();
        (
            prepared["data"]["integration_id"]
                .as_str()
                .unwrap()
                .to_owned(),
            candidate_digest,
        )
    }

    async fn wait_intent_state(
        f: &integration_fixture::Fixture,
        integration_id: &str,
        expected_state: &str,
    ) -> Value {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let view = f
                    .store
                    .inspect_integration(TENANT, PROJECT, WORKER, "a", integration_id)
                    .await
                    .unwrap();
                if view["state"] == expected_state {
                    return view;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("LocalGitWorker did not settle integration intent in time")
    }

    async fn load_report_from_confirmation(
        repo: &git::GitFixture,
        view: &Value,
    ) -> LocalGitIntegrationReport {
        let reference =
            view["confirmation"]["envelope"]["record"]["data"]["provenance"]["reference"]
                .as_str()
                .expect("confirmation provenance reference");
        let prefix = format!("awr-local-git-integration:{}:", repo.config.adapter_id);
        let sha256 = reference
            .strip_prefix(&prefix)
            .expect("local_git integration report provenance prefix");
        let integrator = LocalGitIntegrator::open(LocalGitIntegrationConfig {
            enabled: true,
            repository: repo.config.clone(),
        })
        .await
        .unwrap();
        serde_json::from_slice(&integrator.report_bytes(sha256).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn audit19_freeze_after_prepare() {
        for follow_resource_mappings in [false] {
            let repo = git::GitFixture::integration(false);
            let f = integration_fixture::setup_integration_with_candidate(Some(
                repo.integration_candidate(),
            ))
            .await;

            // Update work item "a"'s authoritative contract in PostgreSQL to scope_paths = ["src/export"].
            let row = f
                .admin
                .query_one(
                    "SELECT snapshot_id, contract_json FROM awr_team.work_contracts
                     WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id='a'",
                    &[&TENANT, &PROJECT],
                )
                .await
                .unwrap();
            let snapshot_id: String = row.get(0);
            let mut contract: WorkContract = serde_json::from_value(row.get(1)).unwrap();
            contract.scope_paths = vec!["src/export".into()];
            let new_hash = contract.hash().unwrap();
            f.admin
                .execute(
                    "UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2
                     WHERE tenant_id=$3 AND project_id=$4 AND snapshot_id=$5 AND scope_id='main' AND work_id='a'",
                    &[&json!(contract), &new_hash, &TENANT, &PROJECT, &snapshot_id],
                )
                .await
                .unwrap();

            let p = prepare(&f.reads, A, "a").await;
            let set = integration_fixture::set(&p);
            assert_eq!(set.contract_hash, new_hash);

            // Switch connector "git" to local_git against this bare repository.
            f.store
                .configure_connector(
                    TENANT,
                    PROJECT,
                    WORKER,
                    ConfigureDeliveryConnector {
                        request_id: "configure-local-git-scope".into(),
                        read_set: set.clone(),
                        expected_connector_version: "1".into(),
                        mapping: DeliveryConnectorMapping {
                            connector_id: "git".into(),
                            provider: "local_git".into(),
                            resource: repo.config.resource.clone(),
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

            let claim_id = f.selection.claim_id.clone();
            let fence = f.selection.fence.clone();
            let lease_version = f.selection.lease_version.clone();
            let initial_digest = f.selection.candidate.binding.digest().unwrap();

            let clean_rev = commit_tree_with_files_and_optional_symlink(
                &repo,
                &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
                None,
                "refs/heads/cand-clean",
            );
            let (clean_id, _) = prepare_approved_intent_for_commit(
                &f,
                &repo,
                &set,
                &claim_id,
                &fence,
                &lease_version,
                "clean",
                "2",
                "2",
                Some(initial_digest),
                &clean_rev,
            )
            .await;
            let freeze = WriteFreezeStore::from_config(f.config.clone())
                .freeze(&WriteFreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    scope_kind: FreezeScopeKind::Work,
                    target_id: "a".into(),
                    trigger_kind: FreezeTriggerKind::Manual,
                    frozen_by_actor_id: "supervisor".into(),
                    reason: "Pause before any repository write".into(),
                    release_condition: "Supervisor checks the candidate".into(),
                })
                .await
                .unwrap();
            assert_eq!(freeze.status, FreezeStatus::Active);
            assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), repo.base);
            // Start the REAL LocalGitWorkerRuntime against PostgreSQL + Git.
            let runtime = LocalGitWorkerRuntime::start(
                &service(),
                Some(worker_config(
                    &repo,
                    if follow_resource_mappings {
                        "scope-worker-mapped"
                    } else {
                        "scope-worker-direct"
                    },
                    follow_resource_mappings,
                )),
                DeliverySyncStore::from_config(f.config.clone()),
                |_| Some(WORKER.into()),
            )
            .await
            .unwrap();

            for _ in 0..60 {
                if repo.bare(&["rev-parse", "refs/heads/main"]) != repo.base {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            runtime.shutdown().await;
            let head = repo.bare(&["rev-parse", "refs/heads/main"]);
            eprintln!(
                "freeze={:?} approved_candidate={clean_rev} target_after_worker={head} intent={clean_id}",
                freeze.status
            );
            assert_eq!(head, repo.base, "worker must not advance a frozen task");
        }
    }

    #[tokio::test]
    async fn audit19_selected_candidate_must_match_verification() {
        let f = integration_fixture::setup_integration().await;
        let mut q = query("work.observe");
        q.work_id = Some("a".into());
        let before = f.reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
        assert_eq!(
            before["data"]["five_facts"]["verified"]["status"],
            "satisfied"
        );
        let mut next = f.selection.clone();
        next.request_id = "new-revision".into();
        next.expected_selected_digest = Some(f.request.candidate_digest.clone());
        next.candidate.binding.candidate_version = "2".into();
        next.candidate
            .binding
            .source_revision
            .as_mut()
            .unwrap()
            .value = "d".repeat(64);
        let res = f
            .store
            .select_candidate(TENANT, PROJECT, A, next)
            .await
            .unwrap();
        assert_eq!(res["data"]["selection_version"], "2");
        let after = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
        let verified = &after["data"]["five_facts"]["verified"];
        eprintln!(
            "selection=2 revision={} verified={}",
            "d".repeat(64),
            verified
        );
        assert_ne!(
            verified["status"], "satisfied",
            "CI for candidate 1 should not count for candidate 2"
        );
    }
    #[tokio::test]
    async fn real_local_git_worker_enforces_scope_paths_against_mixed_diff_prefix_trick_and_symlink_then_accepts_clean_commit()
     {
        for follow_resource_mappings in [false, true] {
            let repo = git::GitFixture::integration(false);
            let f = integration_fixture::setup_integration_with_candidate(Some(
                repo.integration_candidate(),
            ))
            .await;

            // Update work item "a"'s authoritative contract in PostgreSQL to scope_paths = ["src/export"].
            let row = f
                .admin
                .query_one(
                    "SELECT snapshot_id, contract_json FROM awr_team.work_contracts
                     WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id='a'",
                    &[&TENANT, &PROJECT],
                )
                .await
                .unwrap();
            let snapshot_id: String = row.get(0);
            let mut contract: WorkContract = serde_json::from_value(row.get(1)).unwrap();
            contract.scope_paths = vec!["src/export".into()];
            let new_hash = contract.hash().unwrap();
            f.admin
                .execute(
                    "UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2
                     WHERE tenant_id=$3 AND project_id=$4 AND snapshot_id=$5 AND scope_id='main' AND work_id='a'",
                    &[&json!(contract), &new_hash, &TENANT, &PROJECT, &snapshot_id],
                )
                .await
                .unwrap();

            let p = prepare(&f.reads, A, "a").await;
            let set = integration_fixture::set(&p);
            assert_eq!(set.contract_hash, new_hash);

            // Switch connector "git" to local_git against this bare repository.
            f.store
                .configure_connector(
                    TENANT,
                    PROJECT,
                    WORKER,
                    ConfigureDeliveryConnector {
                        request_id: "configure-local-git-scope".into(),
                        read_set: set.clone(),
                        expected_connector_version: "1".into(),
                        mapping: DeliveryConnectorMapping {
                            connector_id: "git".into(),
                            provider: "local_git".into(),
                            resource: repo.config.resource.clone(),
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

            // Start the REAL LocalGitWorkerRuntime against PostgreSQL + Git.
            let runtime = LocalGitWorkerRuntime::start(
                &service(),
                Some(worker_config(
                    &repo,
                    if follow_resource_mappings {
                        "scope-worker-mapped"
                    } else {
                        "scope-worker-direct"
                    },
                    follow_resource_mappings,
                )),
                DeliverySyncStore::from_config(f.config.clone()),
                |_| Some(WORKER.into()),
            )
            .await
            .unwrap();

            let claim_id = f.selection.claim_id.clone();
            let fence = f.selection.fence.clone();
            let lease_version = f.selection.lease_version.clone();
            let initial_digest = f.selection.candidate.binding.digest().unwrap();

            // Stage 1: Mixed candidate touching BOTH in-scope `src/export/retry.rs` AND out-of-scope `src/billing/ledger.rs`.
            let mixed_rev = commit_tree_with_files_and_optional_symlink(
                &repo,
                &[
                    ("src/export/retry.rs", EXPORT_RETRY_CONTENT),
                    ("src/billing/ledger.rs", b"pub fn unauthorized_edit() {}\n"),
                ],
                None,
                "refs/heads/cand-mixed",
            );
            let (mixed_id, mixed_digest) = prepare_approved_intent_for_commit(
                &f,
                &repo,
                &set,
                &claim_id,
                &fence,
                &lease_version,
                "mixed",
                "2",
                "2",
                Some(initial_digest),
                &mixed_rev,
            )
            .await;
            let mixed_view = wait_intent_state(&f, &mixed_id, "rejected").await;
            assert_eq!(mixed_view["scope_paths"], json!(["src/export"]));
            assert_eq!(
                mixed_view["confirmation"]["envelope"]["record"]["data"]["outcome"],
                "rejected"
            );
            let mixed_report = load_report_from_confirmation(&repo, &mixed_view).await;
            assert_eq!(mixed_report.outcome, IntegrationOutcome::Rejected);
            assert!(matches!(
                mixed_report.command_outcome,
                Some(LocalGitAttemptOutcome::NotStarted {
                    diagnostic: LocalGitError::DomainRejected
                })
            ));
            assert_eq!(
                mixed_report.out_of_scope_paths,
                vec!["src/billing/ledger.rs".to_string()],
                "follow_resource_mappings={follow_resource_mappings}"
            );
            assert_eq!(
                repo.bare(&["rev-parse", "refs/heads/main"]),
                repo.base,
                "mixed out-of-scope candidate must NEVER advance refs/heads/main"
            );
            assert_eq!(f.guards().await, 0);

            // Stage 2: Segment-boundary prefix trick (`src/export_extra/foo.rs` vs `src/export/`).
            let prefix_rev = commit_tree_with_files_and_optional_symlink(
                &repo,
                &[
                    ("src/export/retry.rs", EXPORT_RETRY_CONTENT),
                    ("src/export_extra/foo.rs", b"pub fn prefix_bypass() {}\n"),
                ],
                None,
                "refs/heads/cand-prefix",
            );
            let (prefix_id, prefix_digest) = prepare_approved_intent_for_commit(
                &f,
                &repo,
                &set,
                &claim_id,
                &fence,
                &lease_version,
                "prefix",
                "3",
                "3",
                Some(mixed_digest),
                &prefix_rev,
            )
            .await;
            let prefix_view = wait_intent_state(&f, &prefix_id, "rejected").await;
            let prefix_report = load_report_from_confirmation(&repo, &prefix_view).await;
            assert_eq!(prefix_report.outcome, IntegrationOutcome::Rejected);
            assert_eq!(
                prefix_report.out_of_scope_paths,
                vec!["src/export_extra/foo.rs".to_string()],
                "follow_resource_mappings={follow_resource_mappings}"
            );
            assert_eq!(
                repo.bare(&["rev-parse", "refs/heads/main"]),
                repo.base,
                "prefix-boundary trick must NEVER advance refs/heads/main"
            );

            // Stage 3: Escaping symlink (120000) `src/export/link` -> `../billing/ledger.rs`.
            let symlink_rev = commit_tree_with_files_and_optional_symlink(
                &repo,
                &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
                Some(("src/export/link", "../billing/ledger.rs")),
                "refs/heads/cand-symlink",
            );
            let (symlink_id, symlink_digest) = prepare_approved_intent_for_commit(
                &f,
                &repo,
                &set,
                &claim_id,
                &fence,
                &lease_version,
                "symlink",
                "4",
                "4",
                Some(prefix_digest),
                &symlink_rev,
            )
            .await;
            let symlink_view = wait_intent_state(&f, &symlink_id, "rejected").await;
            let symlink_report = load_report_from_confirmation(&repo, &symlink_view).await;
            assert_eq!(symlink_report.outcome, IntegrationOutcome::Rejected);
            assert!(matches!(
                symlink_report.command_outcome,
                Some(LocalGitAttemptOutcome::NotStarted {
                    diagnostic: LocalGitError::DomainRejected
                })
            ));
            assert_eq!(
                symlink_report.out_of_scope_paths,
                vec!["src/export/link -> ../billing/ledger.rs".to_string()],
                "follow_resource_mappings={follow_resource_mappings}"
            );
            assert_eq!(
                repo.bare(&["rev-parse", "refs/heads/main"]),
                repo.base,
                "escaping symlink 120000 must NEVER advance refs/heads/main"
            );

            // Stage 4: Clean candidate touching ONLY `src/export/retry.rs` -> SUCCEEDS and advances target ref!
            let clean_rev = commit_tree_with_files_and_optional_symlink(
                &repo,
                &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
                None,
                "refs/heads/cand-clean",
            );
            let (clean_id, _) = prepare_approved_intent_for_commit(
                &f,
                &repo,
                &set,
                &claim_id,
                &fence,
                &lease_version,
                "clean",
                "5",
                "5",
                Some(symlink_digest),
                &clean_rev,
            )
            .await;
            let clean_view = wait_intent_state(&f, &clean_id, "confirmed").await;
            assert_eq!(
                clean_view["confirmation"]["envelope"]["record"]["data"]["outcome"],
                "applied"
            );
            let clean_report = load_report_from_confirmation(&repo, &clean_view).await;
            assert_eq!(clean_report.outcome, IntegrationOutcome::Applied);
            assert!(clean_report.out_of_scope_paths.is_empty());
            assert_eq!(
                repo.bare(&["rev-parse", "refs/heads/main"]),
                clean_rev,
                "clean in-scope candidate must advance refs/heads/main cleanly"
            );

            runtime.shutdown().await;
        }
    }
}
