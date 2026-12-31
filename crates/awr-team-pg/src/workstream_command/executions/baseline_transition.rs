//! Bounded caller provenance for a Git baseline transition. These statements
//! do not verify Git ancestry, filesystem completeness, or target approval.
use super::*;
use awr_team::delivery::{RevisionFormat, RevisionRef};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    CallerAssertedGitBaselineV1,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    FastForwardOnly,
    MergeNoFf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ContributionTrees {
    imported: String,
    result: String,
}

// A present pair must be an object. Serde also accepts arrays for derived
// structs, and a plain Option would silently erase explicit nulls.
fn present_trees<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ContributionTrees>, D::Error> {
    let object = serde_json::Map::<String, Value>::deserialize(deserializer)?;
    serde_json::from_value(Value::Object(object))
        .map(Some)
        .map_err(serde::de::Error::custom)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BaselineTransition {
    kind: Kind,
    operation: Operation,
    workspace_before_revision: RevisionRef,
    imported_revision: RevisionRef,
    workspace_after_revision: RevisionRef,
    contribution_paths: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_trees"
    )]
    contribution_trees: Option<ContributionTrees>,
}

impl BaselineTransition {
    pub(super) fn validate(&self) -> PgResult<()> {
        let revisions = [
            &self.workspace_before_revision,
            &self.imported_revision,
            &self.workspace_after_revision,
        ];
        if !matches!(self.kind, Kind::CallerAssertedGitBaselineV1)
            || !matches!(
                self.operation,
                Operation::FastForwardOnly | Operation::MergeNoFf
            )
            || revisions.iter().any(|revision| {
                revision.validate().is_err()
                    || !matches!(
                        &revision.format,
                        RevisionFormat::GitSha1 | RevisionFormat::GitSha256
                    )
            })
            || revisions.iter().skip(1).any(|revision| {
                revision.resource != revisions[0].resource || revision.format != revisions[0].format
            })
            || self.contribution_trees.as_ref().is_some_and(|trees| {
                // The checked Git revision fixes the full OID width. All-zero
                // is Git's null object name and cannot identify a tree.
                [&trees.imported, &trees.result].iter().any(|oid| {
                    oid.len() != self.imported_revision.value.len()
                        || oid.bytes().all(|b| b == b'0')
                        || !oid
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            })
            || self.contribution_paths.len() > 128
            || self
                .contribution_paths
                .iter()
                .any(|path| !canonical_path(path))
            || self
                .contribution_paths
                .iter()
                .collect::<BTreeSet<_>>()
                .len()
                != self.contribution_paths.len()
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Check consistency of the caller's successful settlement statement.
    /// Distinct commits may share a tree. Neither tree is verified here.
    pub(super) fn require_clear_contribution(&self) -> PgResult<()> {
        let same_commit = self.imported_revision == self.workspace_after_revision;
        let empty = self.contribution_paths.is_empty();
        let inconsistent = match &self.contribution_trees {
            Some(trees) => {
                // A Git object in one repository cannot be both a commit and a tree.
                let commits = [
                    self.workspace_before_revision.value.as_str(),
                    self.imported_revision.value.as_str(),
                    self.workspace_after_revision.value.as_str(),
                ];
                commits.contains(&trees.imported.as_str())
                    || commits.contains(&trees.result.as_str())
                    || (trees.imported == trees.result) != empty
            }
            None => matches!(self.operation, Operation::MergeNoFf) && !same_commit && empty,
        };
        if (same_commit && !empty) || inconsistent {
            return Err(PgError::baseline_contribution_unclear());
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Origin {
    CallerAsserted,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Purpose {
    ProvenanceOnly,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ProvenanceDescriptor {
    origin: Origin,
    purpose: Purpose,
}

pub(super) fn provenance_descriptor() -> Value {
    json!({"origin":"caller_asserted","purpose":"provenance_only"})
}

/// Validate the full immutable caller statement and its exact server descriptor.
/// Both fields must be absent on a legacy receipt.
pub(crate) fn validate_stored_receipt(payload: &Value) -> PgResult<Option<Value>> {
    match (
        payload.get("baseline_transition"),
        payload.get("baseline_transition_provenance"),
    ) {
        (None, None) => Ok(None),
        (Some(transition), Some(provenance)) => {
            let transition: BaselineTransition =
                serde_json::from_value(transition.clone()).map_err(|_| PgError::EvidenceInvalid)?;
            transition
                .validate()
                .map_err(|_| PgError::EvidenceInvalid)?;
            // Never reinterpret a legacy receipt that predates tree pairs.
            // Failed and unsettled observations remain available for recovery.
            if transition.contribution_trees.is_some()
                && payload.get("outcome").and_then(Value::as_str) == Some("succeeded")
                && payload.get("effects_settled").and_then(Value::as_bool) == Some(true)
            {
                transition
                    .require_clear_contribution()
                    .map_err(|_| PgError::EvidenceInvalid)?;
            }
            let provenance: ProvenanceDescriptor =
                serde_json::from_value(provenance.clone()).map_err(|_| PgError::EvidenceInvalid)?;
            if provenance
                != (ProvenanceDescriptor {
                    origin: Origin::CallerAsserted,
                    purpose: Purpose::ProvenanceOnly,
                })
            {
                return Err(PgError::EvidenceInvalid);
            }
            Ok(Some(provenance_descriptor()))
        }
        _ => Err(PgError::EvidenceInvalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transition() -> Value {
        json!({
            "kind":"caller_asserted_git_baseline_v1",
            "operation":"merge_no_ff",
            "workspace_before_revision":{
                "resource":"local-repository:stored-receipt-test",
                "format":"git_sha1",
                "value":"1".repeat(40)
            },
            "imported_revision":{
                "resource":"local-repository:stored-receipt-test",
                "format":"git_sha1",
                "value":"2".repeat(40)
            },
            "workspace_after_revision":{
                "resource":"local-repository:stored-receipt-test",
                "format":"git_sha1",
                "value":"3".repeat(40)
            },
            "contribution_paths":["src/api/result.rs"]
        })
    }

    fn descriptor() -> Value {
        json!({"origin":"caller_asserted","purpose":"provenance_only"})
    }

    fn assert_invalid(payload: Value) {
        assert!(matches!(
            validate_stored_receipt(&payload),
            Err(PgError::EvidenceInvalid)
        ));
    }

    #[test]
    fn empty_merge_can_declare_matching_git_trees() {
        let mut statement = transition();
        statement["contribution_paths"] = json!([]);
        statement["contribution_trees"] = json!({
            "imported": "a".repeat(40),
            "result": "a".repeat(40)
        });
        let parsed: BaselineTransition = serde_json::from_value(statement.clone()).unwrap();
        parsed.validate().unwrap();
        parsed.require_clear_contribution().unwrap();
        assert_eq!(json!(parsed), statement);
    }

    fn receipt(statement: &Value) -> Value {
        json!({
            "outcome":"succeeded",
            "effects_settled":true,
            "baseline_transition":statement,
            "baseline_transition_provenance":descriptor()
        })
    }

    #[test]
    fn legacy_empty_merge_round_trips_but_new_success_requires_a_clear_contribution() {
        let mut statement = transition();
        statement["contribution_paths"] = json!([]);
        let parsed: BaselineTransition = serde_json::from_value(statement.clone()).unwrap();
        parsed.validate().unwrap();
        assert_eq!(json!(parsed), statement);
        assert_eq!(
            validate_stored_receipt(&receipt(&statement)).unwrap(),
            Some(descriptor())
        );

        let error = parsed.require_clear_contribution().unwrap_err();
        let diagnostic = error
            .settlement_declaration_incomplete_diagnostic()
            .unwrap();
        assert_eq!(diagnostic["reason"], "baseline_contribution_unclear");
        assert_eq!(diagnostic["request_reserved"], false);
        assert_eq!(
            diagnostic["invalid_field"],
            "/args/baseline_transition/contribution_paths"
        );
        assert!(
            PgError::Protocol("baseline_contribution_unclear/untrusted".into())
                .settlement_declaration_incomplete_diagnostic()
                .is_none()
        );
        let missing = PgError::settlement_declaration_incomplete("executor_stopped");
        assert!(missing.baseline_contribution_diagnostic().is_none());
        assert_eq!(
            missing
                .settlement_declaration_incomplete_diagnostic()
                .unwrap()["reason"],
            "settlement_declaration_incomplete"
        );
    }

    #[test]
    fn contribution_consistency_uses_the_imported_commit_and_tree_not_the_workspace_before() {
        let check = |statement: &Value| {
            let parsed: BaselineTransition = serde_json::from_value(statement.clone()).unwrap();
            parsed.validate().unwrap();
            parsed.require_clear_contribution().is_ok()
        };
        for operation in ["fast_forward_only", "merge_no_ff"] {
            let mut statement = transition();
            statement["operation"] = json!(operation);
            assert!(check(&statement));
            statement["contribution_paths"] = json!([]);
            assert_eq!(check(&statement), operation == "fast_forward_only");
            statement["contribution_trees"] =
                json!({"imported":"a".repeat(40),"result":"b".repeat(40)});
            assert!(!check(&statement));
            statement["contribution_paths"] = json!(["src/retained.rs"]);
            assert!(check(&statement));
            statement["contribution_trees"]["result"] = json!("a".repeat(40));
            assert!(!check(&statement));
            statement["workspace_after_revision"] = statement["imported_revision"].clone();
            statement["contribution_trees"]["result"] = json!("b".repeat(40));
            assert!(!check(&statement));
            statement
                .as_object_mut()
                .unwrap()
                .remove("contribution_trees");
            assert!(!check(&statement));
            statement["contribution_paths"] = json!([]);
            assert!(check(&statement));
        }
    }

    #[test]
    fn declared_commits_cannot_double_as_tree_ids() {
        let mut statement = transition();
        statement["contribution_paths"] = json!([]);
        for key in [
            "workspace_before_revision",
            "imported_revision",
            "workspace_after_revision",
        ] {
            let commit = &statement[key]["value"];
            statement["contribution_trees"] = json!({"imported":commit,"result":commit});
            assert_invalid(receipt(&statement));
        }
    }

    #[test]
    fn tree_pair_is_a_closed_object_of_full_git_oids_in_the_declared_format() {
        for (format, width) in [("git_sha1", 40), ("git_sha256", 64)] {
            let mut statement = transition();
            for (key, digit) in [
                ("workspace_before_revision", "1"),
                ("imported_revision", "2"),
                ("workspace_after_revision", "3"),
            ] {
                statement[key]["format"] = json!(format);
                statement[key]["value"] = json!(digit.repeat(width));
            }
            let oid = "a".repeat(width);
            statement["contribution_trees"] = json!({"imported":oid,"result":"b".repeat(width)});
            assert_eq!(
                validate_stored_receipt(&receipt(&statement)).unwrap(),
                Some(descriptor())
            );
            for invalid in [
                Value::Null,
                json!([oid, "b".repeat(width)]),
                json!({"imported":oid}),
                json!({"result":oid}),
                json!({"imported":oid,"result":"b".repeat(width),"verified":true}),
                json!({"imported":oid,"result":"A".repeat(width)}),
                json!({"imported":"g".repeat(width),"result":oid}),
                json!({"imported":oid,"result":"0".repeat(width)}),
                json!({"imported":"f".repeat(width - 1),"result":oid}),
                json!({"imported":oid,"result":"a".repeat(if width == 40 {64} else {40})}),
            ] {
                statement["contribution_trees"] = invalid;
                assert_invalid(receipt(&statement));
            }
        }
    }

    #[test]
    fn contradictory_tree_pair_invalidates_only_stored_settled_success() {
        let mut statement = transition();
        statement["contribution_trees"] =
            json!({"imported":"a".repeat(40),"result":"a".repeat(40)});
        assert_invalid(receipt(&statement));
        for (outcome, settled) in [
            ("failed", true),
            ("cancelled", true),
            ("unknown", false),
            ("succeeded", false),
        ] {
            let mut observation = receipt(&statement);
            observation["outcome"] = json!(outcome);
            observation["effects_settled"] = json!(settled);
            assert_eq!(
                validate_stored_receipt(&observation).unwrap(),
                Some(descriptor())
            );
        }
    }

    #[test]
    fn stored_receipt_accepts_legacy_absence_and_exact_typed_metadata() {
        assert_eq!(validate_stored_receipt(&json!({})).unwrap(), None);
        assert_eq!(
            validate_stored_receipt(&json!({
                "baseline_transition":transition(),
                "baseline_transition_provenance":descriptor()
            }))
            .unwrap(),
            Some(descriptor())
        );
    }

    #[test]
    fn stored_receipt_rejects_null_one_sided_and_incomplete_metadata() {
        for payload in [
            json!({
                "baseline_transition":null,
                "baseline_transition_provenance":descriptor()
            }),
            json!({
                "baseline_transition":transition(),
                "baseline_transition_provenance":null
            }),
            json!({"baseline_transition":transition()}),
            json!({"baseline_transition_provenance":descriptor()}),
        ] {
            assert_invalid(payload);
        }

        let mut incomplete = transition();
        incomplete.as_object_mut().unwrap().remove("operation");
        assert_invalid(json!({
            "baseline_transition":incomplete,
            "baseline_transition_provenance":descriptor()
        }));
    }

    #[test]
    fn stored_receipt_rejects_forged_or_open_provenance_descriptors() {
        for provenance in [
            json!({"origin":"adapter_verified","purpose":"provenance_only"}),
            json!({"origin":"caller_asserted","purpose":"scope_authority"}),
            json!({
                "origin":"caller_asserted",
                "purpose":"provenance_only",
                "verified":true
            }),
        ] {
            assert_invalid(json!({
                "baseline_transition":transition(),
                "baseline_transition_provenance":provenance
            }));
        }
    }
}
