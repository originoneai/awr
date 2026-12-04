use awr_core::Id;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("awr-ledger-scale-{}", Id::new()));
        fs::create_dir_all(&root).unwrap();
        Self(root.canonicalize().unwrap())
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

fn run_awr(project: &Path, args: &[&str]) -> (bool, Value, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_awr"))
        .env("AWR_LOCAL_WEB", "0")
        .env("NO_COLOR", "1")
        .arg("--project")
        .arg(project)
        .arg("--json")
        .args(args)
        .output()
        .expect("spawn awr");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let parsed = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    (
        out.status.success(),
        parsed,
        format!("STDOUT:\n{stdout}\nSTDERR:\n{stderr}"),
    )
}

#[test]
fn ledger_stats_archive_and_shard_e2e() {
    let temp = TempDir::new();
    let root = temp.path();

    fs::create_dir_all(root.join(".awr")).unwrap();
    fs::write(
        root.join(".awr/project.toml"),
        r#"[project]
name = "ledger-scale-e2e"
authority_mode = "source_first"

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
        r#"# Demo Goals

## Goals
### G-AUTH: Authentication
### G-BILL: Billing

## Explicit Non-Goals
- No crypto payments
"#,
    )
    .unwrap();

    fs::write(
        root.join("work-ledger.yaml"),
        r#"schema_version: 1
goals:
  - id: G-AUTH
    title: Authentication
    status: active
  - id: G-BILL
    title: Billing
    status: active
work_items:
  - id: W-1
    title: Completed auth bootstrap
    kind: development
    status: done
    goal: G-AUTH
    acceptance:
      - Unit tests verify token issuance
  - id: W-2
    title: Completed auth schema still needed by W-3
    kind: development
    status: done
    goal: G-AUTH
    acceptance:
      - Schema migration passes cleanly
  - id: W-3
    title: Active OAuth integration
    kind: development
    status: ready
    goal: G-AUTH
    depends_on:
      - W-2
    paths:
      - src/auth/
    acceptance:
      - OAuth callback returns valid session token
  - id: W-4
    title: Completed billing stub
    kind: development
    status: done
    goal: G-BILL
    acceptance:
      - Stub invoice generated
  - id: W-5
    title: Active billing checkout
    kind: development
    status: ready
    goal: G-BILL
    paths:
      - src/billing/
    acceptance:
      - Checkout creates invoice record
"#,
    )
    .unwrap();

    // 1. Initial index
    let (ok, _, log) = run_awr(root, &["source", "reindex"]);
    assert!(ok, "initial reindex failed:\n{log}");

    // 2. Stats on monolithic ledger
    let (ok, stats, log) = run_awr(root, &["ledger", "stats"]);
    assert!(ok, "ledger stats failed:\n{log}");
    assert_eq!(stats["sharded"], false);
    assert_eq!(stats["total_items"], 5);
    assert_eq!(stats["active_items"], 2);
    assert_eq!(stats["terminal_items"], 3);

    // 3. Archive dry-run: W-1 and W-4 should be archived; W-2 kept because W-3 depends_on W-2
    let (ok, dry, log) = run_awr(
        root,
        &[
            "ledger",
            "archive",
            "--output",
            "ledger/archive/2026-q4.yaml",
            "--dry-run",
        ],
    );
    assert!(ok, "archive dry-run failed:\n{log}");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["archived_count"], 2);
    assert_eq!(dry["remaining_active_count"], 3);
    assert_eq!(dry["skipped_active_deps_count"], 1);
    assert!(!root.join("ledger/archive/2026-q4.yaml").exists());

    // 4. Apply archive
    let (ok, applied, log) = run_awr(
        root,
        &[
            "ledger",
            "archive",
            "--output",
            "ledger/archive/2026-q4.yaml",
        ],
    );
    assert!(ok, "archive apply failed:\n{log}");
    assert_eq!(applied["archived_count"], 2);
    assert_eq!(applied["remaining_active_count"], 3);
    assert_eq!(applied["manifest_updated"], true);
    assert_eq!(
        applied["reindexed"], true,
        "archive reindex failed:\n{applied:#}"
    );
    assert!(root.join("ledger/archive/2026-q4.yaml").is_file());

    // Stats now show 3 primary items + 2 supporting archived items
    let (ok, stats2, log) = run_awr(root, &["ledger", "stats"]);
    assert!(ok, "stats after archive failed:\n{log}");
    assert_eq!(stats2["total_items"], 3);
    assert_eq!(stats2["supporting_archive_items"], 2);

    // 5. Shard remaining active ledger by goal (dry-run then apply)
    let (ok, shard_dry, log) = run_awr(root, &["ledger", "shard", "--by", "goal", "--dry-run"]);
    assert!(ok, "shard dry-run failed:\n{log}");
    assert_eq!(shard_dry["dry_run"], true);
    assert_eq!(shard_dry["total_items"], 3);
    assert_eq!(shard_dry["shard_count"], 2);
    assert_eq!(shard_dry["has_meta_file"], true);
    assert!(!root.join("ledger/shards").exists());

    let (ok, shard_applied, log) = run_awr(root, &["ledger", "shard", "--by", "goal"]);
    assert!(ok, "shard apply failed:\n{log}");
    assert_eq!(shard_applied["manifest_updated"], true);
    assert_eq!(
        shard_applied["reindexed"], true,
        "shard reindex failed:\n{shard_applied:#}"
    );
    assert!(root.join("ledger/shards/_meta.yaml").is_file());
    assert!(root.join("ledger/shards/g-auth.yaml").is_file());
    assert!(root.join("ledger/shards/g-bill.yaml").is_file());
    // Original monolith preserved as backup by default
    assert!(root.join("work-ledger.yaml").is_file());

    // 6. Stats on sharded directory
    let (ok, stats3, log) = run_awr(root, &["ledger", "stats"]);
    assert!(ok, "stats after shard failed:\n{log}");
    assert_eq!(stats3["sharded"], true);
    assert_eq!(stats3["adapter"], "yaml-directory-v1");
    assert_eq!(stats3["total_items"], 3);
    assert_eq!(stats3["supporting_archive_items"], 2);

    // 7. `awr plan align` & `awr plan lint` work seamlessly on the sharded directory!
    let (ok, align, log) = run_awr(root, &["plan", "align"]);
    assert!(ok, "plan align on sharded ledger failed:\n{log}");
    assert_eq!(align["scope_creep"]["total_work_items"], 3);

    let (ok, lint, log) = run_awr(root, &["plan", "lint"]);
    assert!(ok, "plan lint on sharded ledger failed:\n{log}");
    assert_eq!(
        lint["counts"]["errors"], 0,
        "unexpected lint errors:\n{log}"
    );
}
