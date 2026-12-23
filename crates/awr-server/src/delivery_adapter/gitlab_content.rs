//! Bounded GitLab REST API v4 reads for complete-tree content equivalence proofs
//! and external deployment/release observations. Never grants approval or completion.

use super::{GitLabCheckObservation, GitLabError, MANIFEST_CHECK, Query, sha};
use crate::delivery_adapter::{
    digest, text,
    trait_adapter::{AdapterReleaseObservation, AdapterReleaseRequest, DeliveryAdapterError},
    tree_proof::{
        MAX_REBASE_CHAIN_STEPS, MAX_TREE_LEAVES, ThreeWayDiffOutcome, TreeEntryLeaf,
        compute_git_tree_sha1, compute_patch_equivalence_digest, manifest_leaves_retained,
        valid_repo_path, valid_sha256_hex, verify_three_way_moved_target_diff,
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
    /// Query GitLab's `GET /projects/:id/repository/merge_base?refs[]=:a&refs[]=:b`
    /// to establish exact commit ancestry (`base` is an ancestor of `head`).
    pub(super) fn contains(&mut self, base: &str, head: &str) -> Result<bool, GitLabError> {
        if base == head {
            return Ok(true);
        }
        let Some(merge_base) = self.get(
            &["repository", "merge_base"],
            &[("refs[]", base.to_owned()), ("refs[]", head.to_owned())],
        )?
        else {
            return Ok(false);
        };
        let mb_sha = sha(&merge_base["id"])?;
        Ok(mb_sha == base)
    }

    /// Collect the complete recursive repository tree at `commit_sha` via bounded
    /// pagination of `GET /projects/:id/repository/tree?ref=:sha&recursive=true`,
    /// then compute its exact canonical Git SHA-1 root tree OID.
    pub(super) fn collect_complete_tree(
        &mut self,
        commit_sha: &str,
    ) -> Result<(String, BTreeMap<String, TreeEntryLeaf>), GitLabError> {
        if let Some(cached) = self.trees.get(commit_sha) {
            return Ok(cached.clone());
        }
        let mut leaves = BTreeMap::new();
        let mut seen_paths = BTreeSet::new();
        let mut page: u32 = 1;
        loop {
            if Instant::now() >= self.deadline {
                return Err(GitLabError::TimedOut);
            }
            let (maybe_value, next_page) = self.get_with_meta(
                &["repository", "tree"],
                &[
                    ("ref", commit_sha.to_owned()),
                    ("recursive", "true".into()),
                    ("per_page", "100".into()),
                    ("page", page.to_string()),
                ],
            )?;
            let value = maybe_value.ok_or(GitLabError::ProviderUnavailable)?;
            let items = value.as_array().ok_or(GitLabError::InvalidResponse)?;
            if items.len() > 100 {
                return Err(GitLabError::InvalidResponse);
            }
            for entry in items {
                let path = entry["path"].as_str().ok_or(GitLabError::InvalidResponse)?;
                if valid_repo_path(path).is_none() || !seen_paths.insert(path.to_owned()) {
                    return Err(GitLabError::InvalidResponse);
                }
                let object_sha = sha(&entry["id"])?;
                match (entry["mode"].as_str(), entry["type"].as_str()) {
                    (Some("040000"), Some("tree")) => {}
                    (Some(mode @ ("100644" | "100755" | "120000")), Some("blob")) => {
                        if leaves.len() >= MAX_TREE_LEAVES {
                            return Err(GitLabError::OutputLimit);
                        }
                        leaves.insert(
                            path.to_owned(),
                            TreeEntryLeaf {
                                mode: mode.to_owned(),
                                kind: "blob".into(),
                                sha: object_sha,
                            },
                        );
                    }
                    (Some("160000"), Some("commit")) => {
                        if leaves.len() >= MAX_TREE_LEAVES {
                            return Err(GitLabError::OutputLimit);
                        }
                        leaves.insert(
                            path.to_owned(),
                            TreeEntryLeaf {
                                mode: "160000".into(),
                                kind: "commit".into(),
                                sha: object_sha,
                            },
                        );
                    }
                    _ => return Err(GitLabError::InvalidResponse),
                }
            }
            match next_page {
                Some(next) if next == page + 1 => page = next,
                Some(_) => return Err(GitLabError::InvalidResponse),
                None if items.len() == 100 => {
                    // Self-hosted proxies or minimal mocks may omit X-Next-Page; probe the
                    // next page within max_requests until a short/empty page terminates it.
                    page += 1;
                }
                None => break,
            }
        }
        let tree_sha = compute_git_tree_sha1(&leaves).map_err(|_| GitLabError::InvalidResponse)?;
        let entry = (tree_sha, leaves);
        self.trees.insert(commit_sha.to_owned(), entry.clone());
        Ok(entry)
    }

    pub(super) fn content_witness(
        &mut self,
        candidate: &DeliveryCandidate,
        source_tree_sha: &str,
        source_leaves: &BTreeMap<String, TreeEntryLeaf>,
        result: Option<&RevisionRef>,
        contains_source: Option<bool>,
    ) -> Result<(IntegrationContentWitness, Vec<GitLabCheckObservation>), GitLabError> {
        let source = candidate.binding.source_revision.as_ref().unwrap();
        let Some(result) = result else {
            return Ok((
                unavailable(ContentProofUnavailableReason::NotObserved),
                Vec::new(),
            ));
        };
        if source == result {
            return Ok((IntegrationContentWitness::ExactRevision, Vec::new()));
        }
        let TargetPrecondition::Exact(base) = &candidate.binding.target.precondition else {
            return Ok((
                unavailable(ContentProofUnavailableReason::BaseChanged),
                Vec::new(),
            ));
        };
        let result_parents = self.commit_parents(&result.value)?;
        let _base_parents = self.commit_parents(&base.value)?;
        if !self.contains(&base.value, &source.value)?
            || !self.contains(&base.value, &result.value)?
        {
            return Ok((
                unavailable(ContentProofUnavailableReason::BaseChanged),
                Vec::new(),
            ));
        }
        let (result_tree_sha, result_leaves) = self.collect_complete_tree(&result.value)?;
        if source_tree_sha == result_tree_sha {
            let snapshot = CompleteSnapshotIdentity {
                resource: self.adapter.config.resource.clone(),
                format: SnapshotIdentityFormat::GitTreeSha1,
                value: source_tree_sha.into(),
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
            return Ok((
                match manifest_leaves_retained(candidate, source_leaves, &result_leaves) {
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

        // Rewritten history (squash-merge or single/multi-commit rebase) onto a target
        // branch that moved past `base`: walk bounded single-parent chain to locate the
        // pre-merge moved target parent and verify exact 3-way tree diff equivalence.
        if result_parents.len() != 1 {
            return Ok((
                unavailable(ContentProofUnavailableReason::ContentChanged),
                Vec::new(),
            ));
        }
        let (_, base_leaves) = self.collect_complete_tree(&base.value)?;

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
            let next_parents = self.commit_parents(&cursor)?;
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
            let (_, parent_leaves) = self.collect_complete_tree(&target_parent)?;
            match verify_three_way_moved_target_diff(
                candidate,
                &base_leaves,
                source_leaves,
                &parent_leaves,
                &result_leaves,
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
            source_tree_sha,
            &result_tree_sha,
            &diff_entries,
        )
        .map_err(|_| GitLabError::InvalidResponse)?;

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
                source_snapshot: source_tree_sha.into(),
                result_snapshot: result_tree_sha.clone(),
                base_revision: base.value.clone(),
                target_parent_revision: target_parent,
                expected_merged_tree: result_tree_sha,
                patch_equivalence_digest,
                target_checks_verified,
            },
            target_checks,
        ))
    }

    /// Observe the latest GitLab deployment for `req.target_environment` (or matching
    /// published release when no environment deployment exists) and convert it into a
    /// provider-neutral `AdapterReleaseObservation` (`trust_level = "adapter_observation"`).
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
        self.project().map_err(DeliveryAdapterError::from)?;

        let deployments = self
            .get(
                &["deployments"],
                &[
                    ("environment", req.target_environment.clone()),
                    ("order_by", "id".into()),
                    ("sort", "desc".into()),
                    ("per_page", "20".into()),
                ],
            )
            .map_err(DeliveryAdapterError::from)?;

        let latest_deployment = deployments
            .as_ref()
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .filter(|item| {
                        item["environment"]["name"].as_str() == Some(&req.target_environment)
                    })
                    .max_by_key(|item| item["id"].as_u64().unwrap_or(0))
            })
            .cloned();

        let releases = self
            .get(&["releases"], &[("per_page", "20".into())])
            .map_err(DeliveryAdapterError::from)?;
        let published_releases: Vec<&Value> = releases
            .as_ref()
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|r| r["upcoming_release"].as_bool() != Some(true))
                    .collect()
            })
            .unwrap_or_default();

        let (
            release_version,
            commit_sha,
            receipt_ref,
            recipient,
            post_status,
            auto_verified,
            matched_release,
        ) = if let Some(deployment) = latest_deployment {
            let deploy_id = deployment["id"]
                .as_u64()
                .filter(|id| *id > 0)
                .ok_or(DeliveryAdapterError::InvalidResponse)?;
            let commit_sha = sha(&deployment["sha"]).map_err(DeliveryAdapterError::from)?;
            let deploy_ref = deployment["ref"]
                .as_str()
                .filter(|s| text(s, 256))
                .ok_or(DeliveryAdapterError::InvalidResponse)?;
            let matched_release = published_releases.iter().copied().find(|r| {
                r["tag_name"].as_str() == Some(deploy_ref)
                    || r["commit"]["id"].as_str() == Some(commit_sha.as_str())
            });
            let version = matched_release
                .and_then(|r| r["tag_name"].as_str())
                .filter(|s| text(s, 256))
                .unwrap_or(deploy_ref)
                .to_owned();
            let recipient = deployment["environment"]["external_url"]
                .as_str()
                .filter(|s| text(s, 256))
                .map(ToOwned::to_owned);
            let (post_status, auto_verified) = match deployment["status"].as_str() {
                Some("success") => ("passed", true),
                Some("failed" | "canceled") => ("failed", false),
                Some("running" | "created" | "blocked") => ("pending", false),
                _ => ("unknown", false),
            };
            (
                version,
                commit_sha,
                format!(
                    "gitlab-deployment:{}:{}:{}",
                    self.adapter.config.gitlab_project_id, req.target_environment, deploy_id
                ),
                recipient,
                post_status.to_owned(),
                auto_verified,
                matched_release.cloned(),
            )
        } else if let Some(release) = published_releases.first().copied() {
            let tag_name = release["tag_name"]
                .as_str()
                .filter(|s| text(s, 256))
                .ok_or(DeliveryAdapterError::InvalidResponse)?;
            let commit_sha = sha(&release["commit"]["id"]).map_err(DeliveryAdapterError::from)?;
            let (post_status, auto_verified) = self
                .commit_release_check_status(&commit_sha)
                .map_err(DeliveryAdapterError::from)?;
            (
                tag_name.to_owned(),
                commit_sha,
                format!(
                    "gitlab-release:{}:{}:{}",
                    self.adapter.config.gitlab_project_id, req.target_environment, tag_name
                ),
                None,
                post_status,
                auto_verified,
                Some(release.clone()),
            )
        } else {
            return Ok(None);
        };

        let artifact_digest = if let Some(evidence_sha) = matched_release
            .as_ref()
            .and_then(|r| r["evidences"].as_array())
            .and_then(|ev| {
                ev.iter()
                    .filter_map(|item| item["sha"].as_str())
                    .find(|s| valid_sha256_hex(s))
            }) {
            evidence_sha.to_owned()
        } else {
            let (tree_sha, _) = self
                .collect_complete_tree(&commit_sha)
                .map_err(DeliveryAdapterError::from)?;
            digest(
                format!(
                    "awr-gitlab-release-commit-v1:{}:{commit_sha}:{tree_sha}",
                    self.adapter.config.gitlab_project_id
                )
                .as_bytes(),
            )
        };

        // Pin project identity again after reading deployment/release metadata.
        self.project().map_err(DeliveryAdapterError::from)?;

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
            provider_id: "gitlab".into(),
            work_id: req.work_id.clone(),
            target_environment: req.target_environment.clone(),
            recipient,
            release_version,
            artifact_digest,
            delivery_receipt_ref: receipt_ref,
            post_release_check_status: post_status,
            automatically_verified: auto_verified,
            completion_receipt_id: None,
            reason: None,
            observed_at_unix_ms,
        };
        observation.validate()?;
        Ok(Some(observation))
    }

    fn commit_release_check_status(
        &mut self,
        commit_sha: &str,
    ) -> Result<(String, bool), GitLabError> {
        let Some(value) = self.get(
            &["pipelines"],
            &[
                ("sha", commit_sha.to_owned()),
                ("order_by", "id".into()),
                ("sort", "desc".into()),
                ("per_page", "20".into()),
            ],
        )?
        else {
            return Ok(("unknown".into(), false));
        };
        let pipelines = value.as_array().ok_or(GitLabError::InvalidResponse)?;
        for pipeline in pipelines {
            if sha(&pipeline["sha"])? != commit_sha {
                return Err(GitLabError::InvalidResponse);
            }
        }
        let Some(latest) = pipelines
            .iter()
            .max_by_key(|p| p["id"].as_u64().unwrap_or(0))
        else {
            return Ok(("unknown".into(), false));
        };
        let result = match latest["status"].as_str() {
            Some("success") => ("passed".into(), true),
            Some("failed" | "canceled") => ("failed".into(), false),
            Some(
                "running"
                | "pending"
                | "created"
                | "waiting_for_resource"
                | "preparing"
                | "scheduled",
            ) => ("pending".into(), false),
            _ => ("unknown".into(), false),
        };
        Ok(result)
    }
}
