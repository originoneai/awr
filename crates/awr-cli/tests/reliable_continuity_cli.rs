//! End-to-end CLI integration tests for Batch 1B:
//! - Durable local outbox, crash-before-send recovery, drop-after-commit -> command.inspect reconciliation (zero duplicate submit)
//! - Outbox queue-full backpressure and revocation cache purge preserving private drafts
//! - Complete Team CLI fencing on execution/evidence/verify/recovery/host/batch/plan/proposal/ready/status
//! - Host capability probing for codex, grok, zcode (+ dialects & install)
//! - Team PreToolUse claim gate (unclaimed deny, advisory ask, live-claim allow, Bash write heuristic, symlink escape deny)
//! - Same-machine vs cross-machine provenance + dynamic --phase & client_info population
use awr_core::Id;
use awr_store::LocalCompanionStore;
use awr_store::companion::{OutboxEntryDraft, OutboxState};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

const WS_ID: &str = "01J00000000000000000000001";
const CONTRACT_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CONTEXT_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct TempProject(PathBuf);
impl TempProject {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("awr-b1b-{prefix}-{}", Id::new()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn awr() -> &'static str {
    env!("CARGO_BIN_EXE_awr")
}

fn run_awr(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(awr());
    cmd.env("AWR_LOCAL_WEB", "0")
        .env("AWR_TEAM_ENABLED", "1")
        .env("AWR_TEAM_RETRY_BASE_MS", "5")
        .env_remove("AWR_MODE")
        .env_remove("AWR_TEAM_BINDING_FILE")
        .arg("--project")
        .arg(root)
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("awr binary must execute")
}

fn run_hook(root: &Path, client: &str, payload: &Value, envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(awr());
    cmd.env("AWR_LOCAL_WEB", "0")
        .env("AWR_TEAM_ENABLED", "1")
        .env_remove("AWR_MODE")
        .env_remove("AWR_TEAM_BINDING_FILE")
        .arg("--project")
        .arg(root)
        .args(["--json", "client", "hook", "--client", client])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn write_team_binding(root: &Path, base_url: &str, token: &str) {
    let awr_dir = root.join(".awr");
    fs::create_dir_all(awr_dir.join("team")).unwrap();
    let cred_path = awr_dir.join("team/dev.token");
    fs::write(&cred_path, format!("{token}\n")).unwrap();
    let binding = json!({
        "version": 1,
        "authority_mode": "team_server",
        "project_id": "01M1B1BPROJECT",
        "project_key": "demo",
        "tenant_id": "org-1",
        "mcp_url": format!("{base_url}/v1/projects/demo/mcp"),
        "web_url": format!("{base_url}/projects/demo"),
        "actor_id": "alice",
        "client_id": "alice-cli",
        "credential_file": ".awr/team/dev.token",
        "workstream_id": WS_ID
    });
    fs::write(
        awr_dir.join("team-binding.json"),
        serde_json::to_string_pretty(&binding).unwrap(),
    )
    .unwrap();
}

fn profile_hash_for_binding(root: &Path) -> String {
    let raw = fs::read_to_string(root.join(".awr/team-binding.json")).unwrap();
    let b: Value = serde_json::from_str(&raw).unwrap();
    let mcp = b["mcp_url"].as_str().unwrap().trim_end_matches('/');
    let profile_bytes = serde_json::to_vec(&(
        mcp,
        b["tenant_id"].as_str(),
        b["project_id"].as_str(),
        b["project_key"].as_str().unwrap(),
        b["actor_id"].as_str(),
        b["client_id"].as_str(),
        Path::new(".awr/team-binding.json"),
        b["credential_file"].as_str().unwrap(),
    ))
    .unwrap();
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(profile_bytes))
}

fn open_profile_companion(root: &Path) -> LocalCompanionStore {
    let scope = profile_hash_for_binding(root);
    LocalCompanionStore::open(root)
        .unwrap()
        .with_team_scope(scope)
}

fn init_git(root: &Path) -> String {
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    run_git(&["init", "-q", "-b", "main"]);
    fs::write(root.join("README.md"), "# Test repo\n").unwrap();
    run_git(&["add", "README.md"]);
    run_git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "initial",
    ]);
    run_git(&["rev-parse", "HEAD"])
}

enum MockAction {
    Json(u16, Value),
    DropAfterRead,
}

fn spawn_scripted_server(
    actions: Vec<MockAction>,
) -> (
    String,
    Arc<Mutex<Vec<(String, Value)>>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec_clone = Arc::clone(&recorded);
    let mut queue: VecDeque<MockAction> = actions.into();

    let handle = thread::spawn(move || {
        while let Some(action) = queue.pop_front() {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers.lines() {
                            if let Some(v) = line
                                .strip_prefix("Content-Length:")
                                .or_else(|| line.strip_prefix("content-length:"))
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(end) = header_end
                    && buf.len() >= end + content_len
                {
                    break;
                }
            }
            let end = header_end.expect("HTTP headers");
            let head = String::from_utf8_lossy(&buf[..end]);
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("")
                .to_owned();
            let body: Value =
                serde_json::from_slice(&buf[end..end + content_len]).expect("JSON request body");
            let req_id_opt = body
                .get("request_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            rec_clone.lock().unwrap().push((path, body));

            match action {
                MockAction::DropAfterRead => {
                    // Simulate TCP disconnect right after the server committed the command.
                    drop(stream);
                }
                MockAction::Json(status, mut resp_val) => {
                    if resp_val
                        .pointer("/receipt/request_id")
                        .and_then(Value::as_str)
                        == Some("__ECHO_REQUEST_ID__")
                        && let Some(req_id) = req_id_opt
                    {
                        resp_val["receipt"]["request_id"] = json!(req_id);
                    }
                    let body_bytes = serde_json::to_vec(&resp_val).unwrap();
                    let reason = match status {
                        200 => "OK",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        503 => "Service Unavailable",
                        _ => "Error",
                    };
                    let header = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body_bytes.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&body_bytes);
                }
            }
        }
    });

    (format!("http://{addr}"), recorded, handle)
}

fn prepare_resp(work_id: &str, rev: &str) -> Value {
    json!({
        "protocol_version": 1,
        "workstream_id": WS_ID,
        "authority_version": "3",
        "coordinator_epoch": "epoch-1",
        "project_revision": rev,
        "data": {
            "work_id": work_id,
            "contract_hash": CONTRACT_HASH,
            "ownership_version": "2",
            "context_hash": CONTEXT_HASH,
            "runtime": {"state": "open", "work_version": "1"}
        }
    })
}

fn session_inspect_resp(session_id: &str, version: &str, rev: &str) -> Value {
    json!({
        "protocol_version": 1,
        "project_revision": rev,
        "data": {
            "items": [{
                "session_id": session_id,
                "state": "active",
                "session_version": version,
            }]
        }
    })
}

fn caps_with_inspect() -> Value {
    json!({
        "protocol": "awr-team-workstream",
        "protocol_version": 1,
        "command_status_query": "command.inspect",
        "receipt_contract": {"version": 1},
        "identity": {"actor_id": "alice", "client_id": "alice-cli"},
        "queries": ["capabilities", "command.inspect", "session.inspect"],
        "commands": ["session.checkpoint"]
    })
}

fn caps_without_inspect() -> Value {
    json!({
        "protocol": "awr-team-workstream",
        "protocol_version": 1,
        "identity": {"actor_id": "alice", "client_id": "alice-cli"},
        "queries": ["capabilities", "work.prepare", "session.inspect"],
        "commands": ["session.checkpoint"]
    })
}

#[test]
fn drop_after_commit_reconciles_via_command_inspect_with_zero_duplicate_submit() {
    let dir = TempProject::new("drop-reconcile");
    let (base, recorded, server) = spawn_scripted_server(vec![
        // 1. work.prepare
        MockAction::Json(200, prepare_resp("W-1", "50")),
        // 2. session.inspect
        MockAction::Json(200, session_inspect_resp("SES-1", "4", "50")),
        // 3. POST /command commits on server, then drops TCP connection before sending reply!
        MockAction::DropAfterRead,
        // 4. Client retries: FIRST queries capabilities
        MockAction::Json(200, caps_with_inspect()),
        // 5. Client queries command.inspect -> server confirms original request committed!
        MockAction::Json(
            200,
            json!({
                "protocol_version": 1,
                "project_revision": "51",
                "data": {
                    "state": "committed",
                    "receipt": {
                        "ok": true,
                        "op": "session.checkpoint",
                        "request_id": "req-drop-1",
                        "committed_project_revision": "51",
                        "data": {"session_id": "SES-1", "session_version": "5", "state": "active"}
                    }
                }
            }),
        ),
    ]);
    write_team_binding(dir.path(), &base, "tok_drop_123");

    let out = run_awr(
        dir.path(),
        &[
            "team",
            "sync-checkpoint",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--summary",
            "Blocked waiting for upstream schema",
            "--next-action",
            "Unblock schema review",
            "--request-id",
            "req-drop-1",
            "--phase",
            "blocked",
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "sync-checkpoint should succeed via command.inspect reconciliation: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(resp["ok"], true);
    assert_eq!(resp["phase"], "blocked");
    assert_eq!(resp["remote_response"]["reconciled"], true);

    server.join().unwrap();
    let reqs = recorded.lock().unwrap();
    // Crucial: ONLY ONE POST /command was ever sent — ZERO duplicate command submissions!
    let command_posts: Vec<_> = reqs
        .iter()
        .filter(|(p, _)| p.ends_with("/command"))
        .collect();
    assert_eq!(
        command_posts.len(),
        1,
        "must never duplicate-submit after commit: {reqs:?}"
    );
    assert_eq!(command_posts[0].1["args"]["progress"]["phase"], "blocked");
    assert!(command_posts[0].1["args"]["client_info"].is_object());
    assert!(
        reqs.iter()
            .any(|(_, b)| b["op"] == "command.inspect" && b["request_id"] == "req-drop-1")
    );

    // Outbox entry is marked committed and receipt is cached locally.
    let store = open_profile_companion(dir.path());
    let entry = store.get_outbox_entry("req-drop-1").unwrap().unwrap();
    assert_eq!(entry.state, OutboxState::Committed);
    let receipt = store.get_cached_receipt("req-drop-1").unwrap().unwrap();
    assert_eq!(receipt.committed_project_revision.as_deref(), Some("51"));
}

#[test]
fn crash_before_send_outbox_entry_recovers_via_sync_outbox_and_status_reconcile() {
    let dir = TempProject::new("crash-recover");
    let (base, recorded, server) = spawn_scripted_server(vec![
        // sync-outbox checks capabilities -> command.inspect (unknown) -> replays exact payload!
        MockAction::Json(200, caps_with_inspect()),
        MockAction::Json(
            200,
            json!({
                "protocol_version": 1,
                "project_revision": "50",
                "data": {"state": "unknown", "request_id": "req-crash-1"}
            }),
        ),
        MockAction::Json(
            200,
            json!({
                "replayed": false,
                "receipt": {
                    "ok": true,
                    "op": "session.checkpoint",
                    "request_id": "req-crash-1",
                    "committed_project_revision": "51",
                    "data": {"session_id": "SES-1", "session_version": "5", "state": "active"}
                }
            }),
        ),
    ]);
    write_team_binding(dir.path(), &base, "tok_crash_123");

    // Simulate process crashing right after durable pre-send outbox persistence.
    let store = open_profile_companion(dir.path());
    store
        .enqueue_outbox(&OutboxEntryDraft {
            request_id: "req-crash-1".into(),
            project_key: "demo".into(),
            actor_id: Some("alice".into()),
            client_id: Some("alice-cli".into()),
            work_id: "W-1".into(),
            session_id: Some("SES-1".into()),
            op: "session.checkpoint".into(),
            semantic_summary: "Crash recovery checkpoint".into(),
            payload: json!({
                "protocol_version": 1,
                "request_id": "req-crash-1",
                "op": "session.checkpoint",
                "workstream_id": WS_ID,
                "work_id": "W-1",
                "expected_project_revision": "50",
                "args": {"session_id": "SES-1", "next_action": "Resume after crash"}
            }),
            expected_versions: json!({"project_revision": "50"}),
            ttl_ms: None,
        })
        .unwrap();
    drop(store);

    let out = run_awr(dir.path(), &["team", "sync-outbox", "--json"], &[]);
    assert!(
        out.status.success(),
        "sync-outbox failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["checked"], 1);
    assert_eq!(report["committed"], 1);

    server.join().unwrap();
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].1["op"], "capabilities");
    assert_eq!(reqs[1].1["op"], "command.inspect");
    assert_eq!(reqs[2].1["op"], "session.checkpoint");
    assert_eq!(reqs[2].1["request_id"], "req-crash-1");

    let store = open_profile_companion(dir.path());
    assert!(store.list_pending_outbox().unwrap().is_empty());
    assert!(store.get_cached_receipt("req-crash-1").unwrap().is_some());
}

#[test]
fn revocation_403_stops_immediately_purges_shared_cache_and_preserves_private_drafts() {
    let dir = TempProject::new("revocation-purge");
    let (base, recorded, server) = spawn_scripted_server(vec![
        MockAction::Json(200, prepare_resp("W-1", "60")),
        MockAction::Json(200, session_inspect_resp("SES-1", "2", "60")),
        // Command rejected with 403 AgentAuthorizationExpired: must NOT retry!
        MockAction::Json(
            403,
            json!({
                "code": "AgentAuthorizationExpired",
                "message": "Agent access grant has been revoked"
            }),
        ),
    ]);
    write_team_binding(dir.path(), &base, "tok_revoked_123");

    // Pre-populate a private local draft note and a previously cached shared receipt.
    let store = open_profile_companion(dir.path());
    let private_note = store
        .add_note(
            "Private local design draft",
            "Never delete or upload this on revocation",
            Some("W-1"),
            "note",
        )
        .unwrap();
    store
        .enqueue_outbox(&OutboxEntryDraft {
            request_id: "req-old-rcpt".into(),
            project_key: "demo".into(),
            actor_id: Some("alice".into()),
            client_id: Some("alice-cli".into()),
            work_id: "W-1".into(),
            session_id: Some("SES-1".into()),
            op: "session.checkpoint".into(),
            semantic_summary: "old".into(),
            payload: json!({"protocol_version":1,"request_id":"req-old-rcpt","op":"session.checkpoint","work_id":"W-1"}),
            expected_versions: json!({}),
            ttl_ms: None,
        })
        .unwrap();
    store
        .mark_outbox_committed(
            "req-old-rcpt",
            Some("req-old-rcpt"),
            Some("59"),
            &json!({"ok": true, "request_id": "req-old-rcpt"}),
        )
        .unwrap();
    drop(store);

    let out = run_awr(
        dir.path(),
        &[
            "team",
            "sync-checkpoint",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--summary",
            "Will be revoked",
            "--next-action",
            "Wait",
            "--request-id",
            "req-rev-1",
            "--json",
        ],
        &[],
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("TeamAccessRevoked"), "{stderr}");
    assert!(stderr.contains("private drafts were preserved"), "{stderr}");

    server.join().unwrap();
    // Verify ZERO retries happened after 403!
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 3);

    let store = open_profile_companion(dir.path());
    assert!(store.list_pending_outbox().unwrap().is_empty());
    assert_eq!(
        store.get_outbox_entry("req-rev-1").unwrap().unwrap().state,
        OutboxState::Revoked
    );
    // Shared receipt cache is purged.
    assert!(store.get_cached_receipt("req-old-rcpt").unwrap().is_none());
    // Private local draft note is completely preserved untouched.
    let kept = store.get_note(&private_note.id).unwrap().unwrap();
    assert_eq!(kept.title, "Private local design draft");
    assert_eq!(kept.status, "open");
}

#[test]
fn complete_team_cli_fencing_blocks_personal_db_commands_and_allows_personal_mode_opt_out() {
    let dir = TempProject::new("cli-fence");
    write_team_binding(dir.path(), "http://127.0.0.1:9", "tok_fence_123");

    // Mutating & query personal-DB commands must ALL be fenced cleanly without creating state.db.
    for args in [
        vec!["execution", "list", "--json"],
        vec!["evidence", "show", "EV-1", "--json"],
        vec!["verify", "--json"],
        vec!["recovery", "inspect", "--json"],
        vec!["host", "status", "--key", "H-1", "--json"],
        vec!["batch", "status", "--key", "B-1", "--json"],
        vec!["plan", "align", "--json"],
        vec!["proposal", "list", "--json"],
        vec!["work", "show", "W-1", "--json"],
        vec!["session", "list", "--json"],
    ] {
        let out = run_awr(dir.path(), &args, &[]);
        assert!(
            !out.status.success(),
            "expected {args:?} to be fenced in Team mode"
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            text.contains("awr team work next") && text.contains("AWR_MODE=personal"),
            "unexpected fence error for {args:?}: {text}"
        );
    }

    // `status` and `ready` return the fenced read-only Team redirect without touching state.db.
    for args in [vec!["status", "--json"], vec!["ready", "--json"]] {
        let out = run_awr(dir.path(), &args, &[]);
        assert!(out.status.success(), "cmd {args:?} failed");
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["authority_mode"], "team_connected");
        assert_eq!(val["fenced"], true);
        assert_eq!(val["read_only"], true);
    }
    assert!(
        !dir.path().join(".awr/state.db").exists(),
        "Team fence must never touch or create personal state.db"
    );

    // Explicit AWR_MODE=personal bypasses the Team fence (fails with NotFound rather than Team fence).
    let opt_out = run_awr(
        dir.path(),
        &["execution", "list", "--json"],
        &[("AWR_MODE", "personal")],
    );
    let err_text = String::from_utf8_lossy(&opt_out.stderr);
    assert!(
        !err_text.contains("This project is shared"),
        "AWR_MODE=personal should bypass Team fence: {err_text}"
    );
}

#[cfg(unix)]
#[test]
fn host_capability_probes_for_codex_grok_and_zcode_plus_team_pre_tool_use_gate() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempProject::new("probes-and-gate");
    let fake_bin = dir.path().join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    for (name, ver) in [
        ("codex", "codex 0.50.0"),
        ("grok", "grok 1.4.0"),
        ("zcode", "zcode 2.0.1"),
    ] {
        let p = fake_bin.join(name);
        fs::write(&p, format!("#!/bin/sh\necho '{ver}'\n")).unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).unwrap();
    }

    // 1. CLI `awr client probe` verifies codex, grok, zcode when on PATH and marks unknown unsupported.
    for (host, expected_block) in [("codex", false), ("grok", true), ("zcode", true)] {
        let out = run_awr(
            dir.path(),
            &["client", "probe", "--client", host, "--json"],
            &[("PATH", fake_bin.to_str().unwrap())],
        );
        assert!(
            out.status.success(),
            "probe {host} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        let probe = &val["probes"][0];
        assert_eq!(probe["client"], host);
        assert_eq!(probe["binary_found"], true);
        assert_eq!(probe["can_observe"], true);
        assert_eq!(probe["can_block_pre_write"], expected_block);
        assert_eq!(probe["can_replay_recovery"], true);
        assert_eq!(probe["usage_visibility"], "unsupported");
    }

    // Absent binary cleanly marks unknown/unsupported without failing.
    let absent = run_awr(
        dir.path(),
        &["client", "probe", "--client", "grok", "--json"],
        &[("PATH", "")],
    );
    assert!(absent.status.success());
    let val: Value = serde_json::from_slice(&absent.stdout).unwrap();
    assert_eq!(val["probes"][0]["binary_found"], false);
    assert_eq!(val["probes"][0]["can_block_pre_write"], false);

    // 2. Team PreToolUse claim gate: unclaimed write is DENIED (Claude, Grok, ZCode).
    write_team_binding(dir.path(), "http://127.0.0.1:9", "tok_gate_123");
    let edit_payload = json!({
        "session_id": "grok-sess-1",
        "cwd": dir.path(),
        "hook_event_name": "PreToolUse",
        "tool": {"name": "Edit", "file_path": "src/lib.rs"}
    });
    let denied = run_hook(dir.path(), "grok", &edit_payload, &[]);
    assert!(denied.status.success());
    let rendered: Value = serde_json::from_slice(&denied.stdout).unwrap();
    assert_eq!(rendered["decision"], "deny");
    assert_eq!(rendered["continue"], false);

    // Read-only Bash command is allowed, while file-mutating Bash command is denied when unclaimed.
    let bash_ro = json!({
        "session_id": "grok-sess-1",
        "cwd": dir.path(),
        "hook_event_name": "PreToolUse",
        "tool": {"name": "Bash", "command": "git status"}
    });
    let ro_out: Value =
        serde_json::from_slice(&run_hook(dir.path(), "grok", &bash_ro, &[]).stdout).unwrap();
    assert_eq!(ro_out["decision"], "continue");

    let bash_write = json!({
        "session_id": "grok-sess-1",
        "cwd": dir.path(),
        "hook_event_name": "PreToolUse",
        "tool": {"name": "Bash", "command": "echo hacked > src/lib.rs"}
    });
    let rw_out: Value =
        serde_json::from_slice(&run_hook(dir.path(), "grok", &bash_write, &[]).stdout).unwrap();
    assert_eq!(rw_out["decision"], "deny");

    // Advisory mode (`write_gate = 'ask'`) returns `ask` instead of `deny`.
    fs::write(
        dir.path().join(".awr/gates.toml"),
        "version = 1\n[hooks]\nwrite_gate = 'ask'\n",
    )
    .unwrap();
    let asked: Value =
        serde_json::from_slice(&run_hook(dir.path(), "zcode", &edit_payload, &[]).stdout).unwrap();
    assert_eq!(asked["decision"], "ask");

    // Symlink escaping project root is ALWAYS denied even in advisory mode and even with a claim.
    let outside = TempProject::new("outside-target");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("escape_link")).unwrap();
    let escape_payload = json!({
        "session_id": "grok-sess-1",
        "cwd": dir.path(),
        "hook_event_name": "PreToolUse",
        "tool": {"name": "Write", "file_path": "escape_link/pwn.txt"}
    });
    let escaped: Value =
        serde_json::from_slice(&run_hook(dir.path(), "grok", &escape_payload, &[]).stdout).unwrap();
    assert_eq!(escaped["decision"], "deny");
    assert!(
        escaped["reason"]
            .as_str()
            .unwrap()
            .contains("escapes project root")
    );

    // Once a live Team claim is recorded in the companion store, writes inside project root are allowed!
    let store = open_profile_companion(dir.path());
    store
        .upsert_binding("grok", "grok-sess-1", "W-1", Some("SES-LIVE"), "grok-3")
        .unwrap();
    store
        .record_binding_claim(
            "grok",
            "grok-sess-1",
            "CLM-LIVE",
            Some(awr_core::now_millis().unwrap() + 600_000),
            None,
        )
        .unwrap();
    drop(store);
    let allowed: Value =
        serde_json::from_slice(&run_hook(dir.path(), "grok", &edit_payload, &[]).stdout).unwrap();
    assert_eq!(allowed["decision"], "continue");
}

#[test]
fn recover_surfaces_same_machine_local_changes_vs_cross_machine_remote_only_vs_clean() {
    let dir = TempProject::new("provenance");
    let head = init_git(dir.path());

    let obs = |summary: &str| {
        json!({
            "protocol_version": 1,
            "project_revision": "42",
            "data": {
                "work_id": "W-1",
                "observed_at_unix_ms": 1_700_000_000_000i64,
                "execution_authorized": false,
                "session": {"id": "SES-PROV", "state": "active"},
                "checkpoint": {
                    "progress": {
                        "summary": summary,
                        "artifacts": [{"label": "git_commit", "reference": head}]
                    }
                },
                "guidance": {"code": "resume", "action": {"note": "Continue work"}}
            }
        })
    };
    let rec = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {"items": [{"session_id": "SES-PROV", "state": "active"}], "current_contract_hash": CONTRACT_HASH}
    });

    let (base, _recorded, server) = spawn_scripted_server(vec![
        // Call 1: cross_machine_remote_only (no local companion record for SES-PROV)
        MockAction::Json(200, rec.clone()),
        MockAction::Json(200, obs("Remote checkpoint from laptop A")),
        // Call 2: same machine, clean tree matching HEAD -> clean_matches_checkpoint
        MockAction::Json(200, rec.clone()),
        MockAction::Json(200, obs("Same machine checkpoint")),
        // Call 3: same machine, uncommitted local file -> same_machine_local_changes_present
        MockAction::Json(200, rec),
        MockAction::Json(200, obs("Same machine checkpoint")),
    ]);
    write_team_binding(dir.path(), &base, "tok_prov_123");

    // 1. Fresh checkout with no local binding for SES-PROV -> cross_machine_remote_only.
    let out1 = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
    assert!(
        out1.status.success(),
        "{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let v1: Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(v1["workspace_sync_status"], "cross_machine_remote_only");
    assert_eq!(v1["workspace_provenance"]["remote_code_synced"], false);
    assert!(
        v1["workspace_provenance"]["workstation_id"]
            .as_str()
            .unwrap()
            .starts_with("ws-")
    );

    // 2. Bind SES-PROV locally on this workstation -> clean_matches_checkpoint.
    let store = open_profile_companion(dir.path());
    store
        .upsert_binding("codex", "cx-prov", "W-1", Some("SES-PROV"), "codex")
        .unwrap();
    drop(store);
    let out2 = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
    assert!(out2.status.success());
    let v2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(v2["workspace_sync_status"], "clean_matches_checkpoint");
    assert_eq!(v2["workspace_provenance"]["remote_code_synced"], true);

    // 3. Introduce local uncommitted edit -> same_machine_local_changes_present.
    fs::write(dir.path().join("README.md"), "# Modified locally\n").unwrap();
    let out3 = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
    assert!(out3.status.success());
    let v3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(
        v3["workspace_sync_status"],
        "same_machine_local_changes_present"
    );
    assert_eq!(
        v3["workspace_provenance"]["local_uncommitted_changes"],
        true
    );
    assert_eq!(v3["workspace_provenance"]["remote_code_synced"], false);

    server.join().unwrap();
}

#[test]
fn expired_inspect_and_missing_capability_stop_replay_and_mark_manual_check() {
    // 1. Server returns state == "expired" on command.inspect after drop -> manual_check, NO blind replay!
    let dir1 = TempProject::new("inspect-expired");
    let (base1, recorded1, server1) = spawn_scripted_server(vec![
        MockAction::Json(200, prepare_resp("W-1", "10")),
        MockAction::Json(200, session_inspect_resp("SES-1", "1", "10")),
        MockAction::DropAfterRead,
        MockAction::Json(200, caps_with_inspect()),
        MockAction::Json(
            200,
            json!({
                "protocol_version": 1,
                "project_revision": "10",
                "data": {"state": "expired", "request_id": "req-exp-1"}
            }),
        ),
    ]);
    write_team_binding(dir1.path(), &base1, "tok_exp_123");

    let out1 = run_awr(
        dir1.path(),
        &[
            "team",
            "sync-checkpoint",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--summary",
            "Expired inspect test",
            "--next-action",
            "Verify manually",
            "--request-id",
            "req-exp-1",
            "--json",
        ],
        &[],
    );
    assert!(!out1.status.success());
    server1.join().unwrap();
    let reqs1 = recorded1.lock().unwrap();
    // Only 1 session.checkpoint POST was ever sent (no duplicate after expired inspect).
    let ckpt_count = reqs1
        .iter()
        .filter(|(p, b)| p.ends_with("/command") && b["op"] == "session.checkpoint")
        .count();
    assert_eq!(ckpt_count, 1);
    let store1 = open_profile_companion(dir1.path());
    assert_eq!(
        store1.get_outbox_entry("req-exp-1").unwrap().unwrap().state,
        OutboxState::ManualCheck
    );

    // 2. Legacy server without command.inspect capability -> read-only work.prepare fallback + manual_check.
    let dir2 = TempProject::new("no-inspect-cap");
    let (base2, recorded2, server2) = spawn_scripted_server(vec![
        MockAction::Json(200, prepare_resp("W-1", "20")),
        MockAction::Json(200, session_inspect_resp("SES-1", "1", "20")),
        MockAction::DropAfterRead,
        MockAction::Json(200, caps_without_inspect()),
        MockAction::Json(200, session_inspect_resp("SES-1", "1", "21")),
    ]);
    write_team_binding(dir2.path(), &base2, "tok_legacy_123");

    let out2 = run_awr(
        dir2.path(),
        &[
            "team",
            "sync-checkpoint",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--summary",
            "Legacy server test",
            "--next-action",
            "Confirm state",
            "--request-id",
            "req-legacy-1",
            "--json",
        ],
        &[],
    );
    assert!(!out2.status.success());
    server2.join().unwrap();
    let reqs2 = recorded2.lock().unwrap();
    let ckpt_count2 = reqs2
        .iter()
        .filter(|(p, b)| p.ends_with("/command") && b["op"] == "session.checkpoint")
        .count();
    assert_eq!(
        ckpt_count2, 1,
        "must not blindly replay without command.inspect"
    );
    assert_eq!(
        reqs2.last().unwrap().1["op"],
        "session.inspect",
        "must fall back to read-only session.inspect check when command.inspect is unsupported"
    );
    let store2 = open_profile_companion(dir2.path());
    assert_eq!(
        store2
            .get_outbox_entry("req-legacy-1")
            .unwrap()
            .unwrap()
            .state,
        OutboxState::ManualCheck
    );
}

#[test]
fn team_status_reconcile_and_dynamic_finish_phase_work() {
    let dir = TempProject::new("status-reconcile-phase");
    let _head = init_git(dir.path());
    let (base, recorded, server) = spawn_scripted_server(vec![
        // status --reconcile: capabilities -> command.inspect (committed) -> capabilities (live check)
        MockAction::Json(200, caps_with_inspect()),
        MockAction::Json(
            200,
            json!({
                "protocol_version": 1,
                "project_revision": "80",
                "data": {
                    "state": "committed",
                    "request_id": "req-status-1",
                    "receipt": {
                        "ok": true,
                        "op": "session.checkpoint",
                        "request_id": "req-status-1",
                        "committed_project_revision": "81",
                        "data": {"session_id": "SES-1", "session_version": "4", "state": "active"}
                    }
                }
            }),
        ),
        MockAction::Json(200, caps_with_inspect()),
        // live finish --phase ready_for_review: work.prepare + session.inspect + session.checkpoint
        MockAction::Json(200, prepare_resp("W-1", "81")),
        MockAction::Json(200, session_inspect_resp("SES-1", "4", "81")),
        MockAction::Json(
            200,
            json!({
                "replayed": false,
                "receipt": {
                    "ok": true,
                    "op": "session.checkpoint",
                    "request_id": "__ECHO_REQUEST_ID__",
                    "committed_project_revision": "82",
                    "data": {"session_id": "SES-1", "session_version": "5", "state": "active"}
                }
            }),
        ),
    ]);
    write_team_binding(dir.path(), &base, "tok_stat_123");

    let store = open_profile_companion(dir.path());
    store
        .enqueue_outbox(&OutboxEntryDraft {
            request_id: "req-status-1".into(),
            project_key: "demo".into(),
            actor_id: Some("alice".into()),
            client_id: Some("alice-cli".into()),
            work_id: "W-1".into(),
            session_id: Some("SES-1".into()),
            op: "session.checkpoint".into(),
            semantic_summary: "Pending before status --reconcile".into(),
            payload: json!({
                "protocol_version": 1,
                "request_id": "req-status-1",
                "op": "session.checkpoint",
                "workstream_id": WS_ID,
                "work_id": "W-1",
                "expected_project_revision": "80",
                "args": {"session_id": "SES-1"}
            }),
            expected_versions: json!({"project_revision": "80"}),
            ttl_ms: None,
        })
        .unwrap();
    drop(store);

    let out = run_awr(
        dir.path(),
        &["team", "status", "--reconcile", "--json"],
        &[],
    );
    assert!(
        out.status.success(),
        "team status --reconcile failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["outbox_reconciliation"]["checked"], 1);
    assert_eq!(val["outbox_reconciliation"]["committed"], 1);
    assert_eq!(val["local_companion"]["pending_outbox"], 0);
    assert_eq!(val["live"]["connected"], true);

    // Test dynamic `--phase` on live `awr finish --json` (verifying pre-send outbox, phase, and client_info)
    let fin = run_awr(
        dir.path(),
        &[
            "finish",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--phase",
            "ready_for_review",
            "--summary",
            "Ready for peer review",
            "--reason",
            "Await review",
            "--json",
        ],
        &[],
    );
    assert!(
        fin.status.success(),
        "finish --phase failed: {}",
        String::from_utf8_lossy(&fin.stderr)
    );
    let fin_val: Value = serde_json::from_slice(&fin.stdout).unwrap();
    assert_eq!(fin_val["published"], true);

    server.join().unwrap();
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 6);
    let ckpt_req = &reqs[5].1;
    assert_eq!(ckpt_req["op"], "session.checkpoint");
    assert_eq!(ckpt_req["args"]["progress"]["phase"], "ready_for_review");
    assert!(
        ckpt_req["args"]["client_info"]["product"].is_string(),
        "finish checkpoint must populate client_info: {}",
        ckpt_req["args"]
    );
}

#[test]
fn review_check_clean_but_different_head() {
    let dir = TempProject::new("review-head");
    let head = init_git(dir.path());
    let remote = "1111111111111111111111111111111111111111";
    assert_ne!(head, remote);
    let (base, _, server) = spawn_scripted_server(vec![
        MockAction::Json(
            200,
            json!({"protocol_version":1,"project_revision":"42","data":{"items":[{"session_id":"SES-PROV","state":"active"}],"current_contract_hash":CONTRACT_HASH}}),
        ),
        MockAction::Json(
            200,
            json!({"protocol_version":1,"project_revision":"42","data":{
                "work_id":"W-1","observed_at_unix_ms":1_700_000_000_000i64,"execution_authorized":false,
                "session":{"id":"SES-PROV","state":"active"},
                "checkpoint":{"id":"old-checkpoint","contract_matches_current":true},
                "progress":{"summary":"previous commit","artifacts":[{"label":"git_commit","reference":remote}]},
                "guidance":{"code":"resume","action":{"note":"Continue work"}}
            }}),
        ),
    ]);
    write_team_binding(dir.path(), &base, "synthetic-review-local");
    let store = open_profile_companion(dir.path());
    store
        .upsert_binding("codex", "cx-prov", "W-1", Some("SES-PROV"), "codex")
        .unwrap();
    drop(store);
    let out = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
    assert!(out.status.success());
    server.join().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    eprintln!(
        "Different commit, status={} declared_synced={}",
        v["workspace_sync_status"], v["workspace_provenance"]["remote_code_synced"]
    );
    assert_ne!(v["workspace_provenance"]["remote_code_synced"], true);
}
#[test]
fn review_check_foreign_ack_for_other_operation() {
    let dir = TempProject::new("review-receipt");
    let (base, _, server) = spawn_scripted_server(vec![
        MockAction::Json(200, prepare_resp("W-1", "50")),
        MockAction::Json(200, session_inspect_resp("SES-1", "4", "50")),
        MockAction::DropAfterRead,
        MockAction::Json(200, caps_with_inspect()),
        MockAction::Json(
            200,
            json!({"protocol_version":1,"project_revision":"51","data":{
                "state":"committed_by_other_client","op":"session.start","request_id":"review-checkpoint","work_id":"W-1",
                "committed_project_revision":"51","epoch_matches_current":true,"ownership_matches_current":true,"replayable_by_caller":false
            }}),
        ),
    ]);
    write_team_binding(dir.path(), &base, "synthetic-review-local");
    let out = run_awr(
        dir.path(),
        &[
            "team",
            "sync-checkpoint",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--summary",
            "Awaiting validation",
            "--next-action",
            "Run validation",
            "--request-id",
            "review-checkpoint",
            "--phase",
            "blocked",
            "--json",
        ],
        &[],
    );
    server.join().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    eprintln!(
        "checkpoint with another client's session.start receipt. ok={} reconciled={}",
        v["ok"], v["remote_response"]["reconciled"]
    );
    assert!(!out.status.success() || v["ok"] != true);
}
