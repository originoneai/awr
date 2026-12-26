use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::Command;

#[test]
fn a_retry_and_a_return_to_earlier_content_replay_without_another_activation() {
    let root = std::env::temp_dir().join(format!("awr-push-replay-{}", awr_core::Id::new()));
    fs::create_dir_all(root.join(".awr")).unwrap();
    fs::write(
        root.join(".awr/project.toml"),
        r#"[project]
name = "Catalog"
external_key = "catalog"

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
    fs::write(
        root.join("GOALS.md"),
        "# G-1: Publish the catalog\n\n- status: active\n- success: A searchable catalog\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut receipts = BTreeMap::new();
        let mut active = String::new();
        let mut checks = 0;
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&socket);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut len = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        len = value.trim().parse::<usize>().unwrap();
                    }
                }
            }
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let (status, response) = if request.starts_with("POST /v1/projects/catalog/query ") {
                assert_eq!(body["op"], "sources.inspect");
                checks += 1;
                if checks == 4 {
                    ("403 Forbidden", json!({"code":"Forbidden"}))
                } else {
                    ("200 OK", json!({"source_snapshot_id":active}))
                }
            } else {
                assert!(request.starts_with("POST /v1/projects/catalog/sync-personal "));
                let id = body["request_id"].as_str().unwrap();
                let replayed = receipts.contains_key(id);
                if !replayed {
                    active = format!("snapshot-{}", receipts.len() + 1);
                    receipts.insert(id.to_owned(), (body.clone(), active.clone()));
                }
                let (original, snapshot) = &receipts[id];
                assert_eq!(original, &body);
                (
                    "200 OK",
                    json!({"protocol_version":1, "request_id":id,
                    "replayed":replayed, "snapshot_id":snapshot}),
                )
            };
            let reply = response.to_string();
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            if body["request_id"] == "restore" {
                break;
            }
        }
        (receipts.len(), active, checks)
    });

    let push = |status: &str, flags: &[&str]| {
        fs::write(
            root.join("work-ledger.yaml"),
            format!("work_items:\n  - id: W-1\n    title: Add filters\n    status: {status}\n    goal: G-1\n    acceptance:\n      - Search results can be filtered\n"),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_awr"))
            .env("AWR_LOCAL_WEB", "0")
            .env("AWR_TEAM_ENABLED", "1")
            .env("AWR_TEAM_TOKEN", "catalog-test-token")
            .env_remove("AWR_TEAM_BINDING_FILE")
            .arg("--project")
            .arg(&root)
            .args([
                "team",
                "push",
                "--sync",
                "--apply",
                "--no-create",
                "--no-bind",
                "--key",
                "catalog",
                "--team-url",
                &url,
            ])
            .args(flags)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let submit = |status| -> Value { serde_json::from_str(&push(status, &["--json"])).unwrap() };
    let first = submit("planned");
    assert_eq!(first["applied"], true);
    let retry = submit("planned");
    assert_eq!(retry["ok"], true);
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["applied"], false);
    assert_eq!(retry["snapshot_current"], true);
    assert!(retry["next_action"].is_null());

    assert_eq!(submit("ready")["applied"], true);
    let earlier = submit("planned");
    assert_eq!(
        earlier["receipt"]["request_id"],
        first["receipt"]["request_id"]
    );
    assert_eq!(
        earlier["receipt"]["snapshot_id"],
        first["receipt"]["snapshot_id"]
    );
    assert_eq!(earlier["replayed"], true);
    assert_eq!(earlier["applied"], false);
    assert_eq!(earlier["snapshot_current"], false);
    assert!(
        earlier["next_action"]
            .as_str()
            .unwrap()
            .contains("--request-id")
    );
    let message = push("planned", &[]);
    assert!(message.contains("No new changes"));
    assert!(message.contains("--request-id"));
    assert!(!message.contains("Synchronized"));
    assert!(!message.contains("Sync summary"));

    let unknown = submit("planned");
    assert_eq!(unknown["applied"], false);
    assert!(unknown["snapshot_current"].is_null());
    assert!(
        unknown["next_action"]
            .as_str()
            .unwrap()
            .contains("--request-id")
    );
    let fresh: Value =
        serde_json::from_str(&push("planned", &["--json", "--request-id", "restore"])).unwrap();
    assert_eq!(fresh["applied"], true);
    assert_eq!(fresh["receipt"]["snapshot_id"], "snapshot-3");
    assert_eq!(server.join().unwrap(), (3, "snapshot-3".into(), 4));
    fs::remove_dir_all(&root).unwrap();
}
