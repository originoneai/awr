#![allow(unused_imports, dead_code)]
#[cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod access;
#[cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "fixtures/local_git.rs"]
mod git;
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
        let mut candidate = build_candidate(repo, set, candidate_version, source_rev);
        if stage_tag == "first-branch" {
            candidate.binding.target.precondition = TargetPrecondition::Missing;
        }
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

    async fn scoped_checkout(missing: bool, caller_limit: bool, recover: bool) {
        scoped_checkout_shape(missing, caller_limit, recover, false).await;
    }

    async fn scoped_checkout_shape(missing: bool, caller_limit: bool, recover: bool, linear: bool) {
        let repo = git::GitFixture::integration(false);
        let f = integration_fixture::setup_integration_with_candidate(Some(
            repo.integration_candidate(),
        ))
        .await;
        let s = &f.selection;
        integration_fixture::run(
            &f.reads,
            A,
            "drop-first",
            "claim.release",
            json!({
                "session_id":s.session_id,"expected_session_version":"1","claim_id":s.claim_id,
                "expected_lease_version":s.lease_version,"expected_fence":s.fence
            }),
        )
        .await;
        let p = prepare(&f.reads, A, "a").await;
        assert_eq!(p["data"]["visible_contract"]["scope_paths"], json!(["src"]));
        let next = integration_fixture::run(
            &f.reads,
            A,
            "narrow-new",
            "claim.acquire",
            json!({
                 "session_id":s.session_id,"expected_session_version":"1",
                 "expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":360,
                 "parallel_intent":{"channel_id":"exports","declared_scope":["src/export"]}
            }),
        )
        .await;
        let claim_id = next["claim_id"].as_str().unwrap().to_owned();
        let fence = next["fence"].as_str().unwrap().to_owned();
        let lease_version = next["lease_version"].as_str().unwrap().to_owned();
        let p = prepare(&f.reads, A, "a").await;
        let set = integration_fixture::set(&p);
        let initial_digest = s.candidate.binding.digest().unwrap();
        let outside=f.reads.commands().execute(TENANT,PROJECT,A,command(&p,"scope-control","execution.prepare",json!({
        "session_id":"session-a","expected_session_version":"1","claim_id":claim_id,
        "expected_fence":fence,"expected_lease_version":lease_version,
        "expected_work_version":p["data"]["runtime"]["work_version"],
        "input_digest":INPUT,"declared_scope":["src/billing"]
   }))).await;
        assert!(
            matches!(outside, Err(PgError::ScopeExceeded)),
            "{outside:?}"
        );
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

        let export = commit_tree_with_files_and_optional_symlink(
            &repo,
            &[("src/export/retry.rs", EXPORT_RETRY_CONTENT)],
            None,
            "refs/heads/export",
        );
        let tip = if missing {
            // Both parents are visible on the remote. The new main target has no history.
            let bill = commit_tree_with_files_and_optional_symlink(
                &repo,
                &[("src/billing/book.rs", b"billing revision")],
                None,
                "refs/heads/bill",
            );
            repo.git(&["checkout", "--detach", "--force", &export]);
            repo.git(&["merge", "--no-ff", &bill, "-m", "Combine the two branches"]);
            let merge = if linear {
                let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
                repo.git(&["commit-tree", &tree, "-p", &bill, "-m", "Add export only"])
            } else {
                repo.git(&["rev-parse", "HEAD"])
            };
            repo.git(&[
                "push",
                repo.config.repository.to_str().unwrap(),
                &format!("{merge}:refs/heads/combined"),
            ]);
            repo.bare(&["update-ref", "-d", "refs/heads/main"]);
            assert_eq!(
                repo.bare(&["ls-tree", "-r", "--name-only", &merge, "--", "src/billing"]),
                "src/billing/book.rs"
            );
            assert_eq!(
                repo.bare(&[
                    "diff-tree",
                    "--root",
                    "-r",
                    "--no-commit-id",
                    "--name-only",
                    &merge
                ]),
                if linear { "src/export/retry.rs" } else { "" }
            );
            merge
        } else {
            export
        };
        let stage = if missing {
            "first-branch"
        } else {
            "known-base"
        };
        let (id, _) = prepare_approved_intent_for_commit(
            &f,
            &repo,
            &set,
            &claim_id,
            &fence,
            &lease_version,
            stage,
            "2",
            "2",
            Some(initial_digest),
            &tip,
        )
        .await;
        let lease = f.leased(&id).await;
        assert_eq!(lease["scope_paths"], json!(["src/export"]));
        let req = f.dispatch_request("r3-do-integrate", &id, lease["lease_id"].as_str().unwrap());
        let adapter = LocalGitIntegrator::open(LocalGitIntegrationConfig {
            enabled: true,
            repository: repo.config.clone(),
        })
        .await
        .unwrap();
        let allowed = if caller_limit {
            vec!["src/export/somewhere-else".to_owned()]
        } else {
            vec![]
        };
        let replay = req.clone();
        let result = adapter
            .execute_with_scope_paths(&f.store, WORKER, req, &allowed)
            .await
            .unwrap();
        let head = repo.bare(&["for-each-ref", "--format=%(objectname)", "refs/heads/main"]);
        let landed = !head.is_empty()
            && repo.bare(&["ls-tree", "-r", "--name-only", &head, "--", "src/billing"])
                == "src/billing/book.rs";
        eprintln!(
            "missing_target={missing} caller_limit={caller_limit} lease={} outcome={:?} main_is_tip={} billing_on_main={landed}",
            lease["scope_paths"],
            result.report.outcome,
            head == tip
        );
        if missing {
            assert!(
                head.is_empty(),
                "the candidate introduced billing content on the restricted branch (linear={linear})"
            );
        } else if caller_limit {
            assert_eq!(head, repo.base)
        } else {
            assert_eq!(head, tip);
        }
        if recover {
            let inspection = f
                .store
                .inspect_integration(TENANT, PROJECT, WORKER, "a", &id)
                .await
                .unwrap();
            let q = adapter
                .query(&f.store, WORKER, &id, "r3-new-read")
                .await
                .map(|s| s.report.outcome);
            let r = adapter
                .execute(&f.store, WORKER, replay)
                .await
                .map(|s| s.report.outcome);
            let poll = adapter
                .reconcile_original_current(&f.store, WORKER, &id)
                .await
                .map(|r| r["integration"]["data"]["state"].clone());
            let guards = f.guards().await;
            eprintln!(
                "lease={} inspection={} query={q:?} replay={r:?} reconcile={poll:?} guards={guards}",
                lease["scope_paths"], inspection["scope_paths"]
            );
            assert!(q.is_ok() && r.is_ok() && poll.is_ok() && guards == 0);
        }
    }
    #[tokio::test]
    async fn r3_missing_ref_two_parent_candidate() {
        scoped_checkout(true, false, false).await;
    }
    #[tokio::test]
    async fn r3_missing_ref_single_parent_candidate() {
        scoped_checkout_shape(true, false, false, true).await;
    }
    #[tokio::test]
    async fn r3_claim_authorized_control() {
        scoped_checkout(false, false, false).await;
    }
    #[tokio::test]
    async fn r3_disjoint_caller_scope_control() {
        scoped_checkout(false, true, false).await;
    }

    #[tokio::test]
    async fn r3_reconcile_restricted_claim_after_success() {
        scoped_checkout(false, false, true).await;
    }
    #[tokio::test]
    async fn r3_reconcile_restricted_claim_after_rejection() {
        scoped_checkout(false, true, true).await;
    }
}

#[cfg(all(feature = "pg-tests", unix))]
async fn stop_pending_write(forwarded: bool, disconnect: bool) {
    use awr_server::delivery_adapter::{LocalGitIntegrationConfig, LocalGitIntegrator};
    use integration_fixture::WORKER;
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    use tokio::time::{sleep, timeout};
    let mut repo = git::GitFixture::integration(false);
    let ready = repo.root.join("waiting");
    let resume = repo.root.join("release");
    let delayed = repo.root.join("delayed");
    let launcher = repo.root.join("launcher");
    let real = repo.config.git_executable.clone();
    // A fixed local command and a bounded test gate; only the synthetic bare ref can be updated.
    let script = format!(
        r#"#!/bin/sh
case "$*" in
    *'update-ref --no-deref'*)
        exec >/dev/null 2>&1
        : > '{}'
        i=0
        while [ ! -f '{}' ]; do
            i=$((i+1))
            [ "$i" -le 500 ] || exit 1
            /bin/sleep 0.02
        done
        ;;
esac
exec '{}' "$@"
"#,
        ready.display(),
        resume.display(),
        real.display()
    );
    fs::write(&delayed, script).unwrap();
    fs::set_permissions(&delayed, fs::Permissions::from_mode(0o700)).unwrap();
    repo.config.git_executable = if forwarded {
        fs::write(
            &launcher,
            format!(
                "#!/bin/sh\nexec >/dev/null 2>&1\n'{}' \"$@\"\nexit $?\n",
                delayed.display()
            )
            .replace(
                "exec >/dev/null 2>&1",
                "case \"$*\" in *'update-ref --no-deref'*) exec >/dev/null 2>&1;; esac",
            ),
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        launcher
    } else {
        delayed
    };
    repo.config.command_timeout_ms = 10000;
    let f =
        integration_fixture::setup_integration_with_candidate(Some(repo.integration_candidate()))
            .await;
    let adapter = LocalGitIntegrator::open(LocalGitIntegrationConfig {
        enabled: true,
        repository: repo.config.clone(),
    })
    .await
    .unwrap();
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let req = f.dispatch_request("stop-pending", id, lease["lease_id"].as_str().unwrap());
    let gate = async {
        timeout(Duration::from_secs(12), async {
            while !ready.exists() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let sql = "SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND usename='awr_app' AND query='LISTEN awr_team_write_freeze' AND state='idle'";
        let pid: i32 = f.admin.query_one(sql, &[]).await.unwrap().get(0);
        if disconnect {
            let gone:bool=f.admin.query_one("SELECT pg_terminate_backend(pid,1500) FROM pg_stat_activity WHERE datname=current_database() AND usename='awr_app' AND pid=$1 AND query='LISTEN awr_team_write_freeze'",&[&pid]).await.unwrap().get(0);
            assert!(gone);
        } else {
            let freeze = WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Work,
                target_id: "a".into(),
                trigger_kind: FreezeTriggerKind::Manual,
                frozen_by_actor_id: "supervisor".into(),
                reason: "Stop before the delayed update".into(),
                release_condition: "Reviewed".into(),
            };
            let rec = WriteFreezeStore::from_config(f.config.clone())
                .freeze(&freeze)
                .await
                .unwrap();
            assert_eq!(rec.status, FreezeStatus::Active);
        }
        // Let cancellation and observation finish before releasing the child.
        sleep(Duration::from_millis(400)).await;
        assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), repo.base);
        fs::write(&resume, "release").unwrap();
    };
    let (result, ()) = tokio::join!(adapter.execute(&f.store, WORKER, req), gate);
    let outcome = result.unwrap().report.outcome;
    for _ in 0..15 {
        if repo.bare(&["rev-parse", "refs/heads/main"]) == repo.source {
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    let actual = repo.bare(&["rev-parse", "refs/heads/main"]);
    eprintln!(
        "closed pipes, forwarding launcher={forwarded} backend_lost={disconnect} reported={outcome:?} main_advanced={}",
        actual == repo.source
    );
    assert_eq!(actual, repo.base);
}
#[cfg(all(feature = "pg-tests", unix))]
#[tokio::test]
async fn r3_backend_loss_no_freeze_and_closed_pipes() {
    stop_pending_write(false, true).await;
}
#[cfg(all(feature = "pg-tests", unix))]
#[tokio::test]
async fn r3_freeze_forwarding_launcher() {
    stop_pending_write(true, false).await;
}
