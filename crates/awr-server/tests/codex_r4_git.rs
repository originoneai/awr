#![cfg(all(feature = "pg-tests", unix))]
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod access;
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "fixtures/local_git.rs"]
mod git;
#[path = "../../awr-team-pg/tests/fixtures/delivery_integration.rs"]
mod integration_fixture;
use access::*;
use awr_server::delivery_adapter::{LocalGitIntegrationConfig, LocalGitIntegrator};
use awr_team_pg::*;
use integration_fixture::{WORKER, setup_integration_with_candidate};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    time::Duration,
};
use tokio::time::{sleep, timeout};

async fn authorize(
    repo: &git::GitFixture,
    missing: bool,
) -> (
    integration_fixture::Fixture,
    LocalGitIntegrator,
    String,
    Value,
) {
    let (f, adapter) = local_fixture(repo, missing).await;
    let p = f.prepared().await;
    let id = p["integration_id"].as_str().unwrap().to_owned();
    let lease = f.leased(&id).await;
    assert_eq!(lease["scope_paths"], json!(["src"]));
    (f, adapter, id, lease)
}

async fn local_fixture(
    repo: &git::GitFixture,
    missing: bool,
) -> (integration_fixture::Fixture, LocalGitIntegrator) {
    let mut c = repo.integration_candidate();
    if missing {
        c.binding.target.precondition = TargetPrecondition::Missing;
    }
    let mut f = setup_integration_with_candidate(Some(c)).await;
    // The generic fixture starts with a reference connector. Register a local
    // Git connector and ingest a fresh check under this exact version.
    use awr_team::delivery::*;
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                request_id: "register-r4-local".into(),
                read_set: f.set.clone(),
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
    f.request.connector_version = "2".into();
    let inspection = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                request_id: "r4-reserve".into(),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                connector_version: "2".into(),
                candidate_digest: f.request.candidate_digest.clone(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap();
    let record = DeliveryRecord::Verification(VerificationRun {
        binding: f.selection.candidate.binding.clone(),
        run_id: "r4-check".into(),
        check: "report".into(),
        outcome: VerificationOutcome::Passed,
        result_artifact: Some(f.selection.candidate.manifest.entries[0].clone()),
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: "fixture://r4".into(),
            observed_at_unix_ms: None,
            recorded_at_unix_ms: 1,
        },
    });
    let ack = f
        .store
        .ingest_facts(
            TENANT,
            PROJECT,
            WORKER,
            IngestDeliveryFacts {
                request_id: "r4-ingest".into(),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                inspection_id: inspection["data"]["inspection_id"].as_str().unwrap().into(),
                event_id: "r4-event".into(),
                records: vec![DeliveryEnvelope {
                    protocol: DELIVERY_PROTOCOL.into(),
                    protocol_version: DELIVERY_PROTOCOL_VERSION,
                    record,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(ack["data"]["observation_receipt"]["state"], "applied");
    let adapter = LocalGitIntegrator::open(LocalGitIntegrationConfig {
        enabled: true,
        repository: repo.config.clone(),
    })
    .await
    .unwrap();
    (f, adapter)
}

async fn missing_tree(case: &str, allow: bool) {
    let mut repo = git::GitFixture::integration(case == "internal");
    repo.git(&["rm", "README.md"]);
    match case {
        "internal" => {
            symlink("result.json", repo.work.join("src/api/alias")).unwrap();
        }
        "external" => {
            symlink("../../README.md", repo.work.join("src/api/alias")).unwrap();
        }
        "cycle" => {
            symlink("second", repo.work.join("src/first")).unwrap();
            symlink("first", repo.work.join("src/second")).unwrap();
        }
        "component" => {
            fs::write(repo.root.join("r4-sentinel"), b"outside").unwrap();
            symlink("..", repo.work.join("src/api/step")).unwrap();
            symlink("step/../../r4-sentinel", repo.work.join("src/api/alias")).unwrap();
            let target = fs::canonicalize(repo.work.join("src/api/alias")).unwrap();
            assert_eq!(
                target,
                fs::canonicalize(repo.root.join("r4-sentinel")).unwrap()
            );
            eprintln!("alias actually resolves outside checkout: {target:?}");
        }
        "literal" => {
            fs::write(repo.work.join(r"src\adjacent.rs"), "sibling").unwrap();
        }
        "deep" | "sibling" => {
            let dir = if case == "deep" {
                "src/deep/a/b/c/d/e"
            } else {
                "src-old/deep/a/b/c/d/e"
            };
            fs::create_dir_all(repo.work.join(dir)).unwrap();
            fs::write(repo.work.join(dir).join("moved.rs"), "other").unwrap();
        }
        "in_gitlink" | "out_gitlink" => {
            let path = if case == "in_gitlink" {
                "src/submodule"
            } else {
                "other/submodule"
            };
            repo.git(&[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{},{path}", repo.base),
            ]);
        }
        _ => unreachable!(),
    }
    if !case.ends_with("gitlink") {
        repo.git(&["add", "-A"]);
    }
    repo.git(&["commit", "-m", "Scope boundary fixture"]);
    repo.git(&[
        "commit",
        "--allow-empty",
        "-m",
        "No changes to inherited entries",
    ]);
    repo.source = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&[
        "push",
        "--force",
        repo.config.repository.to_str().unwrap(),
        "HEAD:refs/heads/candidate",
    ]);
    repo.bare(&["update-ref", "-d", "refs/heads/main"]);
    let (f, adapter, id, lease) = authorize(&repo, true).await;
    let req = f.dispatch_request("r4-tree", &id, lease["lease_id"].as_str().unwrap());
    let r = adapter
        .execute(&f.store, WORKER, req.clone())
        .await
        .unwrap();
    let head = repo.bare(&["for-each-ref", "--format=%(objectname)", "refs/heads/main"]);
    let files = repo.bare(&["ls-tree", "-r", "--name-only", &repo.source]);
    eprintln!(
        "case={case} outcome={:?} target_is_tip={} entries={files:?} rejected={:?}",
        r.report.outcome,
        head == repo.source,
        r.report.out_of_scope_paths
    );
    if case == "literal" {
        assert!(
            repo.bare(&["ls-tree", "-z", "--name-only", &repo.source])
                .split('\0')
                .any(|p| p == r"src\adjacent.rs")
        );
    }
    if allow {
        assert_eq!(head, repo.source);
    } else {
        assert!(head.is_empty(), "restricted missing branch advanced");
        assert!(!r.report.out_of_scope_paths.is_empty());
    }
    let q = adapter
        .query(&f.store, WORKER, &id, "second-look")
        .await
        .unwrap();
    let replay = adapter.execute(&f.store, WORKER, req).await.unwrap();
    assert_eq!(q.report.outcome, replay.report.outcome);
    adapter
        .reconcile_original_current(&f.store, WORKER, &id)
        .await
        .unwrap();
    assert_eq!(f.guards().await, 0);
}
#[tokio::test]
async fn r4_symlink_parent_component() {
    missing_tree("component", false).await
}
#[tokio::test]
async fn r4_git_literal_backslash() {
    missing_tree("literal", false).await
}
#[tokio::test]
async fn r4_internal_link_sha256() {
    missing_tree("internal", true).await
}
#[tokio::test]
async fn r4_external_link() {
    missing_tree("external", false).await
}
#[tokio::test]
async fn r4_link_cycle() {
    missing_tree("cycle", false).await
}
#[tokio::test]
async fn r4_deep_tree() {
    missing_tree("deep", true).await
}
#[tokio::test]
async fn r4_sibling_tree() {
    missing_tree("sibling", false).await
}
#[tokio::test]
async fn r4_in_scope_gitlink() {
    missing_tree("in_gitlink", true).await
}
#[tokio::test]
async fn r4_out_of_scope_gitlink() {
    missing_tree("out_gitlink", false).await
}

// A launcher may exit while a descendant still owns both of its output pipes.
// No child changes group or session. Only the fixture repository is reachable.
async fn freeze_tree(wait: bool) {
    let mut repo = git::GitFixture::integration(false);
    let real = repo.config.git_executable.clone();
    let launcher = repo.root.join("runner");
    let gate = repo.root.join("gate");
    let ready = repo.root.join("ready");
    let waiting = if wait { "wait $!" } else { "exit 0" };
    let script = format!(
        r#"#!/bin/sh
case "$*" in
 *'update-ref --no-deref'*)
   echo $$ > leader
   (
     (
       : > '{}'
       n=0
       until test -e '{}'; do
         n=$((n+1))
         test $n -lt 400 || exit 1
         /bin/sleep 0.025
       done
       exec > r4-child-output 2>&1
       echo "gate opened" > child-started
       exec '{}' "$@"
     ) &
     echo $! > descendant
     wait $!
   ) &
   {}
   ;;
 *) exec '{}' "$@";;
esac
"#,
        ready.display(),
        gate.display(),
        real.display(),
        waiting,
        real.display()
    );
    fs::write(&launcher, script).unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    repo.config.git_executable = launcher;
    repo.config.command_timeout_ms = 10000;
    let (f, adapter, id, lease) = authorize(&repo, false).await;
    let req = f.dispatch_request("r4-freeze", &id, lease["lease_id"].as_str().unwrap());
    let work = adapter.execute(&f.store, WORKER, req);
    tokio::pin!(work);
    let freeze = async {
        timeout(Duration::from_secs(6), async {
            while !ready.exists() || !repo.config.repository.join("descendant").exists() {
                sleep(Duration::from_millis(10)).await;
            }
            let leader: i32 = fs::read_to_string(repo.config.repository.join("leader"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            if !wait {
                // Confirm the launcher exited into zombie state while remaining
                // un-reaped so its PID/PGID stay safely pinned during pipe drainage.
                while !std::process::Command::new("ps")
                    .args(["-o", "state=", "-p", &leader.to_string()])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().starts_with('Z'))
                    .unwrap_or(false)
                {
                    sleep(Duration::from_millis(10)).await;
                }
                assert_eq!(
                    unsafe { libc::kill(leader, 0) },
                    0,
                    "leader must remain pinned until pipe drainage or teardown completes"
                );
            }
            let grandchild: i32 = fs::read_to_string(repo.config.repository.join("descendant"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let pgid = unsafe { libc::getpgid(grandchild) };
            eprintln!("leader={leader} descendant={grandchild} descendant_pgid={pgid}");
            assert_eq!(pgid, leader);
        })
        .await
        .unwrap();
        let rec = WriteFreezeStore::from_config(f.config.clone())
            .freeze(&WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Work,
                target_id: "a".into(),
                trigger_kind: FreezeTriggerKind::Manual,
                frozen_by_actor_id: "supervisor".into(),
                reason: "Hold queued work".into(),
                release_condition: "Reviewed".into(),
            })
            .await
            .unwrap();
        assert_eq!(rec.status, FreezeStatus::Active);
    };
    tokio::select! {
        early=&mut work => panic!("returned while output pipes were still held: {:?}",early.err()),
        ()=freeze=>()
    }
    let report = timeout(Duration::from_secs(3), &mut work)
        .await
        .unwrap()
        .unwrap()
        .report;
    assert_eq!(repo.bare(&["rev-parse", "refs/heads/main"]), repo.base);
    fs::write(gate, "go").unwrap();
    for _ in 0..40 {
        if repo.bare(&["rev-parse", "refs/heads/main"]) != repo.base {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let actual = repo.bare(&["rev-parse", "refs/heads/main"]);
    eprintln!(
        "descendant reached Git={} child output={:?}",
        repo.config.repository.join("child-started").exists(),
        fs::read_to_string(repo.config.repository.join("r4-child-output"))
            .unwrap_or_default()
            .chars()
            .take(400)
            .collect::<String>()
    );
    eprintln!(
        "leader_waits={wait} freeze=active reported={:?} before_release=base after_release_is_tip={}",
        report.outcome,
        actual == repo.source
    );
    assert_eq!(
        actual, repo.base,
        "a pending same-group descendant wrote after the active freeze"
    );
}
#[tokio::test]
async fn r4_freeze_leader_exited() {
    freeze_tree(false).await
}
#[tokio::test]
async fn r4_freeze_leader_waiting() {
    freeze_tree(true).await
}

async fn admission(case: &str) {
    use integration_fixture::{CONTENT, INPUT, SUPERVISOR, run};
    let repo = git::GitFixture::integration(false);
    let (mut f, adapter) = local_fixture(&repo, false).await;
    // Same isolated supervisor fixture as delivery_acceptance::SourceFixture.
    f.admin.execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
        VALUES($1,$2,'session-supervisor','main','a','supervisor','cli-supervisor','supervisor-conversation','active',$3,1)",
        &[&TENANT,&PROJECT,&awr_core::Id::from(1).to_string()]).await.unwrap();
    let execution: String = f
        .admin
        .query_one(
            "SELECT execution_id FROM awr_team.evidence WHERE id=$1",
            &[&f.request.evidence_id],
        )
        .await
        .unwrap()
        .get(0);
    let mut payload = json!({"delivery_candidate_digest":f.request.candidate_digest,"output_digest":f.selection.candidate.manifest.entries[0].sha256});
    match case {
        "wrong_target" => {
            let mut target = json!(f.selection.candidate.binding.target);
            assert_eq!(target["precondition"]["kind"], "exact");
            target["precondition"] = json!({"kind":"missing"});
            payload["target"] = target;
            payload["passed"] = json!(true);
        }
        "failed" => {
            payload["failed_checks"] = json!(["report"]);
        }
        "current" => {
            payload["target"] = json!(f.selection.candidate.binding.target);
            payload["passed"] = json!(true);
            payload["verified_checks"] = json!(["report"]);
        }
        _ => unreachable!(),
    }
    f.evidence=run(&f.reads,A,"r4-submit","evidence.submit",json!({"session_id":"session-a","expected_session_version":"1","input_digest":INPUT,"execution_id":execution,"artifact_text":CONTENT,"dirty_tree":false,"payload":payload})).await;
    f.request.evidence_id = f.evidence["evidence_id"].as_str().unwrap().into();
    f.request.review_decision_id.clear();
    if case == "current" {
        let round = run(
            &f.reads,
            A,
            "r4-new-round",
            "review.open",
            json!({"session_id":"session-a","expected_session_version":"1","evidence_id":f.evidence["evidence_id"]}),
        )
        .await;
        f.request.review_round_id = round["round_id"].as_str().unwrap().into();
        f.approve_source_review_with_key("r4-approval").await;
    } else {
        // First verify the review-open gate itself refuses contradictory or failed evidence.
        let p_author = prepare(&f.reads, A, "a").await;
        let open_attempt = f
            .reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p_author,
                    "r4-new-round-rejected",
                    "review.open",
                    json!({"session_id":"session-a","expected_session_version":"1","evidence_id":f.evidence["evidence_id"]}),
                ),
            )
            .await;
        assert!(
            open_attempt.is_err(),
            "review.open must reject inconsistent/failed submission for case={case}"
        );
        // Defense-in-depth: even if a pre-existing approved round is present,
        // projection, integration admission, and delivery.finalize must all reject it.
        let round_id = format!("r4-preexisting-round-{case}");
        let dec_id = format!("r4-preexisting-dec-{case}");
        let next_idx: i32 = f
            .admin
            .query_one(
                "SELECT COALESCE(MAX(round_index), 0) + 1 FROM awr_team.review_rounds WHERE work_id='a'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let ev_row = f
            .admin
            .query_one(
                "SELECT digest, contract_hash, output_digest, execution_result_digest
                 FROM awr_team.evidence WHERE id=$1",
                &[&f.request.evidence_id],
            )
            .await
            .unwrap();
        let ev_digest: String = ev_row.get(0);
        let ev_contract: String = ev_row.get(1);
        let ev_art: Option<String> = ev_row.get(2);
        let ev_res: Option<String> = ev_row.get(3);
        f.admin
            .execute(
                "INSERT INTO awr_team.review_rounds(
                    tenant_id, project_id, id, work_id, round_index, bundle_hash,
                    contract_hash, author_actor_id, author_person_id, author_client_id,
                    evidence_id, execution_id, artifact_digest, execution_result_digest, state
                 ) VALUES ($1,$2,$3,'a',$4,$5,$6,'actor-a','member-a','cli-a',$7,$8,$9,$10,'approved')",
                &[
                    &TENANT,
                    &PROJECT,
                    &round_id,
                    &next_idx,
                    &ev_digest,
                    &ev_contract,
                    &f.request.evidence_id,
                    &execution,
                    &ev_art,
                    &ev_res,
                ],
            )
            .await
            .unwrap();
        f.admin
            .execute(
                "INSERT INTO awr_team.review_decisions(
                    tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                    reviewer_actor_id, reviewer_person_id, reviewer_client_id,
                    decision, reason, independence_kind, approval_basis
                 ) VALUES ($1,$2,$3,$4,'a',$5,'reviewer','member-b','cli-reviewer',
                           'approve','preexisting','agent_review','agent_review')",
                &[&TENANT, &PROJECT, &dec_id, &round_id, &ev_digest],
            )
            .await
            .unwrap();
        f.request.review_round_id = round_id;
        f.request.review_decision_id = dec_id;
    }
    let store = DeliveryReleaseStore::from_config(f.config.clone());
    let facts = store
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    eprintln!(
        "case={case} before verified={:?} approved={:?}",
        facts.verified.status, facts.approved.status
    );
    match case {
        "wrong_target" => assert_eq!(json!(facts.approved.status), "invalidated"),
        "failed" => assert_eq!(json!(facts.verified.status), "failed"),
        _ => {
            assert_eq!(json!(facts.verified.status), "satisfied");
            assert_eq!(json!(facts.approved.status), "satisfied");
        }
    }
    let preparation = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    let p = match preparation {
        Err(PgError::EvidenceInvalid | PgError::ReviewRequired) if case != "current" => return,
        other => other.unwrap(),
    };
    let id = p["data"]["integration_id"].as_str().unwrap();
    let lease = f.leased(id).await;
    let req = f.dispatch_request("r4-admit", id, lease["lease_id"].as_str().unwrap());
    let r = adapter.execute(&f.store, WORKER, req).await.unwrap();
    let actual = repo.bare(&["rev-parse", "refs/heads/main"]);
    let confirmation = adapter
        .reconcile_original_current(&f.store, WORKER, id)
        .await
        .unwrap();
    let after = store
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    eprintln!(
        "case={case} result={:?} main_is_tip={} final_state={} verified={:?} approved={:?} merged={:?} goal_closable={}",
        r.report.outcome,
        actual == repo.source,
        confirmation["integration"]["data"]["state"],
        after.verified.status,
        after.approved.status,
        after.merged.status,
        after.goal_closable
    );
    let prepared = prepare(&f.reads, SUPERVISOR, "a").await;
    let cmd = command(
        &prepared,
        "r4-finish",
        "delivery.finalize",
        json!({"session_id":"session-supervisor","expected_session_version":"1","evidence_id":f.evidence["evidence_id"],"context_complete":true}),
    );
    let finalized = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, SUPERVISOR, cmd)
        .await;
    let count: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.completion_receipts WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "case={case} delivery.finalize={:?} completion_receipts={count}",
        finalized.as_ref().map(|_| "accepted")
    );
    if case == "current" {
        assert_eq!(actual, repo.source);
        assert!(finalized.is_ok() && count == 1);
    } else {
        assert_eq!(
            actual, repo.base,
            "inconsistent reviewed evidence allowed a real Git update"
        );
    }
}
#[tokio::test]
async fn r4_admission_wrong_target() {
    admission("wrong_target").await
}
#[tokio::test]
async fn r4_admission_failed_checks() {
    admission("failed").await
}
#[tokio::test]
async fn r4_admission_valid() {
    admission("current").await
}
