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
