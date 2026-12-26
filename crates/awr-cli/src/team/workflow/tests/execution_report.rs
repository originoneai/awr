use super::*;
use crate::team::{ExecutionCommand, TeamCommand};
use awr_store::companion::{OutboxEntryDraft, OutboxState};
use clap::Parser;
use sha2::{Digest, Sha256};

fn parse(extra: &[&str]) -> Result<ExecutionReportArgs, clap::Error> {
    let cli = crate::Cli::try_parse_from(
        [
            "awr",
            "team",
            "execution",
            "report",
            "run",
            "--note",
            "Checked the file",
            "--request-id",
            "report-1",
        ]
        .into_iter()
        .chain(extra.iter().copied()),
    )?;
    let Some(crate::Command::Team {
        command:
            TeamCommand::Execution {
                command: ExecutionCommand::Report(args),
            },
    }) = cli.command
    else {
        panic!("unexpected command")
    };
    Ok(args)
}

fn reads(workspace: bool) -> Vec<Value> {
    let mut prepare: Value =
        serde_json::from_str(&prepare_response("task", "42", Some("4"))).unwrap();
    let mut inspect = prepare.clone();
    let mut session = prepare.clone();
    prepare["data"]["published_contract"] = json!({});
    prepare["data"]["context_complete"] = json!(true);
    prepare["data"]["completeness_reasons"] = json!([]);
    prepare["data"]["definition_state"] = json!("enabled");
    prepare["data"]["runtime"]["last_fence"] = json!("3");
    prepare["data"]["runtime"]["recovery_blocked"] = json!(false);
    inspect["data"] = json!({
        "work_id":"task","session_id":"session","execution_id":"run","execution_version":"2",
        "contract_hash":CONTRACT_HASH,"contract_matches_current":true,"epoch_matches_current":true,
        "state":"running","owned_by_client":true,"terminal_reported":false,"recovery_blocked":false,
        "claim_id":"claim","fence":"3","input_digest":CONTEXT_HASH,"lease_live":false,
        "terminal_reporting":null
    });
    if workspace {
        prepare["data"]["published_contract"]["execution_settlement"] = json!({
            "mode":"independent_workspace_v2","workspace_id":"isolated"
        });
        inspect["data"]["terminal_reporting"] = json!({
            "action":{"op":"execution.report","workspace_settlement":{
                "workspace_id":"isolated","input_digest":CONTEXT_HASH,"environment_digest":null,
                "claim_id":"claim","expected_fence":"3","expected_lease_version":"9",
                "executor_stopped":null,"no_external_effects":null
            }}
        });
    }
    session["data"] = json!({"current_contract_hash":CONTRACT_HASH, "items":[
        {"session_id":"session","state":"active","session_version":"8"}
    ]});
    vec![inspect, prepare, session]
}

fn receipt(outcome: &str, settled: bool) -> Value {
    json!({"receipt":{
        "op":"execution.report","request_id":"report-1","work_id":"task","workstream_id":WS_ID,
        "coordinator_epoch":"epoch-1","ownership_version":"2","authority_version":"3",
        "contract_hash":CONTRACT_HASH,"data":{
            "execution_id":"run","execution_version":"3","session_id":"session",
            "receipt_id":"receipt","reported_outcome":outcome,"terminal_reported":outcome!="unknown",
            "state":if settled {outcome} else {"unknown"},"effects_settled":settled,
            "scope_violation":false,"recovery_blocked":!settled,"work_completed":false,
            "artifact_verified":false,"next_action":"Refresh the work."
        }
    }})
}

fn serve(responses: Vec<Value>) -> (std::path::PathBuf, thread::JoinHandle<Vec<Value>>) {
    let (url, handle) = spawn_mock_team(responses.iter().map(Value::to_string).collect());
    (setup_bound_project(&url), handle)
}

#[test]
fn binds_file_bytes_and_current_workspace_without_git_provenance() {
    let mut responses = reads(true);
    responses.push(receipt("succeeded", true));
    let (root, handle) = serve(responses);
    let args = parse(&[
        "--work",
        "task",
        "--outcome",
        "succeeded",
        "--output-file",
        "result",
        "--observed-path",
        "result",
        "--observed-path",
        "removed",
        "--executor-stopped",
        "true",
        "--no-external-effects",
        "true",
    ])
    .unwrap();
    let bytes = b"binary artifact\0\xff\n";
    fs::write(root.join("result"), bytes).unwrap();
    run_execution_report(&root, &args, true).unwrap();
    let sent = handle.join().unwrap();
    assert_eq!(sent[0]["op"], "execution.inspect");
    assert_eq!(sent[0]["execution_id"], "run");
    assert_eq!(sent[1]["op"], "work.prepare");
    assert_eq!(sent[1]["session_id"], "session");
    assert_eq!(sent[2]["op"], "session.inspect");
    assert_valid_envelope(&sent[3], "execution.report", "task");
    let report = &sent[3]["args"];
    assert_eq!(report["expected_execution_version"], "2");
    assert_eq!(report["expected_session_version"], "8");
    assert_eq!(report["observed_paths"], json!(["result", "removed"]));
    assert_eq!(
        report["output_digest"],
        format!("{:x}", Sha256::digest(bytes))
    );
    assert!(report.get("baseline_transition").is_none());
    let ws = &report["workspace_settlement"];
    assert_eq!(ws["expected_lease_version"], "9");
    assert_eq!(ws["environment_digest"].as_str().unwrap().len(), 64);
    assert_eq!(ws["executor_stopped"], true);
    assert_eq!(ws["no_external_effects"], true);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn parses_explicit_effects_and_requires_success_artifact() {
    let mut args = vec!["--session", "session", "--outcome", "succeeded"];
    assert!(parse(&args).is_err());
    args.push("--no-changes");
    assert!(parse(&args).is_err());
    args.extend(["--output-file", "result"]);
    assert!(parse(&args).is_ok());
    args.extend(["--observed-path", "result"]);
    assert!(parse(&args).is_err());
    assert!(
        parse(&[
            "--session",
            "session",
            "--outcome",
            "failed",
            "--no-changes",
            "--executor-stopped",
            "true"
        ])
        .is_err()
    );
    let args = parse(&[
        "--session",
        "session",
        "--outcome",
        "failed",
        "--observed-path",
        "../other",
    ])
    .unwrap();
    let root = setup_bound_project("http://127.0.0.1:1/v1/projects/demo/mcp");
    assert!(matches!(
        run_execution_report(&root, &args, true),
        Err(CliFailure::Local(Error::InvalidInput(_)))
    ));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn output_must_be_a_regular_file_within_this_project() {
    let root = setup_bound_project("http://127.0.0.1:1/v1/projects/demo/mcp");
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::rename(root.join(".awr"), project.join(".awr")).unwrap();
    fs::write(root.join("outside"), "unrelated file").unwrap();
    std::os::unix::fs::symlink("../outside", project.join("link")).unwrap();
    for path in ["../outside", "link", "."] {
        let args = parse(&[
            "--work",
            "task",
            "--outcome",
            "succeeded",
            "--no-changes",
            "--output-file",
            path,
        ])
        .unwrap();
        assert!(matches!(
            run_execution_report(&project, &args, true),
            Err(CliFailure::Local(Error::InvalidInput(_)))
        ));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn existing_report_shows_the_receipt_without_resending() {
    let mut reads = reads(true);
    reads.truncate(1);
    reads[0]["data"]["state"] = json!("unknown");
    reads[0]["data"]["terminal_reported"] = json!(true);
    reads[0]["data"]["recovery_blocked"] = json!(true);
    reads[0]["data"]["latest_receipt"] = json!({"receipt_id":"previous"});
    let (root, handle) = serve(reads);
    let args = parse(&["--work", "task", "--outcome", "failed", "--no-changes"]).unwrap();
    let Err(CliFailure::TeamRemote { report, .. }) = run_execution_report(&root, &args, true)
    else {
        panic!("expected existing receipt")
    };
    assert_eq!(report["code"], "ExecutionReportUnavailable");
    assert_eq!(report["details"]["receipt_id"], "previous");
    assert_eq!(report["details"]["recovery_blocked"], true);
    assert_eq!(handle.join().unwrap().len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn false_declaration_and_ordinary_observation_keep_recovery() {
    for workspace in [true, false] {
        let mut responses = reads(workspace);
        responses.push(receipt("failed", false));
        let (root, handle) = serve(responses);
        let mut flags = vec![
            "--session",
            "session",
            "--outcome",
            "failed",
            "--no-changes",
        ];
        if workspace {
            flags.extend([
                "--executor-stopped",
                "true",
                "--no-external-effects",
                "false",
            ]);
        }
        run_execution_report(&root, &parse(&flags).unwrap(), false).unwrap();
        let sent = handle.join().unwrap();
        let args = &sent[3]["args"];
        assert_eq!(args["observed_paths"], json!([]));
        assert!(args.get("output_digest").is_none());
        if workspace {
            assert_eq!(args["workspace_settlement"]["no_external_effects"], false);
        } else {
            assert!(args.get("workspace_settlement").is_none());
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn preview_is_read_only_and_rejects_stale_or_missing_bindings() {
    for problem in [
        "none",
        "session",
        "claim",
        "policy",
        "declarations",
        "revision",
        "owner",
    ] {
        let mut responses = reads(true);
        let mut flags = vec![
            "--work",
            "task",
            "--outcome",
            "cancelled",
            "--no-changes",
            "--dry-run",
        ];
        if problem != "declarations" {
            flags.extend([
                "--executor-stopped",
                "true",
                "--no-external-effects",
                "true",
            ]);
        }
        match problem {
            "session" => responses[2]["data"]["items"][0]["session_id"] = json!("other"),
            "revision" => responses[2]["project_revision"] = json!("43"),
            "claim" => responses[0]["data"]["claim_id"] = json!("other"),
            "policy" => responses[0]["data"]["terminal_reporting"] = Value::Null,
            "owner" => responses[0]["data"]["owned_by_client"] = json!(false),
            _ => {}
        }
        responses.truncate(match problem {
            "owner" => 1,
            "claim" | "policy" | "declarations" => 2,
            _ => 3,
        });
        let (root, handle) = serve(responses);
        let result = run_execution_report(&root, &parse(&flags).unwrap(), true);
        assert_eq!(result.is_ok(), problem == "none", "{problem}: {result:?}");
        assert!(!root.join(".awr/local-companion.db").exists());
        assert!(
            handle
                .join()
                .unwrap()
                .iter()
                .all(|q| q["op"] != "execution.report")
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn mismatched_receipt_keeps_draft_and_blocks_duplicate_report() {
    let mut responses = reads(false);
    let mut wrong = receipt("unknown", false);
    wrong["receipt"]["data"]["execution_id"] = json!("other");
    responses.push(wrong);
    responses.extend(reads(false));
    let (root, handle) = serve(responses);
    let args = parse(&[
        "--session",
        "session",
        "--outcome",
        "unknown",
        "--no-changes",
    ])
    .unwrap();
    for code in ["TeamResponseInvalid", "ExecutionReportUnconfirmed"] {
        let Err(CliFailure::TeamRemote { report, .. }) = run_execution_report(&root, &args, true)
        else {
            panic!("expected {code}")
        };
        assert_eq!(report["code"], code);
        assert_eq!(report["details"]["request_id"], "report-1");
    }
    let store = open_companion(&root, load_project_binding(&root).unwrap().as_ref()).unwrap();
    assert_eq!(
        store.get_outbox_entry("report-1").unwrap().unwrap().state,
        OutboxState::ManualCheck
    );
    assert!(store.get_cached_receipt("report-1").unwrap().is_none());
    assert_eq!(
        handle
            .join()
            .unwrap()
            .iter()
            .filter(|q| q["op"] == "execution.report")
            .count(),
        1
    );
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn delayed_receipt_must_match_the_original_execution_before_caching() {
    for valid in [true, false] {
        let mut responses = reads(false);
        let mut previous = receipt("failed", false);
        if !valid {
            previous["receipt"]["data"]["execution_id"] = json!("other");
        }
        responses.extend([
            json!({"queries":["command.inspect"]}),
            json!({"data":{"state":"committed","receipt":previous["receipt"]}}),
        ]);
        let (root, handle) = serve(responses);
        let binding = load_project_binding(&root).unwrap().unwrap();
        let client = TeamClient::from_binding(&root, &binding).unwrap();
        let store = open_companion(&root, Some(&binding)).unwrap();
        let args = parse(&["--work", "task", "--outcome", "failed", "--no-changes"]).unwrap();
        let payload = args.prepare(&root, &client).unwrap();
        store
            .enqueue_outbox(&OutboxEntryDraft {
                request_id: "report-1".into(),
                project_key: "demo".into(),
                actor_id: None,
                client_id: None,
                work_id: "task".into(),
                session_id: Some("session".into()),
                op: "execution.report".into(),
                semantic_summary: "draft".into(),
                payload,
                expected_versions: json!({}),
                ttl_ms: None,
            })
            .unwrap();
        let result = reconcile_pending_outbox(&client, &store, &binding, false).unwrap();
        assert_eq!(result["committed"], u64::from(valid));
        assert_eq!(result["manual_check"], u64::from(!valid));
        assert_eq!(
            store.get_cached_receipt("report-1").unwrap().is_some(),
            valid
        );
        assert_eq!(handle.join().unwrap()[4]["op"], "command.inspect");
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn sync_never_counts_a_negative_receipt_as_committed() {
    for op in ["execution.report", "session.checkpoint"] {
        let (root, handle) = serve(vec![
            json!({"queries":["command.inspect"]}),
            json!({"data":{"state":"unknown"}}),
            json!({"ok":false}),
        ]);
        let binding = load_project_binding(&root).unwrap().unwrap();
        let client = TeamClient::from_binding(&root, &binding).unwrap();
        let store = open_companion(&root, Some(&binding)).unwrap();
        let payload = json!({"request_id":"report-1","work_id":"task","op":op});
        store
            .enqueue_outbox(&OutboxEntryDraft {
                request_id: "report-1".into(),
                project_key: "demo".into(),
                actor_id: None,
                client_id: None,
                work_id: "task".into(),
                session_id: None,
                op: op.into(),
                semantic_summary: "draft".into(),
                payload,
                expected_versions: json!({}),
                ttl_ms: None,
            })
            .unwrap();
        let result = reconcile_pending_outbox(&client, &store, &binding, false).unwrap();
        assert_eq!(result["committed"], 0);
        assert_eq!(result["manual_check"], 1);
        assert_eq!(handle.join().unwrap()[1]["op"], "command.inspect");
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn flags_read_only_dependencies_before_writing_but_preserves_real_violations() {
    for (use_admitted, confirm) in [(true, false), (false, false), (true, true)] {
        let mut r = reads(true);
        r[1]["data"]["published_contract"]["scope_paths"] =
            json!([if use_admitted { "src" } else { "src/service" }]);
        if use_admitted {
            r[0]["data"]["declared_scope"] = json!(["src/service"]);
        }
        let mut flags = vec![
            "--work",
            "task",
            "--outcome",
            "failed",
            "--observed-path",
            "src/service/removed",
            "--observed-path",
            "src/service-extra/input",
            "--executor-stopped",
            "true",
            "--no-external-effects",
            "true",
        ];
        if confirm {
            flags.push("--confirm-out-of-scope");
            let mut response = receipt("failed", false);
            response["receipt"]["data"]["scope_violation"] = json!(true);
            r.push(response);
        } else {
            r.truncate(2);
        }
        let (root, server) = serve(r);
        let result = run_execution_report(&root, &parse(&flags).unwrap(), true);
        let seen = server.join().unwrap();
        if confirm {
            result.unwrap();
            assert_eq!(
                seen[3]["args"]["observed_paths"],
                json!(["src/service/removed", "src/service-extra/input"])
            );
            assert!(seen[3]["args"].get("confirm_out_of_scope").is_none());
        } else {
            assert!(
                matches!(result,Err(CliFailure::TeamRemote{report,..}) if report["code"]=="ExecutionScopeMismatch" && !report.to_string().contains("service-extra"))
            );
            assert_eq!(seen.len(), 2);
        }
        fs::remove_dir_all(root).unwrap();
    }
}
