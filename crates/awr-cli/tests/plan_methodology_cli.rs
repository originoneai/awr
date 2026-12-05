use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn awr() -> &'static str {
    env!("CARGO_BIN_EXE_awr")
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "awr-plan-methodology-test-{}-{}",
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

#[test]
fn plan_charter_bootstraps_clean_lint_and_align_project() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap();

    // 1. Preview does not write files
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "charter",
            "--name",
            "DemoApp",
            "--problem",
            "Keep delivery aligned with goals",
            "--goal",
            "Deliver reliable CLI workflow",
            "--success",
            "All CLI commands pass automated tests",
            "--non-goal",
            "No mobile app in v1",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let prev: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(prev["written"], false);
    assert!(!root.join("GOALS.md").exists());

    // 2. Accept writes GOALS.md and work-ledger.yaml
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "charter",
            "--name",
            "DemoApp",
            "--problem",
            "Keep delivery aligned with goals",
            "--goal",
            "Deliver reliable CLI workflow",
            "--success",
            "All CLI commands pass automated tests",
            "--non-goal",
            "No mobile app in v1",
            "--accept",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(root.join("GOALS.md").is_file());
    assert!(root.join("work-ledger.yaml").is_file());

    // 3. Generated charter passes `awr plan lint --fail-on warning` with 0 errors and 0 warnings
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "lint",
            "--fail-on",
            "warning",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "lint failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let lint: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(lint["counts"]["errors"], 0);
    assert_eq!(lint["counts"]["warnings"], 0);

    // Verify GOALS.md is the single goal authority (no duplicated `goals:` block in work-ledger.yaml)
    let goals_md = fs::read_to_string(root.join("GOALS.md")).unwrap();
    let ledger_yaml = fs::read_to_string(root.join("work-ledger.yaml")).unwrap();
    assert!(goals_md.contains("{#G-001 status=active}"));
    assert!(
        !ledger_yaml.contains("\ngoals:\n") && !ledger_yaml.starts_with("goals:\n"),
        "work-ledger.yaml should not duplicate goals from GOALS.md:\n{ledger_yaml}"
    );
}

#[test]
fn plan_charter_with_init_writes_charter_initializes_runtime_and_indexes_immediately() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap();

    let out = Command::new(awr())
        .env("AWR_LOCAL_WEB", "0")
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "charter",
            "--name",
            "OneShotApp",
            "--problem",
            "Bootstrap a clean project in one step",
            "--goal",
            "Ship v1 core API",
            "--goal",
            "Verify CLI workflow end-to-end",
            "--success",
            "All integration tests pass",
            "--non-goal",
            "No desktop GUI in v1",
            "--init",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "charter --init failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let res: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(res["written"], true);
    assert_eq!(res["initialized"], true);
    assert_eq!(res["initialization"]["initialized"], true);
    assert!(root.join(".awr/project.toml").is_file());
    assert!(root.join(".awr/state.db").is_file());

    // `awr status` works immediately without a separate `awr init --accept`
    let status = Command::new(awr())
        .env("AWR_LOCAL_WEB", "0")
        .args(["--project", root.to_str().unwrap(), "status", "--json"])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    // Multi-goal charter passes `awr plan lint --fail-on warning` with 0 errors and 0 warnings
    let lint = Command::new(awr())
        .env("AWR_LOCAL_WEB", "0")
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "lint",
            "--fail-on",
            "warning",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        lint.status.success(),
        "lint failed: stdout={} stderr={}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
}

#[test]
fn init_auto_discovers_yaml_directory_v1_shards_and_embedded_goals() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap();

    fs::create_dir_all(root.join("ledger/shards")).unwrap();
    fs::write(
        root.join("ledger/shards/01-core.yaml"),
        r#"goals:
  - id: G-DIR-1
    title: Support sharded YAML directories
    status: active
work_items:
  - id: DIR-001
    title: Implement sharded auto-discovery
    kind: development
    status: ready
    goal: G-DIR-1
    depends_on: []
    paths:
      - src/
    acceptance:
      - Auto-discovery registers ledger/shards as yaml-directory-v1
    next_action: Verify awr init --accept indexes shard items
"#,
    )
    .unwrap();

    // Preview detects yaml-directory-v1 and does NOT synthesize dummy intake GOALS.md or work-ledger.yaml
    let preview = Command::new(awr())
        .env("AWR_LOCAL_WEB", "0")
        .args(["--project", root.to_str().unwrap(), "init", "--json"])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "init preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let prev: Value = serde_json::from_slice(&preview.stdout).unwrap();
    let sources = prev["authority_mapping"]["sources"].as_array().unwrap();
    let ledger_src = sources
        .iter()
        .find(|s| s["domain"] == "ledger")
        .expect("expected auto-discovered ledger source");
    assert_eq!(ledger_src["adapter"], "yaml-directory-v1");
    assert_eq!(ledger_src["path"], "ledger/shards");
    let generated = prev["draft"]["generated_files"].as_object().unwrap();
    assert!(
        !generated.contains_key(".awr/intake/GOALS.md"),
        "embedded goals in yaml-directory-v1 should suppress synthetic GOALS.md: {generated:?}"
    );
    assert!(
        !generated.contains_key(".awr/intake/work-ledger.yaml"),
        "discovered yaml-directory-v1 should suppress synthetic work-ledger.yaml: {generated:?}"
    );

    // Accept initializes and indexes DIR-001 cleanly
    let accept = Command::new(awr())
        .env("AWR_LOCAL_WEB", "0")
        .args([
            "--project",
            root.to_str().unwrap(),
            "init",
            "--accept",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        accept.status.success(),
        "init --accept failed: {}",
        String::from_utf8_lossy(&accept.stderr)
    );
    let ready = Command::new(awr())
        .env("AWR_LOCAL_WEB", "0")
        .args(["--project", root.to_str().unwrap(), "ready", "--json"])
        .output()
        .unwrap();
    assert!(ready.status.success());
    let ready_val: Value = serde_json::from_slice(&ready.stdout).unwrap();
    let items = ready_val["ready"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|i| i["key"] == "DIR-001" || i["external_key"] == "DIR-001"),
        "expected DIR-001 in ready items: {ready_val}"
    );

    // `awr plan lint` also auto-discovers ledger/shards and validates cleanly
    let lint = Command::new(awr())
        .env("AWR_LOCAL_WEB", "0")
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "lint",
            "--fail-on",
            "warning",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        lint.status.success(),
        "plan lint failed on yaml-directory-v1: stdout={} stderr={}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
}

#[test]
fn plan_lint_catches_all_seven_decomposition_defects_and_align_detects_out_of_scope_edits() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap();

    // Initialize git repo to test working-tree scope drift detection
    assert!(
        Command::new("git")
            .args(["-C", root.to_str().unwrap(), "init"])
            .status()
            .unwrap()
            .success()
    );
    fs::create_dir_all(root.join("src/auth")).unwrap();
    fs::create_dir_all(root.join("src/billing")).unwrap();
    fs::write(root.join("src/auth/mod.rs"), "// auth\n").unwrap();
    fs::write(root.join("src/billing/mod.rs"), "// billing\n").unwrap();

    fs::write(
        root.join("work-ledger.yaml"),
        r#"schema_version: 1
goals:
  - id: G-001
    title: Core auth
    status: active
  - id: G-002
    title: Uncovered goal
    status: active
work_items:
  - id: R-001
    title: Research OAuth provider
    kind: research
    status: ready
    goal: G-001
    depends_on: []
    acceptance:
      - Produce verified OAuth flow comparison matrix
  - id: D-001
    title: Implement auth login
    kind: development
    status: in_progress
    goal: G-001
    depends_on:
      - R-001
    paths:
      - src/auth
    acceptance:
      - works
  - id: D-002
    title: Overlapping auth refactor
    kind: development
    status: ready
    goal: G-001
    depends_on: []
    paths:
      - src/auth/mod.rs
    acceptance:
      - Unit tests pass for token refresh
  - id: ORPHAN-1
    title: Random side quest
    kind: development
    status: ready
    depends_on:
      - MISSING-DEP
    acceptance: []
  - id: CYC-A
    title: Cycle A
    kind: document
    status: planned
    goal: G-001
    depends_on:
      - CYC-B
    acceptance:
      - Document A written with examples
  - id: CYC-B
    title: Cycle B
    kind: document
    status: planned
    goal: G-001
    depends_on:
      - CYC-A
    acceptance:
      - Document B written with examples
"#,
    )
    .unwrap();

    // 1. Lint with --fail-on error should exit non-zero and report all expected rule codes
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "lint",
            "--fail-on",
            "error",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let lint: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rules: Vec<&str> = lint["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["rule"].as_str())
        .collect();
    for expected in [
        "PLAN01_ORPHAN_WORK",
        "PLAN02_UNCOVERED_GOAL",
        "PLAN03_VAGUE_ACCEPTANCE",
        "PLAN04_MISSING_SCOPE_PATHS",
        "PLAN05_UNRESOLVED_PREREQUISITE",
        "PLAN06_UNRESOLVED_DEP",
        "PLAN06_DEPENDENCY_CYCLE",
        "PLAN07_PARALLEL_WRITE_CONFLICT",
    ] {
        assert!(
            rules.contains(&expected),
            "missing expected rule {expected}; got {rules:?}"
        );
    }

    // 2. Align detects uncovered goal G-002, orphan scope creep, and out-of-scope dirty file `src/billing/mod.rs`
    let out = Command::new(awr())
        .args([
            "--project",
            root.to_str().unwrap(),
            "plan",
            "align",
            "--work",
            "D-001",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let align: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(align["scope_creep"]["orphan_or_unregistered_goal_items"], 1);
    let oos: Vec<&str> = align["out_of_scope_edits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        oos.iter().any(|p| p.contains("src/billing")),
        "expected src/billing in out_of_scope_edits, got {oos:?}"
    );
}
