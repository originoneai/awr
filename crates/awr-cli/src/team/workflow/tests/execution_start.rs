use super::*;
use crate::team::{ExecutionCommand, TeamCommand};
use clap::Parser;

fn args() -> ExecutionStartArgs {
    args_for_input(CONTEXT_HASH, None)
}

fn args_for_input(digest: &str, prior: Option<&str>) -> ExecutionStartArgs {
    let mut argv = vec![
        "awr",
        "team",
        "execution",
        "start",
        "--work",
        "task",
        "--input-digest",
        digest,
        "--scope",
        "src",
        "--scope",
        "tests",
    ];
    if let Some(id) = prior {
        argv.extend(["--replace-prepared", id]);
    }
    let cli = crate::Cli::try_parse_from(argv).unwrap();
    let Some(crate::Command::Team {
        command: TeamCommand::Execution {
            command: ExecutionCommand::Start(a),
        },
    }) = cli.command
    else {
        panic!("expected execution start")
    };
    a
}

fn reads(prepared: bool) -> Vec<Value> {
    let (rev, work_version, op) = if prepared {
        ("43", "5", "execution.start")
    } else {
        ("42", "4", "execution.prepare")
    };
    let mut p: Value =
        serde_json::from_str(&prepare_response("task", rev, Some(work_version))).unwrap();
    let mut session = p.clone();
    let mut claim = p.clone();
    p["data"]["definition_state"] = json!("enabled");
    p["data"]["context_complete"] = json!(true);
    p["data"]["completeness_reasons"] = json!([]);
    p["data"]["responsibility"] = responsibility("owned_by_me");
    p["data"]["runtime"]["last_fence"] = json!("3");
    p["data"]["runtime"]["recovery_blocked"] = json!(false);
    p["data"]["guidance"] = json!({"action":{"op":op}});
    let mut snap = p.clone();
    snap["data"]["snapshot"] = json!({});
    snap["data"]["observation"] = json!({
        "session":{"id":"s","state":"active"},
        "claim":{"id":"claim","state":"active","lease_live":true,"epoch_matches_current":true},
        "execution":if prepared {json!({"execution_id":"run","state":"prepared","execution_version":"1",
            "input_digest":CONTEXT_HASH,"claim_id":"claim","session_id":"s","fence":"3",
            "owned_by_client":true,"cancel_requested":false,"lease_live":true,
            "epoch_matches_current":true,"contract_matches_current":true})} else {Value::Null}
    });
    session["data"] = json!({"current_contract_hash":CONTRACT_HASH,"items":[
        {"state":"active","session_id":"s","session_version":"8"}]});
    claim["data"] = json!({"claim_id":"claim","session_id":"s","state":"active","owned_by_client":true,
        "lease_live":true,"current_fence":true,"fence":"3","epoch_matches_current":true,"lease_version":"9"});
    vec![snap, p, session, claim]
}

fn receipt(start: bool) -> Value {
    json!({"replayed":false,"execution_authorized":start,"receipt":{
        "op":if start {"execution.start"} else {"execution.prepare"},
        "request_id":"__REQUEST_ID__","work_id":"task","workstream_id":WS_ID,
        "coordinator_epoch":"epoch-1","authority_version":"3","ownership_version":"2","contract_hash":CONTRACT_HASH,
        "data":{"session_id":"s","claim_id":"claim","fence":"3","execution_id":"run","dispatched":false,
            "execution_version":if start {"2"} else {"1"},"state":if start {"running"} else {"prepared"},
            "input_digest":CONTEXT_HASH,"execution_mode":"caller_managed","declared_scope":["src","tests"],
            "lease_remaining_ms":"200000","admission":"granted_at_commit"}}})
}

fn serve(responses: Vec<Value>) -> (std::path::PathBuf, thread::JoinHandle<Vec<Value>>) {
    let (url, handle) = spawn_mock_team(responses.iter().map(Value::to_string).collect());
    (setup_bound_project(&url), handle)
}

#[test]
fn starts_with_current_versions_after_preparation_and_after_settled_work() {
    for another in [false, true] {
        let mut replies = reads(false);
        if another {
            replies[0]["data"]["observation"]["execution"] =
                json!({"state":"succeeded","effects_settled":true,"recovery_blocked":false});
            replies[1]["data"]["guidance"] =
                json!({"code":"submission","action":{"op":"delivery.neutral.inspect"}});
        }
        replies.push(receipt(false));
        replies.extend(reads(true));
        if another {
            replies[6]["data"]["guidance"] =
                json!({"code":"inspect_delivery","action":{"op":"delivery.inspect"}});
        }
        replies.push(receipt(true));
        let (root, handle) = serve(replies);
        run_execution_start(&root, &args(), true).unwrap();
        let sent = handle.join().unwrap();
        assert_valid_envelope(&sent[4], "execution.prepare", "task");
        assert_eq!(sent[4]["args"]["declared_scope"], json!(["src", "tests"]));
        assert_valid_envelope(&sent[9], "execution.start", "task");
        assert_eq!(sent[9]["expected_project_revision"], "43");
        assert_eq!(sent[9]["args"]["expected_work_version"], "5");
        assert_eq!(sent[9]["args"]["expected_input_digest"], CONTEXT_HASH);
        assert_eq!(sent[9]["args"]["execution_mode"], "caller_managed");
        assert!(sent.iter().all(|r| r["op"] != "claim.acquire"));
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn refuses_running_blocked_unowned_and_unverifiable_prepared_records() {
    for state in ["running", "blocked", "other", "prepared", "lease"] {
        let mut replies = reads(state == "prepared");
        let obs = &mut replies[0]["data"]["observation"];
        match state {
            "running" => obs["execution"] = json!({"state":"running"}),
            "blocked" => obs["progress"] = json!({"phase":"blocked"}),
            "other" => replies[3]["data"]["owned_by_client"] = json!(false),
            "lease" => obs["claim"]["lease_live"] = json!(false),
            _ => {}
        }
        if !matches!(state, "other" | "prepared") {
            replies.truncate(1);
        }
        let (root, handle) = serve(replies);
        assert!(run_execution_start(&root, &args(), true).is_err());
        assert!(
            handle
                .join()
                .unwrap()
                .iter()
                .all(|r| r["op"] != "execution.start" && r["op"] != "execution.prepare")
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn replay_is_never_permission_and_start_is_not_retried() {
    let mut replies = reads(false);
    replies.push(receipt(false));
    replies.extend(reads(true));
    let mut replay = receipt(true);
    replay["replayed"] = json!(true);
    replies.push(replay);
    replies.extend(reads(true));
    let (root, handle) = serve(replies);
    for _ in 0..2 {
        let Err(CliFailure::TeamRemote { report, .. }) = run_execution_start(&root, &args(), true)
        else {
            panic!("expected unconfirmed start")
        };
        assert_eq!(report["code"], "ExecutionUnconfirmed");
    }
    assert_eq!(
        handle
            .join()
            .unwrap()
            .iter()
            .filter(|q| q["op"] == "execution.start")
            .count(),
        1
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn replaces_only_the_named_unstarted_run_after_a_confirmed_stop() {
    for confirmed in [false, true] {
        let a = args_for_input(CONTEXT_HASH, Some("prior"));
        let mut replies = reads(true);
        let prior = &mut replies[0]["data"]["observation"]["execution"];
        prior["execution_id"] = json!("prior");
        prior["input_digest"] = json!("f".repeat(64));
        replies.push(json!({"receipt":{"op":"execution.cancel","work_id":"task","request_id":"__REQUEST_ID__",
            "contract_hash":CONTRACT_HASH,"data":{"session_id":"s","execution_id":"prior",
            "state":"cancelled","stop_confirmed":confirmed}}}));
        if confirmed {
            let mut after = reads(false);
            after[0]["data"]["observation"]["execution"] = json!({"execution_id":"prior","session_id":"s",
                "owned_by_client":true,"claim_id":"claim","cancel_requested":true,"recovery_blocked":false,
                "state":"cancelled","effects_settled":false});
            after[1]["data"]["guidance"] =
                json!({"code":"inspect_delivery","action":{"op":"delivery.inspect"}});
            replies.extend(after);
            replies.push(receipt(false));
            replies.extend(reads(true));
            replies.push(receipt(true));
        }
        let (root, server) = serve(replies);
        assert_eq!(run_execution_start(&root, &a, true).is_ok(), confirmed);
        let sent = server.join().unwrap();
        assert_eq!(sent[4]["op"], "execution.cancel");
        assert_eq!(sent[4]["args"]["execution_id"], "prior");
        assert_eq!(
            sent.iter().filter(|r| r["op"] == "execution.start").count(),
            usize::from(confirmed)
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn changed_input_or_another_preparation_never_cancels_implicitly() {
    for replace in [None, Some("other".to_owned())] {
        let a = args_for_input(&"f".repeat(64), replace.as_deref());
        let (root, server) = serve(vec![reads(true).remove(0)]);
        assert!(run_execution_start(&root, &a, true).is_err());
        assert_eq!(server.join().unwrap()[0]["op"], "work.snapshot");
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn rework_requires_a_current_return_and_fresh_admission() {
    for case in ["returned", "stale", "open", "escalated"] {
        let mut replies = reads(false);
        replies[0]["data"]["observation"]["execution"] =
            json!({"state":"succeeded","effects_settled":true,"recovery_blocked":false});
        replies.push(receipt(false));
        replies.extend(reads(true));
        replies.push(receipt(true));
        for n in [0, 5] {
            replies[n]["data"]["observation"]["collaboration"] = json!({"review":{
                "id":"round","current_candidate":case!="stale","repeated_return":case=="escalated",
                "state":if case=="open" {"open"} else {"rejected"}
            }});
            replies[n + 1]["data"]["guidance"] =
                json!({"code":"rework","action":{"op":"review.inspect"}});
        }
        if case != "returned" {
            replies.truncate(2);
        }
        let (root, handle) = serve(replies);
        assert_eq!(
            run_execution_start(&root, &args(), true).is_ok(),
            case == "returned"
        );
        let sent = handle.join().unwrap();
        let writes: Vec<_> = sent
            .iter()
            .filter(|r| r.get("request_id").is_some())
            .map(|r| r["op"].as_str().unwrap())
            .collect();
        if case == "returned" {
            assert_eq!(writes, ["execution.prepare", "execution.start"]);
        } else {
            assert!(writes.is_empty());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
