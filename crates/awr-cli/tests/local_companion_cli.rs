use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

fn awr() -> &'static str {
    env!("CARGO_BIN_EXE_awr")
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "awr-local-companion-test-{}-{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn setup_fenced_team_project(project: &Path) {
    let awr_dir = project.join(".awr");
    fs::create_dir_all(awr_dir.join("team")).unwrap();
    let cred_path = awr_dir.join("team/dev.token");
    fs::write(&cred_path, "tok_local_companion_test\n").unwrap();
    let binding = json!({
        "version": 1,
        "authority_mode": "team_server",
        "project_id": "01M1FENCEDPROJECT",
        "project_key": "demo",
        "tenant_id": "org-1",
        "mcp_url": "http://127.0.0.1:9/v1/projects/demo/mcp",
        "web_url": "http://127.0.0.1:9/projects/demo",
        "actor_id": "alice",
        "client_id": "alice-cli",
        "credential_file": cred_path.to_string_lossy()
    });
    fs::write(
        awr_dir.join("team-binding.json"),
        serde_json::to_string_pretty(&binding).unwrap(),
    )
    .unwrap();

    // Create a fenced legacy state.db with RAISE(ABORT) triggers to prove hooks never hit it
    let db = Connection::open(awr_dir.join("state.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE projects (id TEXT PRIMARY KEY);
         CREATE TRIGGER team_takeover_fence_0_INSERT BEFORE INSERT ON projects
         BEGIN SELECT RAISE(ABORT, 'Personal SQLite writes are fenced.'); END;",
    )
    .unwrap();
}

#[test]
fn team_connected_client_hooks_and_personal_items_work_even_when_state_db_is_fenced() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap();
    setup_fenced_team_project(&root);

    // 1. Bind a local client conversation directly to a remote Team work key
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "client",
            "bind",
            "--client",
            "claude",
            "--external-session",
            "conv-team-1",
            "--work",
            "AWR-PPO-050",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bind failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bound: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(bound["authority_mode"], "team_connected");
    assert_eq!(bound["binding"]["work_ref"], "AWR-PPO-050");

    // 2. Record local companion progress
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "client",
            "progress",
            "--client",
            "claude",
            "--external-session",
            "conv-team-1",
            "--next-action",
            "Run Playwright pixel checks",
            "--digest",
            "Implemented task detail header",
            "--open-loop",
            "verify dark mode contrast",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "progress failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 3. Show local companion binding
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "client",
            "show",
            "--client",
            "claude",
            "--external-session",
            "conv-team-1",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        shown["binding"]["next_action"],
        "Run Playwright pixel checks"
    );
    assert_eq!(shown["binding"]["digest"], "Implemented task detail header");
    assert_eq!(
        shown["binding"]["open_loops"][0],
        "verify dark mode contrast"
    );

    // 4. Run Claude SessionStart and Stop lifecycle hooks without touching fenced state.db
    for (event_name, expect_context) in [("SessionStart", true), ("Stop", false)] {
        let payload = json!({
            "session_id": "conv-team-1",
            "cwd": root.to_str().unwrap(),
            "hook_event_name": event_name
        });
        let mut child = Command::new(awr())
            .args([
                "--project",
                root.to_str().unwrap(),
                "client",
                "hook",
                "--client",
                "claude",
                "--work",
                "AWR-PPO-050",
                "--json",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "hook {event_name} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rendered: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(rendered["awr"]["authority_mode"], "team_connected");
        if expect_context {
            let ctx = rendered["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or("");
            assert!(
                ctx.contains("AWR-PPO-050") && ctx.contains("Run Playwright pixel checks"),
                "unexpected context: {rendered}"
            );
        }
    }

    // 5. Personal private items (add / list / show / done) work in Team project
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "personal",
            "add",
            "--title",
            "Check edge-case CSS truncation",
            "--body",
            "Private scratch note before raising PR",
            "--work",
            "AWR-PPO-050",
            "--kind",
            "scratch",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "personal add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let added: Value = serde_json::from_slice(&out.stdout).unwrap();
    let item_id = added["item"]["id"].as_str().unwrap().to_string();
    assert_eq!(added["item"]["status"], "open");
    assert_eq!(added["item"]["work_ref"], "AWR-PPO-050");

    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "personal",
            "list",
            "--work",
            "AWR-PPO-050",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed["count"], 1);

    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "personal",
            "done",
            &item_id,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let done_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(done_val["item"]["status"], "done");
}
