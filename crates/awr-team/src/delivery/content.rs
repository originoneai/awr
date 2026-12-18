//! Distinct proofs for exact revisions, retained ancestor artifacts and complete snapshots.
use super::binding::{digest, text};
use super::{
    CandidateBinding, FactProvenance, FactSource, IntegrationObservation, IntegrationOutcome,
    RevisionFormat, RevisionRef, TargetPrecondition, require_same_candidate,
};
use crate::{RequestId, TeamError, TeamResult};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotIdentityFormat {
    GitTreeSha1,
    GitTreeSha256,
}

/// A complete repository tree, including paths, modes and all object identities.
/// A manifest digest or a caller-selected subset is not a snapshot identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteSnapshotIdentity {
    pub resource: String,
    pub format: SnapshotIdentityFormat,
    pub value: String,
}

impl CompleteSnapshotIdentity {
    fn revision_format(&self) -> RevisionFormat {
        match self.format {
            SnapshotIdentityFormat::GitTreeSha1 => RevisionFormat::GitSha1,
            SnapshotIdentityFormat::GitTreeSha256 => RevisionFormat::GitSha256,
        }
    }

    pub fn validate(&self) -> TeamResult<()> {
        RevisionRef {
            resource: self.resource.clone(),
            format: self.revision_format(),
            value: self.value.clone(),
        }
        .validate()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentProofUnavailableReason {
    NotObserved,
    HistoryUnavailable,
    ContentChanged,
    BaseChanged,
    TargetUnstable,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum IntegrationContentWitness {
    ExactRevision,
    /// The source is an ancestor of the result, and every manifest path keeps
    /// its Git object identity and mode. Other paths may have evolved.
    /// This is not a complete-snapshot proof for rewritten history.
    RetainedAncestorArtifacts,
    MatchingCompleteSnapshots {
        source_snapshot: CompleteSnapshotIdentity,
        result_snapshot: CompleteSnapshotIdentity,
        /// The declared exact target must actually remain in both histories.
        retained_base: RevisionRef,
    },
    /// Rewritten history (squash-merge or rebase) onto a target branch that moved
    /// after `base_revision`. Proves that applying `(base_revision -> source)` cleanly
    /// onto `target_parent_revision` produces `expected_merged_tree == result_snapshot`,
    /// with zero unreviewed extra edits or dropped changes, and records whether required
    /// target-branch checks were verified on `result_revision`.
    EquivalentMovedTargetDiff {
        source_snapshot: String,
        result_snapshot: String,
        base_revision: String,
        target_parent_revision: String,
        expected_merged_tree: String,
        patch_equivalence_digest: String,
        target_checks_verified: bool,
    },
    Unavailable {
        reason: ContentProofUnavailableReason,
    },
}

impl IntegrationContentWitness {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ExactRevision => "exact_revision",
            Self::RetainedAncestorArtifacts => "retained_ancestor_artifacts",
            Self::MatchingCompleteSnapshots { .. } => "matching_complete_snapshots",
            Self::EquivalentMovedTargetDiff { .. } => "equivalent_moved_target_diff",
            Self::Unavailable { .. } => "unavailable",
        }
    }
}

/// Description of an adapter's observed proof. Validation grants no authority,
/// performs no repository query and cannot establish human approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationContentProof {
    pub binding: CandidateBinding,
    pub request_id: Option<RequestId>,
    pub observation_reference: String,
    pub result_revision: Option<RevisionRef>,
    pub witness: IntegrationContentWitness,
    pub provenance: FactProvenance,
}

fn invalid() -> TeamError {
    TeamError::InvalidInput("invalid complete integration content proof".into())
}

fn valid_git_oid(value: &str, format: &RevisionFormat) -> bool {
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

impl IntegrationContentProof {
    pub fn validate(&self) -> TeamResult<()> {
        self.binding.validate()?;
        text(
            &self.observation_reference,
            4096,
            "content observation reference",
        )?;
        if let Some(request) = &self.request_id {
            text(request.as_str(), 128, "content proof request")?;
        }
        self.provenance.validate()?;
        if let Some(result) = &self.result_revision {
            result.validate()?;
            if result.resource != self.binding.target.resource {
                return Err(invalid());
            }
        }
        if matches!(self.witness, IntegrationContentWitness::Unavailable { .. }) {
            return Ok(());
        }
        let source = self.binding.source_revision.as_ref().ok_or_else(invalid)?;
        let result = self.result_revision.as_ref().ok_or_else(invalid)?;
        if !matches!(
            source.format,
            RevisionFormat::GitSha1 | RevisionFormat::GitSha256
        ) || source.resource != self.binding.target.resource
            || result.format != source.format
        {
            return Err(invalid());
        }
        match &self.witness {
            IntegrationContentWitness::ExactRevision if source == result => Ok(()),
            IntegrationContentWitness::RetainedAncestorArtifacts if source != result => Ok(()),
            IntegrationContentWitness::MatchingCompleteSnapshots {
                source_snapshot,
                result_snapshot,
                retained_base,
            } => {
                source_snapshot.validate()?;
                result_snapshot.validate()?;
                retained_base.validate()?;
                if source_snapshot != result_snapshot
                    || source_snapshot.resource != source.resource
                    || source_snapshot.revision_format() != source.format
                    || retained_base.format != source.format
                    || self.binding.target.precondition
                        != TargetPrecondition::Exact(retained_base.clone())
                {
                    return Err(invalid());
                }
                Ok(())
            }
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                source_snapshot,
                result_snapshot,
                base_revision,
                target_parent_revision,
                expected_merged_tree,
                patch_equivalence_digest,
                ..
            } if source != result => {
                let TargetPrecondition::Exact(declared_base) = &self.binding.target.precondition
                else {
                    return Err(invalid());
                };
                if !valid_git_oid(source_snapshot, &source.format)
                    || !valid_git_oid(result_snapshot, &source.format)
                    || !valid_git_oid(base_revision, &source.format)
                    || !valid_git_oid(target_parent_revision, &source.format)
                    || !valid_git_oid(expected_merged_tree, &source.format)
                    || result_snapshot != expected_merged_tree
                    || target_parent_revision == &result.value
                    || target_parent_revision == base_revision
                    || declared_base.format != source.format
                    || declared_base.value != *base_revision
                {
                    return Err(invalid());
                }
                digest(patch_equivalence_digest, "patch equivalence digest")
                    .map_err(|_| invalid())?;
                Ok(())
            }
            _ => Err(invalid()),
        }
    }

    /// Check associations only. The ingesting store must independently prove
    /// connector authority, original version, same inbox and inspection timing.
    pub fn proves_observation(&self, observation: &IntegrationObservation) -> TeamResult<bool> {
        self.validate()?;
        require_same_candidate(&self.binding, &observation.binding)?;
        if self.request_id != observation.request_id
            || self.observation_reference != observation.external_reference
            || self.result_revision != observation.result_revision
            || self.provenance.source != FactSource::AdapterObservation
            || observation.provenance.source != FactSource::AdapterObservation
            || self.provenance.reference != observation.provenance.reference
            || self.provenance.observed_at_unix_ms != observation.provenance.observed_at_unix_ms
            || self.provenance.recorded_at_unix_ms != observation.provenance.recorded_at_unix_ms
        {
            return Err(invalid());
        }
        let witness_proves = match &self.witness {
            IntegrationContentWitness::Unavailable { .. } => false,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_checks_verified,
                ..
            } => self.binding.required_checks.is_empty() || *target_checks_verified,
            _ => true,
        };
        Ok(observation.outcome == IntegrationOutcome::Applied && witness_proves)
    }
}

#[cfg(test)]
mod moved_target_tests {
    use super::*;
    use crate::{ProjectId, ScopeId, TenantId, WorkId, delivery::*};

    fn sample_binding(required_checks: Vec<String>) -> CandidateBinding {
        let base = "b".repeat(40);
        let source = "a".repeat(40);
        CandidateBinding {
            tenant_id: TenantId::new("t1").unwrap(),
            project_id: ProjectId::new("p1").unwrap(),
            scope_id: ScopeId::new("main").unwrap(),
            workstream_id: awr_core::Id::from(1).to_string(),
            work_id: WorkId::new("w1").unwrap(),
            candidate_id: RequestId::new("cand-1").unwrap(),
            candidate_version: "1".into(),
            contract_hash: "c".repeat(64),
            manifest_digest: "d".repeat(64),
            source_revision: Some(RevisionRef {
                resource: "repo:demo".into(),
                format: RevisionFormat::GitSha1,
                value: source,
            }),
            source_fetch_ref: None,
            required_checks,
            target: DeliveryTarget {
                resource: "repo:demo".into(),
                reference: Some("refs/heads/main".into()),
                precondition: TargetPrecondition::Exact(RevisionRef {
                    resource: "repo:demo".into(),
                    format: RevisionFormat::GitSha1,
                    value: base,
                }),
            },
        }
    }

    fn make_pair(
        required_checks: Vec<String>,
        witness: IntegrationContentWitness,
    ) -> (IntegrationObservation, IntegrationContentProof) {
        let binding = sample_binding(required_checks);
        let result_rev = RevisionRef {
            resource: "repo:demo".into(),
            format: RevisionFormat::GitSha1,
            value: "9".repeat(40),
        };
        let provenance = FactProvenance {
            source: FactSource::AdapterObservation,
            reference: "report:1".into(),
            observed_at_unix_ms: Some(1_700_000_000_000),
            recorded_at_unix_ms: 1_700_000_000_000,
        };
        let obs = IntegrationObservation {
            binding: binding.clone(),
            request_id: None,
            external_reference: "target:main".into(),
            outcome: IntegrationOutcome::Applied,
            result_revision: Some(result_rev.clone()),
            contains_manifest_digest: Some(binding.manifest_digest.clone()),
            provenance: provenance.clone(),
        };
        let proof = IntegrationContentProof {
            binding,
            request_id: None,
            observation_reference: "target:main".into(),
            result_revision: Some(result_rev),
            witness,
            provenance,
        };
        (obs, proof)
    }

    #[test]
    fn equivalent_moved_target_diff_requires_matching_tree_and_target_checks() {
        let valid_witness = IntegrationContentWitness::EquivalentMovedTargetDiff {
            source_snapshot: "1".repeat(40),
            result_snapshot: "2".repeat(40),
            base_revision: "b".repeat(40),
            target_parent_revision: "3".repeat(40),
            expected_merged_tree: "2".repeat(40),
            patch_equivalence_digest: "4".repeat(64),
            target_checks_verified: true,
        };
        assert_eq!(valid_witness.kind(), "equivalent_moved_target_diff");
        let (obs, proof) = make_pair(vec!["ci".into()], valid_witness);
        assert!(proof.proves_observation(&obs).unwrap());

        let unchecked_witness = IntegrationContentWitness::EquivalentMovedTargetDiff {
            source_snapshot: "1".repeat(40),
            result_snapshot: "2".repeat(40),
            base_revision: "b".repeat(40),
            target_parent_revision: "3".repeat(40),
            expected_merged_tree: "2".repeat(40),
            patch_equivalence_digest: "4".repeat(64),
            target_checks_verified: false,
        };
        let (obs_req, proof_req) = make_pair(vec!["ci".into()], unchecked_witness.clone());
        assert!(!proof_req.proves_observation(&obs_req).unwrap());

        let (obs_none, proof_none) = make_pair(vec![], unchecked_witness);
        assert!(proof_none.proves_observation(&obs_none).unwrap());

        let mismatched_tree = IntegrationContentWitness::EquivalentMovedTargetDiff {
            source_snapshot: "1".repeat(40),
            result_snapshot: "2".repeat(40),
            base_revision: "b".repeat(40),
            target_parent_revision: "3".repeat(40),
            expected_merged_tree: "5".repeat(40),
            patch_equivalence_digest: "4".repeat(64),
            target_checks_verified: true,
        };
        let (_, bad_proof) = make_pair(vec!["ci".into()], mismatched_tree);
        assert!(bad_proof.validate().is_err());
    }
}
