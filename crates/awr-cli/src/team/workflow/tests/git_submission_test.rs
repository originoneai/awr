use super::git_submission::{SubmitGitArgs, run_submit_git};
use super::*;
use clap::Parser;
use sha2::{Digest, Sha256};

// Keep the real Git boundary. Only Team's authenticated responses are scripted.
fn reads(revision: &str) -> [Value; 4] {
    let mut header: Value =
        serde_json::from_str(&prepare_response("task", revision, Some("4"))).unwrap();
    header["source_snapshot_id"] = json!("snapshot");
    let digest = format!("{:x}", Sha256::digest(b"checked result\n"));
    let mut snapshot = header.clone();
    snapshot["data"]["context_complete"] = json!(true);
    snapshot["data"]["completeness_reasons"] = json!([]);
    snapshot["data"]["snapshot"] = json!({});
    snapshot["data"]["responsibility"] = responsibility("owned_by_me");
    snapshot["data"]["observation"] = json!({
        "session":{"id":"s","state":"active"},"claim":{"id":"c","lease_live":true},
        "collaboration":{"delivery_required":true},
        "execution":{"state":"succeeded","effects_settled":true,"owned_by_client":true,
            "execution_id":"e","session_id":"s","claim_id":"c","contract_matches_current":true,
            "epoch_matches_current":true,"recovery_blocked":false,"contract_hash":CONTRACT_HASH,
            "fence":"1","input_digest":CONTEXT_HASH,
            "latest_receipt":{"payload":{"observed_paths":["output.txt"],"output_digest":digest}}}
    });
    let mut description = header.clone();
    description["data"] = json!({"contract":"awr-delivery-submission-v1","connectors_truncated":false,
        "connectors":[{"provider":"local_git","current_epoch":true,"enabled":true,"resource":"repo"}],
        "binding_values":{"tenant_id":"t","project_id":"p","scope_id":"main","workstream_id":WS_ID,
          "work_id":"task","contract_hash":CONTRACT_HASH,"required_checks":["local_git.manifest"]}});
    let mut claim = header.clone();
    claim["data"] = json!({"claim_id":"c","owned_by_client":true,"session_id":"s","current_fence":true,
        "fence":"1","lease_version":"2","lease_live":true,"state":"active"});
    [snapshot, description, header, claim]
}

fn git(root: &Path, argv: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Local Test",
            "-c",
            "user.email=local@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(argv)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn candidate_branch(url: &str) -> std::path::PathBuf {
    let root = setup_bound_project(url);
    let bare = root.with_extension("git");
    git(&root, &["init", "--bare", bare.to_str().unwrap()]);
    git(&root, &["init", "-b", "main"]);
    git(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    fs::write(root.join(".gitignore"), ".awr/\n").unwrap();
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-m", "Initialize"]);
    git(&root, &["push", "origin", "main"]);
    git(&root, &["switch", "-c", "candidate"]);
    fs::write(root.join("output.txt"), "checked result\n").unwrap();
    git(&root, &["add", "output.txt"]);
    git(&root, &["commit", "-m", "Prepare result"]);
    root
}

fn args(preview: bool) -> SubmitGitArgs {
    let mut argv = vec![
        "awr",
        "team",
        "submit-git",
        "--work",
        "task",
        "--target",
        "main",
        "--file",
        "output.txt",
    ];
    if preview {
        argv.push("--dry-run");
    }
    let cli = crate::Cli::try_parse_from(argv).unwrap();
    let Some(crate::Command::Team {
        command: crate::team::TeamCommand::SubmitGit(a),
    }) = cli.command
    else {
        panic!("expected submit-git")
    };
    a
}

#[test]
fn submit_git_verifies_published_bytes_before_any_team_write() {
    let responses = reads("42").map(|r| r.to_string());
    let (url, handle) = spawn_mock_team(responses.into_iter().cycle().take(12).collect());
    let root = candidate_branch(&url);
    let bare = root.with_extension("git");
    assert!(run_submit_git(&root, &args(false), true).is_err());
    git(&root, &["push", "origin", "candidate"]);
    run_submit_git(&root, &args(true), true).unwrap();
    fs::write(root.join("output.txt"), "unsaved change").unwrap();
    assert!(run_submit_git(&root, &args(false), true).is_err());
    let seen = handle.join().unwrap();
    assert_eq!(seen.len(), 12);
    assert!(
        seen.iter()
            .all(|r| r.get("request_id").is_none() && !r.to_string().contains("checked result"))
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn submit_git_preserves_work_and_distinguishes_divergence_from_integration() {
    let responses = reads("42").map(|r| r.to_string());
    let (url, handle) = spawn_mock_team(responses.into_iter().cycle().take(8).collect());
    let root = candidate_branch(&url);
    let bare = root.with_extension("git");
    git(&root, &["push", "origin", "candidate"]);
    git(&root, &["switch", "main"]);
    fs::write(root.join("interface.txt"), "accepted interface\n").unwrap();
    git(&root, &["add", "interface.txt"]);
    git(&root, &["commit", "-m", "Deliver interface"]);
    git(&root, &["push", "origin", "main"]);
    git(&root, &["switch", "candidate"]);
    let preserved = git_head_sha(&root);
    let divergent = run_submit_git(&root, &args(false), true).unwrap_err();
    assert_eq!(preserved, git_head_sha(&root));
    assert!(!root.join("interface.txt").exists());
    // A separate maintainer has now integrated the whole development branch.
    git(&root, &["switch", "main"]);
    git(&root, &["merge", "--no-edit", "candidate"]);
    git(&root, &["push", "origin", "main"]);
    git(&root, &["switch", "candidate"]);
    let integrated = run_submit_git(&root, &args(false), true).unwrap_err();
    assert_eq!(preserved, git_head_sha(&root));
    assert!(!root.join("interface.txt").exists());
    let reads = handle.join().unwrap();
    assert_eq!(reads.len(), 8);
    assert!(reads.iter().all(|r| r.get("request_id").is_none()));
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
    assert!(
        matches!(divergent, CliFailure::Local(Error::SourceConflict(ref message))
        if message.contains("separate review") && message.contains("authorized clean workspace"))
    );
    assert!(
        matches!(integrated, CliFailure::Local(Error::SourceConflict(ref message))
        if message.contains("already includes") && message.contains("delivery receipt"))
    );
}

const RETURNED_DIGEST: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn returned_review_reads(revision: &str, selection: &str) -> Vec<String> {
    let [mut snapshot, mut description, header, claim] = reads(revision);
    let current = selection == RETURNED_DIGEST;
    let collaboration = &mut snapshot["data"]["observation"]["collaboration"];
    collaboration["candidate"] = json!({"digest":selection,"current":true});
    collaboration["review"] = json!({"id":"returned","state":"rejected",
        "current_candidate":current,"candidate_digest":RETURNED_DIGEST});
    description["data"]["stored_selection"] = json!({"binding_digest":selection,"current":true});
    let mut review = header.clone();
    review["data"]["review"] = json!({
        "round_id":"returned","work_id":"task","state":"rejected",
        "execution_id":"previous","contract_hash":CONTRACT_HASH,
        "submission":{"candidate_current":current,"candidate_digest":RETURNED_DIGEST,
                      "source_revision":{"value":HEAD_SHA}}
    });
    [snapshot, description, header, claim, review]
        .iter()
        .map(Value::to_string)
        .collect()
}

#[test]
fn submit_git_resumes_returned_work_after_selection_receipt_is_lost() {
    let mut responses = returned_review_reads("42", RETURNED_DIGEST);
    responses.push("{}".into());
    let (url, handle) = spawn_mock_team(responses);
    let root = candidate_branch(&url);
    git(&root, &["push", "origin", "candidate"]);
    let args = args(false);
    let err = run_submit_git(&root, &args, true).unwrap_err();
    assert!(
        matches!(err, CliFailure::TeamRemote {report, ..} if report["code"] == "SubmissionUnconfirmed")
    );
    let sent = handle.join().unwrap();
    assert_valid_envelope(&sent[5], "delivery.candidate.select", "task");
    assert_eq!(sent[5]["args"]["expected_selected_digest"], RETURNED_DIGEST);
    let binding: awr_team::delivery::CandidateBinding =
        serde_json::from_value(sent[5]["args"]["candidate"]["binding"].clone()).unwrap();
    let digest = binding.digest().unwrap();

    // Team selected the replacement, but the last review still describes its predecessor.
    let receipt = |op: &str, rev: &str, data: Value| {
        json!({"receipt":{
            "op":op,"request_id":"__REQUEST_ID__","work_id":"task","workstream_id":WS_ID,
            "contract_hash":CONTRACT_HASH,"committed_project_revision":rev,"data":data
        }})
        .to_string()
    };
    let mut responses = returned_review_reads("43", &digest);
    responses.extend([
        session_inspect_response("s", "2", "43"),
        receipt(
            "delivery.evidence.submit",
            "44",
            json!({"evidence_id":"proof"}),
        ),
        session_inspect_response("s", "3", "44"),
        receipt(
            "delivery.submit_and_request_review",
            "45",
            json!({"round_id":"next"}),
        ),
    ]);
    let (url, handle) = spawn_mock_team(responses);
    let path = root.join(".awr/team-binding.json");
    let mut team: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    team["mcp_url"] = json!(url);
    fs::write(path, team.to_string()).unwrap();
    let result = run_submit_git(&root, &args, true);
    fs::remove_dir_all(root.with_extension("git")).unwrap();
    fs::remove_dir_all(root).unwrap();
    result.unwrap();
    let sent = handle.join().unwrap();
    assert!(
        sent.iter()
            .all(|cmd| cmd["op"] != "delivery.candidate.select")
    );
    assert_valid_envelope(&sent[6], "delivery.evidence.submit", "task");
    assert_eq!(
        sent[6]["args"]["delivery_payload"]["delivery_candidate_digest"],
        digest
    );
    assert_valid_envelope(&sent[8], "delivery.submit_and_request_review", "task");
    assert_eq!(sent[8]["args"]["evidence_id"], "proof");
}
