use super::*;
use crate::team::{ExecutionCommand, TeamCommand};
use clap::Parser;

fn args() -> ExecutionStartArgs {
    let cli = crate::Cli::try_parse_from([
        "awr",
        "team",
        "execution",
        "start",
        "--work",
        "task",
        "--input-digest",
        CONTEXT_HASH,
        "--scope",
        "src",
        "--scope",
        "tests",
    ])
    .unwrap();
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
