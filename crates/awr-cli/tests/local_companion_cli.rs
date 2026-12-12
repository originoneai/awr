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

fn local_cli(root: &Path) -> Command {
    let mut cmd = Command::new(awr());
    cmd.arg("--project")
        .arg(root)
        .env_remove("AWR_TEAM_BINDING_FILE")
        .env_remove("AWR_MODE")
        .env("AWR_LOCAL_WEB", "0");
    cmd
}

fn run_json(cmd: &mut Command) -> Value {
    let out = cmd.arg("--json").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn team_profiles_keep_identical_conversation_ids_and_progress_separate() {
    let dir = TempDir::new();
    let root = dir.path();
    setup_fenced_team_project(root);
    let other = root.join(".awr/second-binding.json");
    let mut second: Value =
        serde_json::from_slice(&fs::read(root.join(".awr/team-binding.json")).unwrap()).unwrap();
    second["actor_id"] = json!("bob");
    second["client_id"] = json!("bob-cli");
    fs::write(&other, second.to_string()).unwrap();
    let as_second = || {
        let mut cmd = local_cli(root);
        cmd.env("AWR_TEAM_BINDING_FILE", &other);
        cmd
    };
    let conversation = [
        "--client",
        "codex",
        "--external-session",
        "native-conversation",
    ];
    let session = "01J123456789ABCDEFGHJKMNPQ";
    run_json(
        local_cli(root)
            .args(["client", "bind"])
            .args(conversation)
            .args(["--work", "first-task", "--session", session]),
    );
    run_json(
        local_cli(root)
            .args(["client", "progress"])
            .args(conversation)
            .args([
                "--next-action",
                "Private next action",
                "--open-loop",
                "Private follow-up",
            ]),
    );

    let show = run_json(as_second().args(["client", "show"]).args(conversation));
    assert!(show["binding"].is_null());
    for cmd in [
        as_second()
            .args(["finish", "--summary", "Update", "--dry-run"])
            .output()
            .unwrap(),
        as_second()
            .args(["client", "progress"])
            .args(conversation)
            .args(["--next-action", "Replace"])
            .output()
            .unwrap(),
        as_second()
            .args(["team", "publish-checkpoint"])
            .args(conversation)
            .arg("--dry-run")
            .output()
            .unwrap(),
        local_cli(root)
            .args(["team", "publish-checkpoint"])
            .args(conversation)
            .args(["--remote", "elsewhere", "--dry-run"])
            .output()
            .unwrap(),
    ] {
        assert!(!cmd.status.success(), "{cmd:?}");
        for bytes in [&cmd.stdout, &cmd.stderr] {
            let output = String::from_utf8_lossy(bytes);
            assert!(
                !output.contains("Private") && !output.contains("first-task"),
                "{output}"
            );
        }
    }
    run_json(
        as_second()
            .args(["client", "bind"])
            .args(conversation)
            .args(["--work", "second-task", "--session", session]),
    );
    let second_preview = run_json(as_second().args(["finish", "--summary", "Update", "--dry-run"]));
    assert_eq!(second_preview["work"], "second-task");
    assert!(!second_preview.to_string().contains("Private"));
    let first = run_json(local_cli(root).args(["client", "show"]).args(conversation));
    assert_eq!(first["binding"]["work_ref"], "first-task");
    assert_eq!(first["binding"]["open_loops"], json!(["Private follow-up"]));
    let note = run_json(local_cli(root).args(["personal", "add", "--title", "Private note"]));
    let cross_profile = local_cli(root)
        .args([
            "team",
            "promote",
            note["item"]["id"].as_str().unwrap(),
            "--remote",
            "elsewhere",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(!cross_profile.status.success());
    assert!(!String::from_utf8_lossy(&cross_profile.stdout).contains("Private"));
}

#[test]
fn a_legacy_conversation_is_never_attributed_to_the_first_team_profile() {
    let dir = TempDir::new();
    let root = dir.path();
    setup_fenced_team_project(root);
    let db = Connection::open(root.join(".awr/local-companion.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE companion_client_bindings (
             client TEXT, external_session TEXT, work_ref TEXT, status TEXT, next_action TEXT,
             PRIMARY KEY (client, external_session)
         );
         INSERT INTO companion_client_bindings VALUES ('codex','native','legacy','active','Prior progress');"
    ).unwrap();
    let conversation = ["--client", "codex", "--external-session", "native"];
    let shown = run_json(local_cli(root).args(["client", "show"]).args(conversation));
    assert!(shown["binding"].is_null());
    let rebound = run_json(
        local_cli(root)
            .args(["client", "bind"])
            .args(conversation)
            .args(["--work", "current"]),
    );
    assert_eq!(rebound["binding"]["work_ref"], "current");
    assert!(rebound["binding"]["next_action"].is_null());
    let old: String = db
        .query_row(
            "SELECT next_action FROM companion_client_bindings",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, "Prior progress");
}

#[test]
fn competing_conversations_cannot_share_a_live_remote_session() {
    let dir = TempDir::new();
    let root = dir.path();
    setup_fenced_team_project(root);
    let open = || {
        awr_store::LocalCompanionStore::open(root)
            .unwrap()
            .with_team_scope("profile".into())
    };
    let store = open();
    let other = open();
    let barrier = std::sync::Barrier::new(2);
    let race = |db: awr_store::LocalCompanionStore, name: &str| {
        barrier.wait();
        db.attach_binding("codex", name, "work", Some("session"), "test")
    };
    let (a, b) = std::thread::scope(|s| {
        let spawned = s.spawn(|| race(other, "second"));
        let a = race(store, "first");
        (a, spawned.join().unwrap())
    });
    let (owner, loser) = match (a, b) {
        (Ok(a), Err(awr_core::Error::SourceConflict(_))) => (a, "second"),
        (Err(awr_core::Error::SourceConflict(_)), Ok(b)) => (b, "first"),
        other => panic!("expected exactly one binding, got {other:?}"),
    };
    let store = open();
    assert_eq!(store.list_active_bindings().unwrap().len(), 1);
    assert!(store.get_binding("codex", loser).unwrap().is_none());
    assert!(
        store
            .upsert_binding("claude", loser, "work", Some("session"), "test")
            .is_err()
    );
    assert!(
        store
            .attach_binding(
                "codex",
                &owner.external_session,
                "work",
                Some("different"),
                "test"
            )
            .is_err()
    );
    store
        .mark_binding_finished(&owner, "published")
        .unwrap()
        .unwrap();
    let fresh = store
        .attach_binding("codex", loser, "work", Some("session"), "test")
        .unwrap();
    assert_eq!(fresh.remote_session_id.as_deref(), Some("session"));
    assert!(!fresh.open_loops_explicit);
    let cleared = store
        .update_progress("codex", loser, "Next", Some("Digest"), &[], true)
        .unwrap();
    assert!(cleared.open_loops_explicit);
    let rebound = store
        .upsert_binding("codex", loser, "work", Some("replacement"), "test")
        .unwrap();
    assert!(!rebound.open_loops_explicit);
    assert!(rebound.next_action.is_none() && rebound.digest.is_none());
    store
        .record_hook_event("codex", loser, "StopBlock", Some("work"), "head")
        .unwrap();
    assert_eq!(
        store
            .count_hook_events("codex", loser, "StopBlock", "head")
            .unwrap(),
        1
    );
    let other = awr_store::LocalCompanionStore::open(root)
        .unwrap()
        .with_team_scope("other".into());
    assert_eq!(
        other
            .count_hook_events("codex", loser, "StopBlock", "head")
            .unwrap(),
        0
    );
}

#[test]
fn team_context_never_includes_local_notes_even_for_the_requested_work() {
    let dir = TempDir::new();
    let root = dir.path();
    setup_fenced_team_project(root);
    for work in ["WORK-A", "WORK-B"] {
        run_json(local_cli(root).args([
            "personal",
            "add",
            "--title",
            "Private draft",
            "--body",
            "Unshared detail",
            "--work",
            work,
        ]));
    }
    for command in ["compile", "bootstrap", "delta"] {
        let args = ["context", command, "--work", "WORK-A"];
        let context = run_json(local_cli(root).args(args));
        assert_eq!(context["personal_items"], json!([]));
        assert!(
            context["next_action"]
                .as_str()
                .unwrap()
                .contains("awr personal list")
        );
        let text = local_cli(root).args(args).output().unwrap();
        assert!(text.status.success());
        for response in [context.to_string(), String::from_utf8(text.stdout).unwrap()] {
            for content in ["Private draft", "Unshared detail", "WORK-B"] {
                assert!(!response.contains(content), "{command} exposed {content}");
            }
        }
    }
    let notes = run_json(local_cli(root).args(["personal", "list", "--work", "WORK-A"]));
    assert_eq!(notes["count"], 1);
    assert_eq!(notes["items"][0]["body"], "Unshared detail");
}

#[test]
fn switching_team_binding_cannot_read_change_or_promote_another_bindings_note() {
    let dir = TempDir::new();
    let root = dir.path();
    setup_fenced_team_project(root);
    let added = run_json(local_cli(root).args([
        "personal",
        "add",
        "--title",
        "Local draft",
        "--body",
        "Private details",
    ]));
    let id = added["item"]["id"].as_str().unwrap();
    let file = root.join(".awr/team-binding.json");
    let original: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for (key, value) in [
        ("actor_id", "bob"),
        ("client_id", "alice-other-client"),
        ("project_id", "another-project"),
        ("tenant_id", "another-tenant"),
        ("mcp_url", "http://127.0.0.1:8/v1/projects/demo/mcp"),
    ] {
        let mut binding = original.clone();
        binding[key] = json!(value);
        fs::write(&file, binding.to_string()).unwrap();
        let notes = run_json(local_cli(root).args(["personal", "list", "--status", "all"]));
        assert_eq!(notes["count"], 0, "changed {key}");
        for args in [
            &["personal", "show", id][..],
            &["personal", "done", id],
            &["team", "promote", id, "--dry-run"],
        ] {
            let out = local_cli(root).args(args).arg("--json").output().unwrap();
            assert!(!out.status.success(), "changed {key}: {args:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("personal item"));
        }
    }
    fs::write(&file, original.to_string()).unwrap();
    fs::write(root.join(".awr/team/dev.token"), "rotated_token\n").unwrap();
    let shown = run_json(local_cli(root).args(["personal", "show", id]));
    assert_eq!(shown["item"], added["item"]);
}

#[test]
fn a_binding_without_member_ids_uses_the_credential_location_for_local_notes() {
    let dir = TempDir::new();
    let root = dir.path();
    setup_fenced_team_project(root);
    let file = root.join(".awr/team-binding.json");
    let mut binding: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    binding["actor_id"] = Value::Null;
    binding["client_id"] = Value::Null;
    fs::write(&file, binding.to_string()).unwrap();
    let note = run_json(local_cli(root).args(["personal", "add", "--title", "Private draft"]));

    let other_file = root.join(".awr/other-binding.json");
    binding["credential_file"] = json!(".awr/team/other.token");
    fs::write(&other_file, binding.to_string()).unwrap();
    let listed = run_json(
        local_cli(root)
            .env("AWR_TEAM_BINDING_FILE", other_file)
            .args(["personal", "list"]),
    );
    assert_eq!(listed["count"], 0);
    fs::write(root.join(".awr/team/dev.token"), "replacement_token\n").unwrap();
    let restored = run_json(local_cli(root).args(["personal", "list"]));
    assert_eq!(restored["items"], json!([note["item"]]));
}

#[test]
fn team_notes_stay_out_of_the_legacy_personal_table() {
    let dir = TempDir::new();
    let root = dir.path();
    setup_fenced_team_project(root);
    let personal = || {
        let mut cmd = local_cli(root);
        cmd.env("AWR_MODE", "personal");
        cmd
    };
    let legacy = run_json(personal().args(["personal", "add", "--title", "Old personal note"]));
    let listed = run_json(local_cli(root).args(["personal", "list"]));
    assert_eq!(listed["count"], 0);
    run_json(local_cli(root).args(["personal", "add", "--title", "New Team note"]));
    let restored = run_json(personal().args(["personal", "list"]));
    assert_eq!(restored["items"], json!([legacy["item"]]));
    let db = Connection::open(root.join(".awr/local-companion.db")).unwrap();
    let count: i64 = db
        .query_row("SELECT count(*) FROM companion_notes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1, "older clients must not read new Team notes");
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
            assert_eq!(rendered["awr"]["next_query"]["op"], "work.snapshot");
            assert_eq!(rendered["awr"]["next_query"]["work_id"], "AWR-PPO-050");
            assert_eq!(rendered["awr"]["team_progress_refreshed"], false);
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
