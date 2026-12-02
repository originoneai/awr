use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;

struct TempDir(std::path::PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "awr-team-binding-test-{}-{}",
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

fn tempdir() -> std::io::Result<TempDir> {
    Ok(TempDir::new())
}

fn awr() -> &'static str {
    env!("CARGO_BIN_EXE_awr")
}

fn spawn_mock_team_server(
    expected_requests: usize,
) -> (
    String,
    mpsc::Receiver<(String, String, Value)>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock team server");
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = stream.read(&mut chunk).expect("read");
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
            let end = header_end.expect("headers");
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let req_line = head.lines().next().unwrap_or("");
            let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
            let auth = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .map(|l| l.split_once(':').unwrap().1.trim().to_string())
                .unwrap_or_default();
            let body: Value =
                serde_json::from_slice(&buf[end..end + content_len]).expect("json body");
            tx.send((path.clone(), auth, body.clone())).unwrap();

            let resp_json = if path.ends_with("/command") {
                json!({
                    "ok": true,
                    "protocol_version": 1,
                    "op": body["op"],
                    "request_id": body["request_id"],
                    "project_revision": 42
                })
            } else if body["op"] == "capabilities" {
                json!({
                    "protocol": "awr-team-workstream",
                    "protocol_version": 1,
                    "identity": {"actor_id": "alice", "client_id": "alice-cli"},
                    "queries": ["capabilities", "work.next"],
                    "commands": ["session.checkpoint"]
                })
            } else {
                json!({
                    "protocol_version": 1,
                    "project_revision": 42,
                    "data": {
                        "items": [
                            {
                                "work_id": "W-TEAM-1",
                                "title": "Shared Team Task",
                                "state": "ready",
                                "definition_state": "enabled"
                            }
                        ],
                        "next_cursor": null,
                        "resume": [],
                        "resume_truncated": false,
                        "identity": {"actor_id": "alice", "client_id": "alice-cli"},
                        "execution_authorized": false
                    }
                })
            };
            let body_bytes = serde_json::to_vec(&resp_json).unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_bytes.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body_bytes).unwrap();
        }
    });
    (format!("http://{addr}"), rx, handle)
}

fn write_team_binding(project: &Path, base_url: &str, token: &str) {
    let awr_dir = project.join(".awr");
    fs::create_dir_all(awr_dir.join("team")).unwrap();
    let cred_path = awr_dir.join("team/dev.token");
    fs::write(&cred_path, format!("{token}\n")).unwrap();
    let binding = json!({
        "version": 1,
        "authority_mode": "team_server",
        "project_id": "01M1TESTPROJECT",
        "project_key": "demo",
        "tenant_id": "org-1",
        "mcp_url": format!("{base_url}/v1/projects/demo/mcp"),
        "web_url": format!("{base_url}/projects/demo"),
        "actor_id": "alice",
        "client_id": "alice-cli",
        "credential_file": cred_path.to_string_lossy(),
        "workstream_id": "01M1WS"
    });
    fs::write(
        awr_dir.join("team-binding.json"),
        serde_json::to_string_pretty(&binding).unwrap(),
    )
    .unwrap();
}

#[test]
fn team_binding_routes_team_cli_and_honest_status_without_remote_flag() {
    let dir = tempdir().unwrap();
    let (base_url, rx, server) = spawn_mock_team_server(4);
    write_team_binding(dir.path(), &base_url, "tok_secret_123");

    // 1. `awr status --json` succeeds honestly even with no local state.db
    let out = Command::new(awr())
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status_val["ok"], true);
    assert_eq!(status_val["authority_mode"], "team_connected");
    assert_eq!(status_val["team_binding"]["project_key"], "demo");

    // 2. `awr team status --json` verifies live service connectivity without --remote
    let out = Command::new(awr())
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "team",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let team_status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(team_status["authority_mode"], "team_connected");
    assert_eq!(team_status["live"]["connected"], true);
    assert_eq!(team_status["live"]["query_count"], 2);

    // 3. `awr team work next --json` works without --remote
    let out = Command::new(awr())
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "team",
            "work",
            "next",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let next_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(next_val["data"]["items"][0]["work_id"], "W-TEAM-1");

    // 4. `awr team query --body` hits /query
    let out = Command::new(awr())
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "team",
            "query",
            "--body",
            r#"{"protocol_version":1,"op":"work.next"}"#,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 5. `awr team command --body` hits /command
    let out = Command::new(awr())
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "team",
            "command",
            "--body",
            r#"{"protocol_version":1,"request_id":"req-1","op":"session.checkpoint"}"#,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cmd_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cmd_val["ok"], true);
    assert_eq!(cmd_val["request_id"], "req-1");

    server.join().unwrap();
    let reqs: Vec<_> = rx.try_iter().collect();
    assert_eq!(reqs.len(), 4);
    assert!(
        reqs.iter()
            .all(|(_, auth, _)| auth == "Bearer tok_secret_123")
    );
    assert_eq!(reqs[0].0, "/v1/projects/demo/query");
    assert_eq!(reqs[3].0, "/v1/projects/demo/command");
}

#[test]
fn personal_project_without_team_binding_reports_personal_mode() {
    let dir = tempdir().unwrap();
    let out = Command::new(awr())
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "team",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["authority_mode"], "personal");
    assert!(val["team_binding"].is_null());

    // Calling `awr team work next` without --remote and without binding fails cleanly
    let out = Command::new(awr())
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "team",
            "work",
            "next",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn team_connected_ready_doctor_and_context_compile_do_not_hit_fenced_state_db() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_team_binding(&root, "http://127.0.0.1:9", "tok_ready_doc_ctx");

    for args in [
        vec!["ready", "--json"],
        vec!["doctor", "--json"],
        vec!["context", "compile", "--json"],
    ] {
        let mut full = vec!["--project", root.to_str().unwrap()];
        full.extend(args.iter().copied());
        let out = Command::new(awr()).args(&full).output().unwrap();
        assert!(
            out.status.success(),
            "cmd {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["ok"], true, "{args:?}: {val}");
        assert_eq!(val["authority_mode"], "team_connected", "{args:?}: {val}");
    }

    // Offline graceful fallback when remote Team server is unreachable
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "team",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["authority_mode"], "team_connected");
    assert_eq!(val["live"]["connected"], false);
    assert_eq!(val["live"]["offline_fallback"], true);

    // Explicit AWR_MODE=personal switches to personal view without moving team-binding.json
    let out = Command::new(awr())
        .env("AWR_MODE", "personal")
        .args([
            "--project",
            root.to_str().unwrap(),
            "team",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["authority_mode"], "personal");
    assert!(val["team_binding"].is_null());
}
