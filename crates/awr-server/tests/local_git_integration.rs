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
        service::{
            ProjectBinding, ServiceConfig, delivery_sync::WorkerState,
            local_git_worker::LocalGitWorkerRuntime,
        },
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

    async fn setup_export_work_fixture(
        repo: &git::GitFixture,
    ) -> (integration_fixture::Fixture, DeliveryReadSet) {
        let f = integration_fixture::setup_integration_with_candidate(Some(
            repo.integration_candidate(),
        ))
        .await;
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
        f.store
            .configure_connector(
                TENANT,
                PROJECT,
                WORKER,
                ConfigureDeliveryConnector {
                    request_id: "configure-local-git-freeze-test".into(),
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
        (f, set)
    }

    async fn unfreeze_with_receipt(
        store: &WriteFreezeStore,
        freeze: &WriteFreezeRecord,
        evidence_ref: &str,
    ) {
        let unfrozen = store
            .unfreeze(&UnfreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                freeze_id: freeze.freeze_id.clone(),
                unfrozen_by_actor_id: "supervisor".into(),
                verification_receipt: VerificationReceipt {
                    verified_condition: freeze.release_condition.clone(),
                    evidence_ref: evidence_ref.into(),
                    verified_by_actor_id: "supervisor".into(),
                    summary: Some("Verified release condition before lifting freeze".into()),
                    evidence_digest: None,
                },
            })
            .await
            .unwrap();
        assert_eq!(unfrozen.status, FreezeStatus::Unfrozen);
    }

    #[tokio::test]
    async fn freeze_after_prepare_blocks_direct_and_resource_mapped_worker_then_resumes_after_unfreeze_and_preserves_inspect()
     {
        for (follow_resource_mappings, scope_kind, target_id) in [
            (false, FreezeScopeKind::Resource, "src/export"),
            (true, FreezeScopeKind::Workstream, "alpha"),
        ] {
            let repo = git::GitFixture::integration(false);
            let (f, set) = setup_export_work_fixture(&repo).await;
            let freeze_store = WriteFreezeStore::from_config(f.config.clone());

            let claim_id = f.selection.claim_id.clone();
            let fence = f.selection.fence.clone();
            let lease_version = f.selection.lease_version.clone();
            let initial_digest = f.selection.candidate.binding.digest().unwrap();

            // Verify freeze BEFORE prepare blocks new prepare_integration fail-closed.
            let pre_freeze = freeze_store
                .freeze(&WriteFreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    scope_kind,
                    target_id: target_id.into(),
                    trigger_kind: FreezeTriggerKind::Manual,
                    frozen_by_actor_id: "supervisor".into(),
                    reason: "Freeze before prepare".into(),
                    release_condition: "Clear before prepare".into(),
                })
                .await
                .unwrap();
            let blocked_prepare = f
                .store
                .prepare_integration(
                    TENANT,
                    PROJECT,
                    SUPERVISOR,
                    PrepareDeliveryIntegration {
                        request_id: "prepare-while-frozen".into(),
                        read_set: set.clone(),
                        connector_id: "git".into(),
                        connector_version: "2".into(),
                        candidate_digest: initial_digest.clone(),
                        selection_version: "1".into(),
                        evidence_id: f.request.evidence_id.clone(),
                        review_round_id: f.request.review_round_id.clone(),
                        review_decision_id: f.request.review_decision_id.clone(),
                        operation: IntegrationOperation::FastForward,
                    },
                )
                .await;
            assert!(
                matches!(blocked_prepare, Err(PgError::ProjectNotAvailable)),
                "prepare_integration must fail closed while frozen, got {blocked_prepare:?}"
            );
            unfreeze_with_receipt(&freeze_store, &pre_freeze, "evidence://clear-pre-freeze").await;

            // Prepare an approved clean candidate, then freeze AFTER prepare.
            let clean_rev = commit_tree_with_files_and_optional_symlink(
                &repo,
                &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
                None,
                "refs/heads/cand-freeze-resume",
            );
            let (clean_id, _) = prepare_approved_intent_for_commit(
                &f,
                &repo,
                &set,
                &claim_id,
                &fence,
                &lease_version,
                "clean-resume",
                "2",
                "2",
                Some(initial_digest),
                &clean_rev,
            )
            .await;

            let freeze = freeze_store
                .freeze(&WriteFreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    scope_kind,
                    target_id: target_id.into(),
                    trigger_kind: FreezeTriggerKind::Manual,
                    frozen_by_actor_id: "supervisor".into(),
                    reason: "Pause integration after prepare".into(),
                    release_condition: "Supervisor signed off on candidate".into(),
                })
                .await
                .unwrap();

            // Schedule must mark the work and queued intent as write_frozen, and inspect_integration must succeed.
            let scheduled = f
                .store
                .schedule(
                    TENANT,
                    PROJECT,
                    WORKER,
                    DeliveryScheduleQuery {
                        work_id: "a".into(),
                        connector_id: "git".into(),
                        cursor: None,
                        limit: 4,
                    },
                )
                .await
                .unwrap();
            assert_eq!(scheduled["write_frozen"], true);
            assert_eq!(scheduled["integrations"][0]["write_frozen"], true);
            let inspected_while_frozen = f
                .store
                .inspect_integration(TENANT, PROJECT, WORKER, "a", &clean_id)
                .await
                .unwrap();
            assert_eq!(inspected_while_frozen["state"], "prepared");

            // Start the real LocalGitWorker (direct or resource-mapped) while frozen.
            let runtime = LocalGitWorkerRuntime::start(
                &service(),
                Some(worker_config(
                    &repo,
                    if follow_resource_mappings {
                        "freeze-worker-mapped"
                    } else {
                        "freeze-worker-direct"
                    },
                    follow_resource_mappings,
                )),
                DeliverySyncStore::from_config(f.config.clone()),
                |_| Some(WORKER.into()),
            )
            .await
            .unwrap();
            let monitor = runtime.monitor();
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if monitor.snapshots().first().is_some_and(|s| s.polls >= 4) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            })
            .await
            .expect("worker should keep polling cleanly while task is frozen");
            let snap = &monitor.snapshots()[0];
            assert_eq!(snap.state, WorkerState::Running);
            assert_eq!(snap.failure_code, None);
            assert_eq!(
                repo.bare(&["rev-parse", "refs/heads/main"]),
                repo.base,
                "frozen intent must not advance refs/heads/main (follow_resource_mappings={follow_resource_mappings})"
            );
            let still_prepared = f
                .store
                .inspect_integration(TENANT, PROJECT, WORKER, "a", &clean_id)
                .await
                .unwrap();
            assert_eq!(still_prepared["state"], "prepared");

            // Lift the freeze; the live worker must merge cleanly without restart.
            unfreeze_with_receipt(&freeze_store, &freeze, "evidence://supervisor-signoff").await;
            let confirmed = wait_intent_state(&f, &clean_id, "confirmed").await;
            assert_eq!(
                confirmed["confirmation"]["envelope"]["record"]["data"]["outcome"],
                "applied"
            );
            assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), clean_rev);

            // Re-freezing after execution must still allow inspecting the completed integration.
            freeze_store
                .freeze(&WriteFreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    scope_kind: FreezeScopeKind::Work,
                    target_id: "a".into(),
                    trigger_kind: FreezeTriggerKind::Manual,
                    frozen_by_actor_id: "supervisor".into(),
                    reason: "Post-merge audit freeze".into(),
                    release_condition: "Audit finished".into(),
                })
                .await
                .unwrap();
            let inspected_post_freeze = f
                .store
                .inspect_integration(TENANT, PROJECT, WORKER, "a", &clean_id)
                .await
                .unwrap();
            assert_eq!(inspected_post_freeze["state"], "confirmed");

            runtime.shutdown().await;
        }
    }

    #[tokio::test]
    async fn freeze_after_lease_blocks_dispatch_and_freeze_after_dispatch_blocks_recheck_without_git_write()
     {
        let repo = git::GitFixture::integration(false);
        let (f, set) = setup_export_work_fixture(&repo).await;
        let freeze_store = WriteFreezeStore::from_config(f.config.clone());

        let claim_id = f.selection.claim_id.clone();
        let fence = f.selection.fence.clone();
        let lease_version = f.selection.lease_version.clone();
        let initial_digest = f.selection.candidate.binding.digest().unwrap();

        let clean_rev = commit_tree_with_files_and_optional_symlink(
            &repo,
            &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
            None,
            "refs/heads/cand-after-lease",
        );
        let (intent_id, _) = prepare_approved_intent_for_commit(
            &f,
            &repo,
            &set,
            &claim_id,
            &fence,
            &lease_version,
            "after-lease",
            "2",
            "2",
            Some(initial_digest),
            &clean_rev,
        )
        .await;

        // 1. Acquire a live lease BEFORE freezing.
        let leased = f
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                LeaseDeliveryIntegration {
                    request_id: "lease-before-freeze".into(),
                    read_set: set.clone(),
                    integration_id: intent_id.clone(),
                    lease_seconds: 60,
                },
            )
            .await
            .unwrap();
        let lease_id = leased["data"]["lease_id"].as_str().unwrap().to_owned();

        // 2. Freeze AFTER lease, BEFORE dispatch.
        let freeze_after_lease = freeze_store
            .freeze(&WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Work,
                target_id: "a".into(),
                trigger_kind: FreezeTriggerKind::Manual,
                frozen_by_actor_id: "supervisor".into(),
                reason: "Freeze after lease before dispatch".into(),
                release_condition: "Verified safe to dispatch".into(),
            })
            .await
            .unwrap();

        let dispatch_blocked = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                DispatchDeliveryIntegration {
                    request_id: "dispatch-while-frozen".into(),
                    read_set: set.clone(),
                    integration_id: intent_id.clone(),
                    lease_id: lease_id.clone(),
                },
            )
            .await;
        assert!(
            matches!(dispatch_blocked, Err(PgError::ProjectNotAvailable)),
            "dispatch_integration must reject frozen lease, got {:?}",
            dispatch_blocked.err()
        );
        let view = f
            .store
            .inspect_integration(TENANT, PROJECT, WORKER, "a", &intent_id)
            .await
            .unwrap();
        assert_eq!(view["state"], "leased");
        assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), repo.base);

        // 3. Unfreeze so dispatch issues the unique permit, then freeze AGAIN right before recheck_integration!
        unfreeze_with_receipt(&freeze_store, &freeze_after_lease, "evidence://dispatch-ok").await;
        let dispatched = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                DispatchDeliveryIntegration {
                    request_id: "dispatch-after-unfreeze".into(),
                    read_set: set.clone(),
                    integration_id: intent_id.clone(),
                    lease_id: lease_id.clone(),
                },
            )
            .await
            .unwrap();
        let permit = dispatched
            .permit
            .expect("first dispatch after unfreeze must yield one permit");

        let _freeze_after_dispatch = freeze_store
            .freeze(&WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Work,
                target_id: "a".into(),
                trigger_kind: FreezeTriggerKind::Manual,
                frozen_by_actor_id: "supervisor".into(),
                reason: "Freeze after dispatch before git update-ref".into(),
                release_condition: "Operator re-audit complete".into(),
            })
            .await
            .unwrap();

        // Direct recheck_integration fails closed with ProjectNotAvailable.
        let recheck = f
            .store
            .recheck_integration(TENANT, PROJECT, WORKER, &permit)
            .await;
        assert!(
            matches!(recheck, Err(PgError::ProjectNotAvailable)),
            "recheck_integration must reject frozen permit, got {recheck:?}"
        );

        // LocalGitIntegrator::execute_permit must abort BEFORE git update-ref and record NotStarted.
        let integrator = LocalGitIntegrator::open(LocalGitIntegrationConfig {
            enabled: true,
            repository: repo.config.clone(),
        })
        .await
        .unwrap()
        .with_scope_paths(vec!["src/export".into()]);
        let snapshot = integrator
            .execute_permit(&f.store, WORKER, permit, "freeze-recheck-probe")
            .await
            .unwrap();
        assert_eq!(snapshot.report.outcome, IntegrationOutcome::Rejected);
        assert!(matches!(
            snapshot.report.command_outcome,
            Some(LocalGitAttemptOutcome::NotStarted {
                diagnostic: LocalGitError::AuthorizationUnavailable
            })
        ));
        assert_eq!(
            repo.bare(&["rev-parse", "refs/heads/main"]),
            repo.base,
            "freeze at recheck boundary must NEVER advance refs/heads/main"
        );

        // Reconciliation and inspection of the already-dispatched attempt must still work while frozen
        // and release the target guard cleanly.
        let reconciled = integrator
            .reconcile_original_current(&f.store, WORKER, &intent_id)
            .await
            .unwrap();
        assert_eq!(reconciled["integration"]["data"]["state"], "rejected");
        assert_eq!(f.guards().await, 0);
        let inspected = f
            .store
            .inspect_integration(TENANT, PROJECT, WORKER, "a", &intent_id)
            .await
            .unwrap();
        assert_eq!(inspected["state"], "rejected");
    }

    #[tokio::test]
    async fn unfreeze_after_contract_or_candidate_change_blocks_stale_intent_and_merges_fresh_intent()
     {
        let repo = git::GitFixture::integration(false);
        let (f, set_v1) = setup_export_work_fixture(&repo).await;
        let freeze_store = WriteFreezeStore::from_config(f.config.clone());

        let claim_id = f.selection.claim_id.clone();
        let fence = f.selection.fence.clone();
        let lease_version = f.selection.lease_version.clone();
        let initial_digest = f.selection.candidate.binding.digest().unwrap();

        let rev_v1 = commit_tree_with_files_and_optional_symlink(
            &repo,
            &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
            None,
            "refs/heads/cand-v1",
        );
        let (stale_id, stale_digest) = prepare_approved_intent_for_commit(
            &f,
            &repo,
            &set_v1,
            &claim_id,
            &fence,
            &lease_version,
            "v1",
            "2",
            "2",
            Some(initial_digest),
            &rev_v1,
        )
        .await;

        let freeze = freeze_store
            .freeze(&WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Work,
                target_id: "a".into(),
                trigger_kind: FreezeTriggerKind::Manual,
                frozen_by_actor_id: "supervisor".into(),
                reason: "Freeze while revision is superseded".into(),
                release_condition: "Replacement revision verified".into(),
            })
            .await
            .unwrap();

        // Unfreeze, then advance the selection to a newer candidate V2 before the worker runs.
        unfreeze_with_receipt(&freeze_store, &freeze, "evidence://replacement-ready").await;

        let rev_v2 = commit_tree_with_files_and_optional_symlink(
            &repo,
            &[(
                "src/export/retry.rs",
                b"pub fn retry_export() -> bool { /* v2 */ true }\n",
            )],
            None,
            "refs/heads/cand-v2",
        );
        let candidate_v2 = {
            let bytes_v2 = b"pub fn retry_export() -> bool { /* v2 */ true }\n";
            let manifest = ArtifactManifest {
                entries: vec![ArtifactEntry {
                    artifact_id: "export-retry".into(),
                    sha256: git::sha(bytes_v2),
                    byte_length: bytes_v2.len().to_string(),
                    locator: "git-blob:src/export/retry.rs".into(),
                }],
            };
            serde_json::from_value::<DeliveryCandidate>(json!({
                "binding": {
                    "tenant_id": TENANT,
                    "project_id": PROJECT,
                    "scope_id": "main",
                    "workstream_id": set_v1.workstream_id,
                    "work_id": "a",
                    "candidate_id": "export-candidate",
                    "candidate_version": "3",
                    "contract_hash": set_v1.contract_hash,
                    "manifest_digest": manifest.digest().unwrap(),
                    "source_revision": {
                        "resource": repo.config.resource,
                        "format": repo.format,
                        "value": rev_v2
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
        };
        let digest_v2 = candidate_v2.binding.digest().unwrap();
        f.store
            .select_candidate(
                TENANT,
                PROJECT,
                A,
                SelectDeliveryCandidate {
                    request_id: "select-v2-after-unfreeze".into(),
                    read_set: set_v1.clone(),
                    expected_selected_digest: Some(stale_digest),
                    session_id: "session-a".into(),
                    claim_id: claim_id.clone(),
                    fence: fence.clone(),
                    lease_version: lease_version.clone(),
                    candidate: candidate_v2.clone(),
                },
            )
            .await
            .unwrap();

        // Attempting to lease the stale pre-freeze intent must fail with PreconditionsChanged.
        let stale_lease = f
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                LeaseDeliveryIntegration {
                    request_id: "lease-stale-after-unfreeze".into(),
                    read_set: set_v1.clone(),
                    integration_id: stale_id.clone(),
                    lease_seconds: 30,
                },
            )
            .await;
        assert!(
            matches!(stale_lease, Err(PgError::PreconditionsChanged)),
            "stale intent must be rejected with PreconditionsChanged after unfreeze + version change, got {stale_lease:?}"
        );
        assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), repo.base);

        // Withdraw stale intent, prepare fresh intent for V2, and verify the real worker merges V2.
        f.store
            .reject_prepared_integration(
                TENANT,
                PROJECT,
                SUPERVISOR,
                RejectPreparedDeliveryIntegration {
                    request_id: "reject-stale-v1".into(),
                    read_set: set_v1.clone(),
                    integration_id: stale_id,
                    reason: "Superseded by v2 after unfreeze".into(),
                },
            )
            .await
            .unwrap();

        // Re-execute/review/verify V2 and prepare a fresh intent.
        let bytes_v2 = b"pub fn retry_export() -> bool { /* v2 */ true }\n";
        let exec = integration_fixture::run(
            &f.reads,
            A,
            "exec-prep-v2",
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
            "exec-start-v2",
            "execution.start",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "execution_id": exec["execution_id"],
                "expected_execution_version": exec["execution_version"],
                "claim_id": claim_id,
                "expected_fence": fence,
                "expected_lease_version": lease_version,
                "expected_work_version": prepare(&f.reads, A, "a").await["data"]["runtime"]["work_version"],
                "execution_mode": "caller_managed"
            }),
        )
        .await;
        let artifact_sha_v2 = git::sha(bytes_v2);
        integration_fixture::run(
            &f.reads,
            A,
            "exec-report-v2",
            "execution.report",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "execution_id": exec["execution_id"],
                "expected_execution_version": started["execution_version"],
                "outcome": "succeeded",
                "output_digest": artifact_sha_v2,
                "observed_paths": ["src/export/retry.rs"],
                "note": "Reported v2 export fix.",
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
            "evidence-v2",
            "evidence.submit",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "artifact_text": std::str::from_utf8(bytes_v2).unwrap(),
                "input_digest": INPUT,
                "execution_id": exec["execution_id"],
                "dirty_tree": false,
                "payload": {
                    "passed": true,
                    "output_digest": artifact_sha_v2,
                    "delivery_candidate_digest": digest_v2
                }
            }),
        )
        .await;
        let round = integration_fixture::run(
            &f.reads,
            A,
            "review-open-v2",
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
            "review-approve-v2",
            "review.decide",
            json!({
                "session_id": "session-reviewer",
                "expected_session_version": "1",
                "round_id": round["round_id"],
                "decision": "approve",
                "reason": "Approved fresh v2 candidate after unfreeze."
            }),
        )
        .await;
        let inspection = f
            .store
            .reserve_inspection(
                TENANT,
                PROJECT,
                WORKER,
                ReserveDeliveryInspection {
                    request_id: "reserve-v2".into(),
                    read_set: set_v1.clone(),
                    connector_id: "git".into(),
                    connector_version: "2".into(),
                    candidate_digest: digest_v2.clone(),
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
                    request_id: "ingest-v2".into(),
                    read_set: set_v1.clone(),
                    connector_id: "git".into(),
                    inspection_id: inspection["data"]["inspection_id"].as_str().unwrap().into(),
                    event_id: "check-v2".into(),
                    records: vec![DeliveryEnvelope {
                        protocol: DELIVERY_PROTOCOL.into(),
                        protocol_version: DELIVERY_PROTOCOL_VERSION,
                        record: DeliveryRecord::Verification(VerificationRun {
                            binding: candidate_v2.binding.clone(),
                            run_id: "run-v2".into(),
                            check: "report".into(),
                            outcome: VerificationOutcome::Passed,
                            result_artifact: Some(candidate_v2.manifest.entries[0].clone()),
                            provenance: FactProvenance {
                                source: FactSource::AdapterObservation,
                                reference: "fixture://check/v2".into(),
                                observed_at_unix_ms: None,
                                recorded_at_unix_ms: 1,
                            },
                        }),
                    }],
                },
            )
            .await
            .unwrap();
        let fresh_prepared = f
            .store
            .prepare_integration(
                TENANT,
                PROJECT,
                SUPERVISOR,
                PrepareDeliveryIntegration {
                    request_id: "prepare-fresh-v2".into(),
                    read_set: set_v1.clone(),
                    connector_id: "git".into(),
                    connector_version: "2".into(),
                    candidate_digest: digest_v2,
                    selection_version: "3".into(),
                    evidence_id: evidence["evidence_id"].as_str().unwrap().into(),
                    review_round_id: round["round_id"].as_str().unwrap().into(),
                    review_decision_id: decision["decision_id"].as_str().unwrap().into(),
                    operation: IntegrationOperation::FastForward,
                },
            )
            .await
            .unwrap();
        let fresh_id = fresh_prepared["data"]["integration_id"]
            .as_str()
            .unwrap()
            .to_owned();

        let runtime = LocalGitWorkerRuntime::start(
            &service(),
            Some(worker_config(&repo, "unfreeze-fresh-worker", false)),
            DeliverySyncStore::from_config(f.config.clone()),
            |_| Some(WORKER.into()),
        )
        .await
        .unwrap();
        let confirmed = wait_intent_state(&f, &fresh_id, "confirmed").await;
        assert_eq!(
            confirmed["confirmation"]["envelope"]["record"]["data"]["outcome"],
            "applied"
        );
        assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), rev_v2);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn unrelated_unfrozen_sibling_task_advances_while_frozen_task_stays_paused() {
        let repo_a = git::GitFixture::integration(false);
        let mut repo_b = git::GitFixture::integration(false);
        repo_b.config.resource = "local-git://fixture-sibling-b".into();
        let (f, set_a) = setup_export_work_fixture(&repo_a).await;

        // Provision work item "b-private" (workstream 2 = "private-beta") with its own scope_paths,
        // write grants, claim, candidate, execution, review, and local_git connector to repo_b.
        let ws_b = awr_core::Id::from(2);
        let row_b = f
            .admin
            .query_one(
                "SELECT snapshot_id, contract_json FROM awr_team.work_contracts
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id='b-private'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let snapshot_id: String = row_b.get(0);
        let contract_a: WorkContract = serde_json::from_value(
            prepare(&f.reads, A, "a").await["data"]["published_contract"].clone(),
        )
        .unwrap();
        let mut contract_b: WorkContract = serde_json::from_value(row_b.get(1)).unwrap();
        contract_b.codec = contract_a.codec;
        contract_b.completion_policy = contract_a.completion_policy;
        contract_b.execution_settlement = Some(awr_team::ExecutionSettlementPolicy {
            mode: awr_team::ExecutionSettlementMode::IndependentWorkspaceV1,
            workspace_id: "synthetic-workspace-b".into(),
        });
        contract_b.scope_paths = vec!["src/billing".into()];
        let hash_b = contract_b.hash().unwrap();
        f.admin
            .execute(
                "UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2
                 WHERE tenant_id=$3 AND project_id=$4 AND snapshot_id=$5 AND scope_id='main' AND work_id='b-private'",
                &[&json!(contract_b), &hash_b, &TENANT, &PROJECT, &snapshot_id],
            )
            .await
            .unwrap();
        for (actor, client, can_manage) in [
            ("agent", "cli-a", false),
            ("reviewer", "cli-reviewer", false),
            ("supervisor", "cli-supervisor", false),
            ("integrator", "cli-worker", true),
        ] {
            f.admin
                .execute(
                    "INSERT INTO awr_team.workstream_grants
                        (tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_manage)
                     VALUES($1,$2,$3,$4,$5,1,true,true,$6)
                     ON CONFLICT (tenant_id,project_id,actor_id,client_id,workstream_id)
                     DO UPDATE SET can_read=true,can_write=true,can_manage=$6,grant_version=workstream_grants.grant_version+1",
                    &[&TENANT, &PROJECT, &actor, &client, &ws_b.to_string(), &can_manage],
                )
                .await
                .unwrap();
        }
        // Start a separate executor session for "b-private" using a distinct actor/client?
        // Actually reuse actor "agent" on a separate parallel channel or release/start session on "b-private"
        // by provisioning a dedicated developer agent "agent-b" so "a"'s active claim stays untouched.
        let token_b =
            "awr1.worker-b.dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
        f.admin
            .execute(
                "INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
                 VALUES($1,'agent-b','agent','Worker B','active')",
                &[&TENANT],
            )
            .await
            .unwrap();
        f.admin
            .execute(
                "INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
                 VALUES($1,$2,'agent-b','developer')",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        f.admin
            .execute(
                "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
                 VALUES($1,'worker-b','agent-b','cli-b-agent',$2)",
                &[&TENANT, &workstream_credential_hash(token_b).unwrap()],
            )
            .await
            .unwrap();
        f.admin
            .execute(
                "INSERT INTO awr_team.workstream_grants
                    (tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,can_manage)
                 VALUES($1,$2,'agent-b','cli-b-agent',$3,1,true,true,false)",
                &[&TENANT, &PROJECT, &ws_b.to_string()],
            )
            .await
            .unwrap();
        f.admin
            .execute(
                "INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
                 VALUES($1,$2,'bind-agent-b','member-a','agent-b','active')",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let auth_store = AuthorizationStore::from_config(f.config.clone());
        for (actor, client, member, binding, actions) in [
            (
                "agent-b",
                "cli-b-agent",
                "member-a",
                "bind-agent-b",
                vec![
                    awr_core::AuthorizedAction::Inspect,
                    awr_core::AuthorizedAction::StartWork,
                    awr_core::AuthorizedAction::ClaimCoordination,
                ],
            ),
            (
                "reviewer",
                "cli-reviewer",
                "member-b",
                "bind-reviewer",
                vec![
                    awr_core::AuthorizedAction::Inspect,
                    awr_core::AuthorizedAction::StartWork,
                    awr_core::AuthorizedAction::Review,
                ],
            ),
            (
                "supervisor",
                "cli-supervisor",
                "member-supervisor",
                "bind-supervisor",
                vec![
                    awr_core::AuthorizedAction::Inspect,
                    awr_core::AuthorizedAction::FinalizeDelivery,
                ],
            ),
        ] {
            auth_store
                .issue(
                    TENANT,
                    PROJECT,
                    &awr_core::IssueAuthorizationRequest {
                        request_key: format!("grant-ws2-{actor}"),
                        authorization: awr_core::AgentAuthorization {
                            id: format!("grant-ws2-{actor}"),
                            authorizer_person_id: awr_core::PersonId::new(member).unwrap(),
                            responsible_person_id: awr_core::PersonId::new(member).unwrap(),
                            subject_kind: awr_core::ExecutionSubjectKind::Agent,
                            subject_id: actor.into(),
                            client_id: client.into(),
                            session_id: None,
                            model_id: None,
                            scope: awr_core::AuthorizationScope::Workstream {
                                project_id: PROJECT.into(),
                                workstream_id: ws_b.to_string(),
                            },
                            actions: actions.into_iter().collect(),
                            expires_at_ms: None,
                            status: awr_core::AuthorizationStatus::Active,
                            revoked_at_ms: None,
                            revoked_by: None,
                            verifiable_capabilities: vec![],
                            self_reported_skill_hints: vec![],
                            parent_authorization_id: None,
                            maintainer_person_id: None,
                            created_at_ms: 1000,
                            binding_id: Some(binding.into()),
                        },
                    },
                )
                .await
                .unwrap();
        }
        f.admin
            .execute(
                "INSERT INTO awr_team.sessions
                    (tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
                 VALUES($1,$2,'session-b-private','main','b-private','agent-b','cli-b-agent','conv-b','active',$3,1)",
                &[&TENANT, &PROJECT, &ws_b.to_string()],
            )
            .await
            .unwrap();

        let p_b = prepare(&f.reads, token_b, "b-private").await;
        let set_b: DeliveryReadSet = serde_json::from_value(json!({
            "work_id": "b-private",
            "workstream_id": p_b["workstream_id"],
            "coordinator_epoch": p_b["coordinator_epoch"],
            "source_snapshot_id": p_b["source_snapshot_id"],
            "authority_version": p_b["authority_version"],
            "ownership_version": p_b["data"]["ownership_version"],
            "contract_hash": p_b["data"]["contract_hash"]
        }))
        .unwrap();
        f.store
            .configure_connector(
                TENANT,
                PROJECT,
                WORKER,
                ConfigureDeliveryConnector {
                    request_id: "configure-local-git-b".into(),
                    read_set: set_b.clone(),
                    expected_connector_version: "0".into(),
                    mapping: DeliveryConnectorMapping {
                        connector_id: "git-b".into(),
                        provider: "local_git".into(),
                        resource: repo_b.config.resource.clone(),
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

        // Prepare approved intent for frozen task "a" (repo_a).
        let rev_a = commit_tree_with_files_and_optional_symlink(
            &repo_a,
            &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
            None,
            "refs/heads/cand-a-frozen",
        );
        let (intent_a, _) = prepare_approved_intent_for_commit(
            &f,
            &repo_a,
            &set_a,
            &f.selection.claim_id,
            &f.selection.fence,
            &f.selection.lease_version,
            "sibling-a",
            "2",
            "2",
            Some(f.selection.candidate.binding.digest().unwrap()),
            &rev_a,
        )
        .await;

        // Claim, execute, review, verify, and prepare approved intent for unfrozen task "b-private" (repo_b).
        let cmd_store = WorkstreamCommandStore::from_config(f.config.clone());
        let claimed_b = cmd_store
            .execute(
                TENANT,
                PROJECT,
                token_b,
                command(
                    &prepare(&f.reads, token_b, "b-private").await,
                    "claim-b",
                    "task.claim_available",
                    json!({
                        "session_id": "session-b-private",
                        "expected_session_version": "1",
                        "expected_responsibility_version": "0",
                        "expected_work_version": "0",
                        "ttl_seconds": 3600
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let claim_b = claimed_b["claim_id"].as_str().unwrap().to_owned();
        let fence_b = claimed_b["fence"].as_str().unwrap().to_owned();
        let lease_b = claimed_b["lease_version"].as_str().unwrap().to_owned();

        let billing_bytes = b"pub fn invoice_total() -> u64 { 42 }\n";
        let rev_b = commit_tree_with_files_and_optional_symlink(
            &repo_b,
            &[("src/billing/invoice.rs", billing_bytes)],
            None,
            "refs/heads/cand-b-clean",
        );
        let manifest_b = ArtifactManifest {
            entries: vec![ArtifactEntry {
                artifact_id: "billing-invoice".into(),
                sha256: git::sha(billing_bytes),
                byte_length: billing_bytes.len().to_string(),
                locator: "git-blob:src/billing/invoice.rs".into(),
            }],
        };
        let candidate_b: DeliveryCandidate = serde_json::from_value(json!({
            "binding": {
                "tenant_id": TENANT,
                "project_id": PROJECT,
                "scope_id": "main",
                "workstream_id": set_b.workstream_id,
                "work_id": "b-private",
                "candidate_id": "billing-candidate",
                "candidate_version": "1",
                "contract_hash": set_b.contract_hash,
                "manifest_digest": manifest_b.digest().unwrap(),
                "source_revision": {
                    "resource": repo_b.config.resource,
                    "format": repo_b.format,
                    "value": rev_b
                },
                "required_checks": ["report"],
                "target": {
                    "resource": repo_b.config.resource,
                    "reference": repo_b.config.target_reference,
                    "precondition": {
                        "kind": "exact",
                        "revision": {
                            "resource": repo_b.config.resource,
                            "format": repo_b.format,
                            "value": repo_b.base
                        }
                    }
                }
            },
            "manifest": manifest_b
        }))
        .unwrap();
        let digest_b = candidate_b.binding.digest().unwrap();
        f.store
            .select_candidate(
                TENANT,
                PROJECT,
                token_b,
                SelectDeliveryCandidate {
                    request_id: "select-b".into(),
                    read_set: set_b.clone(),
                    expected_selected_digest: None,
                    session_id: "session-b-private".into(),
                    claim_id: claim_b.clone(),
                    fence: fence_b.clone(),
                    lease_version: lease_b.clone(),
                    candidate: candidate_b.clone(),
                },
            )
            .await
            .unwrap();
        let exec_b = cmd_store
            .execute(
                TENANT,
                PROJECT,
                token_b,
                command(
                    &prepare(&f.reads, token_b, "b-private").await,
                    "exec-prep-b",
                    "execution.prepare",
                    json!({
                        "session_id": "session-b-private",
                        "expected_session_version": "1",
                        "claim_id": claim_b,
                        "expected_fence": fence_b,
                        "expected_lease_version": lease_b,
                        "expected_work_version": prepare(&f.reads, token_b, "b-private").await["data"]["runtime"]["work_version"],
                        "input_digest": INPUT,
                        "declared_scope": ["src/billing"]
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let started_b = cmd_store
            .execute(
                TENANT,
                PROJECT,
                token_b,
                command(
                    &prepare(&f.reads, token_b, "b-private").await,
                    "exec-start-b",
                    "execution.start",
                    json!({
                        "session_id": "session-b-private",
                        "expected_session_version": "1",
                        "execution_id": exec_b["execution_id"],
                        "expected_execution_version": exec_b["execution_version"],
                        "claim_id": claim_b,
                        "expected_fence": fence_b,
                        "expected_lease_version": lease_b,
                        "expected_work_version": prepare(&f.reads, token_b, "b-private").await["data"]["runtime"]["work_version"],
                        "execution_mode": "caller_managed"
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let sha_b = git::sha(billing_bytes);
        cmd_store
            .execute(
                TENANT,
                PROJECT,
                token_b,
                command(
                    &prepare(&f.reads, token_b, "b-private").await,
                    "exec-report-b",
                    "execution.report",
                    json!({
                        "session_id": "session-b-private",
                        "expected_session_version": "1",
                        "execution_id": exec_b["execution_id"],
                        "expected_execution_version": started_b["execution_version"],
                        "outcome": "succeeded",
                        "output_digest": sha_b,
                        "observed_paths": ["src/billing/invoice.rs"],
                        "note": "Billing change verified.",
                        "workspace_settlement": {
                            "workspace_id": "synthetic-workspace-b",
                            "input_digest": INPUT,
                            "environment_digest": "c".repeat(64),
                            "claim_id": claim_b,
                            "expected_fence": fence_b,
                            "expected_lease_version": lease_b,
                            "executor_stopped": true,
                            "no_external_effects": true
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        let ev_b = cmd_store
            .execute(
                TENANT,
                PROJECT,
                token_b,
                command(
                    &prepare(&f.reads, token_b, "b-private").await,
                    "evidence-b",
                    "evidence.submit",
                    json!({
                        "session_id": "session-b-private",
                        "expected_session_version": "1",
                        "artifact_text": std::str::from_utf8(billing_bytes).unwrap(),
                        "input_digest": INPUT,
                        "execution_id": exec_b["execution_id"],
                        "dirty_tree": false,
                        "payload": {
                            "passed": true,
                            "output_digest": sha_b,
                            "delivery_candidate_digest": digest_b
                        }
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let round_b = cmd_store
            .execute(
                TENANT,
                PROJECT,
                token_b,
                command(
                    &prepare(&f.reads, token_b, "b-private").await,
                    "review-open-b",
                    "review.open",
                    json!({
                        "session_id": "session-b-private",
                        "expected_session_version": "1",
                        "evidence_id": ev_b["evidence_id"]
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        f.admin
            .execute(
                "INSERT INTO awr_team.sessions
                    (tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
                 VALUES($1,$2,'session-reviewer-b','main','b-private','reviewer','cli-reviewer','conv-reviewer-b','active',$3,1)",
                &[&TENANT, &PROJECT, &ws_b.to_string()],
            )
            .await
            .unwrap();
        let decision_b = cmd_store
            .execute(
                TENANT,
                PROJECT,
                REVIEWER,
                command(
                    &prepare(&f.reads, REVIEWER, "b-private").await,
                    "review-approve-b",
                    "review.decide",
                    json!({
                        "session_id": "session-reviewer-b",
                        "expected_session_version": "1",
                        "round_id": round_b["round_id"],
                        "decision": "approve",
                        "reason": "Approved unrelated billing task."
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let insp_b = f
            .store
            .reserve_inspection(
                TENANT,
                PROJECT,
                WORKER,
                ReserveDeliveryInspection {
                    request_id: "reserve-b".into(),
                    read_set: set_b.clone(),
                    connector_id: "git-b".into(),
                    connector_version: "1".into(),
                    candidate_digest: digest_b.clone(),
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
                    request_id: "ingest-b".into(),
                    read_set: set_b.clone(),
                    connector_id: "git-b".into(),
                    inspection_id: insp_b["data"]["inspection_id"].as_str().unwrap().into(),
                    event_id: "check-b".into(),
                    records: vec![DeliveryEnvelope {
                        protocol: DELIVERY_PROTOCOL.into(),
                        protocol_version: DELIVERY_PROTOCOL_VERSION,
                        record: DeliveryRecord::Verification(VerificationRun {
                            binding: candidate_b.binding.clone(),
                            run_id: "run-b".into(),
                            check: "report".into(),
                            outcome: VerificationOutcome::Passed,
                            result_artifact: Some(candidate_b.manifest.entries[0].clone()),
                            provenance: FactProvenance {
                                source: FactSource::AdapterObservation,
                                reference: "fixture://check/b".into(),
                                observed_at_unix_ms: None,
                                recorded_at_unix_ms: 1,
                            },
                        }),
                    }],
                },
            )
            .await
            .unwrap();
        let prepared_b = f
            .store
            .prepare_integration(
                TENANT,
                PROJECT,
                SUPERVISOR,
                PrepareDeliveryIntegration {
                    request_id: "prepare-b".into(),
                    read_set: set_b.clone(),
                    connector_id: "git-b".into(),
                    connector_version: "1".into(),
                    candidate_digest: digest_b,
                    selection_version: "1".into(),
                    evidence_id: ev_b["evidence_id"].as_str().unwrap().into(),
                    review_round_id: round_b["round_id"].as_str().unwrap().into(),
                    review_decision_id: decision_b["decision_id"].as_str().unwrap().into(),
                    operation: IntegrationOperation::FastForward,
                },
            )
            .await
            .unwrap();
        let intent_b = prepared_b["data"]["integration_id"]
            .as_str()
            .unwrap()
            .to_owned();

        // Freeze ONLY work item "a" (leaving sibling "b-private" unfrozen).
        WriteFreezeStore::from_config(f.config.clone())
            .freeze(&WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Work,
                target_id: "a".into(),
                trigger_kind: FreezeTriggerKind::Manual,
                frozen_by_actor_id: "supervisor".into(),
                reason: "Freeze only work a".into(),
                release_condition: "Work a cleared".into(),
            })
            .await
            .unwrap();

        let mut repo_b_cfg = repo_b.config.clone();
        repo_b_cfg.work_id = "b-private".into();
        repo_b_cfg.workstream_id = ws_b.to_string();
        repo_b_cfg.connector_id = "git-b".into();
        repo_b_cfg.inspection_timeout_ms = 5000;

        let mut cfg = worker_config(&repo_a, "sibling-worker-a", false);
        cfg.workers.push(LocalGitWorkerSpec {
            project: "team".into(),
            worker_id: "sibling-worker-b".into(),
            credential_env: "AWR_SYNTHETIC_GIT_WORKER".into(),
            integration_enabled: true,
            follow_resource_mappings: true,
            repository: {
                let mut mapped = repo_b_cfg;
                mapped.work_id = "unmapped-b".into();
                mapped.connector_id = "unmapped-b".into();
                mapped
            },
            poll_interval_ms: 100,
            lease_seconds: 10,
            operation_timeout_ms: 5000,
            max_backoff_ms: 1000,
            page_size: 4,
            max_pages_per_poll: 2,
            max_jobs_per_poll: 4,
        });

        let runtime = LocalGitWorkerRuntime::start(
            &service(),
            Some(cfg),
            DeliverySyncStore::from_config(f.config.clone()),
            |_| Some(WORKER.into()),
        )
        .await
        .unwrap();

        // Unfrozen sibling "b-private" must advance cleanly while frozen "a" stays untouched.
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let view_b = f
                    .store
                    .inspect_integration(TENANT, PROJECT, WORKER, "b-private", &intent_b)
                    .await
                    .unwrap();
                if view_b["state"] == "confirmed" {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("unfrozen sibling task b-private must integrate while work a is frozen");

        assert_eq!(repo_b.bare(&["rev-parse", "refs/heads/main"]), rev_b);
        assert_eq!(
            repo_a.bare(&["rev-parse", "refs/heads/main"]),
            repo_a.base,
            "frozen task a must stay paused while sibling b-private advances"
        );
        let view_a = f
            .store
            .inspect_integration(TENANT, PROJECT, WORKER, "a", &intent_a)
            .await
            .unwrap();
        assert_eq!(view_a["state"], "prepared");
        runtime.shutdown().await;
    }

    async fn ready_intent(f: &integration_fixture::Fixture) -> (String, String) {
        let prepared = f.prepared().await;
        let id = prepared["integration_id"].as_str().unwrap().to_owned();
        let lease = f.leased(&id).await;
        (id, lease["lease_id"].as_str().unwrap().to_owned())
    }

    async fn setup_local_integrator(
        repo: git::GitFixture,
        candidate: DeliveryCandidate,
    ) -> (
        git::GitFixture,
        integration_fixture::Fixture,
        LocalGitIntegrator,
    ) {
        let f = integration_fixture::setup_integration_with_candidate(Some(candidate)).await;
        let integrator = LocalGitIntegrator::open(LocalGitIntegrationConfig {
            enabled: true,
            repository: repo.config.clone(),
        })
        .await
        .unwrap();
        (repo, f, integrator)
    }

    #[tokio::test]
    async fn codex_r1_stale_candidate_report_cannot_satisfy_verified() {
        let f = integration_fixture::setup_integration().await;
        let mut q = query("work.observe");
        q.work_id = Some("a".into());
        let mut next = f.selection.clone();
        let old = next
            .candidate
            .binding
            .source_revision
            .as_ref()
            .unwrap()
            .value
            .clone();
        next.request_id = "new-revision".into();
        next.expected_selected_digest = Some(f.request.candidate_digest.clone());
        next.candidate.binding.candidate_version = "2".into();
        next.candidate
            .binding
            .source_revision
            .as_mut()
            .unwrap()
            .value = "d".repeat(64);
        let sel_res = f
            .store
            .select_candidate(TENANT, PROJECT, A, next)
            .await
            .unwrap();
        let new_digest = sel_res["data"]["candidate_digest"]
            .as_str()
            .unwrap()
            .to_owned();
        let baseline = f.reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
        let ff = &baseline["data"]["five_facts"];
        assert_ne!(ff["verified"]["status"], "satisfied");

        // 1. Late report carrying the prior candidate's source_revision must not satisfy v2.
        let _ = integration_fixture::run(
            &f.reads,
            A,
            "old-reported-late",
            "evidence.submit",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "dirty_tree": false,
                "input_digest": integration_fixture::INPUT,
                "payload": {
                    "passed": true,
                    "output_digest": ff["implemented"]["artifact_digest"],
                    "source_revision": old,
                    "manifest_digest": "c".repeat(64),
                    "verified_checks": ["report"],
                }
            }),
        )
        .await;
        let observed = f.reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
        assert_ne!(
            observed["data"]["five_facts"]["verified"]["status"], "satisfied",
            "late report naming prior candidate source_revision must not satisfy new selection"
        );

        // 2. Late report omitting candidate fields altogether must not satisfy v2 either.
        let _ = integration_fixture::run(
            &f.reads,
            A,
            "unbound-reported-late",
            "evidence.submit",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "dirty_tree": false,
                "input_digest": integration_fixture::INPUT,
                "payload": {
                    "passed": true,
                    "output_digest": ff["implemented"]["artifact_digest"],
                    "verified_checks": ["report"],
                }
            }),
        )
        .await;
        let observed_unbound = f.reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
        assert_ne!(
            observed_unbound["data"]["five_facts"]["verified"]["status"], "satisfied",
            "late unbound report must not satisfy an active candidate selection"
        );

        // 3. Fresh report positively bound to candidate v2 satisfies verified.
        let _ = integration_fixture::run(
            &f.reads,
            A,
            "fresh-v2-report",
            "evidence.submit",
            json!({
                "session_id": "session-a",
                "expected_session_version": "1",
                "dirty_tree": false,
                "input_digest": integration_fixture::INPUT,
                "payload": {
                    "passed": true,
                    "output_digest": ff["implemented"]["artifact_digest"],
                    "delivery_candidate_digest": new_digest,
                    "verified_checks": ["report"],
                }
            }),
        )
        .await;
        let observed_fresh = f.reads.query(TENANT, PROJECT, A, q).await.unwrap();
        assert_eq!(
            observed_fresh["data"]["five_facts"]["verified"]["status"], "satisfied",
            "fresh report bound to candidate v2 must satisfy verified"
        );
    }

    #[tokio::test]
    async fn codex_r1_revoked_evidence_blocked_before_prepare_and_recheck() {
        // Case 1: evidence revoked before prepare_integration is rejected.
        let f = integration_fixture::setup_integration().await;
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.evidence
                     SET status='revoked', revoked_at=clock_timestamp(),
                         revoked_by_actor_id='reviewer', revoked_reason='invalid review input'
                     WHERE id=$1",
                    &[&f.request.evidence_id],
                )
                .await
                .unwrap(),
            1
        );
        let res = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await;
        assert!(
            matches!(res, Err(PgError::EvidenceInvalid)),
            "revoked evidence must fail prepare_integration: {res:?}"
        );
        drop(f);

        // Case 2: evidence revoked AFTER prepare + lease fails dispatch_integration.
        let f2 = integration_fixture::setup_integration().await;
        let (intent_id, lease_id) = ready_intent(&f2).await;
        assert_eq!(
            f2.admin
                .execute(
                    "UPDATE awr_team.evidence
                     SET status='revoked', revoked_at=clock_timestamp(),
                         revoked_by_actor_id='reviewer', revoked_reason='revoked post-prepare'
                     WHERE id=$1",
                    &[&f2.request.evidence_id],
                )
                .await
                .unwrap(),
            1
        );
        let dispatch_res = f2
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f2.dispatch_request("dispatch-revoked", &intent_id, &lease_id),
            )
            .await;
        assert!(
            matches!(dispatch_res, Err(PgError::EvidenceInvalid)),
            "revoked evidence must fail dispatch_integration: {:?}",
            dispatch_res.err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_r1_freeze_while_git_pending_cancels_before_cas() {
        use std::os::unix::fs::PermissionsExt;
        let mut repo = git::GitFixture::integration(false);
        let marker = repo.root.join("before-cas");
        let resume = repo.root.join("continue");
        let wrapper = repo.root.join("git-delay");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\ncase \"$*\" in *'update-ref --no-deref'*)\nprintf x > '{}'\nwhile [ ! -e '{}' ]; do /bin/sleep 0.02; done;; esac\nexec '{}' \"$@\"\n",
                marker.display(),
                resume.display(),
                repo.config.git_executable.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        repo.config.git_executable = wrapper;
        let candidate = repo.integration_candidate();
        let (repo, f, integrator) = setup_local_integrator(repo, candidate).await;
        let (id, lease) = ready_intent(&f).await;
        let store = WriteFreezeStore::from_config(f.config.clone());
        let pause = async {
            tokio::time::timeout(Duration::from_secs(6), async {
                while !marker.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let freeze = store
                .freeze(&WriteFreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    scope_kind: FreezeScopeKind::Work,
                    target_id: "a".into(),
                    trigger_kind: FreezeTriggerKind::Manual,
                    frozen_by_actor_id: "supervisor".into(),
                    reason: "Pause pending external write".into(),
                    release_condition: "Only resume after confirmation".into(),
                })
                .await
                .unwrap();
            assert_eq!(freeze.status, FreezeStatus::Active);
            let head = repo.bare(&["rev-parse", "refs/heads/main"]);
            assert_eq!(head, repo.base);
            std::fs::write(&resume, b"go").unwrap();
        };
        let (exec, ()) = tokio::join!(
            integrator.execute(
                &f.store,
                WORKER,
                f.dispatch_request("freeze-last-gap", &id, &lease)
            ),
            pause
        );
        let snap = exec.unwrap();
        assert_ne!(snap.report.outcome, IntegrationOutcome::Applied);
        let after = repo.bare(&["rev-parse", "refs/heads/main"]);
        assert_eq!(
            after, repo.base,
            "pending git CAS must be cancelled when write freeze becomes active"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_r1_freeze_via_pg_notify_only_cancels_pending_git() {
        use std::os::unix::fs::PermissionsExt;
        let mut repo = git::GitFixture::integration(false);
        let marker = repo.root.join("before-cas-notify");
        let resume = repo.root.join("continue-notify");
        let wrapper = repo.root.join("git-delay-notify");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\ncase \"$*\" in *'update-ref --no-deref'*)\nprintf x > '{}'\nwhile [ ! -e '{}' ]; do /bin/sleep 0.02; done;; esac\nexec '{}' \"$@\"\n",
                marker.display(),
                resume.display(),
                repo.config.git_executable.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        repo.config.git_executable = wrapper;
        let candidate = repo.integration_candidate();
        let (repo, f, integrator) = setup_local_integrator(repo, candidate).await;
        let (id, lease) = ready_intent(&f).await;

        // Simulate a separate OS process inserting a write freeze and committing PG NOTIFY
        // directly (bypassing any in-process notification callback).
        let external_freeze = async {
            tokio::time::timeout(Duration::from_secs(6), async {
                while !marker.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let payload = json!({
                "tenant_id": TENANT,
                "project_id": PROJECT,
                "scope_kind": "work",
                "target_id": "a",
            })
            .to_string();
            f.admin
                .execute("SELECT pg_notify('awr_team_write_freeze', $1)", &[&payload])
                .await
                .unwrap();
            // Give the dedicated OS-thread PG LISTEN connection a brief window to kill git-delay.
            tokio::time::sleep(Duration::from_millis(60)).await;
            std::fs::write(&resume, b"go").unwrap();
        };
        let (exec, ()) = tokio::join!(
            integrator.execute(
                &f.store,
                WORKER,
                f.dispatch_request("freeze-pg-notify-only", &id, &lease)
            ),
            external_freeze
        );
        let snap = exec.unwrap();
        assert_ne!(snap.report.outcome, IntegrationOutcome::Applied);
        let after = repo.bare(&["rev-parse", "refs/heads/main"]);
        assert_eq!(
            after, repo.base,
            "external PG NOTIFY write freeze must cancel pending git CAS"
        );
    }
}
