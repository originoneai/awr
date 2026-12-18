//! Bounded complete-tree reads. Rewritten history is observed, never performed.
use super::{LocalGitAdapter, LocalGitError, MANIFEST_CHECK, blob_path};
use awr_team::delivery::*;
use serde_json::json;

const MAX_REBASE_CHAIN_STEPS: usize = 64;

fn unavailable(reason: ContentProofUnavailableReason) -> IntegrationContentWitness {
    IntegrationContentWitness::Unavailable { reason }
}

fn valid_oid_hex(value: &str, format: &RevisionFormat) -> bool {
    let expected_len = match format {
        RevisionFormat::GitSha1 => 40,
        RevisionFormat::GitSha256 => 64,
        RevisionFormat::Artifact => return false,
    };
    value.len() == expected_len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl LocalGitAdapter {
    pub(super) async fn content_witness(
        &self,
        candidate: &DeliveryCandidate,
        result: Option<&RevisionRef>,
        source_available: bool,
        source_is_ancestor: Option<bool>,
    ) -> IntegrationContentWitness {
        self.resolve_content(candidate, result, source_available, source_is_ancestor)
            .await
            .unwrap_or_else(|_| unavailable(ContentProofUnavailableReason::HistoryUnavailable))
    }

    async fn tree(
        &self,
        revision: &RevisionRef,
    ) -> Result<Option<CompleteSnapshotIdentity>, LocalGitError> {
        if revision.resource != self.config.resource
            || revision.format != self.format
            || revision.validate().is_err()
            || self
                .git
                .text(&["cat-file", "-t", &revision.value])
                .await?
                .as_deref()
                != Some("commit")
        {
            return Ok(None);
        }
        let spec = format!("{}^{{tree}}", revision.value);
        let Some(value) = self.git.text(&["rev-parse", "--verify", &spec]).await? else {
            return Ok(None);
        };
        let tree = CompleteSnapshotIdentity {
            resource: self.config.resource.clone(),
            format: if self.format == RevisionFormat::GitSha1 {
                SnapshotIdentityFormat::GitTreeSha1
            } else {
                SnapshotIdentityFormat::GitTreeSha256
            },
            value,
        };
        if tree.validate().is_err()
            || self
                .git
                .text(&["cat-file", "-t", &tree.value])
                .await?
                .as_deref()
                != Some("tree")
        {
            return Ok(None);
        }
        Ok(Some(tree))
    }

    async fn resolve_content(
        &self,
        candidate: &DeliveryCandidate,
        result: Option<&RevisionRef>,
        source_available: bool,
        source_is_ancestor: Option<bool>,
    ) -> Result<IntegrationContentWitness, LocalGitError> {
        let (Some(source), Some(result)) = (candidate.binding.source_revision.as_ref(), result)
        else {
            return Ok(unavailable(ContentProofUnavailableReason::NotObserved));
        };
        if source.format != self.format || result.format != self.format {
            return Ok(unavailable(ContentProofUnavailableReason::Unsupported));
        }
        if !source_available {
            return Ok(unavailable(
                ContentProofUnavailableReason::HistoryUnavailable,
            ));
        }
        if source == result {
            return Ok(IntegrationContentWitness::ExactRevision);
        }
        let TargetPrecondition::Exact(base) = &candidate.binding.target.precondition else {
            return Ok(unavailable(ContentProofUnavailableReason::BaseChanged));
        };
        if base.resource != self.config.resource || base.format != self.format {
            return Ok(unavailable(ContentProofUnavailableReason::Unsupported));
        }
        if self
            .git
            .text(&["cat-file", "-t", &base.value])
            .await?
            .as_deref()
            != Some("commit")
        {
            return Ok(unavailable(
                ContentProofUnavailableReason::HistoryUnavailable,
            ));
        }
        for revision in [source, result] {
            match self
                .git
                .run(
                    &["merge-base", "--is-ancestor", &base.value, &revision.value],
                    4096,
                )
                .await?
                .code
            {
                0 => {}
                1 => return Ok(unavailable(ContentProofUnavailableReason::BaseChanged)),
                _ => {
                    return Ok(unavailable(
                        ContentProofUnavailableReason::HistoryUnavailable,
                    ));
                }
            }
        }
        if source_is_ancestor == Some(true) {
            // Compare tree entries rather than blob bytes alone: chmod, removal
            // and type changes invalidate the delivered artifact too. GitProcess
            // already enforces --literal-pathspecs; pass the validated path as-is.
            let mut args = vec![
                "diff-tree".to_owned(),
                "-r".into(),
                "--quiet".into(),
                "--no-ext-diff".into(),
                "--no-textconv".into(),
                "--no-renames".into(),
                "--ignore-submodules=none".into(),
                source.value.clone(),
                result.value.clone(),
                "--".into(),
            ];
            for entry in &candidate.manifest.entries {
                let Some(path) = blob_path(&entry.locator) else {
                    return Ok(unavailable(ContentProofUnavailableReason::Unsupported));
                };
                args.push(path.into());
            }
            return Ok(
                match self
                    .git
                    .run(&args.iter().map(String::as_str).collect::<Vec<_>>(), 4096)
                    .await?
                    .code
                {
                    0 => IntegrationContentWitness::RetainedAncestorArtifacts,
                    1 => unavailable(ContentProofUnavailableReason::ContentChanged),
                    _ => unavailable(ContentProofUnavailableReason::HistoryUnavailable),
                },
            );
        }
        let (Some(source_snapshot), Some(result_snapshot)) =
            (self.tree(source).await?, self.tree(result).await?)
        else {
            return Ok(unavailable(
                ContentProofUnavailableReason::HistoryUnavailable,
            ));
        };
        if source_snapshot != result_snapshot {
            return self
                .verify_moved_target_diff(
                    candidate,
                    base,
                    source,
                    result,
                    &source_snapshot,
                    &result_snapshot,
                )
                .await;
        }
        // A tree hash covers every path and mode. Check its whole reachable
        // object graph as well, including blobs outside the selected manifest.
        // Quiet traversal is bounded by the existing command/inspection limits
        // and cannot fetch missing objects or execute a helper.
        if !self.tree_objects_complete(&source_snapshot.value).await? {
            return Ok(unavailable(
                ContentProofUnavailableReason::HistoryUnavailable,
            ));
        }
        Ok(IntegrationContentWitness::MatchingCompleteSnapshots {
            source_snapshot,
            result_snapshot,
            retained_base: base.clone(),
        })
    }

    async fn tree_objects_complete(&self, tree_oid: &str) -> Result<bool, LocalGitError> {
        Ok(self
            .git
            .run(
                &[
                    "rev-list",
                    "--objects",
                    "--quiet",
                    "--missing=error",
                    tree_oid,
                ],
                4096,
            )
            .await?
            .code
            == 0)
    }

    async fn single_parent(&self, commit: &str) -> Result<Option<String>, LocalGitError> {
        let Some(line) = self
            .git
            .text(&["rev-list", "--parents", "-n", "1", commit])
            .await?
        else {
            return Ok(None);
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 2 || parts[0] != commit || !valid_oid_hex(parts[1], &self.format) {
            return Ok(None);
        }
        Ok(Some(parts[1].to_owned()))
    }

    /// Verify rewritten history (squash-merge or rebase) onto a target branch
    /// that moved past `base`. Uses Git's working-tree-free 3-way `merge-tree
    /// --write-tree --merge-base=<base> <target_parent> <source>` and requires:
    /// 1. Zero merge conflicts (`merge-tree` exits 0),
    /// 2. Computed 3-way merged tree OID equals `result^{tree}` identically,
    /// 3. Complete reachable object graphs on both source and result trees,
    /// 4. Every manifest path in `result` keeps the exact blob OID & mode from
    ///    the merged tree (and source).
    /// Any extra/dropped edit or conflict fails closed with `ContentChanged`.
    async fn verify_moved_target_diff(
        &self,
        candidate: &DeliveryCandidate,
        base: &RevisionRef,
        source: &RevisionRef,
        result: &RevisionRef,
        source_snapshot: &CompleteSnapshotIdentity,
        result_snapshot: &CompleteSnapshotIdentity,
    ) -> Result<IntegrationContentWitness, LocalGitError> {
        let Some(first_parent) = self.single_parent(&result.value).await? else {
            return Ok(unavailable(ContentProofUnavailableReason::ContentChanged));
        };
        let mut parent_candidates = vec![first_parent];

        // Multi-commit rebase: if `base..source` contains `k` commits (2..=64),
        // the moved target tip before the rebased series is the `k`-th single-parent
        // ancestor of `result`.
        let range = format!("{}..{}", base.value, source.value);
        if let Some(count_text) = self.git.text(&["rev-list", "--count", &range]).await?
            && let Ok(commit_count) = count_text.parse::<usize>()
            && (2..=MAX_REBASE_CHAIN_STEPS).contains(&commit_count)
        {
            let mut cursor = result.value.clone();
            let mut chain_ok = true;
            for _ in 0..commit_count {
                match self.single_parent(&cursor).await? {
                    Some(parent) => cursor = parent,
                    None => {
                        chain_ok = false;
                        break;
                    }
                }
            }
            if chain_ok
                && cursor != base.value
                && cursor != result.value
                && !parent_candidates.contains(&cursor)
            {
                parent_candidates.push(cursor);
            }
        }

        let merge_base_arg = format!("--merge-base={}", base.value);
        let mut matched_parent: Option<(String, String)> = None;
        for target_parent in parent_candidates {
            if target_parent == base.value || target_parent == result.value {
                continue;
            }
            if self
                .git
                .text(&["cat-file", "-t", &target_parent])
                .await?
                .as_deref()
                != Some("commit")
            {
                continue;
            }
            if self
                .git
                .run(
                    &["merge-base", "--is-ancestor", &base.value, &target_parent],
                    4096,
                )
                .await?
                .code
                != 0
            {
                continue;
            }
            let merge = self
                .git
                .run(
                    &[
                        "merge-tree",
                        "--write-tree",
                        &merge_base_arg,
                        &target_parent,
                        &source.value,
                    ],
                    65536,
                )
                .await?;
            if merge.code != 0 {
                continue;
            }
            let Ok(stdout) = std::str::from_utf8(&merge.bytes) else {
                continue;
            };
            let expected_merged_tree = stdout.lines().next().unwrap_or("").trim();
            if valid_oid_hex(expected_merged_tree, &self.format)
                && expected_merged_tree == result_snapshot.value
            {
                matched_parent = Some((target_parent, expected_merged_tree.to_owned()));
                break;
            }
        }

        let Some((target_parent, expected_merged_tree)) = matched_parent else {
            return Ok(unavailable(ContentProofUnavailableReason::ContentChanged));
        };

        if !self.tree_objects_complete(&source_snapshot.value).await?
            || !self.tree_objects_complete(&result_snapshot.value).await?
        {
            return Ok(unavailable(
                ContentProofUnavailableReason::HistoryUnavailable,
            ));
        }

        // Verify every manifest entry in `result` matches exact blob OID and mode
        // in both the expected 3-way merged tree and the reviewed source tree.
        for entry in &candidate.manifest.entries {
            let Some(path) = blob_path(&entry.locator) else {
                return Ok(unavailable(ContentProofUnavailableReason::Unsupported));
            };
            let result_tree_entry = self
                .git
                .run(&["ls-tree", "-z", &result_snapshot.value, "--", path], 4096)
                .await?;
            let expected_tree_entry = self
                .git
                .run(&["ls-tree", "-z", &expected_merged_tree, "--", path], 4096)
                .await?;
            let source_tree_entry = self
                .git
                .run(&["ls-tree", "-z", &source_snapshot.value, "--", path], 4096)
                .await?;
            if result_tree_entry.code != 0
                || expected_tree_entry.code != 0
                || source_tree_entry.code != 0
                || result_tree_entry.bytes.is_empty()
                || result_tree_entry.bytes != expected_tree_entry.bytes
                || result_tree_entry.bytes != source_tree_entry.bytes
            {
                return Ok(unavailable(ContentProofUnavailableReason::ContentChanged));
            }
        }

        let digest_input = serde_json::to_vec(&json!([
            "equivalent_moved_target_diff_v1",
            base.value,
            target_parent,
            source.value,
            result.value,
            source_snapshot.value,
            result_snapshot.value,
            expected_merged_tree,
        ]))
        .map_err(|_| LocalGitError::RepositoryUnavailable)?;
        let patch_equivalence_digest = super::super::digest(&digest_input);

        let target_checks_verified = candidate
            .binding
            .required_checks
            .iter()
            .all(|check| check == MANIFEST_CHECK);

        Ok(IntegrationContentWitness::EquivalentMovedTargetDiff {
            source_snapshot: source_snapshot.value.clone(),
            result_snapshot: result_snapshot.value.clone(),
            base_revision: base.value.clone(),
            target_parent_revision: target_parent,
            expected_merged_tree,
            patch_equivalence_digest,
            target_checks_verified,
        })
    }
}
