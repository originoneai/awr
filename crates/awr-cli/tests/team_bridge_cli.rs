use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;

fn awr() -> &'static str {
    env!("CARGO_BIN_EXE_awr")
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("awr-team-bridge-test-{}-{}", std::process::id(), n));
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

fn spawn_command_server(
    expected_requests: usize,
    mismatched_receipt: bool,
) -> (
    String,
    mpsc::Receiver<(String, String, Value)>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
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

            let resp = if path.ends_with("/planning/suggest") {
                json!({
                    "protocol": "awr-team-planning-command-v1",
                    "op": "planning.propose",
                    "request_id": body["request_id"],
                    "result": {
                        "suggestion_id": "SUG-1001"
                    }
                })
            } else if path.ends_with("/query") && body["op"] == "work.prepare" {
                json!({
                    "protocol_version": 1,
                    "workstream_id": "01J00000000000000000000001",
                    "authority_version": "2",
                    "coordinator_epoch": "epoch-bridge-1",
                    "project_revision": "99",
                    "data": {
                        "work_id": body["work_id"],
                        "contract_hash": "a".repeat(64),
                        "ownership_version": "1",
                        "context_hash": "b".repeat(64),
                        "runtime": { "state": "open", "work_version": "3" }
                    }
                })
            } else if path.ends_with("/query") && body["op"] == "session.inspect" {
                json!({
                    "protocol_version": 1,
                    "project_revision": "99",
                    "data": {
                        "items": [{
                            "session_id": body["session_id"],
                            "contract_matches_current": true,
                            "contract_hash": "a".repeat(64),
                            "next_action": "Repeat the release rehearsal",
                            "open_loops": ["Confirm the release calendar"],
                            "state": "active",
                            "session_version": "4"
                        }]
                    }
                })
            } else {
                json!({
                    "ok": true,
                    "op": body["op"],
                    "request_id": body["request_id"],
                    "project_revision": "100",
                    "data": {
                        "session_id": if mismatched_receipt { json!("other") } else { body["args"]["session_id"].clone() },
                        "session_version": "5"
                    }
                })
            };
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

fn setup_project(root: &Path, base_url: &str) {
    let awr_dir = root.join(".awr");
    fs::create_dir_all(awr_dir.join("team")).unwrap();
    let cred = awr_dir.join("team/dev.token");
    fs::write(&cred, "tok_bridge_456\n").unwrap();
    fs::write(
        awr_dir.join("team-binding.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "authority_mode": "team_server",
            "project_id": "01M1BRIDGE",
            "project_key": "demo",
            "mcp_url": format!("{base_url}/v1/projects/demo/mcp"),
            "credential_file": cred.to_string_lossy(),
            "workstream_id": "01J00000000000000000000002"
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn publish_checkpoint_inherits_the_exact_sessions_progress_and_checks_its_receipt() {
    for mismatch in [true, false] {
        let dir = TempDir::new();
        let root = dir.path().canonicalize().unwrap();
        let (base_url, rx, server) = spawn_command_server(3, mismatch);
        setup_project(&root, &base_url);
        let run = |args: &[&str]| {
            Command::new(awr())
                .env("AWR_LOCAL_WEB", "0")
                .env_remove("AWR_TEAM_BINDING_FILE")
                .env_remove("AWR_MODE")
                .arg("--project")
                .arg(&root)
                .args(args)
                .args(["--client", "codex", "--external-session", "new", "--json"])
                .output()
                .unwrap()
        };
        let linked = run(&[
            "client",
            "bind",
            "--work",
            "release",
            "--session",
            "01J123456789ABCDEFGHJKMNPQ",
        ]);
        assert!(linked.status.success(), "{linked:?}");
        let published = run(&["team", "publish-checkpoint", "--request-id", "followup"]);
        assert_eq!(published.status.success(), !mismatch, "{published:?}");
        if mismatch {
            let error: Value = serde_json::from_slice(&published.stderr).unwrap();
            assert_eq!(error["code"], "TeamResponseInvalid");
            assert_eq!(error["details"]["request_id"], "followup");
        }
        let shown: Value = serde_json::from_slice(&run(&["client", "show"]).stdout).unwrap();
        assert_eq!(shown["binding"]["status"], "active");
        assert_eq!(
            shown["binding"]["last_published_ref"].as_str(),
            (!mismatch).then_some("followup")
        );
        server.join().unwrap();
        let requests: Vec<_> = rx.try_iter().map(|(_, _, body)| body).collect();
        assert!(requests[0].get("workstream_id").is_none());
        assert_eq!(requests[1]["workstream_id"], "01J00000000000000000000001");
        assert_eq!(requests[2]["workstream_id"], requests[1]["workstream_id"]);
        assert_eq!(
            requests[2]["args"]["next_action"],
            "Repeat the release rehearsal"
        );
        assert_eq!(
            requests[2]["args"]["open_loops"],
            json!(["Confirm the release calendar"])
        );
    }
}

#[test]
fn publish_checkpoint_and_promote_bridge_local_companion_to_team_server() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap();
    let (base_url, rx, server) = spawn_command_server(4, false);
    setup_project(&root, &base_url);

    // 1. Bind & save local progress
    assert!(
        Command::new(awr())
            .args([
                "--project",
                root.to_str().unwrap(),
                "client",
                "bind",
                "--client",
                "codex",
                "--external-session",
                "cx-1",
                "--work",
                "AWR-PPD-010",
                "--json"
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(awr())
            .args([
                "--project",
                root.to_str().unwrap(),
                "client",
                "progress",
                "--client",
                "codex",
                "--external-session",
                "cx-1",
                "--next-action",
                "Run PG17 tests",
                "--digest",
                "Implemented periodic update queries",
                "--open-loop",
                "check cursor pagination",
                "--json"
            ])
            .status()
            .unwrap()
            .success()
    );

    // 2. Dry-run publish-checkpoint (no network call)
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "team",
            "publish-checkpoint",
            "--client",
            "codex",
            "--external-session",
            "cx-1",
            "--session",
            "01M1REMOTESESS",
            "--request-id",
            "req-ckpt-1",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let dry: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["payload"]["op"], "session.checkpoint");
    assert_eq!(
        dry["payload"]["args"]["progress"]["summary"],
        "Implemented periodic update queries"
    );

    // 3. Live publish-checkpoint -> /command
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "team",
            "publish-checkpoint",
            "--client",
            "codex",
            "--external-session",
            "cx-1",
            "--session",
            "01M1REMOTESESS",
            "--request-id",
            "req-ckpt-1",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pub_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(pub_val["published"], true);
    assert_eq!(pub_val["binding"]["last_published_ref"], "req-ckpt-1");

    // 4. Add personal scratch item & promote it to Team
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "personal",
            "add",
            "--title",
            "Add index on periodic_updates(project_id, created_at)",
            "--body",
            "Noticed sequential scan during local profiling.",
            "--work",
            "AWR-PPD-010",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let added: Value = serde_json::from_slice(&out.stdout).unwrap();
    let item_id = added["item"]["id"].as_str().unwrap().to_string();

    // Dry-run promote
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "team",
            "promote",
            &item_id,
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let dry_p: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(dry_p["dry_run"], true);
    assert_eq!(dry_p["endpoint"], "planning/suggest");
    assert_eq!(
        dry_p["payload"]["affected_work_keys"],
        json!(["AWR-PPD-010"])
    );
    assert!(
        dry_p["payload"]["rationale"]
            .as_str()
            .unwrap()
            .contains("Add index on periodic_updates")
    );

    // Live promote
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "team",
            "promote",
            &item_id,
            "--request-id",
            "req-prom-1",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let prom_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(prom_val["promoted"], true);
    assert_eq!(prom_val["promoted_ref"], "SUG-1001");
    assert_eq!(prom_val["item"]["status"], "promoted");

    // Duplicate promote must fail cleanly
    let dup = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "team",
            "promote",
            &item_id,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!dup.status.success());

    // 5. `awr status --json` includes local_companion summary
    let out = Command::new(awr())
        .args(["--project", root.to_str().unwrap(), "status", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let st: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(st["authority_mode"], "team_connected");
    assert_eq!(st["local_companion"]["active_bindings"], 1);
    assert_eq!(st["local_companion"]["promoted_notes"], 1);

    server.join().unwrap();
    let reqs: Vec<_> = rx.try_iter().collect();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[0].0, "/v1/projects/demo/query");
    assert_eq!(reqs[0].2["op"], "work.prepare");
    assert_eq!(reqs[1].0, "/v1/projects/demo/query");
    assert_eq!(reqs[1].2["op"], "session.inspect");
    assert_eq!(reqs[2].0, "/v1/projects/demo/command");
    assert_eq!(reqs[2].2["op"], "session.checkpoint");
    assert_eq!(reqs[2].2["expected_project_revision"], "99");
    assert_eq!(reqs[2].2["expected_authority_version"], "2");
    assert_eq!(reqs[2].2["expected_ownership_version"], "1");
    assert_eq!(reqs[2].2["args"]["session_id"], "01M1REMOTESESS");
    assert_eq!(reqs[2].2["args"]["expected_session_version"], "4");
    assert_eq!(reqs[2].2["args"]["context_hash"], "b".repeat(64));
    assert_eq!(reqs[2].2["args"]["next_action"], "Run PG17 tests");
    assert_eq!(
        reqs[2].2["args"]["open_loops"],
        json!(["check cursor pagination"])
    );
    assert_eq!(
        reqs[2].2["args"]["progress"]["summary"],
        "Implemented periodic update queries"
    );
    assert_eq!(reqs[3].0, "/v1/projects/demo/planning/suggest");
    assert_eq!(reqs[3].2["protocol_version"], 1);
    assert_eq!(reqs[3].2["request_id"], "req-prom-1");
    assert_eq!(reqs[3].2["affected_work_keys"], json!(["AWR-PPD-010"]));
    assert!(
        reqs.iter()
            .all(|(_, auth, _)| auth == "Bearer tok_bridge_456")
    );
}
