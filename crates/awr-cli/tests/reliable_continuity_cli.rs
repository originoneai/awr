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
                    if resp_val["data"]["receipt"]["request_hash"] == "__PG_RECEIPT__" {
                        let calls = rec_clone.lock().unwrap();
                        let cmd = &calls
                            .iter()
                            .find(|(path, _)| path.ends_with("/command"))
                            .unwrap()
                            .1;
                        let h=awr_team::request_hash(&json!({
                            "protocol":"awr-team-workstream-command-v1","tenant":"org-1","project":"01M1B1BPROJECT",
                            "actor":"alice","client":"alice-cli","command":cmd
                        })).unwrap();
                        resp_val["data"]["receipt"]["request_hash"] = json!(h);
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
        "identity": {
            "actor_id": "alice",
            "client_id": "alice-cli",
            "tenant_id": "org-1",
            "project_id": "01M1B1BPROJECT"
        },
        "queries": ["capabilities", "command.inspect", "session.inspect"],
        "commands": ["session.checkpoint"]
    })
}

fn caps_without_inspect() -> Value {
    json!({
        "protocol": "awr-team-workstream",
        "protocol_version": 1,
        "identity": {
            "actor_id": "alice",
            "client_id": "alice-cli",
            "tenant_id": "org-1",
            "project_id": "01M1B1BPROJECT"
        },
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
                    "epoch_matches_current": true,
                    "ownership_matches_current": true,
                    "replayable_by_caller": true,
                    "receipt": {
                        "ok": true,
                        "op": "session.checkpoint",
                        "request_id": "req-drop-1",
                        "work_id": "W-1",
                        "workstream_id": WS_ID,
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
                    "id": "ckpt-prov-1",
                    "contract_matches_current": true
                },
                "progress": {
                    "summary": summary,
                    "contract_matches_current": true,
                    "origin": {"session_id": "SES-PROV"},
                    "artifacts": [{"label": "git_commit", "reference": head}]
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
                    "epoch_matches_current": true,
                    "ownership_matches_current": true,
                    "replayable_by_caller": true,
                    "receipt": {
                        "ok": true,
                        "op": "session.checkpoint",
                        "request_id": "req-status-1",
                        "work_id": "W-1",
                        "workstream_id": WS_ID,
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

#[test]
fn workspace_sync_matrix_covers_all_five_cases_and_contract_binding() {
    let dir = TempProject::new("sync-matrix-5");
    let head = init_git(dir.path());
    let short_head = &head[..10];
    let diverged = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    assert_ne!(head, diverged);

    let rec = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {"items": [{"session_id": "SES-M5", "state": "active"}], "current_contract_hash": CONTRACT_HASH}
    });
    let obs_with = |checkpoint: Value, progress: Value| {
        json!({
            "protocol_version": 1,
            "project_revision": "42",
            "data": {
                "work_id": "W-1",
                "observed_at_unix_ms": 1_700_000_000_000i64,
                "execution_authorized": false,
                "session": {"id": "SES-M5", "state": "active"},
                "checkpoint": checkpoint,
                "progress": progress,
                "guidance": {"code": "resume", "action": {"note": "Continue work"}}
            }
        })
    };

    let (base, _recorded, server) = spawn_scripted_server(vec![
        // Case 4: Cross-machine / unbound local provenance -> cross_machine_remote_only
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c1", "contract_matches_current": true}),
                json!({"summary": "remote", "artifacts": [{"label": "git_commit", "reference": head}]}),
            ),
        ),
        // Case 1: Same machine, clean, abbreviated matching commit -> clean_matches_checkpoint
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c2", "contract_matches_current": true}),
                json!({"summary": "match", "origin": {"session_id": "SES-M5"}, "artifacts": [{"label": "commit_sha", "reference": short_head.to_ascii_uppercase()}]}),
            ),
        ),
        // Case 2: Same machine, clean, diverged commit -> clean_diverged_from_checkpoint
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c3", "contract_matches_current": true}),
                json!({"summary": "diverged", "artifacts": [{"label": "git_commit", "reference": diverged}]}),
            ),
        ),
        // Case 3a: Same machine, clean, missing remote commit -> clean_remote_commit_unknown
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c4", "contract_matches_current": true}),
                json!({"summary": "no commit artifact attached", "artifacts": []}),
            ),
        ),
        // Case 3b: Same machine, clean, stale contract (`contract_matches_current: false`) -> clean_remote_commit_unknown
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c5", "contract_matches_current": false}),
                json!({"summary": "old contract", "contract_matches_current": false, "artifacts": [{"label": "git_commit", "reference": head}]}),
            ),
        ),
        // Case 5: Same machine, dirty local working tree -> same_machine_local_changes_present
        MockAction::Json(200, rec),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c6", "contract_matches_current": true}),
                json!({"summary": "match", "artifacts": [{"label": "git_commit", "reference": head}]}),
            ),
        ),
    ]);
    write_team_binding(dir.path(), &base, "tok_m5_123");

    // Case 4: cross-machine before binding
    let v4: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(v4["workspace_sync_status"], "cross_machine_remote_only");
    assert_eq!(v4["workspace_provenance"]["remote_code_synced"], false);

    // Bind session locally on this workstation.
    let store = open_profile_companion(dir.path());
    store
        .upsert_binding("codex", "cx-m5", "W-1", Some("SES-M5"), "codex")
        .unwrap();
    drop(store);

    // Case 1: same machine, clean, matching commit (case-insensitive abbreviated >=7 hex)
    let v1: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(v1["workspace_sync_status"], "clean_matches_checkpoint");
    assert_eq!(v1["workspace_provenance"]["remote_code_synced"], true);
    assert_eq!(v1["workspace_provenance"]["head_matches_checkpoint"], true);
    assert_eq!(
        v1["workspace_provenance"]["remote_commit_source"],
        "progress.artifacts"
    );

    // Case 2: same machine, clean, diverged commit
    let v2: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(
        v2["workspace_sync_status"],
        "clean_diverged_from_checkpoint"
    );
    assert_eq!(v2["workspace_provenance"]["remote_code_synced"], false);
    assert_eq!(v2["workspace_provenance"]["head_matches_checkpoint"], false);
    assert_eq!(v2["workspace_provenance"]["local_head_sha"], head);
    assert_eq!(v2["workspace_provenance"]["remote_commit_sha"], diverged);
    assert!(
        v2["workspace_provenance"]["note"]
            .as_str()
            .unwrap()
            .contains(&head)
    );
    assert!(
        v2["workspace_provenance"]["note"]
            .as_str()
            .unwrap()
            .contains(diverged)
    );

    // Case 3a: same machine, clean, missing remote commit SHA -> NEVER claims synced
    let v3a: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(v3a["workspace_sync_status"], "clean_remote_commit_unknown");
    assert_eq!(v3a["workspace_provenance"]["remote_code_synced"], false);
    assert!(v3a["workspace_provenance"]["remote_commit_sha"].is_null());

    // Case 3b: same machine, clean, stale contract commit ignored -> NEVER claims synced
    let v3b: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(v3b["workspace_sync_status"], "clean_remote_commit_unknown");
    assert_eq!(v3b["workspace_provenance"]["remote_code_synced"], false);
    assert!(v3b["workspace_provenance"]["remote_commit_sha"].is_null());

    // Case 5: dirty local working tree
    fs::write(dir.path().join("README.md"), "# dirty local change\n").unwrap();
    let v5: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(
        v5["workspace_sync_status"],
        "same_machine_local_changes_present"
    );
    assert_eq!(v5["workspace_provenance"]["remote_code_synced"], false);
    assert_eq!(
        v5["workspace_provenance"]["local_uncommitted_changes"],
        true
    );

    server.join().unwrap();
}

#[test]
fn command_inspect_rejects_mismatched_op_work_id_hash_and_other_client_preserving_draft() {
    struct Case {
        name: &'static str,
        req_id: &'static str,
        inspect_data: Value,
        expected_code: &'static str,
    }
    let cases = [
        Case {
            name: "mismatched-op",
            req_id: "req-bad-op",
            inspect_data: json!({
                "state": "committed",
                "epoch_matches_current": true,
                "ownership_matches_current": true,
                "replayable_by_caller": true,
                "receipt": {
                    "ok": true,
                    "op": "session.start",
                    "request_id": "req-bad-op",
                    "work_id": "W-1",
                    "workstream_id": WS_ID,
                    "committed_project_revision": "51"
                }
            }),
            expected_code: "TeamReceiptVerificationFailed",
        },
        Case {
            name: "mismatched-work-id",
            req_id: "req-bad-work",
            inspect_data: json!({
                "state": "committed",
                "epoch_matches_current": true,
                "ownership_matches_current": true,
                "replayable_by_caller": true,
                "receipt": {
                    "ok": true,
                    "op": "session.checkpoint",
                    "request_id": "req-bad-work",
                    "work_id": "W-OTHER",
                    "workstream_id": WS_ID,
                    "committed_project_revision": "51"
                }
            }),
            expected_code: "TeamReceiptVerificationFailed",
        },
        Case {
            name: "mismatched-request-hash",
            req_id: "req-bad-hash",
            inspect_data: json!({
                "state": "committed",
                "epoch_matches_current": true,
                "ownership_matches_current": true,
                "replayable_by_caller": true,
                "receipt": {
                    "ok": true,
                    "op": "session.checkpoint",
                    "request_id": "req-bad-hash",
                    "work_id": "W-1",
                    "workstream_id": WS_ID,
                    "request_hash": "0000000000000000000000000000000000000000000000000000000000000000",
                    "committed_project_revision": "51"
                }
            }),
            expected_code: "TeamReceiptVerificationFailed",
        },
        Case {
            name: "other-client-no-proof",
            req_id: "req-other-client",
            inspect_data: json!({
                "state": "committed_by_other_client",
                "op": "session.checkpoint",
                "request_id": "req-other-client",
                "work_id": "W-1",
                "committed_project_revision": "51",
                "epoch_matches_current": true,
                "ownership_matches_current": true,
                "replayable_by_caller": false
            }),
            expected_code: "TeamReceiptCommittedByOtherClient",
        },
    ];

    for case in cases {
        let dir = TempProject::new(case.name);
        let (base, recorded, server) = spawn_scripted_server(vec![
            MockAction::Json(200, prepare_resp("W-1", "50")),
            MockAction::Json(200, session_inspect_resp("SES-1", "4", "50")),
            MockAction::DropAfterRead,
            MockAction::Json(200, caps_with_inspect()),
            MockAction::Json(
                200,
                json!({
                    "protocol_version": 1,
                    "project_revision": "51",
                    "data": case.inspect_data
                }),
            ),
        ]);
        write_team_binding(dir.path(), &base, "tok_verify_123");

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
                "Preserved local draft summary",
                "--next-action",
                "Verify before replaying",
                "--request-id",
                case.req_id,
                "--phase",
                "blocked",
                "--json",
            ],
            &[],
        );
        server.join().unwrap();
        assert!(
            !out.status.success(),
            "case {} must fail closed, stdout={} stderr={}",
            case.name,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let err_text = String::from_utf8_lossy(&out.stderr);
        assert!(
            err_text.contains(case.expected_code),
            "case {} expected error code {}, got: {err_text}",
            case.name,
            case.expected_code
        );

        // Must NEVER replay a second POST /command.
        let reqs = recorded.lock().unwrap();
        let command_posts = reqs.iter().filter(|(p, _)| p.ends_with("/command")).count();
        assert_eq!(
            command_posts, 1,
            "case {} must not auto-replay after failed receipt verification",
            case.name
        );

        // Local outbox draft MUST be preserved intact in manual_check state, with NO cached receipt.
        let store = open_profile_companion(dir.path());
        let entry = store.get_outbox_entry(case.req_id).unwrap().unwrap();
        assert_eq!(entry.state, OutboxState::ManualCheck, "case {}", case.name);
        assert!(
            entry.payload_json.contains("Preserved local draft summary"),
            "case {} must preserve unsent draft payload",
            case.name
        );
        assert!(
            entry.last_error.as_deref().is_some_and(|e| !e.is_empty()),
            "case {} must record diagnostic reason",
            case.name
        );
        assert!(
            store.get_cached_receipt(case.req_id).unwrap().is_none(),
            "case {} must not cache unverified receipt",
            case.name
        );
    }
}

#[test]
fn cli_paginated_context_write_gate_blocks_missing_page_and_version_drift_then_allows_complete_same_version()
 {
    let dir = TempProject::new("paginated-write-gate");
    fs::create_dir_all(dir.path().join(".awr")).unwrap();
    fs::write(
        dir.path().join(".awr/project.toml"),
        r#"[project]
name = "Paginated Gate"
external_key = "paginated-gate"

[[sources]]
domain = "ledger"
role = "primary"
path = "work.yaml"
adapter = "yaml-ledger-v1"

[[sources]]
domain = "rules"
role = "primary"
path = "rules.md"
adapter = "markdown-rules-v1"
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("work.yaml"),
        r#"goals:
  - id: G-1
    title: Enforce paginated hard-constraint consumption
    status: active
    success_criteria:
      - Every hard constraint page is read before writing
work_items:
  - id: W-1
    title: Apply guarded migration
    status: in_progress
    goal: G-1
    next_action: Read all hard constraint pages before writing
    acceptance:
      - All constraints verified
"#,
    )
    .unwrap();
    let mut rules = String::new();
    for i in 0..10 {
        rules.push_str(&format!(
            "# Mandatory Rule {i} {{#R-{i:02} severity=hard scope=project value=*}}\n\nRule {i:02} requires mandatory constraint verification across every module: {}\n\n",
            "critical-invariant-clause ".repeat(35)
        ));
    }
    fs::write(dir.path().join("rules.md"), &rules).unwrap();

    // 1. Index project & start a claimed session via real CLI.
    let idx_out = run_awr(dir.path(), &["source", "reindex", "--json"], &[]);
    assert!(
        idx_out.status.success(),
        "source reindex failed: {}",
        String::from_utf8_lossy(&idx_out.stderr)
    );
    let idx_val: Value = serde_json::from_slice(&idx_out.stdout).unwrap();
    let rev1 = idx_val["project_revision"].as_u64().unwrap();

    let start_out = run_awr(
        dir.path(),
        &[
            "session",
            "start",
            "--work",
            "W-1",
            "--claim",
            "--agent",
            "agent-cli",
            "--provider",
            "test",
            "--model",
            "test",
            "--expected-revision",
            &rev1.to_string(),
            "--json",
        ],
        &[],
    );
    assert!(
        start_out.status.success(),
        "session start failed: {}",
        String::from_utf8_lossy(&start_out.stderr)
    );
    let start_val: Value = serde_json::from_slice(&start_out.stdout).unwrap();
    let session_id = start_val["session"]["id"].as_str().unwrap().to_owned();
    let rev2 = start_val["project_revision"].as_u64().unwrap();

    // 2. Read ONLY page 0 of a multi-page hard-constraint bundle via real `awr context compile`.
    let p0_out = run_awr(
        dir.path(),
        &[
            "context",
            "compile",
            "--work",
            "W-1",
            "--session",
            &session_id,
            "--budget",
            "450",
            "--page",
            "0",
            "--json",
        ],
        &[],
    );
    assert!(
        p0_out.status.success(),
        "context compile --page 0 failed: {}",
        String::from_utf8_lossy(&p0_out.stderr)
    );
    let p0: Value = serde_json::from_slice(&p0_out.stdout).unwrap();
    let total_pages = p0["total_pages"].as_u64().unwrap() as usize;
    let version_v1 = p0["pinned_version_digest"].as_str().unwrap().to_owned();
    let hash_v1 = version_v1.strip_prefix("sha256:").unwrap().to_owned();
    assert!(
        total_pages >= 2,
        "expected hard constraints to span >= 2 pages, got {total_pages}"
    );
    assert!(p0["write_readiness"].is_null());

    // 3. Attempt real `awr session checkpoint` while missing page 1+ -> MUST BE REJECTED!
    let blocked_ckpt = run_awr(
        dir.path(),
        &[
            "session",
            "checkpoint",
            "--session",
            &session_id,
            "--context-hash",
            &hash_v1,
            "--digest",
            "Attempt with unread constraint pages",
            "--next-action",
            "Should be blocked",
            "--expected-revision",
            &rev2.to_string(),
            "--json",
        ],
        &[],
    );
    assert!(
        !blocked_ckpt.status.success(),
        "checkpoint must be rejected when page 1 was not read: stdout={}",
        String::from_utf8_lossy(&blocked_ckpt.stdout)
    );
    let blocked_err = String::from_utf8_lossy(&blocked_ckpt.stderr);
    assert!(
        blocked_err.contains("ContextIncomplete") && blocked_err.contains("missing pages"),
        "expected ContextIncomplete listing missing pages, got: {blocked_err}"
    );

    // 4. Consume ALL remaining pages of v1 at the exact same pinned version.
    for idx in 1..total_pages {
        let idx_str = idx.to_string();
        let page_out = run_awr(
            dir.path(),
            &[
                "context",
                "compile",
                "--work",
                "W-1",
                "--session",
                &session_id,
                "--budget",
                "450",
                "--page",
                &idx_str,
                "--expected-version",
                &version_v1,
                "--json",
            ],
            &[],
        );
        assert!(
            page_out.status.success(),
            "context compile --page {idx} failed: {}",
            String::from_utf8_lossy(&page_out.stderr)
        );
        let page_val: Value = serde_json::from_slice(&page_out.stdout).unwrap();
        assert_eq!(page_val["pinned_version_digest"], version_v1);
        if idx + 1 == total_pages {
            assert_eq!(page_val["write_readiness"]["writes_allowed"], true);
        }
    }

    // 5. Retry the EXACT SAME `awr session checkpoint` -> NOW SUCCEEDS!
    let ok_ckpt = run_awr(
        dir.path(),
        &[
            "session",
            "checkpoint",
            "--session",
            &session_id,
            "--context-hash",
            &hash_v1,
            "--digest",
            "Checkpoint after consuming all v1 hard-constraint pages",
            "--next-action",
            "Continue to verification",
            "--expected-revision",
            &rev2.to_string(),
            "--json",
        ],
        &[],
    );
    assert!(
        ok_ckpt.status.success(),
        "checkpoint should succeed after consuming all v1 pages: {}",
        String::from_utf8_lossy(&ok_ckpt.stderr)
    );
    let ok_val: Value = serde_json::from_slice(&ok_ckpt.stdout).unwrap();
    let _rev3 = ok_val["project_revision"].as_u64().unwrap();

    // 6. Version drift test: mutate rules.md and reindex -> context version becomes v2 != v1.
    let updated_rules = format!(
        "{rules}\n# Mandatory Rule 99 {{#R-99 severity=hard scope=project value=*}}\n\nNever bypass post-update pagination checks.\n"
    );
    fs::write(dir.path().join("rules.md"), updated_rules).unwrap();
    let reidx_out = run_awr(dir.path(), &["source", "reindex", "--json"], &[]);
    assert!(reidx_out.status.success());
    let reidx_val: Value = serde_json::from_slice(&reidx_out.stdout).unwrap();
    let rev_v2 = reidx_val["project_revision"].as_u64().unwrap();

    // Mix page 0 from v1 (still stored) with page 1 from v2 -> MUST BE REJECTED!
    let v2_p1_out = run_awr(
        dir.path(),
        &[
            "context",
            "compile",
            "--work",
            "W-1",
            "--session",
            &session_id,
            "--budget",
            "450",
            "--page",
            "1",
            "--json",
        ],
        &[],
    );
    assert!(v2_p1_out.status.success());
    let v2_p1: Value = serde_json::from_slice(&v2_p1_out.stdout).unwrap();
    let version_v2 = v2_p1["pinned_version_digest"].as_str().unwrap().to_owned();
    let hash_v2 = version_v2.strip_prefix("sha256:").unwrap().to_owned();
    let total_pages_v2 = v2_p1["total_pages"].as_u64().unwrap() as usize;
    assert_ne!(version_v2, version_v1);

    let drift_ckpt = run_awr(
        dir.path(),
        &[
            "session",
            "checkpoint",
            "--session",
            &session_id,
            "--context-hash",
            &hash_v2,
            "--digest",
            "Attempt with mixed v1/v2 pages",
            "--next-action",
            "Must fail due to version drift",
            "--expected-revision",
            &rev_v2.to_string(),
            "--json",
        ],
        &[],
    );
    assert!(
        !drift_ckpt.status.success(),
        "checkpoint must be rejected on mixed v1/v2 pages: stdout={}",
        String::from_utf8_lossy(&drift_ckpt.stdout)
    );
    let drift_err = String::from_utf8_lossy(&drift_ckpt.stderr);
    assert!(
        drift_err.contains("SourceConflict") && drift_err.contains("does not match required"),
        "expected SourceConflict version drift error, got: {drift_err}"
    );

    // 7. Consume ALL pages of v2 (0..total_pages_v2) at version_v2 -> retry checkpoint SUCCEEDS!
    for idx in 0..total_pages_v2 {
        let idx_str = idx.to_string();
        let page_out = run_awr(
            dir.path(),
            &[
                "context",
                "compile",
                "--work",
                "W-1",
                "--session",
                &session_id,
                "--budget",
                "450",
                "--page",
                &idx_str,
                "--expected-version",
                &version_v2,
                "--json",
            ],
            &[],
        );
        assert!(
            page_out.status.success(),
            "v2 page {idx} failed: {}",
            String::from_utf8_lossy(&page_out.stderr)
        );
    }

    let ok_v2_ckpt = run_awr(
        dir.path(),
        &[
            "session",
            "checkpoint",
            "--session",
            &session_id,
            "--context-hash",
            &hash_v2,
            "--digest",
            "Checkpoint after consuming all v2 hard-constraint pages",
            "--next-action",
            "Done",
            "--expected-revision",
            &rev_v2.to_string(),
            "--json",
        ],
        &[],
    );
    assert!(
        ok_v2_ckpt.status.success(),
        "checkpoint should succeed after consuming all v2 pages: {}",
        String::from_utf8_lossy(&ok_v2_ckpt.stderr)
    );
}

fn audit_reconcile_after_drop(remove_ids: bool) {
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
                    "epoch_matches_current": true,
                    "ownership_matches_current": true,
                    "replayable_by_caller": true,
                    "receipt": {
                        "ok": true, "request_hash": "__PG_RECEIPT__",
                        "op": "session.checkpoint",
                        "request_id": "req-drop-1",
                        "work_id": "W-1",
                        "workstream_id": WS_ID,
                        "committed_project_revision": "51",
                        "data": {"session_id": "SES-1", "session_version": "5", "state": "active"}
                    }
                }
            }),
        ),
    ]);
    write_team_binding(dir.path(), &base, "tok_drop_123");

    if remove_ids {
        let file = dir.path().join(".awr/team-binding.json");
        let mut val: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        for field in ["tenant_id", "project_id"] {
            val.as_object_mut().unwrap().remove(field);
        }
        fs::write(&file, serde_json::to_vec(&val).unwrap()).unwrap();
    }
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
    eprintln!(
        "sparse={remove_ids}, ok={}, error={}",
        out.status.success(),
        String::from_utf8_lossy(&out.stderr)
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
}
#[test]
fn audit19_full_binding() {
    audit_reconcile_after_drop(false);
}
#[test]
fn audit19_ordinary_binding() {
    audit_reconcile_after_drop(true);
}
#[test]
fn audit19_base_commit_is_not_final_commit() {
    let dir = TempProject::new("sync-matrix-5");
    let head = init_git(dir.path());
    let short_head = &head[..10];
    let diverged = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    assert_ne!(head, diverged);

    let rec = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {"items": [{"session_id": "SES-M5", "state": "active"}], "current_contract_hash": CONTRACT_HASH}
    });
    let obs_with = |checkpoint: Value, progress: Value| {
        json!({
            "protocol_version": 1,
            "project_revision": "42",
            "data": {
                "work_id": "W-1",
                "observed_at_unix_ms": 1_700_000_000_000i64,
                "execution_authorized": false,
                "session": {"id": "SES-M5", "state": "active"},
                "checkpoint": checkpoint,
                "progress": progress,
                "guidance": {"code": "resume", "action": {"note": "Continue work"}}
            }
        })
    };

    let (base, _recorded, server) = spawn_scripted_server(vec![
        // Case 4: Cross-machine / unbound local provenance -> cross_machine_remote_only
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c1", "contract_matches_current": true}),
                json!({"summary": "remote", "artifacts": [{"label": "git_commit", "reference": head}]}),
            ),
        ),
        // Case 1: Same machine, clean, abbreviated matching commit -> clean_matches_checkpoint
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c2", "contract_matches_current": true}),
                json!({"summary": "match", "origin": {"session_id": "SES-M5"}, "artifacts": [{"label": "commit_sha", "reference": short_head.to_ascii_uppercase()}]}),
            ),
        ),
        // Case 2: Same machine, clean, diverged commit -> clean_diverged_from_checkpoint
        MockAction::Json(200, rec.clone()),
        MockAction::Json(
            200,
            obs_with(
                json!({"id": "c3", "contract_matches_current": true}),
                json!({"summary": format!("ready (commit: {diverged})"), "artifacts": [{"label": "base_commit", "reference": head}]}),
            ),
        ),
    ]);
    write_team_binding(dir.path(), &base, "tok_m5_123");

    // Case 4: cross-machine before binding
    let v4: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(v4["workspace_sync_status"], "cross_machine_remote_only");
    assert_eq!(v4["workspace_provenance"]["remote_code_synced"], false);

    // Bind session locally on this workstation.
    let store = open_profile_companion(dir.path());
    store
        .upsert_binding("codex", "cx-m5", "W-1", Some("SES-M5"), "codex")
        .unwrap();
    drop(store);

    // Case 1: same machine, clean, matching commit (case-insensitive abbreviated >=7 hex)
    let v1: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(v1["workspace_sync_status"], "clean_matches_checkpoint");
    assert_eq!(v1["workspace_provenance"]["remote_code_synced"], true);
    assert_eq!(v1["workspace_provenance"]["head_matches_checkpoint"], true);
    assert_eq!(
        v1["workspace_provenance"]["remote_commit_source"],
        "progress.artifacts"
    );

    // Case 2: same machine, clean, diverged commit
    let v2: Value = serde_json::from_slice(
        &run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]).stdout,
    )
    .unwrap();
    eprintln!(
        "base={head} expected={diverged} inferred={} synced={}",
        v2["workspace_provenance"]["remote_commit_sha"],
        v2["workspace_provenance"]["remote_code_synced"]
    );
    assert_eq!(
        v2["workspace_sync_status"],
        "clean_diverged_from_checkpoint"
    );
    assert_eq!(v2["workspace_provenance"]["remote_code_synced"], false);
    assert_eq!(v2["workspace_provenance"]["head_matches_checkpoint"], false);
    assert_eq!(v2["workspace_provenance"]["local_head_sha"], head);
    assert_eq!(v2["workspace_provenance"]["remote_commit_sha"], diverged);
    assert!(
        v2["workspace_provenance"]["note"]
            .as_str()
            .unwrap()
            .contains(&head)
    );
    assert!(
        v2["workspace_provenance"]["note"]
            .as_str()
            .unwrap()
            .contains(diverged)
    );

    server.join().unwrap();
}

#[test]
fn base_commit_only_without_final_commit_reports_unknown_and_never_synced() {
    let dir = TempProject::new("base-commit-only");
    let head = init_git(dir.path());
    let rec = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {"items": [{"session_id": "SES-BASE", "state": "active"}], "current_contract_hash": CONTRACT_HASH}
    });
    let obs = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {
            "work_id": "W-1",
            "observed_at_unix_ms": 1_700_000_000_000i64,
            "execution_authorized": false,
            "session": {"id": "SES-BASE", "state": "active"},
            "checkpoint": {"id": "c-base", "contract_matches_current": true},
            "progress": {
                "summary": "Still investigating baseline history",
                "artifacts": [
                    {"label": "base_commit", "reference": head},
                    {"label": "parent_commit", "reference": head},
                    {"label": "merge_base", "reference": head},
                    {"label": "start_commit", "reference": head},
                    {"label": "unlabeled_hex_artifact", "reference": head}
                ]
            },
            "guidance": {"code": "resume", "action": {"note": "Continue work"}}
        }
    });
    let (base, _recorded, server) =
        spawn_scripted_server(vec![MockAction::Json(200, rec), MockAction::Json(200, obs)]);
    write_team_binding(dir.path(), &base, "tok_base_only");
    let store = open_profile_companion(dir.path());
    store
        .upsert_binding("codex", "cx-base", "W-1", Some("SES-BASE"), "codex")
        .unwrap();
    drop(store);

    let out = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.join().unwrap();

    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["workspace_sync_status"], "clean_remote_commit_unknown");
    assert_eq!(v["workspace_provenance"]["remote_code_synced"], false);
    assert!(v["workspace_provenance"]["remote_commit_sha"].is_null());
}

#[test]
fn conflicting_remote_commit_signals_report_conflict_and_never_synced() {
    let dir = TempProject::new("commit-conflict");
    let head = init_git(dir.path());
    let other = "cafebabecafebabecafebabecafebabecafebabe";
    assert_ne!(head, other);

    let rec = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {"items": [{"session_id": "SES-CONF", "state": "active"}], "current_contract_hash": CONTRACT_HASH}
    });
    // Conflict 1: progress.artifacts `git_commit` disagrees with progress.summary `(commit: ...)`
    let obs_summary_conflict = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {
            "work_id": "W-1",
            "observed_at_unix_ms": 1_700_000_000_000i64,
            "execution_authorized": false,
            "session": {"id": "SES-CONF", "state": "active"},
            "checkpoint": {"id": "c-conf-1", "contract_matches_current": true},
            "progress": {
                "summary": format!("ready (commit: {other})"),
                "artifacts": [{"label": "git_commit", "reference": head}]
            },
            "guidance": {"code": "resume", "action": {"note": "Continue work"}}
        }
    });
    // Conflict 2: progress.artifacts `git_commit` disagrees with delivery.head_sha
    let obs_delivery_conflict = json!({
        "protocol_version": 1,
        "project_revision": "42",
        "data": {
            "work_id": "W-1",
            "observed_at_unix_ms": 1_700_000_000_000i64,
            "execution_authorized": false,
            "session": {"id": "SES-CONF", "state": "active"},
            "checkpoint": {"id": "c-conf-2", "contract_matches_current": true},
            "progress": {
                "summary": "Delivered patch",
                "artifacts": [{"label": "git_commit", "reference": head}]
            },
            "delivery": {
                "contract_matches_current": true,
                "head_sha": other
            },
            "guidance": {"code": "resume", "action": {"note": "Continue work"}}
        }
    });

    let (base, _recorded, server) = spawn_scripted_server(vec![
        MockAction::Json(200, rec.clone()),
        MockAction::Json(200, obs_summary_conflict),
        MockAction::Json(200, rec),
        MockAction::Json(200, obs_delivery_conflict),
    ]);
    write_team_binding(dir.path(), &base, "tok_conf_123");
    let store = open_profile_companion(dir.path());
    store
        .upsert_binding("codex", "cx-conf", "W-1", Some("SES-CONF"), "codex")
        .unwrap();
    drop(store);

    for case in ["artifact-vs-summary", "artifact-vs-delivery"] {
        let out = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
        assert!(
            out.status.success(),
            "case {case}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            v["workspace_sync_status"], "clean_remote_commit_conflict",
            "case {case}"
        );
        assert_eq!(
            v["workspace_provenance"]["remote_code_synced"], false,
            "case {case}"
        );
        assert_eq!(
            v["workspace_provenance"]["head_matches_checkpoint"], false,
            "case {case}"
        );
        assert_eq!(
            v["workspace_provenance"]["remote_commit_source"], "conflicting",
            "case {case}"
        );
        let note = v["workspace_provenance"]["note"].as_str().unwrap();
        assert!(
            note.contains(&head) && note.contains(other),
            "case {case}: {note}"
        );
        let conflicts = v["workspace_provenance"]["conflicting_remote_commits"]
            .as_array()
            .expect("conflicting_remote_commits array");
        assert!(conflicts.len() >= 2, "case {case}: {conflicts:?}");
    }

    server.join().unwrap();
}

#[test]
fn team_join_persists_verified_tenant_and_project_ids_from_capabilities_and_rejects_mismatch() {
    let dir = TempProject::new("join-trusted-ids");
    let caps = json!({
        "protocol": "awr-team-workstream",
        "protocol_version": 1,
        "command_status_query": "command.inspect",
        "receipt_contract": {"version": 1},
        "identity": {
            "actor_id": "alice",
            "client_id": "alice-cli",
            "tenant_id": "org-trusted-9",
            "project_id": "01M9TRUSTEDPROJ"
        },
        "queries": ["capabilities", "command.inspect"],
        "commands": ["session.checkpoint"]
    });
    let (base, _recorded, server) = spawn_scripted_server(vec![
        MockAction::Json(200, caps.clone()),
        MockAction::Json(200, caps),
    ]);
    let join_url = format!("{base}/v1/projects/demo/mcp");

    // 1. Ordinary join without --tenant-id / --project-id auto-populates both from trusted capabilities.
    let ok_join = run_awr(
        dir.path(),
        &[
            "team",
            "join",
            &join_url,
            "--token-env",
            "AWR_TEST_JOIN_TOK",
            "--json",
        ],
        &[("AWR_TEST_JOIN_TOK", "tok_join_trusted_123")],
    );
    assert!(
        ok_join.status.success(),
        "join failed: {}",
        String::from_utf8_lossy(&ok_join.stderr)
    );
    let binding_raw: Value =
        serde_json::from_slice(&fs::read(dir.path().join(".awr/team-binding.json")).unwrap())
            .unwrap();
    assert_eq!(binding_raw["tenant_id"], "org-trusted-9");
    assert_eq!(binding_raw["project_id"], "01M9TRUSTEDPROJ");
    assert_eq!(binding_raw["actor_id"], "alice");
    assert_eq!(binding_raw["client_id"], "alice-cli");

    // 2. Explicit --tenant-id conflicting with verified capabilities is rejected.
    let bad_join = run_awr(
        dir.path(),
        &[
            "team",
            "join",
            &join_url,
            "--tenant-id",
            "org-wrong",
            "--token-env",
            "AWR_TEST_JOIN_TOK",
            "--force",
            "--json",
        ],
        &[("AWR_TEST_JOIN_TOK", "tok_join_trusted_123")],
    );
    assert!(!bad_join.status.success());
    let err_text = String::from_utf8_lossy(&bad_join.stderr);
    assert!(err_text.contains("tenant_id"), "{err_text}");

    server.join().unwrap();
}

#[test]
fn ordinary_binding_rejects_tampered_hash_other_client_and_legacy_missing_server_ids() {
    // 1. Ordinary binding + capabilities WITH tenant_id/project_id + tampered request_hash -> REJECTED!
    let dir_tamper = TempProject::new("ord-tamper");
    let (base1, rec1, srv1) = spawn_scripted_server(vec![
        MockAction::Json(200, prepare_resp("W-1", "50")),
        MockAction::Json(200, session_inspect_resp("SES-1", "4", "50")),
        MockAction::DropAfterRead,
        MockAction::Json(200, caps_with_inspect()),
        MockAction::Json(
            200,
            json!({
                "protocol_version": 1,
                "project_revision": "51",
                "data": {
                    "state": "committed",
                    "epoch_matches_current": true,
                    "ownership_matches_current": true,
                    "replayable_by_caller": true,
                    "receipt": {
                        "ok": true,
                        "request_hash": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                        "op": "session.checkpoint",
                        "request_id": "req-ord-tamper",
                        "work_id": "W-1",
                        "workstream_id": WS_ID,
                        "committed_project_revision": "51"
                    }
                }
            }),
        ),
    ]);
    write_team_binding(dir_tamper.path(), &base1, "tok_ord_tamper");
    let file1 = dir_tamper.path().join(".awr/team-binding.json");
    let mut b1: Value = serde_json::from_slice(&fs::read(&file1).unwrap()).unwrap();
    b1.as_object_mut().unwrap().remove("tenant_id");
    b1.as_object_mut().unwrap().remove("project_id");
    fs::write(&file1, serde_json::to_vec(&b1).unwrap()).unwrap();

    let out1 = run_awr(
        dir_tamper.path(),
        &[
            "team",
            "sync-checkpoint",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--summary",
            "Tamper check on ordinary binding",
            "--next-action",
            "Verify",
            "--request-id",
            "req-ord-tamper",
            "--json",
        ],
        &[],
    );
    srv1.join().unwrap();
    assert!(!out1.status.success());
    let err1 = String::from_utf8_lossy(&out1.stderr);
    assert!(err1.contains("TeamReceiptVerificationFailed"), "{err1}");
    assert_eq!(
        rec1.lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p.ends_with("/command"))
            .count(),
        1
    );
    let store1 = open_profile_companion(dir_tamper.path());
    assert_eq!(
        store1
            .get_outbox_entry("req-ord-tamper")
            .unwrap()
            .unwrap()
            .state,
        OutboxState::ManualCheck
    );

    // 2. Ordinary binding + legacy server capabilities WITHOUT tenant_id/project_id -> fails closed with actionable guidance!
    let dir_legacy = TempProject::new("ord-legacy-caps");
    let legacy_caps = json!({
        "protocol": "awr-team-workstream",
        "protocol_version": 1,
        "command_status_query": "command.inspect",
        "receipt_contract": {"version": 1},
        "identity": {"actor_id": "alice", "client_id": "alice-cli"},
        "queries": ["capabilities", "command.inspect", "session.inspect"],
        "commands": ["session.checkpoint"]
    });
    let (base2, rec2, srv2) = spawn_scripted_server(vec![
        MockAction::Json(200, prepare_resp("W-1", "50")),
        MockAction::Json(200, session_inspect_resp("SES-1", "4", "50")),
        MockAction::DropAfterRead,
        MockAction::Json(200, legacy_caps),
        MockAction::Json(
            200,
            json!({
                "protocol_version": 1,
                "project_revision": "51",
                "data": {
                    "state": "committed",
                    "epoch_matches_current": true,
                    "ownership_matches_current": true,
                    "replayable_by_caller": true,
                    "receipt": {
                        "ok": true,
                        "request_hash": "__PG_RECEIPT__",
                        "op": "session.checkpoint",
                        "request_id": "req-ord-legacy",
                        "work_id": "W-1",
                        "workstream_id": WS_ID,
                        "committed_project_revision": "51"
                    }
                }
            }),
        ),
    ]);
    write_team_binding(dir_legacy.path(), &base2, "tok_ord_legacy");
    let file2 = dir_legacy.path().join(".awr/team-binding.json");
    let mut b2: Value = serde_json::from_slice(&fs::read(&file2).unwrap()).unwrap();
    b2.as_object_mut().unwrap().remove("tenant_id");
    b2.as_object_mut().unwrap().remove("project_id");
    fs::write(&file2, serde_json::to_vec(&b2).unwrap()).unwrap();

    let out2 = run_awr(
        dir_legacy.path(),
        &[
            "team",
            "sync-checkpoint",
            "--work",
            "W-1",
            "--session",
            "SES-1",
            "--summary",
            "Legacy server missing tenant/project in capabilities",
            "--next-action",
            "Upgrade or re-join",
            "--request-id",
            "req-ord-legacy",
            "--json",
        ],
        &[],
    );
    srv2.join().unwrap();
    assert!(!out2.status.success());
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(err2.contains("TeamReceiptVerificationFailed"), "{err2}");
    assert!(
        err2.contains("cannot verify server-salted request_hash")
            && err2.contains("awr team join --force"),
        "{err2}"
    );
    assert_eq!(
        rec2.lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p.ends_with("/command"))
            .count(),
        1
    );
    let store2 = open_profile_companion(dir_legacy.path());
    assert_eq!(
        store2
            .get_outbox_entry("req-ord-legacy")
            .unwrap()
            .unwrap()
            .state,
        OutboxState::ManualCheck
    );
}
