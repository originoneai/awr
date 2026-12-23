//! Shared provider-neutral Git tree hashing, 3-way moved-target diff verification,
//! and bounded identifier validators used across HTTP delivery adapters.

use super::digest;
use awr_team::delivery::DeliveryCandidate;
use ring::digest::{Context as DigestContext, SHA1_FOR_LEGACY_USE_ONLY};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

pub(super) const MAX_TREE_LEAVES: usize = 16_384;
pub(super) const MAX_TREE_DEPTH: usize = 64;
pub(super) const MAX_REBASE_CHAIN_STEPS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TreeEntryLeaf {
    pub mode: String,
    pub kind: String,
    pub sha: String,
}

pub(super) fn valid_git_sha1(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn valid_branch_name(branch: &str) -> bool {
    super::text(branch, 1024)
        && !branch.contains([' ', '~', '^', '*', '[', '\\', ':', '?', '#'])
        && !branch.contains("..")
        && !branch.contains("@{")
        && branch.split('/').count() <= 16
        && branch.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.ends_with(".lock")
        })
}

pub(super) fn valid_repo_path(path: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = path.split('/').collect();
    if !super::text(path, 1024)
        || path.contains(['\\', '\0', ':', '?', '#'])
        || parts.len() > MAX_TREE_DEPTH
        || parts
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    Some(parts)
}

fn decode_sha1_bytes(hex: &str) -> Result<[u8; 20], ()> {
    if !valid_git_sha1(hex) {
        return Err(());
    }
    let mut out = [0u8; 20];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).map_err(|_| ())?;
    }
    Ok(out)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

enum TreeNode {
    Leaf { mode: String, sha: [u8; 20] },
    Dir(BTreeMap<String, TreeNode>),
}

/// Git canonical tree sort order (`base_name_compare` in Git's `tree-walk.c`):
/// directories sort as if suffixed by `/`, whereas non-directories sort as if
/// suffixed by `\0`.
fn git_tree_entry_cmp(a: (&str, bool), b: (&str, bool)) -> Ordering {
    let (a_bytes, a_dir) = (a.0.as_bytes(), a.1);
    let (b_bytes, b_dir) = (b.0.as_bytes(), b.1);
    let shared = a_bytes.len().min(b_bytes.len());
    match a_bytes[..shared].cmp(&b_bytes[..shared]) {
        Ordering::Equal => {
            let next_a = if a_bytes.len() > shared {
                a_bytes[shared]
            } else if a_dir {
                b'/'
            } else {
                0
            };
            let next_b = if b_bytes.len() > shared {
                b_bytes[shared]
            } else if b_dir {
                b'/'
            } else {
                0
            };
            next_a.cmp(&next_b)
        }
        other => other,
    }
}

fn hash_tree_dir(children: &BTreeMap<String, TreeNode>) -> [u8; 20] {
    let mut entries: Vec<(&str, bool, &str, [u8; 20])> = Vec::with_capacity(children.len());
    for (name, node) in children {
        match node {
            TreeNode::Leaf { mode, sha } => {
                let canonical_mode = mode.trim_start_matches('0');
                entries.push((name.as_str(), false, canonical_mode, *sha));
            }
            TreeNode::Dir(sub) => {
                let sub_sha = hash_tree_dir(sub);
                entries.push((name.as_str(), true, "40000", sub_sha));
            }
        }
    }
    entries.sort_by(|a, b| git_tree_entry_cmp((a.0, a.1), (b.0, b.1)));

    let mut payload = Vec::new();
    for (name, _, mode, sha) in entries {
        payload.extend_from_slice(mode.as_bytes());
        payload.push(b' ');
        payload.extend_from_slice(name.as_bytes());
        payload.push(0);
        payload.extend_from_slice(&sha);
    }

    let mut ctx = DigestContext::new(&SHA1_FOR_LEGACY_USE_ONLY);
    let header = format!("tree {}\0", payload.len());
    ctx.update(header.as_bytes());
    ctx.update(&payload);
    let digest = ctx.finish();
    let mut out = [0u8; 20];
    out.copy_from_slice(digest.as_ref());
    out
}

/// Compute the exact canonical Git SHA-1 root tree object ID from a complete
/// repository leaf map `{relative_path -> (mode, kind, sha1)}`.
pub(super) fn compute_git_tree_sha1(
    leaves: &BTreeMap<String, TreeEntryLeaf>,
) -> Result<String, ()> {
    let mut root = BTreeMap::new();
    for (path, leaf) in leaves {
        let parts = valid_repo_path(path).ok_or(())?;
        let sha_bytes = decode_sha1_bytes(&leaf.sha)?;
        if !matches!(
            (leaf.mode.as_str(), leaf.kind.as_str()),
            ("100644" | "100755" | "120000", "blob") | ("160000", "commit")
        ) {
            return Err(());
        }
        let mut cursor = &mut root;
        for (index, segment) in parts.iter().enumerate() {
            if index + 1 == parts.len() {
                if cursor.contains_key(*segment) {
                    return Err(());
                }
                cursor.insert(
                    (*segment).to_owned(),
                    TreeNode::Leaf {
                        mode: leaf.mode.clone(),
                        sha: sha_bytes,
                    },
                );
            } else {
                let entry = cursor
                    .entry((*segment).to_owned())
                    .or_insert_with(|| TreeNode::Dir(BTreeMap::new()));
                match entry {
                    TreeNode::Dir(sub) => cursor = sub,
                    TreeNode::Leaf { .. } => return Err(()),
                }
            }
        }
    }
    Ok(encode_hex(&hash_tree_dir(&root)))
}

/// Outcome of verifying a rewritten commit (squash-merge or rebase) onto a moved
/// target branch via exact 3-way complete-tree comparison across all paths.
pub(super) enum ThreeWayDiffOutcome {
    /// Diff entries and whether any candidate-changed path already matched `parent_map`
    /// (`s == tp`, which occurs on intermediate commits of a multi-commit rebase).
    Equivalent {
        diff_entries: Vec<Value>,
        has_overlap: bool,
    },
    ContentChanged,
    UnsupportedManifestLocator,
}

/// Verify that `result_map` equals the exact, conflict-free 3-way merge of
/// `(base_map -> source_map)` onto `parent_map` across every repository path,
/// and that every manifest path in `result_map` retains its exact reviewed leaf.
pub(super) fn verify_three_way_moved_target_diff(
    candidate: &DeliveryCandidate,
    base_map: &BTreeMap<String, TreeEntryLeaf>,
    source_map: &BTreeMap<String, TreeEntryLeaf>,
    parent_map: &BTreeMap<String, TreeEntryLeaf>,
    result_map: &BTreeMap<String, TreeEntryLeaf>,
) -> ThreeWayDiffOutcome {
    let all_paths: BTreeSet<&str> = base_map
        .keys()
        .chain(source_map.keys())
        .chain(parent_map.keys())
        .chain(result_map.keys())
        .map(String::as_str)
        .collect();
    let mut diff_entries = Vec::new();
    let mut has_overlap = false;
    for path in all_paths {
        let b = base_map.get(path);
        let s = source_map.get(path);
        let tp = parent_map.get(path);
        let r = result_map.get(path);
        let expected = if s == b {
            tp
        } else if tp == b {
            s
        } else if s == tp {
            has_overlap = true;
            s
        } else {
            // Both candidate and moved target modified the same path differently;
            // fail closed because conflict resolution introduces unreviewed edits.
            return ThreeWayDiffOutcome::ContentChanged;
        };
        if r != expected {
            return ThreeWayDiffOutcome::ContentChanged;
        }
        if s != b {
            diff_entries.push(json!([
                path,
                s.map(|e| (&e.mode, &e.kind, &e.sha)),
                r.map(|e| (&e.mode, &e.kind, &e.sha)),
            ]));
        }
    }
    for entry in &candidate.manifest.entries {
        let Some(path) = entry.locator.strip_prefix("git-blob:") else {
            return ThreeWayDiffOutcome::UnsupportedManifestLocator;
        };
        let Some(source_leaf) = source_map.get(path) else {
            return ThreeWayDiffOutcome::ContentChanged;
        };
        if result_map.get(path) != Some(source_leaf) {
            return ThreeWayDiffOutcome::ContentChanged;
        }
    }
    ThreeWayDiffOutcome::Equivalent {
        diff_entries,
        has_overlap,
    }
}

/// Verify that every manifest entry retains its exact Git leaf (mode, kind, sha)
/// between `source_map` and `result_map` (used for `RetainedAncestorArtifacts`).
pub(super) fn manifest_leaves_retained(
    candidate: &DeliveryCandidate,
    source_map: &BTreeMap<String, TreeEntryLeaf>,
    result_map: &BTreeMap<String, TreeEntryLeaf>,
) -> ThreeWayDiffOutcome {
    for entry in &candidate.manifest.entries {
        let Some(path) = entry.locator.strip_prefix("git-blob:") else {
            return ThreeWayDiffOutcome::UnsupportedManifestLocator;
        };
        let Some(source_leaf) = source_map.get(path) else {
            return ThreeWayDiffOutcome::ContentChanged;
        };
        if result_map.get(path) != Some(source_leaf) {
            return ThreeWayDiffOutcome::ContentChanged;
        }
    }
    ThreeWayDiffOutcome::Equivalent {
        diff_entries: Vec::new(),
        has_overlap: false,
    }
}

pub(super) fn compute_patch_equivalence_digest(
    base_rev: &str,
    target_parent: &str,
    source_rev: &str,
    result_rev: &str,
    source_tree: &str,
    result_tree: &str,
    diff_entries: &[Value],
) -> Result<String, ()> {
    let bytes = serde_json::to_vec(&json!([
        "equivalent_moved_target_diff_v1",
        base_rev,
        target_parent,
        source_rev,
        result_rev,
        source_tree,
        result_tree,
        diff_entries,
    ]))
    .map_err(|_| ())?;
    Ok(digest(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_tree_matches_canonical_git_sha1() {
        let empty = BTreeMap::new();
        assert_eq!(
            compute_git_tree_sha1(&empty).unwrap(),
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        );
    }

    #[test]
    fn git_tree_sort_order_matches_git_base_name_compare() {
        // In Git, blob "foo-bar" ('-' = 0x2d) sorts BEFORE tree "foo" ('/' = 0x2f),
        // while blob "foo" (0x00) sorts BEFORE blob "foo-bar" ('-' = 0x2d).
        assert_eq!(
            git_tree_entry_cmp(("foo-bar", false), ("foo", true)),
            Ordering::Less
        );
        assert_eq!(
            git_tree_entry_cmp(("foo", false), ("foo-bar", false)),
            Ordering::Less
        );
    }

    #[test]
    fn tree_hash_changes_on_mode_or_nonmanifest_path_edits() {
        let blob_a = "a".repeat(40);
        let mut t1 = BTreeMap::new();
        t1.insert(
            "result.txt".into(),
            TreeEntryLeaf {
                mode: "100644".into(),
                kind: "blob".into(),
                sha: blob_a.clone(),
            },
        );
        let mut t2 = t1.clone();
        t2.get_mut("result.txt").unwrap().mode = "100755".into();
        let mut t3 = t1.clone();
        t3.insert(
            "dir/extra.txt".into(),
            TreeEntryLeaf {
                mode: "100644".into(),
                kind: "blob".into(),
                sha: blob_a,
            },
        );
        let h1 = compute_git_tree_sha1(&t1).unwrap();
        let h2 = compute_git_tree_sha1(&t2).unwrap();
        let h3 = compute_git_tree_sha1(&t3).unwrap();
        assert_ne!(h1, h2);
        assert_ne!(h1, h3);
        assert_ne!(h2, h3);
    }

    #[test]
    fn tree_hash_matches_real_git_rev_parse_tree_when_git_is_available() {
        let dir = std::env::temp_dir().join(format!("awr-tree-hash-test-{}", awr_core::Id::new()));
        std::fs::create_dir(&dir).unwrap();
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
        };
        if let Ok(init) = run(&["init", "--object-format=sha1", "-b", "main"])
            && init.status.success()
        {
            std::fs::write(dir.join("foo-bar"), b"dash file\n").unwrap();
            std::fs::create_dir(dir.join("foo")).unwrap();
            std::fs::write(dir.join("foo/nested.txt"), b"nested content\n").unwrap();
            assert!(run(&["add", "."]).unwrap().status.success());
            assert!(run(&["commit", "-m", "initial"]).unwrap().status.success());
            let expected_tree =
                String::from_utf8(run(&["rev-parse", "HEAD^{tree}"]).unwrap().stdout)
                    .unwrap()
                    .trim()
                    .to_owned();
            let ls_tree =
                String::from_utf8(run(&["ls-tree", "-r", "HEAD"]).unwrap().stdout).unwrap();
            let mut leaves = BTreeMap::new();
            for line in ls_tree.lines() {
                let (meta, path) = line.split_once('\t').unwrap();
                let parts: Vec<&str> = meta.split_whitespace().collect();
                leaves.insert(
                    path.to_owned(),
                    TreeEntryLeaf {
                        mode: parts[0].to_owned(),
                        kind: parts[1].to_owned(),
                        sha: parts[2].to_owned(),
                    },
                );
            }
            assert_eq!(compute_git_tree_sha1(&leaves).unwrap(), expected_tree);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
