//! Bounded provider reads establish content identity, never integration authority.
use super::{GitHubCheckObservation, GitHubError, MANIFEST_CHECK, Query, sha};
use awr_team::delivery::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};
use url::Url;

const MAX_TREE_LEAVES: usize = 16_384;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeEntryLeaf {
    mode: String,
    kind: String,
    sha: String,
}

fn unavailable(reason: ContentProofUnavailableReason) -> IntegrationContentWitness {
    IntegrationContentWitness::Unavailable { reason }
}

impl Query<'_> {
    /// REST comparison has no `head_commit` field. Bind its response URL to the
    /// exact requested revision pair, independently of commit-list pagination.
    /// This checks identity only and never follows a provider-supplied URL.
    pub(super) fn comparison(&mut self, base: &str, head: &str) -> Result<Value, GitHubError> {
        let pair = format!("{base}...{head}");
        let comparison = self.required(&["compare", &pair])?;
        let mut expected = Url::parse(&self.adapter.config.api_base_url).unwrap();
        expected
            .path_segments_mut()
            .map_err(|_| GitHubError::InvalidConfiguration)?
            .pop_if_empty()
            .extend([
                "repos",
                &self.adapter.config.owner,
                &self.adapter.config.repository,
                "compare",
                &pair,
            ]);
        let actual = comparison["url"]
            .as_str()
            .and_then(|value| Url::parse(value).ok())
            .ok_or(GitHubError::BindingMismatch)?;
        let expected_parts: Vec<_> = expected.path_segments().unwrap().collect();
        let actual_parts: Vec<_> = actual
            .path_segments()
            .ok_or(GitHubError::BindingMismatch)?
            .collect();
        let repository_part = expected_parts.len() - 4;
        let same_path = actual_parts.len() == expected_parts.len()
            && actual_parts
                .iter()
                .zip(&expected_parts)
                .enumerate()
                .all(|(index, (a, e))| {
                    if index == repository_part || index == repository_part + 1 {
                        a.eq_ignore_ascii_case(e)
                    } else {
                        a == e
                    }
                });
        if actual.origin() != expected.origin()
            || !actual.username().is_empty()
            || actual.password().is_some()
            || actual.query().is_some()
            || actual.fragment().is_some()
            || !same_path
            || sha(&comparison["base_commit"]["sha"])? != base
        {
            return Err(GitHubError::BindingMismatch);
        }
        Ok(comparison)
    }

    /// A status or merge base from another requested pair cannot prove ancestry.
    pub(super) fn contains(&mut self, base: &str, head: &str) -> Result<bool, GitHubError> {
        if base == head {
            return Ok(true);
        }
        let comparison = self.comparison(base, head)?;
        let ancestor = sha(&comparison["merge_base_commit"]["sha"])? == base;
        match comparison["status"].as_str() {
            Some("ahead" | "identical") if ancestor => Ok(true),
            Some("behind" | "diverged") if !ancestor => Ok(false),
            _ => Err(GitHubError::InvalidResponse),
        }
    }

    /// Read every subtree, including paths outside the selected manifest. Git's
    /// root tree identity includes all paths, modes and object identities. These
    /// observations trust the configured provider transport, not caller URLs or
    /// a caller-supplied tree. Every response is nonrecursive and nontruncated,
    /// and uses the existing aggregate request, response and deadline budgets.
    fn complete_tree(&mut self, root: &str) -> Result<(), GitHubError> {
        let mut pending = vec![(root.to_owned(), false)];
        let mut visiting = BTreeSet::new();
        let mut complete = BTreeSet::new();
        while let Some((id, exiting)) = pending.pop() {
            if Instant::now() >= self.deadline {
                return Err(GitHubError::TimedOut);
            }
            if exiting {
                visiting.remove(&id);
                complete.insert(id);
                continue;
            }
            if complete.contains(&id) {
                continue;
            }
            if !visiting.insert(id.clone()) {
                return Err(GitHubError::InvalidResponse);
            }
            let tree = self.tree(&id)?;
            pending.push((id, true));
            let mut paths = BTreeSet::new();
            for entry in tree["tree"].as_array().unwrap() {
                let path = entry["path"].as_str().ok_or(GitHubError::InvalidResponse)?;
                if path.is_empty()
                    || matches!(path, "." | "..")
                    || path.contains(['/', '\0'])
                    || !paths.insert(path)
                {
                    return Err(GitHubError::InvalidResponse);
                }
                let object = sha(&entry["sha"])?;
                match (entry["mode"].as_str(), entry["type"].as_str()) {
                    (Some("040000"), Some("tree")) => pending.push((object, false)),
                    (Some("100644" | "100755" | "120000"), Some("blob")) => {}
                    // A gitlink belongs to the snapshot, not to this repository's
                    // reachable tree. Do not follow a different repository.
                    (Some("160000"), Some("commit")) => {}
                    _ => return Err(GitHubError::InvalidResponse),
                }
            }
        }
        Ok(())
    }

    fn collect_complete_tree(
        &mut self,
        root: &str,
    ) -> Result<BTreeMap<String, TreeEntryLeaf>, GitHubError> {
        let mut leaves = BTreeMap::new();
        let mut pending: Vec<(String, String, bool)> =
            vec![(root.to_owned(), String::new(), false)];
        let mut visiting = BTreeSet::new();
        while let Some((id, prefix, exiting)) = pending.pop() {
            if Instant::now() >= self.deadline {
                return Err(GitHubError::TimedOut);
            }
            if exiting {
                visiting.remove(&id);
                continue;
            }
            if !visiting.insert(id.clone()) {
                return Err(GitHubError::InvalidResponse);
            }
            let tree = self.tree(&id)?;
            pending.push((id, prefix.clone(), true));
            let mut paths = BTreeSet::new();
            for entry in tree["tree"].as_array().unwrap() {
                let path = entry["path"].as_str().ok_or(GitHubError::InvalidResponse)?;
                if path.is_empty()
                    || matches!(path, "." | "..")
                    || path.contains(['/', '\0'])
                    || !paths.insert(path)
                {
                    return Err(GitHubError::InvalidResponse);
                }
                let full_path = if prefix.is_empty() {
                    path.to_owned()
                } else {
                    format!("{prefix}/{path}")
                };
                let object = sha(&entry["sha"])?;
                match (entry["mode"].as_str(), entry["type"].as_str()) {
                    (Some("040000"), Some("tree")) => pending.push((object, full_path, false)),
                    (Some(mode @ ("100644" | "100755" | "120000")), Some("blob")) => {
                        if leaves.len() >= MAX_TREE_LEAVES {
                            return Err(GitHubError::OutputLimit);
                        }
                        leaves.insert(
                            full_path,
                            TreeEntryLeaf {
                                mode: mode.into(),
                                kind: "blob".into(),
                                sha: object,
                            },
                        );
                    }
                    (Some("160000"), Some("commit")) => {
                        if leaves.len() >= MAX_TREE_LEAVES {
                            return Err(GitHubError::OutputLimit);
                        }
                        leaves.insert(
                            full_path,
                            TreeEntryLeaf {
                                mode: "160000".into(),
                                kind: "commit".into(),
                                sha: object,
                            },
                        );
                    }
                    _ => return Err(GitHubError::InvalidResponse),
                }
            }
        }
        Ok(leaves)
    }

    pub(super) fn content_witness(
        &mut self,
        candidate: &DeliveryCandidate,
        source_tree: &str,
        result: Option<&RevisionRef>,
    ) -> Result<(IntegrationContentWitness, Vec<GitHubCheckObservation>), GitHubError> {
        let source = candidate.binding.source_revision.as_ref().unwrap();
        let Some(result) = result else {
            return Ok((
                unavailable(ContentProofUnavailableReason::NotObserved),
                Vec::new(),
            ));
        };
        if source == result {
            self.complete_tree(source_tree)?;
            return Ok((IntegrationContentWitness::ExactRevision, Vec::new()));
        }
        let TargetPrecondition::Exact(base) = &candidate.binding.target.precondition else {
            return Ok((
                unavailable(ContentProofUnavailableReason::BaseChanged),
                Vec::new(),
            ));
        };
        let (result_tree, result_parents) = self.commit_with_parents(&result.value)?;
        let base_tree = self.commit(&base.value)?;
        if !self.contains(&base.value, &source.value)?
            || !self.contains(&base.value, &result.value)?
        {
            return Ok((
                unavailable(ContentProofUnavailableReason::BaseChanged),
                Vec::new(),
            ));
        }
        if source_tree == result_tree {
            self.complete_tree(source_tree)?;
            let snapshot = CompleteSnapshotIdentity {
                resource: self.adapter.config.resource.clone(),
                format: SnapshotIdentityFormat::GitTreeSha1,
                value: source_tree.into(),
            };
            return Ok((
                IntegrationContentWitness::MatchingCompleteSnapshots {
                    source_snapshot: snapshot.clone(),
                    result_snapshot: snapshot,
                    retained_base: base.clone(),
                },
                Vec::new(),
            ));
        }
        // Rewritten history onto a moved target branch (squash-merge or rebase):
        // require a single-parent commit whose parent moved past `base`, prove exact
        // 3-way tree diff equivalence across every repository path, and verify required
        // CI checks on `result_revision` itself.
        if result_parents.len() != 1 {
            return Ok((
                unavailable(ContentProofUnavailableReason::ContentChanged),
                Vec::new(),
            ));
        }
        let target_parent = result_parents[0].clone();
        if target_parent == base.value || target_parent == result.value {
            return Ok((
                unavailable(ContentProofUnavailableReason::ContentChanged),
                Vec::new(),
            ));
        }
        if !self.contains(&base.value, &target_parent)? {
            return Ok((
                unavailable(ContentProofUnavailableReason::BaseChanged),
                Vec::new(),
            ));
        }
        let target_parent_tree = self.commit(&target_parent)?;
        let base_map = self.collect_complete_tree(&base_tree)?;
        let source_map = self.collect_complete_tree(source_tree)?;
        let parent_map = self.collect_complete_tree(&target_parent_tree)?;
        let result_map = self.collect_complete_tree(&result_tree)?;

        let all_paths: BTreeSet<&str> = base_map
            .keys()
            .chain(source_map.keys())
            .chain(parent_map.keys())
            .chain(result_map.keys())
            .map(String::as_str)
            .collect();
        let mut diff_entries = Vec::new();
        for path in all_paths {
            let b = base_map.get(path);
            let s = source_map.get(path);
            let tp = parent_map.get(path);
            let r = result_map.get(path);
            let expected = if s == b {
                tp
            } else if tp == b || s == tp {
                s
            } else {
                // Both the PR and the moved target modified the same path differently;
                // fail closed because conflict resolution introduces unreviewed edits.
                return Ok((
                    unavailable(ContentProofUnavailableReason::ContentChanged),
                    Vec::new(),
                ));
            };
            if r != expected {
                return Ok((
                    unavailable(ContentProofUnavailableReason::ContentChanged),
                    Vec::new(),
                ));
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
                return Ok((
                    unavailable(ContentProofUnavailableReason::Unsupported),
                    Vec::new(),
                ));
            };
            let Some(source_leaf) = source_map.get(path) else {
                return Ok((
                    unavailable(ContentProofUnavailableReason::ContentChanged),
                    Vec::new(),
                ));
            };
            if result_map.get(path) != Some(source_leaf) {
                return Ok((
                    unavailable(ContentProofUnavailableReason::ContentChanged),
                    Vec::new(),
                ));
            }
        }

        let digest_input = serde_json::to_vec(&json!([
            "equivalent_moved_target_diff_v1",
            base.value,
            target_parent,
            source.value,
            result.value,
            source_tree,
            result_tree,
            diff_entries,
        ]))
        .map_err(|_| GitHubError::InvalidResponse)?;
        let patch_equivalence_digest = super::digest(&digest_input);

        let target_checks = self.checks_on_revision(candidate, &result.value)?;
        let has_unsupported_checks = candidate.binding.required_checks.iter().any(|check| {
            check != MANIFEST_CHECK && !self.adapter.config.checks.iter().any(|m| &m.check == check)
        });
        let target_checks_verified = !has_unsupported_checks
            && target_checks
                .iter()
                .all(|check| check.outcome == VerificationOutcome::Passed);

        Ok((
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                source_snapshot: source_tree.into(),
                result_snapshot: result_tree.clone(),
                base_revision: base.value.clone(),
                target_parent_revision: target_parent,
                expected_merged_tree: result_tree,
                patch_equivalence_digest,
                target_checks_verified,
            },
            target_checks,
        ))
    }
}
