//! End-to-end CLI verification that Git linked worktrees share the main repository's AWR project.
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct TempFixture(PathBuf);
impl TempFixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("awr-wt-cli-{name}-{}", awr_core::Id::new()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must be installed");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn awr(project: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_awr"))
        .env("AWR_LOCAL_WEB", "0")
        .arg("--project")
        .arg(project)
        .arg("--json")
        .args(args)
        .output()
        .expect("awr binary must execute");
    assert!(
        out.status.success(),
        "awr {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON output")
}

fn setup_repo_with_worktree(name: &str) -> (TempFixture, PathBuf, PathBuf) {
    let tmp = TempFixture::new(name);
    let main = tmp.0.join("main-repo");
    let wt = tmp.0.join("wt-feat");
    fs::create_dir_all(main.join("src")).unwrap();
    fs::write(main.join("GOALS.md"), "# Goals\n\n## G-001: Ship core\n").unwrap();
    fs::write(
        main.join("work-ledger.yaml"),
        "schema_version: 1\nwork_items:\n- id: W-1\n  title: Implement feature\n  kind: development\n  status: ready\n  goal: G-001\n  paths:\n  - src/\n  acceptance:\n  - Unit test passes\n  next_action: Implement src/lib.rs\n",
    )
    .unwrap();
    fs::write(main.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["add", "."]);
    git(
        &main,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "-q",
            "-m",
            "initial commit",
        ],
    );
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/wt",
            wt.to_str().unwrap(),
        ],
    );
    (tmp, main, wt)
}

#[test]
fn worktree_shares_main_awr_runtime_and_preserves_worktree_git_context() {
    let (_tmp, main, wt) = setup_repo_with_worktree("shared");

    // 1. Initialize from the linked worktree: runtime is created ONLY in main, never in worktree.
    let init = awr(&wt, &["init", "--accept"]);
    assert_eq!(init["initialized"], true);
    assert!(main.join(".awr/project.toml").is_file());
    assert!(main.join(".awr/state.db").is_file());
    assert!(
        !wt.join(".awr").exists(),
        "linked worktree must not create its own .awr directory"
    );

    // 2. Status from both main and worktree return the exact same project ID and work items.
    let main_status = awr(&main, &["status", "--view", "full"]);
    let wt_status = awr(&wt, &["status", "--view", "full"]);
    assert!(main_status["project_id"].is_string());
    assert_eq!(main_status["project_id"], wt_status["project_id"]);
    assert_eq!(main_status["project"], wt_status["project"]);
    assert_eq!(
        main_status["project_revision"],
        wt_status["project_revision"]
    );

    // 3. plan align invoked in the linked worktree inspects dirty files in THAT worktree
    // while reading the shared ledger from main.
    fs::write(wt.join("outside.txt"), "drift file\n").unwrap();
    let align = awr(&wt, &["plan", "align", "--work", "W-1"]);
    let out_of_scope = align["out_of_scope_edits"]
        .as_array()
        .expect("out_of_scope_edits array");
    assert!(
        out_of_scope
            .iter()
            .any(|v| v.as_str() == Some("outside.txt")),
        "plan align should detect dirty files in the invoked worktree: {align}"
    );
    fs::remove_file(wt.join("outside.txt")).unwrap();

    // 4. Commit a change in the linked worktree and verify `awr finish --dry-run` records the
    // worktree's own HEAD SHA while using the shared session in main.
    fs::write(wt.join("src/lib.rs"), "pub fn ok() -> bool { 1 == 1 }\n").unwrap();
    git(&wt, &["add", "src/lib.rs"]);
    git(
        &wt,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "-q",
            "-m",
            "worktree commit",
        ],
    );
    let main_head = git(&main, &["rev-parse", "HEAD"]);
    let wt_head = git(&wt, &["rev-parse", "HEAD"]);
    assert_ne!(main_head, wt_head);

    let rev = wt_status["project_revision"].as_i64().unwrap();
    let rev_str = rev.to_string();
    let started = awr(
        &wt,
        &[
            "session",
            "start",
            "--work",
            "W-1",
            "--agent",
            "wt-agent",
            "--provider",
            "test",
            "--model",
            "test-model",
            "--claim",
            "--expected-revision",
            &rev_str,
        ],
    );
    assert_eq!(started["ok"], true);
    let dry = awr(&wt, &["finish", "--summary", "done in wt", "--dry-run"]);
    assert_eq!(dry["commit_sha"], wt_head);
    assert!(!wt.join(".awr").exists());
}

#[test]
fn worktree_isolated_env_opt_out_allows_standalone_project() {
    let (_tmp, main, wt) = setup_repo_with_worktree("optout");
    let _ = awr(&main, &["init", "--accept"]);
    let out = Command::new(env!("CARGO_BIN_EXE_awr"))
        .env("AWR_LOCAL_WEB", "0")
        .env("AWR_WORKTREE_ISOLATED", "1")
        .arg("--project")
        .arg(&wt)
        .arg("--json")
        .args(["init", "--accept"])
        .output()
        .expect("awr binary must execute");
    assert!(
        out.status.success(),
        "isolated init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(wt.join(".awr/project.toml").is_file());
}

#[test]
fn team_hooks_share_authority_but_keep_the_actual_checkout_and_conversation() {
    use std::io::Write;
    use std::process::Stdio;
    let (_tmp, main, wt) = setup_repo_with_worktree("team-hooks");
    fs::create_dir_all(main.join(".awr")).unwrap();
    fs::write(
        main.join(".awr/team-binding.json"),
        serde_json::json!({
            "authority_mode":"team_server", "project_key":"demo",
            "mcp_url":"http://127.0.0.1:9/v1/projects/demo/mcp",
            "credential_file":".awr/private.token"
        })
        .to_string(),
    )
    .unwrap();
    git(
        &wt,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "--allow-empty",
            "-qm",
            "change only the linked checkout",
        ],
    );
    let head = git(&wt, &["rev-parse", "HEAD"]);
    assert_ne!(head, git(&main, &["rev-parse", "HEAD"]));
    let hook = |cwd: &Path| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_awr"))
            .env("AWR_LOCAL_WEB", "0")
            .env_remove("AWR_TEAM_BINDING_FILE")
            .env_remove("AWR_MODE")
            .arg("--project")
            .arg(&wt)
            .args(["--json", "client", "hook", "--client", "claude"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({"session_id":"independent","cwd":cwd,"hook_event_name":"SessionStart"});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let out = hook(&wt);
    assert!(out.status.success(), "{out:?}");
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["awr"]["next_query"]["op"], "work.next");
    assert_eq!(value["awr"]["team_progress_refreshed"], false);
    assert!(value["awr"]["binding"].is_null());
    assert!(head.starts_with(value["awr"]["commit_short"].as_str().unwrap()));
    assert!(!hook(&main).status.success());
    for event in ["post-commit", "pre-push"] {
        let value = awr(&wt, &["client", "git-hooks", "run", event]);
        assert_eq!(value["commit_sha"], head);
    }
    assert!(main.join(".awr/local-companion.db").is_file());
    assert!(!wt.join(".awr").exists());
    assert!(!main.join(".awr/state.db").exists());
}
