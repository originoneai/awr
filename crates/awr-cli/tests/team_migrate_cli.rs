use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_personal_project() -> TempDir {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "awr-team-migrate-cli-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(dir.join(".awr")).unwrap();
    fs::write(
        dir.join("GOALS.md"),
        "# G-1: Launch Team GA\n\n- status: active\n- success: Personal projects migrate with provenance\n",
    )
    .unwrap();
    fs::write(
        dir.join("work-ledger.yaml"),
        r#"work_items:
  - id: W-1
    title: Foundation schema
    status: completed
    goal: G-1
    acceptance:
      - Schema passes tests
  - id: W-2
    title: Migration preview
    status: in_progress
    goal: G-1
    depends_on:
      - W-1
    acceptance:
      - Preview is read-only and deterministic
  - id: W-3
    title: Follow-up cleanup
    status: planned
    goal: G-1
    acceptance:
      - Cleanup finishes
"#,
    )
    .unwrap();
    fs::write(
        dir.join(".awr/project.toml"),
        r#"[project]
name = "Personal Migration Fixture"
external_key = "mig-fixture"

[[sources]]
domain = "goal"
role = "primary"
path = "GOALS.md"
adapter = "markdown-heading-v1"

[[sources]]
domain = "ledger"
role = "primary"
path = "work-ledger.yaml"
adapter = "yaml-ledger-v1"
"#,
    )
    .unwrap();
    TempDir(dir)
}

fn awr(project: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_awr"));
    cmd.env("AWR_TEAM_ENABLED", "1")
        .arg("--project")
        .arg(&project.0);
    cmd
}

fn spawn_mock_team_server(seen: Arc<Mutex<BTreeMap<String, Value>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&buf[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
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
            let Some(end) = header_end else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("")
                .to_string();
            let body: Value =
                serde_json::from_slice(&buf[end..end + content_len]).unwrap_or(json!({}));

            let (status, resp) = if path == "/v1/projects/team-target/query" {
                match body.get("op").and_then(Value::as_str) {
                    Some("workstreams.list") => (
                        200,
                        json!({ "ok": true, "data": { "items": [{ "workstream_id": "ws-1", "external_key": "main" }] } }),
                    ),
                    Some("work.list") => (200, json!({ "ok": true, "data": { "items": [] } })),
                    _ => (400, json!({ "code": "InvalidInput" })),
                }
            } else if path == "/v1/projects/team-target/planning/suggest" {
                let req_id = body["request_id"].as_str().unwrap_or("").to_string();
                let mut map = seen.lock().unwrap();
                if let Some(prev) = map.get(&req_id) {
                    if prev == &body {
                        (
                            200,
                            json!({ "ok": true, "replayed": true, "result": { "suggestion_id": "sug-1" } }),
                        )
                    } else {
                        (
                            409,
                            json!({ "code": "Conflict", "message": "divergent payload for request_id" }),
                        )
                    }
                } else {
                    map.insert(req_id, body);
                    (
                        200,
                        json!({ "ok": true, "replayed": false, "result": { "suggestion_id": "sug-1" } }),
                    )
                }
            } else {
                (404, json!({ "code": "NotFound" }))
            };

            let payload = resp.to_string();
            let http = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            let _ = stream.write_all(http.as_bytes());
        }
    });
    format!("http://{addr}")
}

#[test]
fn cli_team_migrate_dry_run_bundle_and_idempotent_apply() {
    let proj = temp_personal_project();
    let bundle_dir = proj.0.join("exported-bundle");

    // 1) Default dry-run with --work W-2 pulls W-1 via dependency closure, writes bundle, and never creates .awr/state.db.
    let dry = awr(&proj)
        .args([
            "--json",
            "team",
            "migrate",
            "--work",
            "W-2",
            "--export-bundle",
            bundle_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(!proj.0.join(".awr/state.db").exists());
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["mode"], "dry_run");
    assert_eq!(dry_json["applied"], false);
    assert_eq!(
        dry_json["plan"]["selected_works"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        dry_json["plan"]["excluded_works"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        dry_json["plan"]["trust_guarantees"]["grants_completion_receipt"],
        false
    );
    assert!(bundle_dir.join("manifest.json").is_file());
    assert!(bundle_dir.join("provenance.json").is_file());
    assert!(bundle_dir.join("sources/work-ledger.yaml").is_file());

    // 2) Apply twice against mock Team server -> first creates, second replays idempotently.
    let seen = Arc::new(Mutex::new(BTreeMap::new()));
    let team_url = spawn_mock_team_server(seen);
    let token = "awr1.mig-cli.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    let apply1 = awr(&proj)
        .env("AWR_TEAM_TOKEN", token)
        .args([
            "--json",
            "team",
            "migrate",
            "--work",
            "W-2",
            "--team-url",
            &team_url,
            "--project-key",
            "team-target",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        apply1.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&apply1.stderr)
    );
    let a1: Value = serde_json::from_slice(&apply1.stdout).unwrap();
    assert_eq!(a1["applied"], true);
    assert_eq!(a1["replayed"], false);
    assert_eq!(a1["batches"][0]["suggestion_id"], "sug-1");

    let apply2 = awr(&proj)
        .env("AWR_TEAM_TOKEN", token)
        .args([
            "--json",
            "team",
            "migrate",
            "--work",
            "W-2",
            "--team-url",
            &team_url,
            "--project-key",
            "team-target",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        apply2.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&apply2.stderr)
    );
    let a2: Value = serde_json::from_slice(&apply2.stdout).unwrap();
    assert_eq!(a2["applied"], true);
    assert_eq!(a2["replayed"], true);
    assert_eq!(a1["plan"]["idempotency_key"], a2["plan"]["idempotency_key"]);
}
