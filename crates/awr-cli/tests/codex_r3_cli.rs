#![allow(unused_imports, dead_code)]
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
fn recover_case(kind: &str) -> Value {
    let dir = TempProject::new("r2-recover");
    let head = init_git(dir.path());
    let other = if head.starts_with('c') {
        "d".repeat(40)
    } else {
        "c".repeat(40)
    };
    let rec = json!({"protocol_version":1,"project_revision":"21","data":{
        "items":[{"session_id":"SES-R2","state":"active"}],"current_contract_hash":CONTRACT_HASH}});
    let mut obs = json!({"protocol_version":1,"project_revision":"21","data":{
        "work_id":"W-1","session":{"id":"SES-R2","state":"active"},
        "checkpoint":{"id":"c-r2","contract_matches_current":true},
        "observed_at_unix_ms":1_700_000_000_000i64,"execution_authorized":false,
        "guidance":{"code":"resume","action":{"note":"Continue work"}}
    }});
    let mut pr = json!({"id":"prior","contract_matches_current":true,"state":"invalidated","head_sha":head,"submitted":true,"approved":false,"merged":false});

    pr["state"] = json!("active");
    match kind {
        "fresh-pr" => {
            obs["data"]["checkpoint"]["contract_matches_current"] = json!(false);
            obs["data"]["pr_deliveries"] = json!([pr]);
        }
        "stale-checkpoint-conflict" => {
            obs["data"]["checkpoint"]["contract_matches_current"] = json!(false);
            obs["data"]["progress"] = json!({"contract_matches_current":true,"origin":{"session_id":"SES-R2"},"summary":format!("(commit: {head})")});
            pr["head_sha"] = json!(other);
            obs["data"]["pr_deliveries"] = json!([pr]);
        }
        "bad-delivery" => {
            pr["state"] = json!("invalidated");
            obs["data"]["delivery"] = pr;
        }
        "third" => {
            obs["data"]["progress"] = json!({"contract_matches_current":true,"origin":{"session_id":"SES-R2"},"summary":format!("(commit: {head}) (commit: {}) (commit: {other})",&head[..9])});
        }
        "incomplete-then-valid" => {
            obs["data"]["progress"] = json!({"contract_matches_current":true,"origin":{"session_id":"SES-R2"},"summary":format!("Originally (commit: {head}). Revision (commit: unfinished. Corrected (commit: {other})")});
        }
        "two-pr" => {
            obs["data"]["pr_deliveries"] =
                json!([pr,{"state":"active","head_sha":other,"contract_matches_current":true}]);
        }
        _ => panic!(),
    }
    let (base, _, srv) =
        spawn_scripted_server(vec![MockAction::Json(200, rec), MockAction::Json(200, obs)]);
    write_team_binding(dir.path(), &base, "local-fixture");
    open_profile_companion(dir.path())
        .upsert_binding("codex", "cx-review", "W-1", Some("SES-R2"), "codex")
        .unwrap();
    let out = run_awr(dir.path(), &["team", "recover", "W-1", "--json"], &[]);
    srv.join().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    eprintln!(
        "{kind} status={} synced={} source={}",
        v["workspace_sync_status"],
        v["workspace_provenance"]["remote_code_synced"],
        v["workspace_provenance"]["remote_commit_source"]
    );
    v
}

#[test]
fn r3_current_pr_survives_unrelated_stale_checkpoint() {
    assert_eq!(
        recover_case("fresh-pr")["workspace_provenance"]["remote_code_synced"],
        true
    );
}
#[test]
fn r3_current_progress_and_current_pr_disagree() {
    assert_eq!(
        recover_case("stale-checkpoint-conflict")["workspace_sync_status"],
        "clean_remote_commit_conflict"
    );
}
#[test]
fn r3_invalidated_delivery_control() {
    assert_eq!(
        recover_case("bad-delivery")["workspace_provenance"]["remote_code_synced"],
        false
    );
}
#[test]
fn r3_active_pr_conflict_control() {
    assert_eq!(
        recover_case("two-pr")["workspace_sync_status"],
        "clean_remote_commit_conflict"
    );
}
#[test]
fn r3_third_marker_control() {
    assert_eq!(
        recover_case("third")["workspace_sync_status"],
        "clean_remote_commit_conflict"
    );
}
#[test]
fn r3_incomplete_marker_must_not_swallow_later_complete_marker() {
    assert_eq!(
        recover_case("incomplete-then-valid")["workspace_provenance"]["remote_code_synced"],
        false
    );
}
