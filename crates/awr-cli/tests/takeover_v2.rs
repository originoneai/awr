use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct SyntheticRepo {
    base: PathBuf,
    root: PathBuf,
    state: PathBuf,
    home: PathBuf,
}

impl SyntheticRepo {
    fn new(label: &str) -> Self {
        let base =
            std::env::temp_dir().join(format!("awr-takeover-v2-{label}-{}", awr_core::Id::new()));
        let root = base.join("project");
        let state = base.join("state");
        let home = base.join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&home).unwrap();
        Self {
            base,
            root,
            state,
            home,
        }
    }

    fn init_git(&self) {
        self.git(&["init", "-q"]);
        self.git(&["config", "user.name", "Takeover Fixture"]);
        self.git(&["config", "user.email", "fixture@example.invalid"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        self.git(&["config", "gc.auto", "0"]);
        self.git(&["config", "maintenance.auto", "0"]);
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .env("GIT_AUTHOR_DATE", "1730000000 +0000")
            .env("GIT_COMMITTER_DATE", "1730000000 +0000")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn commit_all(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn populate_rich_fixture(&self) {
        self.init_git();
        self.write(
            "Cargo.toml",
            "[package]\nname = \"demo-portal\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        self.write(
            "README.md",
            "# Demo Portal\n\n## Goals\n- Provide fast local search\n- Keep deterministic state\n\n## Non-goals\n- No cloud lock-in\n",
        );
        self.write(
            "docs/design/architecture.md",
            "# Architecture\n\n## Decisions\n- Use SQLite projection\n",
        );
        self.write(
            "src/lib.rs",
            "pub fn index() {\n    // TODO: implement incremental indexing\n}\n\npub fn search() {\n    todo!(\"wire ranking\")\n}\n",
        );
        self.write(
            "tests/basic_test.rs",
            "#[test]\nfn smoke() { assert_eq!(1 + 1, 2); }\n",
        );
        self.commit_all("Initial portal scaffold");
        self.git(&["tag", "-a", "v0.1.0", "-m", "Initial release"]);

        // Create an unmerged feature branch as an active sideline.
        let main_branch = self.git(&["rev-parse", "--abbrev-ref", "HEAD"]);
        self.git(&["checkout", "-q", "-b", "feat/search-api"]);
        self.write(
            "src/search.rs",
            "pub fn query(_q: &str) {\n    // FIXME: handle empty query\n}\n",
        );
        self.commit_all("Add search API sideline");
        self.git(&["checkout", "-q", &main_branch]);

        // Leave an uncommitted working-tree edit.
        self.write(
            "src/wip_notes.rs",
            "// TODO: finish uncommitted helper\npub fn helper() {}\n",
        );
    }

    fn run_takeover(&self, state_dir: &Path, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_awr"))
            .arg("--project")
            .arg(&self.root)
            .arg("--json")
            .arg("takeover")
            .arg("--state-dir")
            .arg(state_dir)
            .args(extra)
            .env("AWR_LOCAL_HOME", &self.home)
            .env("AWR_LOCAL_WEB", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output()
            .unwrap()
    }

    fn run_ok(&self, state_dir: &Path, extra: &[&str]) -> Value {
        let out = self.run_takeover(state_dir, extra);
        assert!(
            out.status.success(),
            "awr takeover {extra:?} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for SyntheticRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn replay_mode_collects_git_code_and_doc_evidence_and_writes_receipt() {
    let repo = SyntheticRepo::new("replay");
    repo.populate_rich_fixture();

    let outcome = repo.run_ok(&repo.state, &["--mode", "replay"]);
    assert_eq!(outcome["outcome"], "completed", "{outcome}");

    let receipt: Value =
        serde_json::from_slice(&fs::read(repo.root.join(".awr/takeover/receipt.json")).unwrap())
            .unwrap();
    assert_eq!(receipt["mode"], "replay");
    assert_eq!(receipt["analysis"]["history_replayed"], true);
    assert_eq!(receipt["analysis"]["sessions_included"], false);
    assert!(receipt["evidence_counts"]["git"].as_u64().unwrap() >= 3);
    assert!(receipt["evidence_counts"]["code_modules"].as_u64().unwrap() >= 1);
    assert!(receipt["evidence_counts"]["code_wip"].as_u64().unwrap() >= 2);
    assert!(receipt["evidence_counts"]["docs"].as_u64().unwrap() >= 3);
    assert_eq!(receipt["evidence_counts"]["sessions"], 0);

    let report_path = receipt["analysis"]["path"].as_str().unwrap();
    let report: Value = serde_json::from_slice(&fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["mode"], "replay");
    assert_eq!(report["history_replayed"], true);
    assert!(!report["git"]["tags"].as_array().unwrap().is_empty());
    assert!(
        report["git"]["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["name"] == "feat/search-api" && b["merged_into_head"] == false)
    );
    assert!(
        report["git"]["working_tree_changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["path"] == "src/wip_notes.rs")
    );
    assert!(!report["git"]["git_clusters"].as_array().unwrap().is_empty());

    let ids: Vec<&str> = report["evidence_index"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert!(ids.iter().any(|id| id.starts_with("F-GIT-")), "{ids:?}");
    assert!(
        ids.iter().any(|id| id.starts_with("F-CODE-MOD-")),
        "{ids:?}"
    );
    assert!(
        ids.iter().any(|id| id.starts_with("F-CODE-WIP-")),
        "{ids:?}"
    );
    assert!(ids.iter().any(|id| id.starts_with("F-DOC-")), "{ids:?}");

    // Verify module test file discovery.
    let rust_mod = report["code"]["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "demo-portal")
        .expect("demo-portal module");
    assert_eq!(rust_mod["test_file_count"], 1);
    assert_eq!(rust_mod["test_files"][0], "tests/basic_test.rs");
}

#[test]
fn fresh_mode_skips_git_history_and_keeps_code_and_doc_topology() {
    let repo = SyntheticRepo::new("fresh");
    repo.populate_rich_fixture();

    let outcome = repo.run_ok(&repo.state, &["--mode", "fresh"]);
    assert_eq!(outcome["outcome"], "completed", "{outcome}");

    let receipt: Value =
        serde_json::from_slice(&fs::read(repo.root.join(".awr/takeover/receipt.json")).unwrap())
            .unwrap();
    assert_eq!(receipt["mode"], "fresh");
    assert_eq!(receipt["analysis"]["history_replayed"], false);
    assert_eq!(receipt["evidence_counts"]["git"], 0);
    assert!(receipt["evidence_counts"]["code_modules"].as_u64().unwrap() >= 1);
    assert!(receipt["evidence_counts"]["code_wip"].as_u64().unwrap() >= 2);
    assert!(receipt["evidence_counts"]["docs"].as_u64().unwrap() >= 3);

    let report_path = receipt["analysis"]["path"].as_str().unwrap();
    let report: Value = serde_json::from_slice(&fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["mode"], "fresh");
    assert_eq!(report["history_replayed"], false);
    assert!(report["git"]["git_clusters"].as_array().unwrap().is_empty());
    assert!(report["git"]["branches"].as_array().unwrap().is_empty());
    assert!(report["git"]["tags"].as_array().unwrap().is_empty());

    let ids: Vec<&str> = report["evidence_index"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert!(!ids.iter().any(|id| id.starts_with("F-GIT-")));
    assert!(ids.iter().any(|id| id.starts_with("F-CODE-MOD-")));
    assert!(ids.iter().any(|id| id.starts_with("F-CODE-WIP-")));
    assert!(ids.iter().any(|id| id.starts_with("F-DOC-")));
}

#[test]
fn include_sessions_harvests_structured_signals_and_redacts_secrets() {
    let repo = SyntheticRepo::new("sessions");
    repo.populate_rich_fixture();

    let session_dir = repo.base.join("sessions");
    fs::create_dir_all(&session_dir).unwrap();
    let secret_token = "ghp_1234567890abcdefghijklmnopqrstuvwxyz1234";
    let session_jsonl = format!(
        "{}\n{}\n{}\n",
        json!({"role": "user", "content": "Implement deterministic search ranking for demo-portal"}),
        json!({"role": "user", "content": format!("Use token {secret_token} to deploy")}),
        json!({"outcome": "Added initial index scaffold", "open_loops": ["Finish query ranking tests"]}),
    );
    fs::write(session_dir.join("session-001.jsonl"), session_jsonl).unwrap();

    let session_dir_arg = session_dir.to_string_lossy().into_owned();
    let outcome = repo.run_ok(
        &repo.state,
        &[
            "--mode",
            "replay",
            "--include-sessions",
            "--session-dir",
            &session_dir_arg,
        ],
    );
    assert_eq!(outcome["outcome"], "completed", "{outcome}");

    let receipt_bytes = fs::read(repo.root.join(".awr/takeover/receipt.json")).unwrap();
    let receipt_text = String::from_utf8_lossy(&receipt_bytes);
    assert!(
        !receipt_text.contains(secret_token),
        "secret leaked into receipt"
    );

    let receipt: Value = serde_json::from_slice(&receipt_bytes).unwrap();
    assert_eq!(receipt["analysis"]["sessions_included"], true);
    assert!(receipt["evidence_counts"]["sessions"].as_u64().unwrap() >= 3);

    let report_path = receipt["analysis"]["path"].as_str().unwrap();
    let report_bytes = fs::read(report_path).unwrap();
    let report_text = String::from_utf8_lossy(&report_bytes);
    assert!(
        !report_text.contains(secret_token),
        "secret leaked into analysis-report.json"
    );

    let report: Value = serde_json::from_slice(&report_bytes).unwrap();
    assert_eq!(report["sessions"]["enabled"], true);
    assert_eq!(report["sessions"]["files_scanned"], 1);
    assert!(report["sessions"]["redacted_count"].as_u64().unwrap() >= 1);

    let signals = report["sessions"]["signals"].as_array().unwrap();
    assert!(
        signals
            .iter()
            .all(|s| s["id"].as_str().unwrap().starts_with("F-SESS-"))
    );
    assert!(
        signals
            .iter()
            .any(|s| s["kind"] == "user_goal" && s["withheld"] == false)
    );
    assert!(
        signals
            .iter()
            .any(|s| s["kind"] == "user_goal" && s["withheld"] == true && s["text"].is_null())
    );
    assert!(signals.iter().any(|s| s["kind"] == "final_outcome"));
    assert!(signals.iter().any(|s| s["kind"] == "open_loop"));
}

#[test]
fn provenance_gate_flags_ungrounded_reviewed_items_as_needs_owner_confirmation() {
    let repo = SyntheticRepo::new("provenance");
    repo.populate_rich_fixture();

    let waiting = repo.run_ok(&repo.state, &["--mode", "replay", "--await-review"]);
    assert_eq!(waiting["outcome"], "awaiting_review", "{waiting}");

    let request_path = waiting["record"]["stop"]["detail"]["request_path"]
        .as_str()
        .unwrap();
    let request: Value = serde_json::from_slice(&fs::read(request_path).unwrap()).unwrap();
    assert_eq!(request["mode"], "replay");
    let index = request["analysis"]["evidence_index"].as_array().unwrap();
    let valid_code_id = index
        .iter()
        .find_map(|e| {
            let id = e["id"].as_str()?;
            id.starts_with("F-CODE-MOD-").then(|| id.to_string())
        })
        .expect("F-CODE-MOD-* in request analysis index");

    let reviewed_ledger = [
        "goals:".to_string(),
        "- id: goal-grounded".to_string(),
        "  status: candidate".to_string(),
        format!("  title: Maintain demo-portal crate ({valid_code_id})"),
        format!("  summary: Grounded in {valid_code_id}"),
        "  success_criteria: []".to_string(),
        "- id: goal-ungrounded".to_string(),
        "  status: candidate".to_string(),
        "  title: Invented milestone without evidence".to_string(),
        "  summary: No evidence cited".to_string(),
        "  success_criteria: []".to_string(),
        "work_items:".to_string(),
        "- id: W-GROUNDED".to_string(),
        "  status: ready".to_string(),
        format!("  title: Verify crate module ({valid_code_id})"),
        "  acceptance: [Verify demo-portal crate builds]".to_string(),
        "  next_action: Run cargo check on demo-portal".to_string(),
        "- id: W-BADREF".to_string(),
        "  status: ready".to_string(),
        "  title: Reference missing evidence (F-DOC-000000000000)".to_string(),
        "  acceptance: [Owner confirms whether this item is needed]".to_string(),
        "  next_action: Ask owner to confirm".to_string(),
    ]
    .join("\n")
        + "\n";
    let answer_path = repo.base.join("reviewed-answer.json");
    fs::write(
        &answer_path,
        serde_json::to_vec_pretty(&json!({
            "generated_files": {
                ".awr/intake/work-ledger.yaml": reviewed_ledger,
            },
            "notes": "Synthetic provenance verification test"
        }))
        .unwrap(),
    )
    .unwrap();

    let answer_arg = answer_path.to_string_lossy().into_owned();
    let done = repo.run_ok(
        &repo.state,
        &["--mode", "replay", "--reviewed", &answer_arg],
    );
    assert_eq!(done["outcome"], "completed", "{done}");

    let receipt: Value =
        serde_json::from_slice(&fs::read(repo.root.join(".awr/takeover/receipt.json")).unwrap())
            .unwrap();
    let prov = &receipt["provenance"];
    assert_eq!(prov["checked_items"], 4, "{prov}");
    assert_eq!(prov["grounded_count"], 2, "{prov}");
    assert_eq!(prov["needs_owner_confirmation_count"], 2, "{prov}");

    let flagged = prov["needs_owner_confirmation"].as_array().unwrap();
    let flagged_ids: Vec<&str> = flagged
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(flagged_ids.contains(&"goal-ungrounded"), "{flagged:?}");
    assert!(flagged_ids.contains(&"W-BADREF"), "{flagged:?}");
    assert!(
        flagged
            .iter()
            .all(|item| item["status"] == "needs_owner_confirmation")
    );
}
