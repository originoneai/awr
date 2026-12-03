use awr_core::*;
use awr_source::{
    Manifest, SourceWriteMode, index_project, prepare_yaml_mutation, source_write_mode,
};
use awr_store::Store;
use serde_json::json;
use std::{fs, path::PathBuf};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("awr-yaml-dir-{}", Id::new()));
        fs::create_dir_all(&root).unwrap();
        Self(root.canonicalize().unwrap())
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn yaml_directory_indexes_multi_and_single_item_shards_incrementally() {
    let temp = TempDir::new();
    let root = &temp.0;

    fs::create_dir_all(root.join(".awr")).unwrap();
    fs::create_dir_all(root.join("ledger/shards")).unwrap();
    fs::write(
        root.join(".awr/project.toml"),
        r#"[project]
name = "sharded-demo"
authority_mode = "source_first"

[[sources]]
domain = "ledger"
role = "primary"
path = "ledger/shards"
adapter = "yaml-directory-v1"
"#,
    )
    .unwrap();

    // Shard 1: standard multi-item shard
    fs::write(
        root.join("ledger/shards/auth.yaml"),
        r#"goals:
  - id: G-AUTH
    title: Authentication
    status: active
work_items:
  - id: W-1
    title: Add login endpoint
    status: ready
    goal: G-AUTH
  - id: W-2
    title: Add logout endpoint
    status: done
    goal: G-AUTH
"#,
    )
    .unwrap();

    // Shard 2: single-item top-level shard
    fs::write(
        root.join("ledger/shards/W-3.yaml"),
        r#"id: W-3
title: Add session refresh
status: ready
goal: G-AUTH
"#,
    )
    .unwrap();

    // Hidden file must be ignored
    fs::write(root.join("ledger/shards/.hidden.yaml"), "invalid: [").unwrap();

    assert_eq!(
        source_write_mode("yaml-directory-v1").unwrap(),
        SourceWriteMode::ShardedFiles
    );

    let manifest = Manifest::load(root).unwrap();
    let mut store = Store::open(&root.join(".awr/state.db")).unwrap();
    let report1 = index_project(&mut store, root, &manifest, false).unwrap();
    assert!(report1.ok, "initial index failed: {:?}", report1.issues);
    assert_eq!(report1.indexed, 2);
    assert_eq!(report1.unchanged, 0);

    let items = store.work_items(report1.project_id).unwrap();
    assert_eq!(items.len(), 3);
    let keys: Vec<&str> = items
        .iter()
        .map(|i| i.item.meta.external_key.as_str())
        .collect();
    assert!(keys.contains(&"W-1"));
    assert!(keys.contains(&"W-2"));
    assert!(keys.contains(&"W-3"));

    // Modify ONLY auth.yaml -> W-3.yaml must stay unchanged (incremental reindex!)
    fs::write(
        root.join("ledger/shards/auth.yaml"),
        r#"goals:
  - id: G-AUTH
    title: Authentication
    status: active
work_items:
  - id: W-1
    title: Add login endpoint v2
    status: ready
    goal: G-AUTH
  - id: W-2
    title: Add logout endpoint
    status: done
    goal: G-AUTH
"#,
    )
    .unwrap();

    let report2 = index_project(&mut store, root, &manifest, false).unwrap();
    assert!(report2.ok);
    assert_eq!(report2.indexed, 1, "only modified shard should reindex");
    assert_eq!(report2.unchanged, 1, "untouched shard must stay unchanged");

    // Mutate W-1 in auth.yaml via prepare_yaml_mutation without touching W-3.yaml
    let target = store
        .mutation_target(report2.project_id, EntityKind::WorkItem, "W-1")
        .unwrap();
    let patch = MutationPatch {
        version: 1,
        host_edit: None,
        work_action: None,
        target: MutationTarget {
            kind: EntityKind::WorkItem,
            meta: serde_json::from_value(target.item).unwrap(),
        },
        source_config: target.source.config.clone(),
        intent: "Update W-1 title in sharded ledger".into(),
        changes: json!({ "title": "Add login endpoint v3" }),
    };
    let proposal = MutationProposal {
        id: Id::new(),
        project_id: report2.project_id,
        work_item_id: None,
        source_id: target.source.id,
        base_fingerprint: target.source.fingerprint.clone(),
        expected_revision: target.project_revision,
        mutation_type: "update_fields".into(),
        patch: serde_json::to_value(patch).unwrap(),
        status: ProposalStatus::Approved,
        created_by_session: None,
        revision: 1,
    };
    let prepared = prepare_yaml_mutation(
        root,
        &target.source,
        &proposal,
        store.projection_ids(&target.source).unwrap(),
    )
    .unwrap();
    assert!(prepared.path.ends_with("auth.yaml"));
    assert!(
        prepared
            .after
            .text()
            .unwrap()
            .contains("Add login endpoint v3")
    );

    // Delete W-3.yaml -> retired cleanly while auth.yaml stays unchanged
    fs::remove_file(root.join("ledger/shards/W-3.yaml")).unwrap();
    let report3 = index_project(&mut store, root, &manifest, false).unwrap();
    assert!(report3.ok);
    assert_eq!(report3.retired, 1);
    assert_eq!(report3.unchanged, 1);
    assert_eq!(store.work_items(report3.project_id).unwrap().len(), 2);
}
