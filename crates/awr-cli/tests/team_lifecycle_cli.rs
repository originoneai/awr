use awr_store::companion::OutboxEntryDraft;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

#[path = "support/team_companion.rs"]
mod team_companion;
use team_companion::open_team_companion;

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unique_temp(prefix: &str) -> TempDir {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn awr(project: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_awr"));
    cmd.env("AWR_LOCAL_WEB", "0")
        .env("AWR_TEAM_ENABLED", "1")
        .env_remove("AWR_MODE")
        .env_remove("AWR_TEAM_BINDING_FILE")
        .arg("--project")
        .arg(project);
    cmd
}

fn write_team_binding(root: &Path, mcp_url: &str, cred_rel: &str, token: &str) {
    let cred_path = root.join(cred_rel);
    if let Some(parent) = cred_path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&cred_path, format!("{token}\n")).unwrap();
    fs::create_dir_all(root.join(".awr")).unwrap();
    let binding = json!({
        "version": 1,
        "authority_mode": "team_server",
        "project_id": "PRJ-LIFE",
        "project_key": "life-demo",
        "tenant_id": "tenant-life",
        "mcp_url": mcp_url,
        "web_url": "http://127.0.0.1:7390/projects/life-demo",
        "actor_id": "alice",
        "client_id": "cli-alice",
        "credential_file": cred_rel,
        "workstream_id": "WS-MAIN"
    });
    fs::write(
        root.join(".awr/team-binding.json"),
        serde_json::to_string_pretty(&binding).unwrap(),
    )
    .unwrap();
}

#[test]
fn default_profile_matches_the_existing_cli_key_and_isolates_other_bindings_and_projects() {
    let dir = unique_temp("awr-team-profile");
    write_team_binding(
        &dir.0,
        "https://team.example/v1/projects/life-demo/mcp",
        ".awr/team/join-life.token",
        "tok-life-123",
    );
    // Pin the key already used by the CLI with a canonical root on each platform.
    let expected = if cfg!(windows) {
        "12ae87e303007a7a9fdb8ae1261dd3e6097adb54cb8be7457081734828c8f73b"
    } else {
        "fca245a4c8c0ba54e61417554df8f18d6a6363165a3aedaf1bf9319a990e7a85"
    };
    let ordinary = open_team_companion(&dir.0);
    assert_eq!(ordinary.profile_name(), expected);
    ordinary
        .add_note("Private", "One project only", None, "note")
        .unwrap();
    drop(ordinary);
    let canonical = dir.0.canonicalize().unwrap();
    assert_eq!(open_team_companion(&canonical).profile_name(), expected);

    let note_count = |path: &str| {
        let output = awr(&dir.0)
            .env("AWR_TEAM_BINDING_FILE", path)
            .args(["team", "leave", "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let preview: Value = serde_json::from_slice(&output.stdout).unwrap();
        preview["companion"]["team_scoped_notes_count"]
            .as_u64()
            .unwrap()
    };
    let default = ".awr/team-binding.json";
    let other = ".awr/second-binding.json";
    fs::copy(dir.0.join(default), dir.0.join(other)).unwrap();
    assert_eq!(note_count(default), 1);
    assert_eq!(note_count(other), 0);
    let mut project: Value =
        serde_json::from_slice(&fs::read(dir.0.join(default)).unwrap()).unwrap();
    project["project_id"] = json!("PRJ-OTHER");
    fs::write(dir.0.join(default), project.to_string()).unwrap();
    assert_eq!(note_count(default), 0);
}

#[test]
fn team_leave_cli_dry_run_outbox_gate_and_notes_preservation() {
    let dir = unique_temp("awr-team-leave-cli");
    write_team_binding(
        &dir.0,
        "https://team.example/v1/projects/life-demo/mcp",
        ".awr/team/join-life.token",
        "tok-life-123",
    );
    fs::write(dir.0.join(".awr/team/extra-cache.json"), "{}\n").unwrap();

    // Seed a private Team-scoped note and a pending outbox command.
    let store = open_team_companion(&dir.0);
    store
        .add_note(
            "Private retro note",
            "Keep this note after leaving Team",
            Some("W-1"),
            "note",
        )
        .unwrap();
    store
        .enqueue_outbox(&OutboxEntryDraft {
            request_id: "req-leave-1".into(),
            project_key: "life-demo".into(),
            actor_id: Some("alice".into()),
            client_id: Some("cli-alice".into()),
            work_id: "W-1".into(),
            session_id: Some("S-1".into()),
            op: "session.checkpoint".into(),
            semantic_summary: "unsynced local checkpoint".into(),
            payload: json!({
                "protocol_version": 1,
                "request_id": "req-leave-1",
                "op": "session.checkpoint",
                "work_id": "W-1",
            }),
            expected_versions: json!({}),
            ttl_ms: None,
        })
        .unwrap();
    drop(store);

    // 1. Default preview reports blocked_by_unsynced and touches nothing.
    let preview = awr(&dir.0)
        .args(["team", "leave", "--json"])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "preview stderr: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_json: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview_json["mode"], "dry_run");
    assert_eq!(preview_json["applied"], false);
    assert_eq!(preview_json["blocked_by_unsynced"], true);
    assert_eq!(preview_json["remote_data_untouched"], true);
    assert_eq!(preview_json["companion"]["unsynced_outbox_count"], 1);
    assert!(dir.0.join(".awr/team-binding.json").is_file());

    // 2. --accept without --discard-unsynced fails closed.
    let blocked = awr(&dir.0)
        .args(["team", "leave", "--accept", "--json"])
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    let err_json: Value = serde_json::from_slice(&blocked.stderr).unwrap();
    assert_eq!(err_json["code"], "UnsyncedOutboxBlocked");
    assert!(dir.0.join(".awr/team-binding.json").is_file());

    // 3. --accept --discard-unsynced --purge-cache unbinds cleanly and keeps private notes by default.
    let applied = awr(&dir.0)
        .args([
            "team",
            "leave",
            "--accept",
            "--discard-unsynced",
            "--purge-cache",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        applied.status.success(),
        "applied stderr: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json: Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(applied_json["ok"], true);
    assert_eq!(applied_json["applied"], true);
    assert_eq!(applied_json["authority_mode"], "personal");
    assert_eq!(applied_json["remote_data_untouched"], true);
    assert_eq!(applied_json["companion"]["migrated_notes_count"], 1);
    assert_eq!(applied_json["companion"]["preserved_notes_count"], 1);
    assert!(!dir.0.join(".awr/team-binding.json").exists());
    // This legacy path has no profile binding. An external profile can still use it.
    assert!(dir.0.join(".awr/team/join-life.token").exists());
    assert!(dir.0.join(".awr/team/extra-cache.json").exists());

    // 4. `awr team status --offline --json` now reports personal mode.
    let status = awr(&dir.0)
        .args(["team", "status", "--offline", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status_json["authority_mode"], "personal");

    // 5. `awr personal list --json` still sees the preserved private note.
    let notes = awr(&dir.0)
        .args(["personal", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        notes.status.success(),
        "personal list stderr: {}",
        String::from_utf8_lossy(&notes.stderr)
    );
    let notes_text = String::from_utf8_lossy(&notes.stdout);
    assert!(
        notes_text.contains("Private retro note"),
        "expected preserved note in personal list: {notes_text}"
    );
}

#[test]
fn team_export_personal_from_snapshot_initializes_as_personal_awr() {
    let dir = unique_temp("awr-team-export-snapshot");
    let snap_path = dir.0.join("team-snapshot.json");
    let snapshot = json!({
        "schema": "awr-team-export-snapshot/v1",
        "project_key": "billing",
        "project_name": "Billing Core",
        "project_id": "PRJ-BILL",
        "tenant_id": "org-billing",
        "source_url": "https://team.example/v1/projects/billing/mcp",
        "project_revision": 19,
        "source_snapshot_id": "snap-19",
        "coordinator_epoch": 2,
        "exported_at_unix_ms": 1700000000000i64,
        "workstreams": [
            { "id": "WS-1", "external_key": "core", "title": "Core", "state": "active" }
        ],
        "goals": [
            {
                "id": "G-BILL-1",
                "title": "Reliable invoice export",
                "status": "active",
                "priority": "P0",
                "summary": "Keep invoice pipelines auditable.",
                "success_criteria": ["Zero drift between ledger and exports"]
            }
        ],
        "work_items": [
            {
                "id": "BILL-1",
                "title": "Create invoice schema",
                "status": "completed",
                "workstream": "core",
                "owner": "alice",
                "goals": ["G-BILL-1"],
                "depends_on": [],
                "acceptance": ["Schema migration tests pass"],
                "evidence": [
                    { "locator": "reports/bill-1.json", "summary": "Migration verified" }
                ]
            },
            {
                "id": "BILL-2",
                "title": "Implement PDF exporter",
                "status": "ready",
                "workstream": "core",
                "owner": "bob",
                "goals": ["G-BILL-1"],
                "depends_on": ["BILL-1"],
                "acceptance": ["Golden PDF fixtures pass"],
                "next_action": "Implement streaming PDF renderer"
            }
        ],
        "decisions": [
            {
                "id": "DEC-10",
                "key": "ADR-010",
                "work_id": "BILL-2",
                "work_title": "Implement PDF exporter",
                "state": "decided",
                "question": "Render PDFs deterministically without timestamps?",
                "reply": "Yes, pin PDF metadata timestamp for reproducible hashes.",
                "decided_by": "alice"
            }
        ]
    });
    fs::write(&snap_path, serde_json::to_string_pretty(&snapshot).unwrap()).unwrap();

    let export_dir = dir.0.join("personal-export");

    // 1. Dry-run preview writes nothing.
    let dry = awr(&dir.0)
        .args([
            "team",
            "export-personal",
            "--from-snapshot",
            snap_path.to_str().unwrap(),
            "--output",
            export_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "dry-run stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(!export_dir.exists());

    // 2. Apply writes all expected files and valid SHA-256 provenance.
    let apply = awr(&dir.0)
        .args([
            "team",
            "export-personal",
            "--from-snapshot",
            snap_path.to_str().unwrap(),
            "--output",
            export_dir.to_str().unwrap(),
            "--apply",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        apply.status.success(),
        "apply stderr: {}",
        String::from_utf8_lossy(&apply.stderr)
    );
    let apply_json: Value = serde_json::from_slice(&apply.stdout).unwrap();
    assert_eq!(apply_json["applied"], true);
    assert_eq!(apply_json["counts"]["goals"], 1);
    assert_eq!(apply_json["counts"]["work_items"], 2);
    assert_eq!(apply_json["counts"]["dependencies"], 1);
    assert_eq!(apply_json["counts"]["decisions"], 1);
    assert_eq!(apply_json["counts"]["evidence_summaries"], 1);

    // 3. Exported directory initializes directly with `awr init --accept` and opens with `awr status`.
    let init = awr(&export_dir)
        .args(["init", "--accept", "--json"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init stderr: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let status = awr(&export_dir)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "status stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert!(
        status_json["counts"]["work_items"].as_u64().unwrap_or(0) == 2
            || status_json.to_string().contains("BILL-2"),
        "unexpected Personal status output: {status_json}"
    );
}

fn spawn_mock_export_server() -> String {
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
            let body: Value =
                serde_json::from_slice(&buf[end..end + content_len]).unwrap_or(json!({}));
            let op = body.get("op").and_then(Value::as_str).unwrap_or("");
            let resp = match op {
                "capabilities" => json!({
                    "protocol": "awr-team-workstream",
                    "protocol_version": 1,
                    "identity": {
                        "tenant_id": "tenant-life",
                        "project_id": "PRJ-LIFE",
                        "actor_id": "alice"
                    },
                    "queries": [
                        "capabilities",
                        "workstreams.list",
                        "goals.list",
                        "work.graph",
                        "decisions.list"
                    ],
                    "commands": []
                }),
                "workstreams.list" => json!({
                    "protocol_version": 1,
                    "items": [
                        { "id": "WS-MAIN", "external_key": "main", "title": "Mainline", "state": "active" }
                    ],
                    "total": 1,
                    "next_cursor": null
                }),
                "goals.list" => json!({
                    "protocol_version": 1,
                    "project_revision": "77",
                    "source_snapshot_id": "snap-77",
                    "coordinator_epoch": 4,
                    "data": {
                        "items": [
                            {
                                "kind": "goal",
                                "goal_id": "G-LIVE-1",
                                "title": "Live Team Goal",
                                "status": "active",
                                "success_criteria": ["Exported cleanly from live server"]
                            }
                        ],
                        "total": 1,
                        "next_cursor": null
                    }
                }),
                "work.graph" => json!({
                    "protocol_version": 1,
                    "project_revision": "77",
                    "source_snapshot_id": "snap-77",
                    "coordinator_epoch": 4,
                    "data": {
                        "items": [
                            {
                                "work_id": "01LIVE1",
                                "external_key": "LIVE-1",
                                "title": "Setup storage",
                                "state": "completed",
                                "definition_state": "active",
                                "dependencies_complete": true,
                                "required_dependencies": [],
                                "goals": ["G-LIVE-1"],
                                "owner": "alice"
                            },
                            {
                                "work_id": "01LIVE2",
                                "external_key": "LIVE-2",
                                "title": "Build export handler",
                                "state": "in_progress",
                                "definition_state": "active",
                                "dependencies_complete": true,
                                "required_dependencies": ["01LIVE1"],
                                "goals": ["G-LIVE-1"],
                                "owner": "bob"
                            }
                        ],
                        "total": 2,
                        "next_cursor": null
                    }
                }),
                "decisions.list" => json!({
                    "protocol_version": 1,
                    "project_revision": "77",
                    "source_snapshot_id": "snap-77",
                    "coordinator_epoch": 4,
                    "data": {
                        "items": [
                            {
                                "decision_id": "DEC-LIVE-1",
                                "decision_key": "Q-1",
                                "work_id": "01LIVE2",
                                "work_title": "Build export handler",
                                "state": "open",
                                "question": "Keep provenance JSON sorted?"
                            }
                        ],
                        "next_cursor": null
                    }
                }),
                _ => json!({ "code": "Unsupported", "message": "unsupported op" }),
            };
            let body_str = resp.to_string();
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            let _ = stream.write_all(http.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{addr}/v1/projects/life-demo/mcp")
}

#[test]
fn team_export_personal_from_live_team_binding_maps_dependencies_and_initializes() {
    let mcp_url = spawn_mock_export_server();
    let workspace = unique_temp("awr-team-export-live-ws");
    write_team_binding(
        &workspace.0,
        &mcp_url,
        ".awr/team/live.token",
        "tok-live-99",
    );
    let export_dir = unique_temp("awr-team-export-live-out");
    let target = export_dir.0.join("exported");

    let output = awr(&workspace.0)
        .args([
            "team",
            "export-personal",
            "--output",
            target.to_str().unwrap(),
            "--apply",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "live export stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["source_mode"], "live_team_query");
    assert_eq!(payload["project_revision"], "77");
    assert_eq!(payload["source_snapshot_id"], "snap-77");
    assert_eq!(payload["counts"]["work_items"], 2);
    assert_eq!(payload["counts"]["dependencies"], 1);
    assert_eq!(payload["counts"]["decisions"], 1);

    // Internal work_id 01LIVE1 must have been mapped to external key LIVE-1 in work-ledger.yaml.
    let ledger = fs::read_to_string(target.join("work-ledger.yaml")).unwrap();
    assert!(
        ledger.contains("LIVE-1"),
        "ledger missing LIVE-1:\n{ledger}"
    );
    assert!(
        !ledger.contains("01LIVE1"),
        "internal work_id leaked into depends_on:\n{ledger}"
    );

    // Exported directory opens cleanly via Personal AWR init & status.
    let init = awr(&target)
        .args(["init", "--accept", "--json"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init stderr: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let status = awr(&target).args(["status", "--json"]).output().unwrap();
    assert!(
        status.status.success(),
        "status stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}
