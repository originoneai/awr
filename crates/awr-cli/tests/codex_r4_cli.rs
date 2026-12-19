#![allow(dead_code, unused_imports)]
// Reuse only the local Git, companion and HTTP test harness from codex_r3_cli.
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
fn check(kind: &str, expected: &str) {
    let dir = TempProject::new("r4");
    let head = init_git(dir.path());
    let other = if head.starts_with("d") {
        "e".repeat(40)
    } else {
        "d".repeat(40)
    };
    let rec = json!({"protocol_version":1,"project_revision":"9","data":{"items":[{"session_id":"s1","state":"active"}],"current_contract_hash":CONTRACT_HASH}});
    let mut obs = json!({"work_id":"W-1","session":{"id":"s1","state":"active"},
        "checkpoint":{"id":"old","contract_matches_current":false,"head_sha":other},
        "observed_at_unix_ms":1_700_000_000_000i64,"execution_authorized":false,
        "guidance":{"code":"resume","action":{"note":"Continue"}}});
    let current = json!({"state":"active","head_sha":head,"contract_matches_current":true});
    let divergent = json!({"state":"active","head_sha":other,"contract_matches_current":true});
    let stale = json!({"state":"active","head_sha":other,"contract_matches_current":false});
    let withdrawn = json!({"state":"invalidated","head_sha":other,"contract_matches_current":true});
    let summary = match kind {
        "mixed" => {
            obs["delivery"] = current.clone();
            obs["delivery_candidate"] = stale.clone();
            obs["pr_deliveries"] = json!([withdrawn, stale, current]);
            None
        }
        "conflict" => {
            obs["delivery_candidate"] = current;
            obs["delivery"] = withdrawn;
            obs["pr_deliveries"] = json!([stale, divergent]);
            None
        }
        "unknown" => {
            obs["delivery"] = json!({"head_sha":head});
            obs["pr_deliveries"] = json!([withdrawn, stale]);
            None
        }
        "explicit_stale" => {
            obs["checkpoint"] = json!({"id":"new","contract_matches_current":true});
            obs["delivery_candidate"] = stale.clone();
            obs["pr_deliveries"] = json!([stale, withdrawn]);
            None
        }
        "nested" => Some(format!(
            "(commit: {head})(commit: partial (commit: partial (commit: {other}))"
        )),
        "adjacent" => Some(format!(
            "(commit: {})(commit: {head})(commit: {other})",
            &head[..8]
        )),
        "malformed" => Some(format!(
            "(commit: nope)(commit: (commit: (commit: {}) (commit: 123)(commit: open",
            head.to_uppercase()
        )),
        "truncated" => Some(format!(
            "(commit: 123456)(commit: {} (commit: 未完成",
            &head[..8]
        )),
        "checkpoint" => {
            obs["checkpoint"] = json!({"id":"new","contract_matches_current":true,"progress":{"summary":format!("(commit: {head}) (commit: ? (commit: {other})")}});
            None
        }
        _ => unreachable!(),
    };
    if let Some(text) = summary {
        obs["progress"] =
            json!({"contract_matches_current":true,"origin":{"session_id":"s1"},"summary":text});
    }
    let (base, _, server) = spawn_scripted_server(vec![
        MockAction::Json(200, rec),
        MockAction::Json(
            200,
            json!({"protocol_version":1,"project_revision":"9","data":obs}),
        ),
    ]);
    write_team_binding(dir.path(), &base, "local-fixture");
    open_profile_companion(dir.path())
        .upsert_binding("codex", "round4", "W-1", Some("s1"), "codex")
        .unwrap();
    let out = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
    server.join().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let sync = &result["workspace_provenance"]["remote_code_synced"];
    eprintln!(
        "{} {} synced={}",
        kind, result["workspace_sync_status"], sync
    );
    assert_eq!(result["workspace_sync_status"], expected);
    assert_eq!(sync, &json!(expected == "clean_matches_checkpoint"));
}
#[test]
fn mixed() {
    check("mixed", "clean_matches_checkpoint")
}
#[test]
fn conflict() {
    check("conflict", "clean_remote_commit_conflict")
}
#[test]
fn unknown() {
    check("unknown", "clean_remote_commit_unknown")
}
#[test]
fn explicit_stale() {
    check("explicit_stale", "clean_remote_commit_unknown")
}
#[test]
fn nested() {
    check("nested", "clean_remote_commit_conflict")
}
#[test]
fn adjacent() {
    check("adjacent", "clean_remote_commit_conflict")
}
#[test]
fn malformed() {
    check("malformed", "clean_matches_checkpoint")
}
#[test]
fn truncated() {
    check("truncated", "clean_remote_commit_unknown")
}
#[test]
fn checkpoint() {
    check("checkpoint", "clean_remote_commit_conflict")
}
