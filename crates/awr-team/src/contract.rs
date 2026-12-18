use crate::canonical::{canonical_json, contract_hash};
use crate::error::{TeamError, TeamResult};
use crate::ids::WorkId;
use awr_core::ExampleKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_CONTRACT_EXAMPLES: usize = 64;
pub const MAX_LOGICAL_RESOURCES: usize = 128;
pub const MAX_EXTERNAL_APPROVAL_MAPPINGS: usize = 128;
const MAX_EXAMPLE_TEXT: usize = 4096;
const MAX_CHECK_ID: usize = 128;

/// Explicit completion lifecycle stage declared on a work contract.
/// Stages remain separate facts; satisfying `merged` never infers `released_or_delivered`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionStage {
    Implemented,
    Verified,
    Approved,
    Merged,
    ReleasedOrDelivered,
}

impl CompletionStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Implemented => "implemented",
            Self::Verified => "verified",
            Self::Approved => "approved",
            Self::Merged => "merged",
            Self::ReleasedOrDelivered => "released_or_delivered",
        }
    }

    pub fn parse(raw: &str) -> TeamResult<Self> {
        match raw {
            "implemented" => Ok(Self::Implemented),
            "verified" => Ok(Self::Verified),
            "approved" => Ok(Self::Approved),
            "merged" => Ok(Self::Merged),
            "released_or_delivered" => Ok(Self::ReleasedOrDelivered),
            other => Err(TeamError::InvalidContract(format!(
                "unsupported completion stage: {other}"
            ))),
        }
    }
}

/// Explicit mapping from an external provider reviewer identity to an AWR actor/person.
/// Mapping records identity correspondence only; it never grants approval by itself.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalApprovalMapping {
    pub provider: String,
    pub external_identity: String,
    pub awr_actor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
}

impl ExternalApprovalMapping {
    pub fn validate(&self) -> TeamResult<()> {
        let valid_field = |value: &str, max: usize| {
            !value.trim().is_empty()
                && value == value.trim()
                && value.len() <= max
                && !value.chars().any(char::is_control)
        };
        if !valid_field(&self.provider, 64) {
            return Err(TeamError::InvalidContract(
                "external_approval_identity_map provider must be a trimmed nonblank string of 1..=64 bytes".into(),
            ));
        }
        if !valid_field(&self.external_identity, 256) {
            return Err(TeamError::InvalidContract(
                "external_approval_identity_map external_identity must be a trimmed nonblank string of 1..=256 bytes".into(),
            ));
        }
        if !valid_field(&self.awr_actor_id, 128) {
            return Err(TeamError::InvalidContract(
                "external_approval_identity_map awr_actor_id must be a trimmed nonblank string of 1..=128 bytes".into(),
            ));
        }
        if let Some(person_id) = &self.person_id
            && !valid_field(person_id, 128)
        {
            return Err(TeamError::InvalidContract(
                "external_approval_identity_map person_id must be a trimmed nonblank string of 1..=128 bytes".into(),
            ));
        }
        Ok(())
    }
}

/// Contract-gated opt-in for operator-recorded release or integration attestations.
/// Defaults to closed (`false`/empty) so manual attestations are denied unless explicitly permitted
/// and can never masquerade as automatically verified adapter observations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualAttestationPolicy {
    #[serde(default)]
    pub allow_operator_recorded_release: bool,
    #[serde(default)]
    pub allow_operator_recorded_integration: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_approval_identity_map: Vec<ExternalApprovalMapping>,
}

impl ManualAttestationPolicy {
    pub fn is_default(&self) -> bool {
        !self.allow_operator_recorded_release
            && !self.allow_operator_recorded_integration
            && self.external_approval_identity_map.is_empty()
    }

    pub fn validate(&self) -> TeamResult<()> {
        if self.external_approval_identity_map.len() > MAX_EXTERNAL_APPROVAL_MAPPINGS {
            return Err(TeamError::InvalidContract(
                "external_approval_identity_map holds at most 128 entries".into(),
            ));
        }
        let mut seen = BTreeSet::new();
        for mapping in &self.external_approval_identity_map {
            mapping.validate()?;
            if !seen.insert((
                mapping.provider.as_str(),
                mapping.external_identity.as_str(),
            )) {
                return Err(TeamError::InvalidContract(
                    "duplicate (provider, external_identity) in external_approval_identity_map"
                        .into(),
                ));
            }
        }
        Ok(())
    }
}

/// Explicit logical or path resource bound declared on a work contract.
///
/// Path kinds (`file`, `dir`, `prefix`, `workspace`) are worktree-local, while
/// `external`, `integration`, and `named` contend project-wide across worktrees.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredResource {
    pub kind: String,
    pub key: String,
}

impl DeclaredResource {
    pub const ALLOWED_KINDS: &'static [&'static str] = &[
        "file",
        "dir",
        "prefix",
        "workspace",
        "external",
        "integration",
        "named",
    ];

    pub fn validate(&self) -> TeamResult<()> {
        if !Self::ALLOWED_KINDS.contains(&self.kind.as_str()) {
            return Err(TeamError::InvalidContract(format!(
                "unsupported logical_resources kind: {}",
                self.kind
            )));
        }
        if self.key.trim().is_empty()
            || self.key.len() > 4096
            || self.key.chars().any(char::is_control)
        {
            return Err(TeamError::InvalidContract(
                "logical_resources key must be a nonblank bounded string without control characters"
                    .into(),
            ));
        }
        if self.kind == "workspace" && self.key.len() > 512 {
            return Err(TeamError::InvalidContract(
                "workspace logical_resources key exceeds 512 bytes".into(),
            ));
        }
        if matches!(self.kind.as_str(), "file" | "dir" | "prefix") {
            let normalized = self.key.replace('\\', "/");
            if normalized.starts_with('/') || normalized.split('/').any(|seg| seg == "..") {
                return Err(TeamError::InvalidContract(format!(
                    "logical_resources path key must be relative without parent segments: {}",
                    self.key
                )));
            }
            let has_segment = normalized
                .split('/')
                .any(|seg| !seg.is_empty() && seg != ".");
            if !has_segment {
                return Err(TeamError::InvalidContract(format!(
                    "logical_resources path key must contain a non-empty path segment: {}",
                    self.key
                )));
            }
        }
        Ok(())
    }
}

/// One acceptance example linking an exact criterion to an optional Team check identifier.
/// Mirrors personal-edition `awr_core::Example` (`id`, `criterion`, `kind`, `given`, `when`,
/// `then`), binding `check_id` to candidate-scoped `VerificationRun.check` results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractExample {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub criterion: String,
    pub kind: ExampleKind,
    pub given: String,
    pub when: String,
    pub then: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
}

fn valid_example_text(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= MAX_EXAMPLE_TEXT
        && !value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

fn valid_example_id(value: &str) -> bool {
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=32).contains(&value.len())
        && value.bytes().next().is_some_and(alphanumeric)
        && value.bytes().all(|b| alphanumeric(b) || b == b'-')
}

fn valid_check_id(value: &str) -> bool {
    !value.trim().is_empty()
        && value == value.trim()
        && value.len() <= MAX_CHECK_ID
        && !value.chars().any(char::is_control)
}

pub(crate) fn validate_examples(
    examples: &[ContractExample],
    acceptance: &[String],
) -> TeamResult<()> {
    if examples.len() > MAX_CONTRACT_EXAMPLES {
        return Err(TeamError::InvalidContract(
            "examples hold at most 64 entries".into(),
        ));
    }
    let criteria: BTreeSet<&str> = acceptance.iter().map(String::as_str).collect();
    let mut ids = BTreeSet::new();
    for (index, example) in examples.iter().enumerate() {
        if let Some(id) = &example.id {
            if !valid_example_id(id) {
                return Err(TeamError::InvalidContract(format!(
                    "examples[{index}].id must match [a-z0-9][a-z0-9-]{{0,31}}"
                )));
            }
            if !ids.insert(id.as_str()) {
                return Err(TeamError::InvalidContract(format!(
                    "examples[{index}].id repeats an identifier in this contract"
                )));
            }
        }
        if !valid_example_text(&example.criterion)
            || !valid_example_text(&example.given)
            || !valid_example_text(&example.when)
            || !valid_example_text(&example.then)
        {
            return Err(TeamError::InvalidContract(format!(
                "examples[{index}] requires nonblank bounded criterion, given, when and then text"
            )));
        }
        if !criteria.contains(example.criterion.as_str()) {
            return Err(TeamError::InvalidContract(format!(
                "examples[{index}].criterion must match an acceptance criterion of the work"
            )));
        }
        if let Some(check_id) = &example.check_id {
            if example.id.is_none() {
                return Err(TeamError::InvalidContract(format!(
                    "examples[{index}].id is required when check_id is set"
                )));
            }
            if !valid_check_id(check_id) {
                return Err(TeamError::InvalidContract(format!(
                    "examples[{index}].check_id must be a trimmed nonblank string of 1..=128 bytes without control characters"
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn present_examples<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<ContractExample>>, D::Error> {
    // A present null is invalid, not an omitted legacy field.
    Vec::<ContractExample>::deserialize(d).map(Some)
}

/// A consumer explicitly selects this assurance basis for one required input.
/// Omission preserves the legacy policy; this never claims human acceptance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyAcceptanceMode {
    AgentReviewedCallerAssertedReconciled,
    SimulatedMemberIndependent,
    /// V6 declaration only. A runtime must verify an exact adopted export;
    /// an upstream completion receipt by itself never satisfies this mode.
    CrossWorkstream(CrossWorkstreamDependencyPolicy),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossWorkstreamReviewAssurance {
    TeamIndependent,
    SimulatedMemberIndependent,
}

/// Review identity and version selection are separate from execution assurance
/// and from the consumer's own completion policy. No field grants authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrossWorkstreamDependencyPolicy {
    pub review_assurance: CrossWorkstreamReviewAssurance,
    pub version_policy: awr_core::DeliveryVersionPolicy,
}

/// An explicit agreement about workspace-local caller-managed effects. This
/// does not attest to process termination, OS isolation or artifact quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionSettlementMode {
    IndependentWorkspaceV1,
    /// Allows only the original current claim's terminal report after expiry.
    /// Admission, renewal and review retain their existing authority checks.
    IndependentWorkspaceV2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSettlementPolicy {
    pub mode: ExecutionSettlementMode,
    /// Stable opaque workspace identity; never a path or an authority grant.
    pub workspace_id: String,
}

impl ExecutionSettlementPolicy {
    pub const COMPLETION_POLICY: &'static str = "caller_managed_execution_and_agent_review";
    /// Explicit team simulation policy. The physical operator count is not an
    /// identity or approval grant; authenticated member independence is separate.
    pub const SIMULATED_MEMBER_COMPLETION_POLICY: &'static str =
        "caller_managed_execution_and_simulated_member_review";

    pub fn validate(&self) -> TeamResult<()> {
        let id = self.workspace_id.as_bytes();
        if id.is_empty()
            || id.len() > 128
            || !id[0].is_ascii_alphanumeric()
            || !id
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(c))
        {
            return Err(TeamError::InvalidContract(
                "workspace_id must be a stable opaque identity of 1..128 ASCII bytes".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkDefinitionState {
    Draft,
    Enabled,
    Archived,
    Cancelled,
}

/// Semantic work definition used for Team contract hashing.
/// Progress notes and next_action are intentionally excluded.
/// The V1 contract is closed: unknown fields are rejected instead of being
/// silently dropped before hashing (CR #34 P2-2). Extension requires an
/// explicit codec/version bump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireContract")]
pub struct WorkContract {
    pub codec: String,
    pub work_id: WorkId,
    pub external_key: String,
    pub goals: Vec<String>,
    pub hard_rules: Vec<String>,
    pub scope_paths: Vec<String>,
    pub acceptance: Vec<String>,
    pub required_dependencies: Vec<String>,
    pub completion_policy: String,
    pub verification_requirements: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dependency_acceptance: BTreeMap<String, DependencyAcceptanceMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_settlement: Option<ExecutionSettlementPolicy>,
    /// V7 onward: acceptance examples linking criteria to Team check identifiers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub examples: Option<Vec<ContractExample>>,
    /// Optional declared logical/shared resource bounds (e.g. `external`,
    /// `integration`, `named`, or typed path bounds). Backwards-compatible when omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logical_resources: Vec<DeclaredResource>,
    /// Optional explicit set of required completion stages for goal closure.
    /// Backwards-compatible and omitted from canonical hashing when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_completion_stages: Vec<CompletionStage>,
    /// Optional contract-gated policy permitting operator-recorded release or integration
    /// attestations. Defaults to closed and omitted from canonical hashing when absent/default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_attestation_policy: Option<ManualAttestationPolicy>,
}

// V1 remains a closed wire contract, including rejection of an empty V2 field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireContract {
    codec: String,
    work_id: WorkId,
    external_key: String,
    goals: Vec<String>,
    hard_rules: Vec<String>,
    scope_paths: Vec<String>,
    acceptance: Vec<String>,
    required_dependencies: Vec<String>,
    completion_policy: String,
    verification_requirements: Vec<String>,
    #[serde(default, deserialize_with = "present_modes")]
    dependency_acceptance: Option<BTreeMap<String, DependencyAcceptanceMode>>,
    #[serde(default, deserialize_with = "present_settlement")]
    execution_settlement: Option<ExecutionSettlementPolicy>,
    #[serde(default, deserialize_with = "present_examples")]
    examples: Option<Vec<ContractExample>>,
    #[serde(default)]
    logical_resources: Vec<DeclaredResource>,
    #[serde(default)]
    required_completion_stages: Vec<CompletionStage>,
    #[serde(default)]
    manual_attestation_policy: Option<ManualAttestationPolicy>,
}

fn present_settlement<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ExecutionSettlementPolicy>, D::Error> {
    // A present null is invalid, not an omitted opt-in. Old codecs must never
    // silently ignore a requested settlement policy.
    ExecutionSettlementPolicy::deserialize(d).map(Some)
}

pub(crate) fn present_modes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<BTreeMap<String, DependencyAcceptanceMode>>, D::Error> {
    struct Modes;
    impl<'de> serde::de::Visitor<'de> for Modes {
        type Value = BTreeMap<String, DependencyAcceptanceMode>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a dependency acceptance map with unique keys")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut input: M,
        ) -> Result<Self::Value, M::Error> {
            let mut modes = BTreeMap::new();
            while let Some((key, value)) = input.next_entry::<String, DependencyAcceptanceMode>()? {
                if modes.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom(
                        "duplicate dependency acceptance key",
                    ));
                }
            }
            Ok(modes)
        }
    }
    d.deserialize_map(Modes).map(Some)
}

impl TryFrom<WireContract> for WorkContract {
    type Error = TeamError;

    fn try_from(wire: WireContract) -> TeamResult<Self> {
        if wire.codec == Self::CODEC && wire.dependency_acceptance.is_some() {
            return Err(TeamError::InvalidContract(
                "dependency_acceptance requires contract V2".into(),
            ));
        }
        if !matches!(
            wire.codec.as_str(),
            Self::CODEC_V3 | Self::CODEC_V4 | Self::CODEC_V5 | Self::CODEC_V6 | Self::CODEC_V7
        ) && wire.execution_settlement.is_some()
        {
            return Err(TeamError::InvalidContract(
                "execution_settlement requires contract V3/V4/V5/V6/V7".into(),
            ));
        }
        if wire.codec != Self::CODEC_V7 && wire.examples.is_some() {
            return Err(TeamError::InvalidContract(
                "examples requires contract V7".into(),
            ));
        }
        let dependency_acceptance = wire.dependency_acceptance.unwrap_or_default();
        let contract = Self {
            codec: wire.codec,
            work_id: wire.work_id,
            external_key: wire.external_key,
            goals: wire.goals,
            hard_rules: wire.hard_rules,
            scope_paths: wire.scope_paths,
            acceptance: wire.acceptance,
            required_dependencies: wire.required_dependencies,
            completion_policy: wire.completion_policy,
            verification_requirements: wire.verification_requirements,
            dependency_acceptance,
            execution_settlement: wire.execution_settlement,
            examples: wire.examples,
            logical_resources: wire.logical_resources,
            required_completion_stages: wire.required_completion_stages,
            manual_attestation_policy: wire.manual_attestation_policy,
        };
        contract.validate()?;
        Ok(contract)
    }
}

impl WorkContract {
    pub const CODEC: &'static str = "awr-team-contract-v1";
    pub const CODEC_V2: &'static str = "awr-team-contract-v2";
    pub const CODEC_V3: &'static str = "awr-team-contract-v3";
    pub const CODEC_V4: &'static str = "awr-team-contract-v4";
    pub const CODEC_V5: &'static str = "awr-team-contract-v5";
    pub const CODEC_V6: &'static str = "awr-team-contract-v6";
    pub const CODEC_V7: &'static str = "awr-team-contract-v7";

    pub fn validate(&self) -> TeamResult<()> {
        if !matches!(
            self.codec.as_str(),
            Self::CODEC
                | Self::CODEC_V2
                | Self::CODEC_V3
                | Self::CODEC_V4
                | Self::CODEC_V5
                | Self::CODEC_V6
                | Self::CODEC_V7
        ) {
            return Err(TeamError::InvalidContract(
                "unsupported contract codec".into(),
            ));
        }
        if (self.codec == Self::CODEC_V7) != self.examples.is_some() {
            return Err(TeamError::InvalidContract(
                "examples requires contract V7; V7 requires an explicit examples list".into(),
            ));
        }
        if (self.codec == Self::CODEC && !self.dependency_acceptance.is_empty())
            || (self.codec == Self::CODEC_V2 && self.dependency_acceptance.is_empty())
            || (matches!(
                self.codec.as_str(),
                Self::CODEC_V2
                    | Self::CODEC_V3
                    | Self::CODEC_V4
                    | Self::CODEC_V5
                    | Self::CODEC_V6
                    | Self::CODEC_V7
            ) && self
                .required_dependencies
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != self.required_dependencies.len())
            || self.dependency_acceptance.keys().any(|upstream| {
                upstream == self.work_id.as_str() || !self.required_dependencies.contains(upstream)
            })
        {
            return Err(TeamError::InvalidContract(
                "dependency_acceptance requires V2/V3/V4/V5/V6/V7 and unique existing required predecessors; V2 requires a nonempty map".into(),
            ));
        }
        let simulated_dependency = self
            .dependency_acceptance
            .values()
            .any(|mode| *mode == DependencyAcceptanceMode::SimulatedMemberIndependent);
        let cross_stream_dependency = self
            .dependency_acceptance
            .values()
            .any(|mode| matches!(mode, DependencyAcceptanceMode::CrossWorkstream(_)));
        if self.codec != Self::CODEC_V7 && cross_stream_dependency != (self.codec == Self::CODEC_V6)
        {
            return Err(TeamError::InvalidContract(
                "cross_workstream dependencies require V6/V7; V6 requires at least one explicit cross-stream predecessor".into(),
            ));
        }
        if !matches!(self.codec.as_str(), Self::CODEC_V6 | Self::CODEC_V7)
            && simulated_dependency != (self.codec == Self::CODEC_V5)
        {
            return Err(TeamError::InvalidContract(
                "simulated_member_independent dependencies require V5; V5 requires at least one explicit simulated predecessor".into(),
            ));
        }
        if self.completion_policy == ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY
            && !matches!(
                self.codec.as_str(),
                Self::CODEC_V4 | Self::CODEC_V5 | Self::CODEC_V6 | Self::CODEC_V7
            )
        {
            return Err(TeamError::InvalidContract(
                "simulated member review requires contract V4/V5/V6/V7".into(),
            ));
        }
        match (&self.execution_settlement, self.codec.as_str()) {
            (
                Some(policy),
                Self::CODEC_V3 | Self::CODEC_V4 | Self::CODEC_V5 | Self::CODEC_V6 | Self::CODEC_V7,
            ) => {
                policy.validate()?;
                let supported_policy = match self.codec.as_str() {
                    Self::CODEC_V4 => {
                        self.completion_policy
                            == ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY
                    }
                    Self::CODEC_V5 | Self::CODEC_V6 | Self::CODEC_V7 => matches!(
                        self.completion_policy.as_str(),
                        ExecutionSettlementPolicy::COMPLETION_POLICY
                            | ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY
                    ),
                    _ => self.completion_policy == ExecutionSettlementPolicy::COMPLETION_POLICY,
                };
                if !supported_policy
                    || self.scope_paths.is_empty()
                    || self.scope_paths.iter().any(|p| p.trim().is_empty())
                    || self.verification_requirements.is_empty()
                    || self
                        .verification_requirements
                        .iter()
                        .any(|v| v.trim().is_empty())
                {
                    return Err(TeamError::InvalidContract(
                        "independent workspace settlement requires scoped paths, verification requirements and the codec's explicit review policy".into(),
                    ));
                }
            }
            (None, Self::CODEC | Self::CODEC_V2) => {}
            (None, Self::CODEC_V5 | Self::CODEC_V6 | Self::CODEC_V7)
                if self.completion_policy
                    != ExecutionSettlementPolicy::SIMULATED_MEMBER_COMPLETION_POLICY => {}
            _ => {
                return Err(TeamError::InvalidContract(
                    "execution_settlement is required for V3/V4 and simulated completion, forbidden in V1/V2, and otherwise optional in V5/V6/V7".into(),
                ));
            }
        }
        if self.external_key.trim().is_empty() {
            return Err(TeamError::InvalidContract("external_key required".into()));
        }
        if self.acceptance.is_empty() {
            return Err(TeamError::InvalidContract("acceptance required".into()));
        }
        if let Some(examples) = &self.examples {
            validate_examples(examples, &self.acceptance)?;
        }
        if self.logical_resources.len() > MAX_LOGICAL_RESOURCES {
            return Err(TeamError::InvalidContract(
                "logical_resources hold at most 128 entries".into(),
            ));
        }
        for resource in &self.logical_resources {
            resource.validate()?;
        }
        if !self.required_completion_stages.is_empty() {
            let unique: BTreeSet<_> = self.required_completion_stages.iter().copied().collect();
            if unique.len() != self.required_completion_stages.len() {
                return Err(TeamError::InvalidContract(
                    "required_completion_stages must not contain duplicate stages".into(),
                ));
            }
        }
        if let Some(policy) = &self.manual_attestation_policy {
            policy.validate()?;
        }
        if self.completion_policy.trim().is_empty() {
            return Err(TeamError::InvalidContract(
                "completion_policy required".into(),
            ));
        }
        Ok(())
    }

    pub fn hash(&self) -> TeamResult<String> {
        self.validate()?;
        contract_hash(&self.canonical_fields()?)
    }

    fn canonical_fields(&self) -> TeamResult<Value> {
        let mut goals = self.goals.clone();
        let mut hard_rules = self.hard_rules.clone();
        let mut scope_paths = self.scope_paths.clone();
        let mut acceptance = self.acceptance.clone();
        let mut required_dependencies = self.required_dependencies.clone();
        let mut verification_requirements = self.verification_requirements.clone();
        goals.sort();
        hard_rules.sort();
        scope_paths.sort();
        acceptance.sort();
        required_dependencies.sort();
        verification_requirements.sort();
        let mut value = json!({
            "codec": self.codec,
            "work_id": self.work_id.as_str(),
            "external_key": self.external_key,
            "goals": goals,
            "hard_rules": hard_rules,
            "scope_paths": scope_paths,
            "acceptance": acceptance,
            "required_dependencies": required_dependencies,
            "completion_policy": self.completion_policy,
            "verification_requirements": verification_requirements,
        });
        if matches!(
            self.codec.as_str(),
            Self::CODEC_V2
                | Self::CODEC_V3
                | Self::CODEC_V4
                | Self::CODEC_V5
                | Self::CODEC_V6
                | Self::CODEC_V7
        ) {
            value["dependency_acceptance"] = json!(self.dependency_acceptance);
        }
        if matches!(
            self.codec.as_str(),
            Self::CODEC_V3 | Self::CODEC_V4 | Self::CODEC_V5 | Self::CODEC_V6 | Self::CODEC_V7
        ) {
            value["execution_settlement"] = json!(self.execution_settlement);
        }
        if self.codec == Self::CODEC_V7 {
            let mut examples = self.examples.clone().unwrap_or_default();
            examples.sort_by(|a, b| {
                let kind_rank = |k: ExampleKind| match k {
                    ExampleKind::Positive => 0u8,
                    ExampleKind::Negative => 1u8,
                };
                a.criterion
                    .cmp(&b.criterion)
                    .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
                    .then_with(|| a.id.cmp(&b.id))
                    .then_with(|| a.check_id.cmp(&b.check_id))
                    .then_with(|| a.given.cmp(&b.given))
                    .then_with(|| a.when.cmp(&b.when))
                    .then_with(|| a.then.cmp(&b.then))
            });
            value["examples"] = json!(examples);
        }
        if !self.logical_resources.is_empty() {
            let mut logical_resources = self.logical_resources.clone();
            logical_resources.sort();
            logical_resources.dedup();
            value["logical_resources"] = json!(logical_resources);
        }
        if !self.required_completion_stages.is_empty() {
            let mut stages = self.required_completion_stages.clone();
            stages.sort();
            stages.dedup();
            value["required_completion_stages"] = json!(stages);
        }
        if let Some(policy) = &self.manual_attestation_policy
            && !policy.is_default()
        {
            let mut normalized = policy.clone();
            normalized.external_approval_identity_map.sort();
            value["manual_attestation_policy"] = json!(normalized);
        }
        let _ = canonical_json(&value)?;
        Ok(value)
    }
}

#[cfg(test)]
mod completion_stage_tests {
    use super::*;

    fn base_contract() -> WorkContract {
        WorkContract {
            codec: WorkContract::CODEC.into(),
            work_id: WorkId::new("work-stage-test").unwrap(),
            external_key: "STAGE-1".into(),
            goals: vec!["ship".into()],
            hard_rules: vec!["keep compatibility".into()],
            scope_paths: vec!["src/lib.rs".into()],
            acceptance: vec!["passes tests".into()],
            required_dependencies: vec![],
            completion_policy: "review".into(),
            verification_requirements: vec!["unit".into()],
            dependency_acceptance: BTreeMap::new(),
            execution_settlement: None,
            examples: None,
            logical_resources: vec![],
            required_completion_stages: vec![],
            manual_attestation_policy: None,
        }
    }

    #[test]
    fn empty_or_default_completion_stages_and_attestation_policy_preserve_contract_hash() {
        let baseline = base_contract();
        let baseline_hash = baseline.hash().unwrap();
        let baseline_wire = serde_json::to_value(&baseline).unwrap();
        assert!(baseline_wire.get("required_completion_stages").is_none());
        assert!(baseline_wire.get("manual_attestation_policy").is_none());

        let mut with_default_policy = baseline.clone();
        with_default_policy.manual_attestation_policy = Some(ManualAttestationPolicy::default());
        assert_eq!(with_default_policy.hash().unwrap(), baseline_hash);

        let mut with_stages = baseline.clone();
        with_stages.required_completion_stages = vec![
            CompletionStage::ReleasedOrDelivered,
            CompletionStage::Implemented,
            CompletionStage::Approved,
        ];
        let mut with_stages_reordered = baseline.clone();
        with_stages_reordered.required_completion_stages = vec![
            CompletionStage::Implemented,
            CompletionStage::Approved,
            CompletionStage::ReleasedOrDelivered,
        ];
        assert_ne!(with_stages.hash().unwrap(), baseline_hash);
        assert_eq!(
            with_stages.hash().unwrap(),
            with_stages_reordered.hash().unwrap()
        );

        let mut with_manual = baseline.clone();
        with_manual.manual_attestation_policy = Some(ManualAttestationPolicy {
            allow_operator_recorded_release: true,
            allow_operator_recorded_integration: false,
            external_approval_identity_map: vec![ExternalApprovalMapping {
                provider: "github".into(),
                external_identity: "octocat".into(),
                awr_actor_id: "reviewer-1".into(),
                person_id: Some("person-1".into()),
            }],
        });
        assert_ne!(with_manual.hash().unwrap(), baseline_hash);
        let roundtrip: WorkContract =
            serde_json::from_value(serde_json::to_value(&with_manual).unwrap()).unwrap();
        assert_eq!(roundtrip, with_manual);
    }

    #[test]
    fn duplicate_stages_and_duplicate_external_mappings_are_rejected() {
        let mut dup_stages = base_contract();
        dup_stages.required_completion_stages =
            vec![CompletionStage::Merged, CompletionStage::Merged];
        assert!(dup_stages.validate().is_err());

        let mut dup_mapping = base_contract();
        let entry = ExternalApprovalMapping {
            provider: "github".into(),
            external_identity: "alice".into(),
            awr_actor_id: "actor-a".into(),
            person_id: None,
        };
        dup_mapping.manual_attestation_policy = Some(ManualAttestationPolicy {
            allow_operator_recorded_release: false,
            allow_operator_recorded_integration: false,
            external_approval_identity_map: vec![entry.clone(), entry],
        });
        assert!(dup_mapping.validate().is_err());
    }
}
