//! Bounded Gitea / Forgejo REST API v1 reads for complete-tree content equivalence
//! proofs and release/tag observations. Never grants approval or completion.

use super::{GiteaCheckObservation, GiteaError, MANIFEST_CHECK, Query, sha};
use crate::delivery_adapter::{
    digest, text,
    trait_adapter::{AdapterReleaseObservation, AdapterReleaseRequest, DeliveryAdapterError},
    tree_proof::{
        MAX_REBASE_CHAIN_STEPS, MAX_TREE_LEAVES, ThreeWayDiffOutcome, TreeEntryLeaf,
        compute_patch_equivalence_digest, manifest_leaves_retained, valid_git_sha1,
        valid_sha256_hex, verify_three_way_moved_target_diff,
    },
};
use awr_team::delivery::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

fn unavailable(reason: ContentProofUnavailableReason) -> IntegrationContentWitness {
    IntegrationContentWitness::Unavailable { reason }
}

impl Query<'_> {
    /// Check commit ancestry (`base` is an ancestor of `head`) via Gitea/Forgejo's
    /// `GET /repos/:owner/:repo/compare/:base...:head`.
    /// Supports both explicit `merge_base` / `merge_base_commit.sha` fields and
    /// Gitea 1.21's `(total_commits, commits)` format using the exact reverse-compare
    /// identity (`base` is an ancestor of `head` iff `head..base` is empty and
    /// `base..head` is non-empty when `base != head`).
    pub(super) fn contains(&mut self, base: &str, head: &str) -> Result<bool, GiteaError> {
        if base == head {
            return Ok(true);
        }
        let pair = format!("{base}...{head}");
        let comparison = self.required(&["compare", &pair])?;
        if let Some(base_commit_sha) = comparison["base_commit"]["sha"].as_str()
            && base_commit_sha != base
        {
            return Err(GiteaError::BindingMismatch);
        }
        if let Some(mb_val) = comparison
            .get("merge_base")
            .filter(|v| !v.is_null())
            .or_else(|| {
                comparison["merge_base_commit"]
                    .get("sha")
                    .filter(|v| !v.is_null())
            })
        {
            let mb = sha(mb_val)?;
            if let Some(status) = comparison["status"].as_str() {
                return match status {
                    "ahead" | "identical" if mb == base => Ok(true),
                    "behind" | "diverged" if mb != base => Ok(false),
                    _ => Err(GiteaError::InvalidResponse),
                };
            }
            return Ok(mb == base);
        }

        let forward_total = comparison["total_commits"]
            .as_u64()
            .ok_or(GiteaError::InvalidResponse)?;
        let forward_commits = comparison["commits"]
            .as_array()
            .ok_or(GiteaError::InvalidResponse)?;
        if forward_total == 0 || forward_commits.is_empty() {
            return Ok(false);
        }
        let reverse_pair = format!("{head}...{base}");
        let reverse = self.required(&["compare", &reverse_pair])?;
        let reverse_total = reverse["total_commits"]
            .as_u64()
            .ok_or(GiteaError::InvalidResponse)?;
        let reverse_commits = reverse["commits"]
            .as_array()
            .ok_or(GiteaError::InvalidResponse)?;
        Ok(reverse_total == 0 && reverse_commits.is_empty())
    }

    /// Walk every non-recursive subtree of `root` to verify tree structural integrity
    /// and collect the complete repository leaf map (including non-manifest files and modes).
    pub(super) fn collect_complete_tree(
        &mut self,
        root: &str,
    ) -> Result<BTreeMap<String, TreeEntryLeaf>, GiteaError> {
        let mut leaves = BTreeMap::new();
        let mut pending: Vec<(String, String, bool)> =
            vec![(root.to_owned(), String::new(), false)];
        let mut visiting = BTreeSet::new();
        while let Some((id, prefix, exiting)) = pending.pop() {
            if Instant::now() >= self.deadline {
                return Err(GiteaError::TimedOut);
            }
            if exiting {
                visiting.remove(&id);
                continue;
            }
            if !visiting.insert(id.clone()) {
                return Err(GiteaError::InvalidResponse);
            }
            let tree = self.tree(&id)?;
            pending.push((id, prefix.clone(), true));
            let mut paths = BTreeSet::new();
            for entry in tree["tree"].as_array().unwrap() {
                let path = entry["path"].as_str().ok_or(GiteaError::InvalidResponse)?;
                if path.is_empty()
                    || matches!(path, "." | "..")
                    || path.contains(['/', '\0'])
                    || !paths.insert(path)
                {
                    return Err(GiteaError::InvalidResponse);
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
                            return Err(GiteaError::OutputLimit);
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
                            return Err(GiteaError::OutputLimit);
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
                    _ => return Err(GiteaError::InvalidResponse),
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
        contains_source: Option<bool>,
    ) -> Result<(IntegrationContentWitness, Vec<GiteaCheckObservation>), GiteaError> {
        let source = candidate.binding.source_revision.as_ref().unwrap();
        let Some(result) = result else {
            return Ok((
                unavailable(ContentProofUnavailableReason::NotObserved),
                Vec::new(),
            ));
        };
        if source == result {
            self.collect_complete_tree(source_tree)?;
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
            self.collect_complete_tree(source_tree)?;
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
        if contains_source == Some(true) {
            let source_map = self.collect_complete_tree(source_tree)?;
            let result_map = self.collect_complete_tree(&result_tree)?;
            return Ok((
                match manifest_leaves_retained(candidate, &source_map, &result_map) {
                    ThreeWayDiffOutcome::Equivalent { .. } => {
                        IntegrationContentWitness::RetainedAncestorArtifacts
                    }
                    ThreeWayDiffOutcome::ContentChanged => {
                        unavailable(ContentProofUnavailableReason::ContentChanged)
                    }
                    ThreeWayDiffOutcome::UnsupportedManifestLocator => {
                        unavailable(ContentProofUnavailableReason::Unsupported)
                    }
                },
                Vec::new(),
            ));
        }

        if result_parents.len() != 1 {
            return Ok((
                unavailable(ContentProofUnavailableReason::ContentChanged),
                Vec::new(),
            ));
        }
        let base_map = self.collect_complete_tree(&base_tree)?;
        let source_map = self.collect_complete_tree(source_tree)?;
        let result_map = self.collect_complete_tree(&result_tree)?;

        let mut candidate_parents = Vec::new();
        let mut cursor = result_parents[0].clone();
        for step in 0..MAX_REBASE_CHAIN_STEPS {
            if cursor == base.value || cursor == result.value {
                break;
            }
            candidate_parents.push(cursor.clone());
            if step + 1 >= MAX_REBASE_CHAIN_STEPS {
                break;
            }
            let (_, next_parents) = self.commit_with_parents(&cursor)?;
            if next_parents.len() != 1 {
                break;
            }
            cursor = next_parents[0].clone();
        }
        if candidate_parents.is_empty() {
            return Ok((
                unavailable(ContentProofUnavailableReason::ContentChanged),
                Vec::new(),
            ));
        }

        let mut matched: Option<(String, Vec<Value>)> = None;
        let mut fallback_overlap: Option<(String, Vec<Value>)> = None;
        let mut saw_base_changed = false;
        let mut saw_unsupported = false;
        for target_parent in candidate_parents {
            if !self.contains(&base.value, &target_parent)? {
                saw_base_changed = true;
                continue;
            }
            let parent_tree = self.commit(&target_parent)?;
            let parent_map = self.collect_complete_tree(&parent_tree)?;
            match verify_three_way_moved_target_diff(
                candidate,
                &base_map,
                &source_map,
                &parent_map,
                &result_map,
            ) {
                ThreeWayDiffOutcome::Equivalent {
                    diff_entries,
                    has_overlap: false,
                } => {
                    matched = Some((target_parent, diff_entries));
                    break;
                }
                ThreeWayDiffOutcome::Equivalent {
                    diff_entries,
                    has_overlap: true,
                } => {
                    if fallback_overlap.is_none() {
                        fallback_overlap = Some((target_parent, diff_entries));
                    }
                }
                ThreeWayDiffOutcome::UnsupportedManifestLocator => {
                    saw_unsupported = true;
                    break;
                }
                ThreeWayDiffOutcome::ContentChanged => {}
            }
        }

        let Some((target_parent, diff_entries)) = matched.or(fallback_overlap) else {
            let reason = if saw_unsupported {
                ContentProofUnavailableReason::Unsupported
            } else if saw_base_changed {
                ContentProofUnavailableReason::BaseChanged
            } else {
                ContentProofUnavailableReason::ContentChanged
            };
            return Ok((unavailable(reason), Vec::new()));
        };

        let patch_equivalence_digest = compute_patch_equivalence_digest(
            &base.value,
            &target_parent,
            &source.value,
            &result.value,
            source_tree,
            &result_tree,
            &diff_entries,
        )
        .map_err(|_| GiteaError::InvalidResponse)?;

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

    /// Observe the latest published Gitea / Forgejo release (skipping drafts, and
    /// skipping prereleases when targeting `production` / `prod`), resolve its tag
    /// commit SHA, verify commit status checks, and construct an `AdapterReleaseObservation`.
    pub(super) fn observe_release(
        &mut self,
        req: &AdapterReleaseRequest,
    ) -> Result<Option<AdapterReleaseObservation>, DeliveryAdapterError> {
        if req.work_id != self.adapter.config.work_id
            || !text(&req.target_environment, 128)
            || req
                .expected_artifact_digest
                .as_deref()
                .is_some_and(|d| !valid_sha256_hex(d))
        {
            return Err(DeliveryAdapterError::BindingMismatch);
        }
        self.repository().map_err(DeliveryAdapterError::from)?;

        let releases_val = self
            .get(
                &["releases"],
                &[("limit", "20".into()), ("page", "1".into())],
            )
            .map_err(DeliveryAdapterError::from)?;
        let Some(items) = releases_val.as_ref().and_then(Value::as_array) else {
            return Ok(None);
        };
        let is_prod = req.target_environment.eq_ignore_ascii_case("production")
            || req.target_environment.eq_ignore_ascii_case("prod");
        let Some(release) = items
            .iter()
            .filter(|r| {
                r["draft"].as_bool() != Some(true)
                    && (!is_prod || r["prerelease"].as_bool() != Some(true))
            })
            .max_by_key(|r| r["id"].as_u64().unwrap_or(0))
        else {
            return Ok(None);
        };

        let release_id = release["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .ok_or(DeliveryAdapterError::InvalidResponse)?;
        let tag_name = release["tag_name"]
            .as_str()
            .filter(|s| text(s, 256))
            .ok_or(DeliveryAdapterError::InvalidResponse)?;

        // Resolve the tag to an exact immutable commit SHA.
        let commit_sha = if let Some(tag) = self
            .get(&["tags", tag_name], &[])
            .map_err(DeliveryAdapterError::from)?
        {
            if tag["name"].as_str() != Some(tag_name) {
                return Err(DeliveryAdapterError::BindingMismatch);
            }
            sha(&tag["commit"]["sha"]).map_err(DeliveryAdapterError::from)?
        } else if let Some(commitish) = release["target_commitish"]
            .as_str()
            .filter(|s| valid_git_sha1(s))
        {
            commitish.to_owned()
        } else {
            return Err(DeliveryAdapterError::InvalidResponse);
        };

        // Check structured asset digests if present; otherwise derive deterministic SHA-256
        // from the verified commit and its complete Git tree.
        let asset_digests: Vec<String> = release["assets"]
            .as_array()
            .map(|assets| {
                assets
                    .iter()
                    .filter_map(|a| a["sha256"].as_str())
                    .filter(|s| valid_sha256_hex(s))
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let artifact_digest = if !asset_digests.is_empty() {
            if let Some(expected) = &req.expected_artifact_digest {
                if asset_digests.iter().any(|d| d == expected) {
                    expected.clone()
                } else {
                    return Err(DeliveryAdapterError::PreconditionsChanged);
                }
            } else {
                asset_digests[0].clone()
            }
        } else {
            let tree_sha = self
                .commit(&commit_sha)
                .map_err(DeliveryAdapterError::from)?;
            self.collect_complete_tree(&tree_sha)
                .map_err(DeliveryAdapterError::from)?;
            digest(
                format!(
                    "awr-gitea-release-commit-v1:{}:{commit_sha}:{tree_sha}",
                    self.adapter.config.repository_id
                )
                .as_bytes(),
            )
        };

        let (post_status, auto_verified) = self
            .release_commit_status(&commit_sha)
            .map_err(DeliveryAdapterError::from)?;

        self.repository().map_err(DeliveryAdapterError::from)?;

        if let Some(expected) = &req.expected_artifact_digest
            && expected != &artifact_digest
        {
            return Err(DeliveryAdapterError::PreconditionsChanged);
        }

        let observed_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| DeliveryAdapterError::ProviderUnavailable)?
            .as_millis() as u64;
        let observation = AdapterReleaseObservation {
            provider_id: "gitea".into(),
            work_id: req.work_id.clone(),
            target_environment: req.target_environment.clone(),
            recipient: None,
            release_version: tag_name.to_owned(),
            artifact_digest,
            delivery_receipt_ref: format!(
                "gitea-release:{}:{}:{}",
                self.adapter.config.repository_id, req.target_environment, release_id
            ),
            post_release_check_status: post_status,
            automatically_verified: auto_verified,
            completion_receipt_id: None,
            reason: None,
            observed_at_unix_ms,
        };
        observation.validate()?;
        Ok(Some(observation))
    }

    fn release_commit_status(&mut self, commit_sha: &str) -> Result<(String, bool), GiteaError> {
        let Some(combined) = self.get(&["commits", commit_sha, "status"], &[])? else {
            return Ok(("unknown".into(), false));
        };
        if sha(&combined["sha"])? != commit_sha {
            return Err(GiteaError::InvalidResponse);
        }
        let result = match combined["state"].as_str() {
            Some("success") => ("passed".into(), true),
            Some("failure" | "error") => ("failed".into(), false),
            Some("pending") => ("pending".into(), false),
            _ => ("unknown".into(), false),
        };
        Ok(result)
    }
}
