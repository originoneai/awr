use super::git_submission::run_submit_git;
use super::*;
use clap::Parser;
use sha2::{Digest, Sha256};

// Keep the real Git boundary. Only Team's authenticated responses are scripted.
#[test]
fn submit_git_verifies_published_bytes_before_any_team_write() {
    let mut header: Value =
        serde_json::from_str(&prepare_response("task", "42", Some("4"))).unwrap();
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
    let responses = [snapshot, description, header, claim].map(|r| r.to_string());
    let (url, handle) = spawn_mock_team(responses.into_iter().cycle().take(12).collect());
    let root = setup_bound_project(&url);
    let bare = root.with_extension("git");
    let git = |argv: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&root)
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
    };
    git(&["init", "--bare", bare.to_str().unwrap()]);
    git(&["init", "-b", "main"]);
    git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    fs::write(root.join(".gitignore"), ".awr/\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "-m", "Initialize"]);
    git(&["push", "origin", "main"]);
    git(&["switch", "-c", "candidate"]);
    fs::write(root.join("output.txt"), "checked result\n").unwrap();
    git(&["add", "output.txt"]);
    git(&["commit", "-m", "Prepare result"]);
    let args = |preview: bool| {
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
    };
    assert!(run_submit_git(&root, &args(false), true).is_err());
    git(&["push", "origin", "candidate"]);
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
