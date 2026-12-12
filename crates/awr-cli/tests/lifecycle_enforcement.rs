use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;

#[path = "support/team_companion.rs"]
mod team_companion;
use team_companion::open_team_companion;

fn awr() -> &'static str {
    env!("CARGO_BIN_EXE_awr")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "awr-lifecycle-{label}-{}-{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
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

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_git_repo(root: &Path) -> String {
    git(root, &["init", "--quiet"]);
    git(root, &["config", "user.name", "Lifecycle Test"]);
    git(root, &["config", "user.email", "lifecycle@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("README.md"), "# Lifecycle Test\n").unwrap();
    git(root, &["add", "README.md"]);
    git(root, &["commit", "--quiet", "-m", "Initial commit"]);
    git(root, &["rev-parse", "--verify", "HEAD"])
}

fn setup_personal_project(root: &Path) -> String {
    fs::create_dir_all(root.join(".awr")).unwrap();
    for (name, contents) in [
        (
            ".awr/project.toml",
            include_str!("../../../examples/basic/project.toml"),
        ),
        ("GOALS.md", include_str!("../../../examples/basic/GOALS.md")),
        ("PLAN.md", include_str!("../../../examples/basic/PLAN.md")),
        ("RULES.md", include_str!("../../../examples/basic/RULES.md")),
        (
            "work-ledger.yaml",
            include_str!("../../../examples/basic/work-ledger.yaml"),
        ),
    ] {
        fs::write(
            root.join(name),
            contents.replace("status: ready", "status: in_progress"),
        )
        .unwrap();
    }
    fs::write(root.join(".gitignore"), ".awr/\n").unwrap();
    git(root, &["init", "--quiet"]);
    git(root, &["config", "user.name", "Lifecycle Test"]);
    git(root, &["config", "user.email", "lifecycle@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", "Initial project"]);
    let sha = git(root, &["rev-parse", "--verify", "HEAD"]);

    // Index the project into .awr/state.db
    let out = run_awr(root, &["source", "reindex", "--json"], &[]);
    assert!(
        out.status.success(),
        "source reindex failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    sha
}

fn run_awr(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(awr());
    cmd.env("AWR_LOCAL_WEB", "0")
        .env_remove("AWR_TEAM_BINDING_FILE")
        .env_remove("AWR_MODE")
        .arg("--project")
        .arg(root)
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn run_awr_hook(
    root: &Path,
    client: &str,
    work: Option<&str>,
    payload: &Value,
    envs: &[(&str, &str)],
) -> Output {
    let mut cmd = Command::new(awr());
    cmd.env("AWR_LOCAL_WEB", "0")
        .arg("--project")
        .arg(root)
        .args(["client", "hook", "--client", client]);
    if let Some(w) = work {
        cmd.args(["--work", w]);
    }
    cmd.arg("--json");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd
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
    child.wait_with_output().unwrap()
}

fn checkpoint_receipt(body: &Value) -> Value {
    json!({
        "ok": true,
        "op": body["op"],
        "request_id": body["request_id"],
        "work_id": body["work_id"],
        "project_revision": "42",
        "data": {
            "session_id": body["args"]["session_id"],
            "state": "active",
            "session_version": "4"
        }
    })
}

type FinishServer = (
    String,
    mpsc::Receiver<(String, String, Value)>,
    thread::JoinHandle<()>,
);

fn spawn_finish_server(reply: impl Fn(&Value) -> Value + Send + 'static) -> FinishServer {
    spawn_finish_server_with_session(None, 3, reply)
}

fn spawn_finish_server_with_session(
    inspected: Option<Value>,
    requests: usize,
    reply: impl Fn(&Value) -> Value + Send + 'static,
) -> FinishServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        for _ in 0..requests {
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
                        let headers_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers_str.lines() {
                            if let Some(v) = line
                                .strip_prefix("Content-Length:")
                                .or_else(|| line.strip_prefix("content-length:"))
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if buf.len() >= end + content_len {
                        break;
                    }
                }
            }
            let end = header_end.unwrap();
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let path = head
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .to_string();
            let auth = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .map(|l| l.split_once(':').unwrap().1.trim().to_string())
                .unwrap_or_default();
            let body: Value = serde_json::from_slice(&buf[end..end + content_len]).unwrap();
            tx.send((path.clone(), auth, body.clone())).unwrap();

            let resp = if path.ends_with("/query") && body["op"] == "work.prepare" {
                json!({
                    "protocol_version": 1,
                    "workstream_id": "01J00000000000000000000001",
                    "authority_version": "2",
                    "coordinator_epoch": "epoch-finish-1",
                    "project_revision": "41",
                    "data": {
                        "work_id": body["work_id"],
                        "contract_hash": "a".repeat(64),
                        "ownership_version": "1",
                        "context_hash": "b".repeat(64),
                        "runtime": { "state": "open", "work_version": "1" }
                    }
                })
            } else if path.ends_with("/query") && body["op"] == "session.inspect" {
                json!({
                    "protocol_version": 1,
                    "project_revision": "41",
                    "data": {
                        "current_contract_hash": "a".repeat(64),
                        "items": [inspected.clone().unwrap_or_else(|| json!({
                            "session_id": body["session_id"],
                            "state": "active",
                            "session_version": "3"
                        }))]
                    }
                })
            } else {
                reply(&body)
            };
            if resp.is_null() {
                // Simulate a lost response after Team received the command.
                continue;
            }
            let bytes = serde_json::to_vec(&resp).unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&bytes).unwrap();
        }
    });
    (format!("http://{addr}"), rx, handle)
}

#[test]
fn awr_finish_dry_run_and_live_in_personal_mode() {
    let dir = TempDir::new("personal-finish");
    let root = dir.path();
    let head_sha = setup_personal_project(root);

    // Start an active claimed session on EXAMPLE-001
    let status: Value =
        serde_json::from_slice(&run_awr(root, &["status", "--json"], &[]).stdout).unwrap();
    let rev = status["project_revision"].to_string();
    let started = run_awr(
        root,
        &[
            "session",
            "start",
            "--work",
            "EXAMPLE-001",
            "--claim",
            "--agent",
            "agent-1",
            "--provider",
            "codex",
            "--model",
            "test",
            "--expected-revision",
            &rev,
            "--json",
        ],
        &[],
    );
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let started_json: Value = serde_json::from_slice(&started.stdout).unwrap();
    let session_id = started_json["session"]["id"].as_str().unwrap().to_owned();

    // 1. Dry-run previews closure plan without mutating state
    let dry = run_awr(
        root,
        &[
            "finish",
            "--summary",
            "Implemented EXAMPLE-001",
            "--dry-run",
            "--json",
        ],
        &[],
    );
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["authority_mode"], "personal");
    assert_eq!(dry_json["work"], "EXAMPLE-001");
    assert_eq!(dry_json["session_id"], session_id);
    assert_eq!(dry_json["commit_sha"], head_sha);

    // Session is still active after dry-run
    let active_after_dry: Value = serde_json::from_slice(
        &run_awr(root, &["session", "list", "--active", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(active_after_dry["sessions"].as_array().unwrap().len(), 1);

    let context: Value = serde_json::from_slice(
        &run_awr(
            root,
            &["context", "compile", "--session", &session_id, "--json"],
            &[],
        )
        .stdout,
    )
    .unwrap();
    let prior = run_awr(
        root,
        &[
            "session",
            "checkpoint",
            "--session",
            &session_id,
            "--context-hash",
            context["work_context"]["context_hash"].as_str().unwrap(),
            "--digest",
            "Reviewed the source list",
            "--next-action",
            "Run indexing twice",
            "--open-loop",
            "Confirm unchanged sources are skipped",
            "--expected-revision",
            &active_after_dry["project_revision"].to_string(),
        ],
        &[],
    );
    assert!(prior.status.success(), "{prior:?}");

    // 2. Live finish without locally_verified evidence closes session cleanly & reports awaiting_verification
    let live = run_awr(
        root,
        &["finish", "--summary", "Implemented EXAMPLE-001", "--json"],
        &[],
    );
    assert!(
        live.status.success(),
        "{}",
        String::from_utf8_lossy(&live.stderr)
    );
    let live_json: Value = serde_json::from_slice(&live.stdout).unwrap();
    assert_eq!(live_json["dry_run"], false);
    assert_eq!(live_json["closure_status"], "awaiting_verification");
    assert_eq!(live_json["session_status"], "ended");
    let ended: Value = serde_json::from_slice(
        &run_awr(root, &["session", "show", &session_id, "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(ended["checkpoint"]["next_action"], "Run indexing twice");
    assert_eq!(
        live_json["open_loops"],
        json!(["Confirm unchanged sources are skipped"])
    );
    assert_eq!(ended["checkpoint"]["open_loops"], live_json["open_loops"]);
    assert_eq!(live_json["commit_sha"], head_sha);
    assert!(live_json["checkpoint_id"].is_string());
    assert!(live_json["evidence_id"].is_string());
    assert!(
        !live_json["remaining_blockers"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // No orphaned active session or claim remains
    let active_after_live: Value = serde_json::from_slice(
        &run_awr(root, &["session", "list", "--active", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(active_after_live["sessions"].as_array().unwrap().len(), 0);

    // 3. With locally_verified evidence bound to HEAD, awr finish completes the work atomically!
    let status2: Value =
        serde_json::from_slice(&run_awr(root, &["status", "--json"], &[]).stdout).unwrap();
    let rev2 = status2["project_revision"].to_string();
    let started2 = run_awr(
        root,
        &[
            "session",
            "start",
            "--work",
            "EXAMPLE-001",
            "--claim",
            "--agent",
            "agent-2",
            "--provider",
            "codex",
            "--model",
            "test",
            "--expected-revision",
            &rev2,
            "--json",
        ],
        &[],
    );
    assert!(started2.status.success());

    fs::create_dir_all(root.join("reports")).unwrap();
    let report = json!({
        "version": 1,
        "work_item": "EXAMPLE-001",
        "source_sha": head_sha,
        "command": "cargo test",
        "scope": ["EXAMPLE-001"],
        "verified_at": 1700000000000_i64,
        "checks": [{
            "name": "unit tests",
            "passed": true,
            "details": "All checks passed",
            "criteria": [
                "List the configured project sources.",
                "Repeat indexing and confirm unchanged sources are skipped."
            ]
        }]
    });
    let report_bytes = serde_json::to_vec_pretty(&report).unwrap();
    fs::write(root.join("reports/test-report.json"), &report_bytes).unwrap();
    let report_sha256 = format!("{:x}", Sha256::digest(&report_bytes));

    let ev_path = root.join(".awr/ev-verified.json");
    fs::write(
        &ev_path,
        serde_json::to_string(&json!({
            "external_key": "EV-VERIFIED-001",
            "work_item_key": "EXAMPLE-001",
            "evidence_type": "completion_report",
            "level": "locally_verified",
            "summary": "All unit tests pass",
            "locator": "reports/test-report.json",
            "sha256": report_sha256,
            "source_sha": head_sha,
            "command": "cargo test",
            "scope": ["EXAMPLE-001"],
            "verified_at": 1700000000000_i64
        }))
        .unwrap(),
    )
    .unwrap();
    let status3: Value =
        serde_json::from_slice(&run_awr(root, &["status", "--json"], &[]).stdout).unwrap();
    let rev3 = status3["project_revision"].to_string();
    let ev_add = run_awr(
        root,
        &[
            "evidence",
            "add",
            "--input",
            ev_path.to_str().unwrap(),
            "--expected-revision",
            &rev3,
            "--json",
        ],
        &[],
    );
    assert!(
        ev_add.status.success(),
        "{}",
        String::from_utf8_lossy(&ev_add.stderr)
    );

    let completed = run_awr(
        root,
        &[
            "finish",
            "--work",
            "EXAMPLE-001",
            "--summary",
            "All acceptance criteria verified",
            "--json",
        ],
        &[],
    );
    assert!(
        completed.status.success(),
        "{}",
        String::from_utf8_lossy(&completed.stderr)
    );
    let completed_json: Value = serde_json::from_slice(&completed.stdout).unwrap();
    assert_eq!(
        completed_json["closure_status"], "completed",
        "unexpected completed_json={completed_json}"
    );
    assert_eq!(completed_json["session_status"], "ended");

    let work_show: Value = serde_json::from_slice(
        &run_awr(root, &["work", "show", "EXAMPLE-001", "--json"], &[]).stdout,
    )
    .unwrap();
    assert_eq!(work_show["work"]["status"], "completed");
}

fn setup_finish_team(root: &Path, base_url: &str) {
    let awr_dir = root.join(".awr");
    fs::create_dir_all(awr_dir.join("team")).unwrap();
    let cred = awr_dir.join("team/dev.token");
    fs::write(&cred, "tok_finish_team_123\n").unwrap();
    fs::write(
        awr_dir.join("team-binding.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "authority_mode": "team_server",
            "project_id": "01M1FINISH",
            "project_key": "demo",
            "mcp_url": format!("{base_url}/v1/projects/demo/mcp"),
            "credential_file": cred.to_string_lossy()
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn awr_finish_dry_run_and_live_in_team_connected_mode() {
    let dir = TempDir::new("team-finish");
    let root = dir.path();
    let head_sha = init_git_repo(root);
    let (base_url, rx, server) = spawn_finish_server(checkpoint_receipt);
    setup_finish_team(root, &base_url);

    // Bind local companion conversation
    let bind = run_awr(
        root,
        &[
            "client",
            "bind",
            "--client",
            "codex",
            "--external-session",
            "cx-finish-1",
            "--work",
            "AWR-LC-001",
            "--session",
            "01J123456789ABCDEFGHJKMNPQ",
            "--json",
        ],
        &[],
    );
    assert!(
        bind.status.success(),
        "{}",
        String::from_utf8_lossy(&bind.stderr)
    );
    let progress = run_awr(
        root,
        &[
            "client",
            "progress",
            "--client",
            "codex",
            "--external-session",
            "cx-finish-1",
            "--next-action",
            "Run the migration rehearsal",
            "--open-loop",
            "Check backup",
            "--open-loop",
            "Confirm rollback",
        ],
        &[],
    );
    assert!(progress.status.success(), "{progress:?}");

    // 1. Dry-run does not contact server
    let dry = run_awr(
        root,
        &[
            "finish",
            "--summary",
            "Shipped lifecycle enforcement",
            "--dry-run",
            "--json",
        ],
        &[],
    );
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["authority_mode"], "team_connected");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["published"], false);
    assert_eq!(dry_json["work"], "AWR-LC-001");
    assert_eq!(dry_json["commit_sha"], head_sha);
    let expected_loops = json!(["Check backup", "Confirm rollback"]);
    let preview_args = &dry_json["payload"]["args"];
    assert_eq!(preview_args["next_action"], "Run the migration rehearsal");
    assert_eq!(preview_args["open_loops"], expected_loops);
    assert_eq!(preview_args["progress"]["phase"], "implementing");
    assert!(rx.try_recv().is_err());

    // 2. Live finish publishes session.checkpoint with HEAD SHA and marks companion binding ended
    let live = run_awr(
        root,
        &[
            "finish",
            "--summary",
            "Shipped lifecycle enforcement",
            "--json",
        ],
        &[],
    );
    assert!(
        live.status.success(),
        "{}",
        String::from_utf8_lossy(&live.stderr)
    );
    let live_json: Value = serde_json::from_slice(&live.stdout).unwrap();
    assert_eq!(live_json["authority_mode"], "team_connected");
    assert_eq!(live_json["published"], true);
    assert_eq!(live_json["closure_status"], "published");
    assert_eq!(live_json["work_completed"], false);
    assert_eq!(live_json["team_session_ended"], false);
    assert_eq!(live_json["local_binding_status"], "ended");
    assert_eq!(live_json["review_requested"], false);
    assert_eq!(live_json["open_loops"], expected_loops);
    assert_eq!(live_json["binding"]["status"], "ended");
    assert!(
        live_json["binding"]["last_published_ref"]
            .as_str()
            .unwrap()
            .contains(&head_sha)
    );

    let (q1_path, q1_auth, q1_body) = rx.recv().unwrap();
    assert_eq!(q1_path, "/v1/projects/demo/query");
    assert_eq!(q1_auth, "Bearer tok_finish_team_123");
    assert_eq!(q1_body["op"], "work.prepare");

    let (q2_path, q2_auth, q2_body) = rx.recv().unwrap();
    assert_eq!(q2_path, "/v1/projects/demo/query");
    assert_eq!(q2_auth, "Bearer tok_finish_team_123");
    assert_eq!(q2_body["op"], "session.inspect");

    let (path, auth, body) = rx.recv().unwrap();
    assert_eq!(path, "/v1/projects/demo/command");
    assert_eq!(auth, "Bearer tok_finish_team_123");
    assert_eq!(body["op"], "session.checkpoint");
    assert_eq!(body["work_id"], "AWR-LC-001");
    assert_eq!(body["workstream_id"], "01J00000000000000000000001");
    assert_eq!(body["coordinator_epoch"], "epoch-finish-1");
    assert_eq!(body["expected_project_revision"], "41");
    assert_eq!(body["expected_authority_version"], "2");
    assert_eq!(body["expected_ownership_version"], "1");
    assert_eq!(body["expected_contract_hash"], "a".repeat(64));
    assert_eq!(body["args"]["session_id"], "01J123456789ABCDEFGHJKMNPQ");
    assert_eq!(body["args"]["expected_session_version"], "3");
    assert_eq!(body["args"]["context_hash"], "b".repeat(64));
    assert_eq!(body["args"]["progress"]["phase"], "implementing");
    assert_eq!(body["args"]["next_action"], preview_args["next_action"]);
    assert_eq!(body["args"]["open_loops"], expected_loops);
    assert_eq!(
        body["args"]["progress"]["artifacts"],
        json!([{"label": "git_commit", "reference": head_sha}])
    );
    assert!(
        body["args"]["progress"]["summary"]
            .as_str()
            .unwrap()
            .contains("Shipped lifecycle enforcement")
    );
    server.join().unwrap();
}

#[test]
fn awr_finish_needs_an_unambiguous_team_session_before_any_request() {
    let dir = TempDir::new("team-finish-target");
    let root = dir.path();
    let (base_url, rx, server) =
        spawn_finish_server(|body| json!({"receipt": checkpoint_receipt(body)}));
    setup_finish_team(root, &base_url);
    let store = open_team_companion(root);
    let finish = |args: &[&str]| {
        let mut cmd = vec!["finish", "--summary", "Rehearsed migration"];
        cmd.extend_from_slice(args);
        run_awr(root, &cmd, &[])
    };
    let direct = finish(&[
        "--work",
        "W",
        "--session",
        "remote-a",
        "--dry-run",
        "--json",
    ]);
    assert!(direct.status.success(), "{direct:?}");
    let direct: Value = serde_json::from_slice(&direct.stdout).unwrap();
    assert_eq!(direct["payload"]["args"]["session_id"], "remote-a");
    assert!(!finish(&["--work", "W"]).status.success());
    assert!(rx.try_recv().is_err());

    for (client, conversation, work, remote) in [
        ("codex", "a", "W", Some("remote-a")),
        ("claude", "b", "W", Some("remote-b")),
        ("codex", "c", "X", None),
    ] {
        store
            .upsert_binding(client, conversation, work, remote, "test")
            .unwrap();
    }
    for selectors in [
        &[][..],
        &["--work", "W"],
        &["--work", "W", "--session", "remote-missing"],
        &["--work", "X", "--session", "remote-b"],
        &["--work", "X"],
        &["--session", "c"],
        &["--work", "Y"],
    ] {
        for flags in [&["--dry-run"][..], &[]] {
            let args = [selectors, flags].concat();
            let rejected = finish(&args);
            assert!(!rejected.status.success(), "{args:?} {rejected:?}");
            assert!(
                String::from_utf8_lossy(&rejected.stderr).contains("--session"),
                "{args:?} {rejected:?}"
            );
            assert!(rx.try_recv().is_err(), "Team contacted for {args:?}");
        }
    }
    assert_eq!(store.list_active_bindings().unwrap().len(), 3);
    let selected = finish(&["--session", "remote-b", "--dry-run", "--json"]);
    let selected: Value = serde_json::from_slice(&selected.stdout).unwrap();
    assert_eq!(selected["work"], "W");
    assert_eq!(selected["session_id"], "remote-b");
    let live = finish(&["--work", "W", "--session", "a"]);
    assert!(live.status.success(), "{live:?}");
    let text = String::from_utf8(live.stdout).unwrap();
    assert!(text.contains("Progress published"), "{text}");
    assert!(text.contains("Team session remains open"), "{text}");
    assert!(!text.contains("Finished"), "{text}");
    for op in ["work.prepare", "session.inspect", "session.checkpoint"] {
        let (_, _, body) = rx.recv().unwrap();
        assert_eq!(body["op"], op);
        assert_eq!(body["work_id"], "W");
        assert_eq!(
            body.get("session_id")
                .unwrap_or(&body["args"]["session_id"]),
            "remote-a"
        );
    }
    server.join().unwrap();
    assert_eq!(
        store.get_binding("codex", "a").unwrap().unwrap().status,
        "ended"
    );
    assert_eq!(
        store.get_binding("claude", "b").unwrap().unwrap().status,
        "active"
    );
}

#[test]
fn awr_finish_inherits_only_unspecified_fields_from_the_inspected_checkpoint() {
    for (local_next, clear, expected_next, expected_loops) in [
        (None, false, "Test failover", json!(["Confirm backup"])),
        (
            Some("Retry migration"),
            false,
            "Retry migration",
            json!(["Confirm backup"]),
        ),
        (Some("Send report"), true, "Send report", json!([])),
    ] {
        let dir = TempDir::new("team-finish-inherit");
        let root = dir.path();
        let (base_url, rx, server) = spawn_finish_server_with_session(
            Some(json!({
                "session_id":"remote-a", "state":"active", "session_version":"17",
                "checkpoint_id":"saved", "contract_hash":"a".repeat(64),
                "contract_matches_current":true, "next_action":"Test failover",
                "open_loops":["Confirm backup"]
            })),
            3,
            checkpoint_receipt,
        );
        setup_finish_team(root, &base_url);
        let store = open_team_companion(root);
        store
            .upsert_binding("codex", "new-chat", "W", Some("remote-a"), "test")
            .unwrap();
        if let Some(next) = local_next {
            store
                .update_progress("codex", "new-chat", next, None, &[], clear)
                .unwrap();
        }
        let output = run_awr(
            root,
            &["finish", "--summary", "Rehearsed migration", "--json"],
            &[],
        );
        assert!(output.status.success(), "{output:?}");
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        server.join().unwrap();
        let calls: Vec<_> = rx.into_iter().map(|(_, _, body)| body).collect();
        assert_eq!(calls[0]["op"], "work.prepare");
        assert_eq!(calls[1]["op"], "session.inspect");
        assert_eq!(calls[2]["op"], "session.checkpoint");
        let args = &calls[2]["args"];
        assert_eq!(args["session_id"], "remote-a");
        assert_eq!(args["expected_session_version"], "17");
        assert_eq!(args["next_action"], expected_next);
        assert_eq!(args["open_loops"], expected_loops);
        assert_eq!(result["open_loops"], args["open_loops"]);
        assert_eq!(result["next_action"], args["next_action"]);
    }
}

#[test]
fn awr_finish_rejects_another_session_or_stale_checkpoint_before_writing() {
    for (session, contract, current) in [
        ("remote-b", "a", true),
        ("remote-a", "c", false),
        ("remote-a", "c", true),
    ] {
        let dir = TempDir::new("team-finish-stale");
        let root = dir.path();
        let (base_url, rx, server) = spawn_finish_server_with_session(
            Some(json!({
                "session_id":session, "state":"active", "session_version":"12",
                "checkpoint_id":"prior", "contract_hash":contract.repeat(64),
                "contract_matches_current":current, "next_action":"Check old contract",
                "open_loops":["Check old scope"]
            })),
            2,
            checkpoint_receipt,
        );
        setup_finish_team(root, &base_url);
        let store = open_team_companion(root);
        store
            .upsert_binding("codex", "new-chat", "W", Some("remote-a"), "test")
            .unwrap();
        let output = run_awr(
            root,
            &["finish", "--summary", "Rehearsed migration", "--json"],
            &[],
        );
        assert!(!output.status.success(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "SourceConflict");
        server.join().unwrap();
        assert!(rx.into_iter().all(|(path, _, _)| path.ends_with("/query")));
        assert_eq!(store.list_active_bindings().unwrap().len(), 1);
    }
}

#[test]
fn awr_finish_keeps_the_binding_active_if_team_does_not_confirm_this_checkpoint() {
    for lost_response in [true, false] {
        let dir = TempDir::new("team-finish-receipt");
        let root = dir.path();
        let (base_url, rx, server) = spawn_finish_server(move |body| {
            if lost_response {
                return Value::Null;
            }
            let mut receipt = checkpoint_receipt(body);
            receipt["data"]["session_id"] = json!("different-session");
            json!({"receipt": receipt})
        });
        setup_finish_team(root, &base_url);
        let store = open_team_companion(root);
        store
            .upsert_binding("codex", "a", "W", Some("remote-a"), "test")
            .unwrap();
        let live = run_awr(
            root,
            &["finish", "--summary", "Rehearsed migration", "--json"],
            &[],
        );
        assert!(!live.status.success(), "{live:?}");
        let error: Value = serde_json::from_slice(&live.stderr).unwrap();
        assert_eq!(
            error["code"],
            if lost_response {
                "TeamTransport"
            } else {
                "TeamResponseInvalid"
            }
        );
        server.join().unwrap();
        let (_, _, command) = rx.into_iter().last().unwrap();
        assert_eq!(command["op"], "session.checkpoint");
        assert_eq!(error["details"]["request_id"], command["request_id"]);
        assert_eq!(error["details"]["work"], command["work_id"]);
        assert_eq!(
            error["details"]["session_id"],
            command["args"]["session_id"]
        );
        assert!(
            error["details"]["next_action"]
                .as_str()
                .unwrap()
                .contains("command inspect")
        );
        let local = store.get_binding("codex", "a").unwrap().unwrap();
        assert_eq!(local.status, "active");
        assert!(local.last_published_ref.is_none());
    }
}

#[test]
fn awr_finish_does_not_close_a_conversation_updated_while_publishing() {
    for rebind in [true, false] {
        let dir = TempDir::new("team-finish-race");
        let root = dir.path();
        let path = root.to_path_buf();
        let (base_url, _rx, server) = spawn_finish_server(move |body| {
            assert_eq!(body["args"]["session_id"], "remote-a");
            let other = open_team_companion(&path);
            if rebind {
                other
                    .upsert_binding("codex", "a", "W", Some("remote-b"), "test")
                    .unwrap();
            } else {
                other
                    .update_progress(
                        "codex",
                        "a",
                        "Test rollback",
                        None,
                        &["Confirm backup".into()],
                        false,
                    )
                    .unwrap();
            }
            checkpoint_receipt(body)
        });
        setup_finish_team(root, &base_url);
        let store = open_team_companion(root);
        store
            .upsert_binding("codex", "a", "W", Some("remote-a"), "test")
            .unwrap();
        let live = run_awr(
            root,
            &["finish", "--summary", "Rehearsed migration", "--json"],
            &[],
        );
        assert!(live.status.success(), "{live:?}");
        let published: Value = serde_json::from_slice(&live.stdout).unwrap();
        assert_eq!(published["published"], true);
        assert_eq!(published["local_binding_status"], "changed");
        assert!(published["binding"].is_null());
        server.join().unwrap();
        let current = store.get_binding("codex", "a").unwrap().unwrap();
        assert_eq!(current.status, "active");
        assert!(current.last_published_ref.is_none());
        if rebind {
            assert_eq!(current.remote_session_id.as_deref(), Some("remote-b"));
        } else {
            assert_eq!(current.next_action.as_deref(), Some("Test rollback"));
            assert_eq!(current.open_loops, ["Confirm backup"]);
        }
    }
}

#[test]
fn stop_hook_blocks_dirty_work_with_finish_command_and_breaks_loop_after_two_blocks() {
    // Part A: Personal mode
    let dir = TempDir::new("stop-gate-personal");
    let root = dir.path();
    let _sha = setup_personal_project(root);

    let status: Value =
        serde_json::from_slice(&run_awr(root, &["status", "--json"], &[]).stdout).unwrap();
    let rev = status["project_revision"].to_string();
    let started: Value = serde_json::from_slice(
        &run_awr(
            root,
            &[
                "session",
                "start",
                "--work",
                "EXAMPLE-001",
                "--claim",
                "--agent",
                "claude-agent",
                "--provider",
                "claude",
                "--model",
                "test",
                "--expected-revision",
                &rev,
                "--json",
            ],
            &[],
        )
        .stdout,
    )
    .unwrap();
    let session_id = started["session"]["id"].as_str().unwrap();

    let bind = run_awr(
        root,
        &[
            "client",
            "bind",
            "--client",
            "claude",
            "--external-session",
            "weak-agent-1",
            "--work",
            "EXAMPLE-001",
            "--session",
            session_id,
            "--json",
        ],
        &[],
    );
    assert!(bind.status.success());

    // Create uncommitted dirty change
    fs::write(root.join("dirty.txt"), "uncommitted progress\n").unwrap();

    let stop_payload = |turn: &str| {
        json!({
            "session_id": "weak-agent-1",
            "cwd": root,
            "hook_event_name": "Stop",
            "turn_id": turn
        })
    };

    // Block 1
    let b1 = run_awr_hook(
        root,
        "claude",
        None,
        &stop_payload("t1"),
        &[("AWR_ENFORCE_LIFECYCLE", "1")],
    );
    assert!(b1.status.success());
    let b1_json: Value = serde_json::from_slice(&b1.stdout).unwrap();
    assert_eq!(
        b1_json["decision"],
        "block",
        "unexpected b1_json={b1_json}, stderr={}",
        String::from_utf8_lossy(&b1.stderr)
    );
    assert!(
        b1_json["reason"]
            .as_str()
            .unwrap()
            .contains("awr finish --work EXAMPLE-001 --summary")
    );

    // Block 2
    let b2 = run_awr_hook(
        root,
        "claude",
        None,
        &stop_payload("t2"),
        &[("AWR_ENFORCE_LIFECYCLE", "1")],
    );
    assert!(b2.status.success());
    let b2_json: Value = serde_json::from_slice(&b2.stdout).unwrap();
    assert_eq!(b2_json["decision"], "block");

    // Attempt 3: Loop breaker allows stop & records safety note
    let b3 = run_awr_hook(
        root,
        "claude",
        None,
        &stop_payload("t3"),
        &[("AWR_ENFORCE_LIFECYCLE", "1")],
    );
    assert!(b3.status.success());
    let b3_json: Value = serde_json::from_slice(&b3.stdout).unwrap();
    assert_ne!(b3_json["decision"], "block");
    assert_eq!(b3_json["awr"]["enforcement_loop_breaker"], true);
    assert_eq!(b3_json["awr"]["safety_note_recorded"], true);

    // Part B: Team-connected mode Stop enforcement + SessionEnd safety summary
    let team_dir = TempDir::new("stop-gate-team");
    let troot = team_dir.path();
    let _head = init_git_repo(troot);
    let short_sha = git(troot, &["rev-parse", "--short", "HEAD"]);
    let awr_dir = troot.join(".awr");
    fs::create_dir_all(awr_dir.join("team")).unwrap();
    let cred = awr_dir.join("team/dev.token");
    fs::write(&cred, "tok_stop_team\n").unwrap();
    fs::write(
        awr_dir.join("team-binding.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "authority_mode": "team_server",
            "project_id": "01M1STOPTEAM",
            "project_key": "demo",
            "mcp_url": "http://127.0.0.1:9/v1/projects/demo/mcp",
            "credential_file": cred.to_string_lossy()
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(
        run_awr(
            troot,
            &[
                "client",
                "bind",
                "--client",
                "claude",
                "--external-session",
                "team-weak-1",
                "--work",
                "AWR-LC-002",
                "--json"
            ],
            &[]
        )
        .status
        .success()
    );

    fs::write(troot.join("wip.txt"), "dirty team work\n").unwrap();
    let team_stop = json!({
        "session_id": "team-weak-1",
        "cwd": troot,
        "hook_event_name": "Stop"
    });

    for _ in 0..2 {
        let out = run_awr_hook(
            troot,
            "claude",
            Some("AWR-LC-002"),
            &team_stop,
            &[("AWR_ENFORCE_LIFECYCLE", "1")],
        );
        assert!(out.status.success());
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["decision"], "block");
        let reason = val["reason"].as_str().unwrap();
        assert!(reason.contains("awr finish --work AWR-LC-002 --summary"));
        assert!(reason.contains("awr team publish-checkpoint"));
    }

    // 3rd Stop breaks the loop
    let out3 = run_awr_hook(
        troot,
        "claude",
        Some("AWR-LC-002"),
        &team_stop,
        &[("AWR_ENFORCE_LIFECYCLE", "1")],
    );
    assert!(out3.status.success());
    let val3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_ne!(val3["decision"], "block");
    assert_eq!(val3["awr"]["enforcement_loop_breaker"], true);

    // SessionEnd records safety summary with short HEAD SHA in local-companion.db
    let session_end = json!({
        "session_id": "team-weak-1",
        "cwd": troot,
        "hook_event_name": "SessionEnd"
    });
    let end_out = run_awr_hook(troot, "claude", Some("AWR-LC-002"), &session_end, &[]);
    assert!(end_out.status.success());
    let end_val: Value = serde_json::from_slice(&end_out.stdout).unwrap();
    assert!(
        end_val["awr"]["hook_event"]["summary"]
            .as_str()
            .unwrap()
            .contains(&short_sha)
    );
    assert!(end_val["awr"]["safety_note_id"].is_string());
}

#[test]
fn git_hooks_install_run_and_uninstall_preserve_user_hooks() {
    let dir = TempDir::new("git-hooks");
    let root = dir.path();
    let _sha = setup_personal_project(root);

    let hooks_dir = root.join(".git/hooks");
    let post_commit_path = hooks_dir.join("post-commit");
    let pre_push_path = hooks_dir.join("pre-push");
    fs::write(
        &post_commit_path,
        "#!/bin/sh\necho \"user-custom-post-commit\"\n",
    )
    .unwrap();

    // 1. Preview install (without --accept) does not modify hooks
    let preview = run_awr(
        root,
        &["client", "git-hooks", "install", "--strict", "--json"],
        &[],
    );
    assert!(preview.status.success());
    let preview_json: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview_json["accepted"], false);
    assert!(!pre_push_path.exists());
    assert!(
        !fs::read_to_string(&post_commit_path)
            .unwrap()
            .contains("AWR MANAGED HOOK START")
    );

    // 2. Install with --accept preserves user content and adds marker blocks
    let installed = run_awr(
        root,
        &[
            "client",
            "git-hooks",
            "install",
            "--strict",
            "--accept",
            "--json",
        ],
        &[],
    );
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let post_content = fs::read_to_string(&post_commit_path).unwrap();
    assert!(post_content.contains("user-custom-post-commit"));
    assert!(post_content.contains("AWR MANAGED HOOK START"));
    assert!(post_content.contains("client git-hooks run post-commit"));

    let pre_content = fs::read_to_string(&pre_push_path).unwrap();
    assert!(pre_content.contains("AWR MANAGED HOOK START"));
    assert!(pre_content.contains("client git-hooks run pre-push --strict"));

    // 3. Start an active session so pre-push detects unclosed work
    let status: Value =
        serde_json::from_slice(&run_awr(root, &["status", "--json"], &[]).stdout).unwrap();
    let rev = status["project_revision"].to_string();
    assert!(
        run_awr(
            root,
            &[
                "session",
                "start",
                "--work",
                "EXAMPLE-001",
                "--claim",
                "--agent",
                "hook-agent",
                "--provider",
                "codex",
                "--model",
                "test",
                "--expected-revision",
                &rev,
                "--json",
            ],
            &[]
        )
        .status
        .success()
    );

    // 4. run post-commit always exits 0 and prints awr finish reminder
    let pc = run_awr(
        root,
        &["client", "git-hooks", "run", "post-commit", "--json"],
        &[],
    );
    assert!(pc.status.success());
    let pc_json: Value = serde_json::from_slice(&pc.stdout).unwrap();
    assert_eq!(pc_json["active_work"], "EXAMPLE-001");
    assert!(
        pc_json["finish_command"]
            .as_str()
            .unwrap()
            .contains("awr finish --work EXAMPLE-001")
    );

    // 5. run pre-push warn mode exits 0 with warning
    let pp_warn = run_awr(
        root,
        &["client", "git-hooks", "run", "pre-push", "--json"],
        &[],
    );
    assert!(pp_warn.status.success());
    let pp_warn_json: Value = serde_json::from_slice(&pp_warn.stdout).unwrap();
    assert_eq!(pp_warn_json["warning"], true);
    assert!(
        pp_warn_json["remediation"]
            .as_str()
            .unwrap()
            .contains("awr finish --work EXAMPLE-001")
    );

    // 6. run pre-push --strict exits 1 when unclosed work exists
    let pp_strict = run_awr(
        root,
        &[
            "client",
            "git-hooks",
            "run",
            "pre-push",
            "--strict",
            "--json",
        ],
        &[],
    );
    assert!(!pp_strict.status.success());
    let stderr_str = String::from_utf8_lossy(&pp_strict.stderr);
    assert!(stderr_str.contains("awr finish --work EXAMPLE-001"));

    // 7. After awr finish, pre-push --strict exits 0!
    assert!(
        run_awr(
            root,
            &["finish", "--summary", "Closed before push", "--json"],
            &[]
        )
        .status
        .success()
    );
    let pp_after = run_awr(
        root,
        &[
            "client",
            "git-hooks",
            "run",
            "pre-push",
            "--strict",
            "--json",
        ],
        &[],
    );
    assert!(
        pp_after.status.success(),
        "{}",
        String::from_utf8_lossy(&pp_after.stderr)
    );

    // 8. Uninstall --accept removes only AWR block and preserves user hook content
    let uninstalled = run_awr(
        root,
        &["client", "git-hooks", "uninstall", "--accept", "--json"],
        &[],
    );
    assert!(uninstalled.status.success());
    let post_after = fs::read_to_string(&post_commit_path).unwrap();
    assert!(post_after.contains("user-custom-post-commit"));
    assert!(!post_after.contains("AWR MANAGED HOOK START"));
    assert!(!pre_push_path.exists());
}
