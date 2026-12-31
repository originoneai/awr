use thiserror::Error;

pub type PgResult<T> = Result<T, PgError>;

/// Where a refusal for evidence that cannot bind to the settled execution result happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingStage {
    /// The author binds a review round to the evidence.
    Open,
    /// A reviewer approves a round.
    Decide,
    /// The supervisor prepares the integration.
    Prepare,
    /// An already prepared integration is re-checked (it holds the target guard).
    Revalidate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourcePackageLimitKind {
    FileBytes,
    PackageBytes,
    FileCount,
    LedgerBytes,
}

impl SourcePackageLimitKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FileBytes => "file_bytes",
            Self::PackageBytes => "package_bytes",
            Self::FileCount => "file_count",
            Self::LedgerBytes => "ledger_bytes",
        }
    }
}

#[derive(Debug, Error)]
pub enum PgError {
    #[error(transparent)]
    Workstream(#[from] awr_core::WorkstreamError),
    #[error("schema incompatible: {0}")]
    SchemaIncompatible(String),
    #[error("idempotency conflict")]
    IdempotencyConflict,
    #[error("project already exists")]
    ProjectAlreadyExists,
    #[error("project not available")]
    ProjectNotAvailable,
    #[error("unsafe source path: {0}")]
    UnsafeSourcePath(String),
    #[error("source package or server ledger exceeds a deterministic size limit")]
    SourcePackageTooLarge {
        limit_kind: SourcePackageLimitKind,
        file: Option<String>,
        actual: u64,
        limit: u64,
        package_bytes: u64,
        files: usize,
    },
    #[error("file is not valid UTF-8: {0}")]
    InvalidUtf8(String),
    #[error("snapshot content drifted from its recorded digest: {0}")]
    SnapshotDrift(String),
    #[error("stale or unbound approval")]
    StaleApproval,
    #[error("authority epoch mismatch")]
    EpochMismatch,
    #[error("parser version mismatch")]
    ParserMismatch,
    #[error("candidate is not approved")]
    CandidateNotApproved,
    #[error("author cannot approve their own candidate")]
    AuthorCannotApprove,
    #[error("candidate is not the active source")]
    InactiveCandidate,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("event cursor expired")]
    CursorExpired,
    #[error("coordinator epoch changed")]
    EpochChanged,
    #[error("session not found")]
    SessionNotFound,
    #[error("claim held")]
    ClaimHeld,
    #[error("finish or safely pause the previous work before switching tasks")]
    PriorWorkPending,
    #[error("lease expired")]
    LeaseExpired,
    #[error("recovery blocked")]
    RecoveryBlocked,
    #[error("open wait blocks progress")]
    WaitOpen,
    #[error("forbidden")]
    Forbidden,
    #[error("stale fence")]
    StaleFence,
    /// Directed closed path (first == last) explaining the hard cycle.
    #[error("dependency cycle: {}", .0.join(" -> "))]
    DependencyCycle(Vec<String>),
    #[error("missing required dependency")]
    MissingDependency,
    #[error("resource conflict")]
    ResourceConflict,
    #[error("scope unsupported")]
    ScopeUnsupported,
    #[error("parent evidence required")]
    ParentEvidenceRequired,
    #[error("dependency binding invalid")]
    BindingInvalid,
    #[error("action blocked by selective invalidation or planning change: {0}")]
    ActionBlockedByInvalidation(String),
    #[error("planning change pending confirmation")]
    PlanningChangePending,
    #[error("claimed work blocks activation")]
    ClaimBlocksActivation,
    #[error("planning writeback refused: {0}")]
    WritebackRefused(String),
    #[error("planning activation impact unproven: {0}")]
    ActivationImpactUnproven(String),
    #[error("graph budget exceeded")]
    GraphBudgetExceeded,
    #[error("execution not found")]
    ExecutionNotFound,
    #[error("scope exceeded")]
    ScopeExceeded,
    #[error("exactly-once unsupported")]
    ExactlyOnceUnsupported,
    #[error("evidence invalid")]
    EvidenceInvalid,
    #[error("review required")]
    ReviewRequired,
    #[error("rework requires a returned review")]
    ReworkRequiresReturnedReview,
    #[error("review unavailable in selected work")]
    ReviewUnavailable,
    #[error("author cannot review")]
    AuthorCannotReview,
    #[error("completion rejected")]
    CompletionRejected,
    /// A work that delivers a selected candidate into a repository is complete only after the
    /// integration of that candidate was confirmed for its current binding. `reason` is one of
    /// the closed `integration_*` labels of [`PgError::integration_not_confirmed_diagnostic`].
    #[error("integration not confirmed ({reason})")]
    IntegrationNotConfirmed { reason: &'static str },
    /// Evidence for a workspace-settled execution cannot satisfy the exact result binding that completion and
    /// repository integration verify, so no review round may be bound to it or approve it. `reasons` are the
    /// closed labels of [`PgError::evidence_result_binding_diagnostic`], in the order completion checks them; the
    /// digests are validated 12-character prefixes, `none` or `invalid`.
    #[error("evidence does not bind to the settled execution result ({})", .reasons.first().copied().unwrap_or("unknown"))]
    EvidenceResultBinding {
        stage: BindingStage,
        reasons: Vec<&'static str>,
        execution_result: String,
        declared: String,
        artifact: String,
    },
    #[error("policy downgrade")]
    PolicyDowngrade,
    /// Governed work needs a current admission decision. `code` is one of the closed `admission_*`
    /// codes of the Core evaluator and `detail` is the reason it gives.
    #[error("admission required ({code}): {detail}")]
    AdmissionRequired { code: &'static str, detail: String },
    /// A review decision or a completion contradicts the findings of the work: a return without a
    /// blocking finding, an approval while blocking findings are open, or a completion with any.
    #[error("review findings block this: {detail}")]
    FindingsBlock { detail: String },
    #[error("context incomplete")]
    ContextIncomplete,
    #[error("serialized response exceeds service limit")]
    ResponseTooLarge,
    #[error("command preconditions changed; refresh the selected work or session")]
    PreconditionsChanged,
    #[error("delivery route reuse is not applicable: {reason}")]
    DeliveryRouteReuseBlocked { reason: &'static str },
    #[error("source divergence")]
    SourceDivergence,
    #[error("restore incomplete")]
    RestoreIncomplete,
    #[error("outbox replay forbidden")]
    OutboxReplayForbidden,
    #[error("rollback forbidden")]
    RollbackForbidden,
    /// A planning create named a candidate id that already exists, and the request is not the
    /// creation that candidate recorded. Nothing was written. `differs_in` holds the closed
    /// labels of [`PgError::planning_input_diagnostic`]; the other fields describe the existing,
    /// unchanged candidate.
    #[error("planning candidate already exists with a different creation request")]
    PlanningCandidateExists {
        candidate_id: String,
        draft_revision: i32,
        candidate_digest: String,
        state: String,
        differs_in: Vec<&'static str>,
    },
    #[error("{0}")]
    Db(#[from] tokio_postgres::Error),
    #[error("connection pool: {0}")]
    Pool(#[from] deadpool_postgres::PoolError),
    #[error("{0}")]
    Protocol(String),
}

impl PgError {
    pub fn source_ledger_too_large(file: &str, actual: u64, limit: u64) -> Self {
        Self::SourcePackageTooLarge {
            limit_kind: SourcePackageLimitKind::LedgerBytes,
            file: Some(file.into()),
            actual,
            limit,
            // No package exists yet; one observed ledger is the complete input.
            package_bytes: actual,
            files: 1,
        }
    }

    pub fn delivery_route_reuse_diagnostic(&self) -> Option<serde_json::Value> {
        let Self::DeliveryRouteReuseBlocked { reason } = self else {
            return None;
        };
        let (condition, action) = match *reason {
            "existing_mapping" => (
                "This task already has a delivery mapping.",
                "Do not retry delivery.route.reuse. Inspect delivery.neutral.inspect; keep a current enabled mapping and continue the dispatch/claim flow from work.prepare. Stale or disabled mappings require the established operator administration path.",
            ),
            "work_entered" => (
                "This task has unsettled execution, prior delivery effects or a closed outcome.",
                "Do not retry delivery.route.reuse until the blocking state changes. Inspect work.prepare and the original effects. Settle active execution normally; unknown effects, prior delivery and closed work retain their established recovery or administration path. Do not reset work or replay effects to obtain a route.",
            ),
            "candidate_resource" => (
                "The selected candidate does not use the template's repository resource.",
                "Inspect delivery.routes and the selected candidate through delivery.neutral.inspect. Choose a template for the actual candidate resource; do not rebind approved content to another repository.",
            ),
            _ => return None,
        };
        Some(serde_json::json!({
            "code":"PreconditionsChanged","reason":reason,
            "message":"route reuse cannot replace a mapping, reinterpret a candidate or cross unsettled or historical effects",
            "next_step":action,
            "action_guidance":{"condition":condition,
                "basis":"Current persisted task and mapping state; no mapping or permission was changed.",
                "next_action":action,
                "recheck":"After task, mapping or authority changes. Query delivery.neutral.outcome after an uncertain original response; a missing receipt does not prove no concurrent commit."}
        }))
    }

    pub(crate) fn review_finding_reference(index: usize, field: &'static str) -> Self {
        if index >= 32 || !matches!(field, "criterion" | "rule" | "criterion_ref" | "rule_ref") {
            return Self::invalid_command_fields();
        }
        Self::Protocol(format!(
            "review_input/findings/{index}/{field}/contract_reference"
        ))
    }

    pub(crate) fn review_resolution_reference(index: usize) -> Self {
        if index >= 32 {
            return Self::invalid_command_fields();
        }
        Self::Protocol(format!(
            "review_input/resolutions/{index}/finding_key/open_blocking_reference"
        ))
    }

    /// Closed field identifiers only: neither submitted text nor source content
    /// may become a public validation diagnostic.
    pub fn review_finding_input_diagnostic(&self) -> Option<serde_json::Value> {
        let Self::Protocol(message) = self else {
            return None;
        };
        let (collection, reference) = message.strip_prefix("review_input/")?.split_once('/')?;
        let (index, field) = reference.split_once('/')?;
        let number: usize = index.parse().ok()?;
        if number >= 32 || number.to_string() != index {
            return None;
        }
        let (field, source) = match (collection, field) {
            ("resolutions", "finding_key/open_blocking_reference") => {
                return Some(serde_json::json!({
                    "code":"InvalidInput",
                    "message":"resolution must reference a blocking finding already open before this decision",
                    "invalid_field":format!("/args/resolutions/{number}/finding_key"),
                    "constraint":"existing_open_blocking_finding",
                    "request_reserved":false,
                    "action_guidance":{
                        "when":"A resolution names a new, unknown, resolved or nonblocking finding.",
                        "because":"Only a previously open blocking finding can be resolved; a new finding cannot resolve itself in the same decision.",
                        "action":"Read review.inspect for the current round. Resolve existing blocking findings only after verifying their fixes. Return unmet blocking findings with review.return instead of approving them. This refusal recorded no decision or findings; correct the unused request and retry.",
                        "recheck_on":"After evidence, findings, contract or round changes; review authority and independence still apply."
                    }
                }));
            }
            ("findings", "criterion/contract_reference") => ("criterion", "acceptance"),
            ("findings", "rule/contract_reference") => ("rule", "hard_rules"),
            ("findings", "criterion_ref/contract_reference") => ("criterion_ref", "acceptance"),
            ("findings", "rule_ref/contract_reference") => ("rule_ref", "hard_rules"),
            _ => return None,
        };
        let text_field = field.strip_suffix("_ref").unwrap_or(field);
        Some(serde_json::json!({
            "code":"InvalidInput",
            "message":"finding reference must match one current contract entry exactly",
            "invalid_field":format!("/args/findings/{number}/{field}"),
            "constraint":"exact_current_contract_reference",
            "request_reserved":false,
            "action_guidance":{
                "when":"A finding has an unknown or stale reference, cites inexact text, or supplies both forms.",
                "because":"Severity requires one exact current contract entry for each cited field.",
                "action":format!("Read work.prepare. Select the matching data.finding_references.{source} value for {text_field}_ref or use one complete data.published_contract.{source} entry verbatim in {text_field}. Send only one form. Keep the explanation in summary, the counterexample and any re-review scope."),
                "recheck_on":"After correcting the finding; refresh if the contract or round changed. Review authority and independence still apply."
            }
        }))
    }

    // The same domain checks also run while resuming historical reservations.
    // Only the fresh preflight can promise that the request ID is still unused.
    pub(crate) fn fresh_draft_error(self) -> Self {
        match self {
            Self::Protocol(message) if message == "planning_input/goals/undeclared" => {
                Self::Protocol("planning_input/goals/undeclared/fresh".into())
            }
            other => other,
        }
    }

    pub(crate) fn planning_verification_invalid(index: usize) -> Self {
        Self::Protocol(format!("planning_input/verification_requirements/{index}"))
    }

    pub(crate) fn planning_scope_invalid() -> Self {
        Self::Protocol("planning_input/scope_paths/bounds".into())
    }

    pub(crate) fn planning_task_policy_misplaced() -> Self {
        Self::Protocol("planning_input/self_approve_policy/task_policy".into())
    }

    /// `mode` edit changes a draft candidate that already exists, so it needs that candidate's id.
    pub(crate) fn planning_draft_candidate_required() -> Self {
        Self::Protocol("planning_input/candidate_id/required_for_edit".into())
    }

    /// `mode` is the candidate mode, `create` or `edit`; a change's own operation lives in `changes`.
    pub(crate) fn planning_draft_mode_invalid() -> Self {
        Self::Protocol("planning_input/mode/create_or_edit".into())
    }

    /// Fixed diagnostics for fresh planning input rejection; never echo the assertion.
    pub fn planning_input_diagnostic(&self) -> Option<serde_json::Value> {
        if let Self::PlanningCandidateExists {
            candidate_id,
            draft_revision,
            candidate_digest,
            state,
            differs_in,
        } = self
        {
            return Some(serde_json::json!({
                "code": "InvalidInput",
                "reason": "candidate_exists_with_different_request",
                "message": "a planning candidate with this candidate_id already exists and was created from a different request; this request was not applied",
                "invalid_field": "/candidate_id",
                "constraint": "new_candidate_id_or_same_creation_request",
                "differs_in": differs_in,
                "candidate_id": candidate_id,
                "draft_revision": draft_revision,
                "candidate_digest": candidate_digest,
                "state": state,
                "candidate_changed": false,
                "request_reserved": false,
                "next_step": format!("The existing candidate {candidate_id} was not changed; it still holds the changes of its earlier create. To change this draft, use mode edit with candidate_id {candidate_id}; edit replaces its changes with the list you send. To start a new draft, use mode create with a new candidate_id or leave candidate_id out. Repeat a create with an existing candidate_id only to retry the same creation request. Correct this unused request and retry.")
            }));
        }
        if let Self::Protocol(message) = self
            && let Some(raw) = message.strip_prefix("planning_input/verification_requirements/")
        {
            let index: usize = raw.parse().ok()?;
            if index >= 1_024 || raw != index.to_string() {
                return None;
            }
            return Some(serde_json::json!({
                "code":"InvalidInput",
                "message":"Workspace verification requires a nonempty list of nonblank check names.",
                "invalid_field":format!("/changes/{index}/after/verification_requirements"),
                "constraint":"nonempty_workspace_verification",
                "request_reserved":false,
                "next_step":"Name the checks that will verify this workspace result. Correct only verification_requirements in the original changes and retry this unused request. Keep required_dependencies and dependency_acceptance intact. Verify the dependencies and checks in the preview before approval."
            }));
        }
        if matches!(self, Self::Protocol(message) if message == "planning_input/impact_proven/required")
        {
            return Some(serde_json::json!({
                "code": "InvalidInput",
                "message": "activate=true requires an explicit impact_proven confirmation",
                "invalid_field": "/impact_proven",
                "related_fields": ["/activate"],
                "constraint": "required_when_activating",
                "request_reserved": false,
                "publication_performed": false,
                "activation_performed": false,
                "next_step": "Inspect the candidate's current impact and supply impact_proven=true only after proving it. This call performed no publication, activation or reservation. Correct a new request and retry; if this ID was submitted before, inspect planning.outcome and retain its original intent. Recheck after candidate, source or execution changes."
            }));
        }
        if let Self::Protocol(message) = self
            && matches!(
                message.as_str(),
                "planning_input/goals/undeclared" | "planning_input/goals/undeclared/fresh"
            )
        {
            let mut diagnostic = serde_json::json!({
                "code":"InvalidInput",
                "message":"Each task goal must belong to the declared project goals.",
                "invalid_field":"/changes",
                "related_fields":["/project_goal_keys"],
                "constraint":"declared_project_goal",
                "next_step":"Inspect planning.outcome before correcting the plan. Never change the payload of a reserved request."
            });
            if message.ends_with("/fresh") {
                diagnostic["request_reserved"] = false.into();
                diagnostic["next_step"] = "Check after.goals against the project. Include existing project goal keys in project_goal_keys when creating the draft. Edits use the original draft's goal keys. Preserve dependencies and review the corrected plan before approval.".into();
            }
            return Some(diagnostic);
        }
        if matches!(self, Self::Protocol(message) if message == "planning_input/self_approve_policy/task_policy")
        {
            return Some(serde_json::json!({
                "code": "InvalidInput",
                "message": "Simulated member review applies to individual tasks only.",
                "invalid_field": "/self_approve_policy/delivery_completion_policy",
                "constraint": "task_policy_outside_plan",
                "request_reserved": false,
                "next_step": "Set only self_approve_policy.delivery_completion_policy to independent_review and retry this unused request. Keep allow_self_approve_ordinary, each task's completion_policy and all dependencies unchanged."
            }));
        }
        if matches!(self, Self::Protocol(message) if message == "planning_input/scope_paths/bounds")
        {
            return Some(serde_json::json!({
                "code": "InvalidInput",
                "message": "planning scope_paths must be project-relative and within allowed_spec_roots",
                "invalid_field": "/changes",
                "related_fields": ["/allowed_spec_roots"],
                "constraint": "project_relative_scope_bounds",
                "request_reserved": false,
                "next_step": "Read the selected work's scope_paths. Every after.scope_paths entry must be project-relative, without empty, dot or parent segments. Include its code, test or specification directory in allowed_spec_roots when declaring bounds. Correct this unused request and retry; declared roots grant no additional authority."
            }));
        }
        if matches!(self, Self::Protocol(message) if message == "planning_input/candidate_id/required_for_edit")
        {
            return Some(serde_json::json!({
                "code": "InvalidInput",
                "message": "mode edit changes an existing planning candidate and needs its candidate_id",
                "invalid_field": "/candidate_id",
                "related_fields": ["/mode"],
                "constraint": "required_when_editing_a_draft",
                "request_reserved": false,
                "next_step": "Mode edit changes a planning candidate that already exists: pass the candidate_id returned by your earlier create; edit replaces that candidate's changes with the list you send. To start a new draft, including a change to existing work, use mode create with the changes; each change to existing work carries the exact prior definition in before. Correct this unused request and retry; if this ID was submitted before, inspect planning.outcome and retain its original intent."
            }));
        }
        if matches!(self, Self::Protocol(message) if message == "planning_input/mode/create_or_edit")
        {
            return Some(serde_json::json!({
                "code": "InvalidInput",
                "message": "mode must be create or edit",
                "invalid_field": "/mode",
                "constraint": "create_or_edit",
                "request_reserved": false,
                "next_step": "Mode names what happens to the planning candidate: create starts a new candidate (also for changes to existing work) and edit changes an existing candidate by its candidate_id. A change's own operation (create_task, edit_fields, split, cancel, archive) goes in changes[].op. Correct this unused request and retry; if this ID was submitted before, inspect planning.outcome and retain its original intent."
            }));
        }
        if !matches!(self, Self::Protocol(message) if message == "planning_input/author_person_id/actor_mismatch")
        {
            return None;
        }
        Some(serde_json::json!({
            "code": "Forbidden",
            "message": "author_person_id must match the authenticated actor_id",
            "invalid_field": "/author_person_id",
            "constraint": "authenticated_actor_assertion",
            "request_reserved": false,
            "next_step": "Normally omit author_person_id. If supplied, use the credential's actor_id, not the responsible member ID. Correct this unused request and retry; this assertion grants no authority."
        }))
    }

    /// Validation records only fixed field/rule identifiers. Never store caller
    /// values here or forward arbitrary Protocol text to a transport.
    pub(crate) fn query_field(field: &'static str, rule: &'static str) -> Self {
        Self::Protocol(format!("query_input/{field}/{rule}"))
    }

    /// Bounded diagnostics from the query validator, shared by HTTP and MCP.
    /// Preserve the public enum for downstream exhaustive matches. Both parts
    /// are allowlisted again so an unrelated Protocol error cannot echo input.
    pub fn query_input_diagnostic(&self) -> Option<serde_json::Value> {
        let Self::Protocol(message) = self else {
            return None;
        };
        let (field, rule) = message.strip_prefix("query_input/")?.split_once('/')?;
        let field = [
            "workstream_id",
            "work_id",
            "session_id",
            "request_id",
            "claim_id",
            "execution_id",
            "handoff_id",
            "update_id",
            "goal_id",
            "evidence_id",
            "review_round_id",
            "artifact_id",
            "export_id",
            "change_id",
            "member_actor_id",
            "category",
            "include_denies",
            "limit",
            "cursor",
            "search",
            "max_context_bytes",
            "source_path",
            "expected_sha256",
        ]
        .into_iter()
        .find(|known| *known == field)?;
        let (constraint, correction) = match rule {
            "unsupported" => (
                "unsupported_for_operation",
                "Omit this field for the selected query operation.",
            ),
            "required" => (
                "required",
                "Supply this field using the selected operation's discovered input schema.",
            ),
            "selector" => (
                "selector_format",
                "Use a nonempty selector of at most 128 UTF-8 bytes, without control characters.",
            ),
            "limit" => (
                "bounds",
                "Use an integer from 1 through 100, or omit this optional field.",
            ),
            "cursor" => (
                "max_bytes",
                "Use the returned cursor unchanged, at most 4096 UTF-8 bytes; omit it to start a new read.",
            ),
            "context" => (
                "bounds",
                "Use an integer from 1 through 262144 bytes, or omit this optional budget.",
            ),
            "segment_context" => (
                "bounds",
                "Use an integer from 1 through 4096 raw bytes per segment, or omit the budget for 2048 bytes.",
            ),
            "artifact_context" => (
                "bounds",
                "Use an integer from 1 through 1048576 bytes, or omit this optional budget.",
            ),
            "search" => (
                "search_format",
                "Use a nonempty search of at most 512 UTF-8 bytes, without control characters.",
            ),
            "required_digest" => (
                "sha256_format",
                "Supply exactly 64 lowercase hexadecimal characters from the current authorized artifact reference; artifact.segment requires this digest.",
            ),
            "digest" => (
                "sha256_format",
                "Use exactly 64 lowercase hexadecimal characters for the expected SHA-256, or omit it.",
            ),
            "source_path" => (
                "relative_path",
                "Use a registered source path relative to the active snapshot, at most 512 UTF-8 bytes; no absolute path, URL, '..', backslash, colon or control characters.",
            ),
            "source_unavailable" => (
                "registered_source_required",
                "Use a registered source reference from work.prepare. For repository delivery files, follow an authorized artifact.content query from the delivery or review manifest; source.content does not read arbitrary repository files.",
            ),
            "artifact_selection" => (
                "exactly_one",
                "Supply exactly one of artifact_id or export_id from the authorized artifact reference.",
            ),
            "work_selection" => (
                "required_selection",
                "Supply work_id or session_id from an authorized work or session reference.",
            ),
            _ => return None,
        };
        Some(serde_json::json!({
            "code":"InvalidInput", "message":"query field violates the selected operation's contract",
            "invalid_field":format!("/{field}"), "constraint":constraint,
            "action_guidance":{
                "condition":"This read query was rejected.",
                "basis":"The query validator requires the indicated field constraint.",
                "next_action":correction,
                "recheck":"After correcting the query inputs. Current permission and state checks still apply; this advice does not authorize execution or command replay."
            }
        }))
    }

    const EXPIRED_AGENT_AUTHORIZATION: &'static str = "authenticated Agent read delegation expired";

    /// A safe discovery diagnosis, never an authentication or execution permit.
    /// Keep the public enum stable for downstream exhaustive matches.
    pub(crate) fn expired_agent_authorization() -> Self {
        Self::Protocol(Self::EXPIRED_AGENT_AUTHORIZATION.into())
    }

    pub fn is_expired_agent_authorization(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::EXPIRED_AGENT_AUTHORIZATION)
    }

    // Keep the existing Protocol representation: PgError is a public,
    // exhaustively matched enum, and callers already classify it as bad input.
    const SOURCE_STORAGE_IO: &'static str = "authoritative source storage is unavailable";
    const SOURCE_STORAGE_PERMISSION: &'static str =
        "authoritative source storage permission denied";

    /// Classify filesystem failures without retaining private paths or raw OS errors.
    /// Keep Protocol for compatibility with downstream exhaustive enum matches.
    pub fn source_storage_unavailable(error: std::io::Error) -> Self {
        Self::Protocol(
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                Self::SOURCE_STORAGE_PERMISSION
            } else {
                Self::SOURCE_STORAGE_IO
            }
            .into(),
        )
    }

    /// PostgreSQL rolled the whole transaction back because of a deadlock or a
    /// serialization failure. Nothing was committed, so repeating the same request
    /// with its original request ID is safe. Every other database error, including
    /// a lost connection, leaves the outcome open and is not classified here.
    pub fn is_retryable(&self) -> bool {
        use tokio_postgres::error::SqlState;
        matches!(
            self,
            Self::Db(error) if error.code().is_some_and(|code| {
                *code == SqlState::T_R_DEADLOCK_DETECTED
                    || *code == SqlState::T_R_SERIALIZATION_FAILURE
            })
        )
    }

    pub fn source_storage_reason(&self) -> Option<&'static str> {
        match self {
            Self::Protocol(message) if message == Self::SOURCE_STORAGE_PERMISSION => {
                Some("permission_denied")
            }
            Self::Protocol(message) if message == Self::SOURCE_STORAGE_IO => Some("io_error"),
            _ => None,
        }
    }

    const INVALID_COMMAND_FIELDS: &'static str = "invalid scoped command fields or bounds";
    const MISSING_EXECUTION_PREPARE_SESSION_BINDING: &'static str =
        "execution.prepare requires session binding";
    const MISSING_SESSION_START_CONVERSATION_ID: &'static str =
        "session.start requires conversation_id";

    const MISSING_HANDOFF_FENCE: &'static str = "handoff.accept requires the current runtime fence";
    const HANDOFF_UNAVAILABLE: &'static str = "handoff unavailable in selected work";

    const HANDOFF_RECIPIENT_UNRESOLVED: &'static str = "handoff recipient name unresolved";

    pub fn handoff_recipient_unresolved() -> Self {
        Self::Protocol(Self::HANDOFF_RECIPIENT_UNRESOLVED.into())
    }

    pub fn is_handoff_recipient_unresolved(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::HANDOFF_RECIPIENT_UNRESOLVED)
    }

    pub fn handoff_unavailable() -> Self {
        Self::Protocol(Self::HANDOFF_UNAVAILABLE.into())
    }

    pub fn is_handoff_unavailable(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::HANDOFF_UNAVAILABLE)
    }

    pub fn missing_handoff_fence() -> Self {
        Self::Protocol(Self::MISSING_HANDOFF_FENCE.into())
    }

    pub fn is_missing_handoff_fence(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::MISSING_HANDOFF_FENCE)
    }

    pub fn invalid_command_fields() -> Self {
        Self::Protocol(Self::INVALID_COMMAND_FIELDS.into())
    }

    pub fn is_invalid_command_fields(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::INVALID_COMMAND_FIELDS)
    }

    pub fn missing_execution_prepare_session_binding() -> Self {
        Self::Protocol(Self::MISSING_EXECUTION_PREPARE_SESSION_BINDING.into())
    }

    pub fn is_missing_execution_prepare_session_binding(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::MISSING_EXECUTION_PREPARE_SESSION_BINDING)
    }

    pub fn missing_session_start_conversation_id() -> Self {
        Self::Protocol(Self::MISSING_SESSION_START_CONVERSATION_ID.into())
    }

    pub fn is_missing_session_start_conversation_id(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::MISSING_SESSION_START_CONVERSATION_ID)
    }

    const DELIVERY_PAYLOAD_INVALID: &'static str = "delivery_payload_invalid";

    /// Definite pre-persistence rejection of a malformed delivery_payload.
    /// Field and constraint are fixed allowlisted labels; caller values are
    /// never stored or echoed.
    pub fn delivery_payload_invalid(field: &'static str, constraint: &'static str) -> Self {
        Self::Protocol(format!(
            "{}/{field}/{constraint}",
            Self::DELIVERY_PAYLOAD_INVALID
        ))
    }

    pub fn is_delivery_payload_invalid(&self) -> bool {
        matches!(self, Self::Protocol(message) if message.starts_with("delivery_payload_invalid/"))
    }

    /// Bounded diagnostics for the typed delivery evidence entry, shared by HTTP
    /// and MCP. Both parts are allowlisted again so an unrelated Protocol error
    /// cannot echo input.
    pub fn delivery_payload_invalid_diagnostic(&self) -> Option<serde_json::Value> {
        let Self::Protocol(message) = self else {
            return None;
        };
        let rest = message.strip_prefix("delivery_payload_invalid/")?;
        let (field, constraint) = rest.split_once('/')?;
        let invalid_field = match field {
            "delivery_payload" => "/args/delivery_payload",
            "delivery_candidate_digest" => "/args/delivery_payload/delivery_candidate_digest",
            "passed" => "/args/delivery_payload/passed",
            "output_digest" => "/args/delivery_payload/output_digest",
            _ => return None,
        };
        let correction = match (field, constraint) {
            ("delivery_payload", "required") => {
                "Include args.delivery_payload as a JSON object; the generic payload alias is not accepted here."
            }
            ("delivery_payload", "type") => {
                "Submit args.delivery_payload as a JSON object, not a stringified JSON text, null, array or scalar."
            }
            ("delivery_candidate_digest", "required") => {
                "Include delivery_candidate_digest in args.delivery_payload."
            }
            ("delivery_candidate_digest", "pattern") => {
                "Use exactly 64 lowercase hexadecimal characters from the successful selection receipt's data.candidate_digest."
            }
            ("passed", "type") => "Use a JSON boolean for passed, or omit it.",
            ("output_digest", "type") => "Use a string for output_digest, or omit it.",
            ("output_digest", "pattern") => {
                "Use exactly 64 lowercase hexadecimal characters for output_digest, or omit it."
            }
            _ => return None,
        };
        Some(serde_json::json!({
            "code":"InvalidInput","reason":"delivery_payload_invalid",
            "message":"args.delivery_payload violates the delivery.evidence.submit input contract",
            "invalid_field":invalid_field,"constraint":constraint,
            "next_step":"Correct the indicated field and retry with the same request_id; query delivery.submission.describe for this work's typed input shape. Nothing was recorded.",
            "action_guidance":{
                "condition":"delivery.evidence.submit rejected the delivery_payload before any persistence.",
                "basis":"The typed entry requires a JSON object whose declared fields match its discovered schema.",
                "action":correction,
                "recheck":"After correcting args.delivery_payload. Current session, ownership, contract and authority checks still apply; this advice does not authorize execution or command replay."
            }
        }))
    }

    const BASELINE_CONTRIBUTION_UNCLEAR: &'static str = "baseline_contribution_unclear";

    pub fn baseline_contribution_unclear() -> Self {
        Self::Protocol(Self::BASELINE_CONTRIBUTION_UNCLEAR.into())
    }

    /// Only a fixed pre-write refusal may advise correcting this request.
    pub fn baseline_contribution_diagnostic(&self) -> Option<serde_json::Value> {
        if !matches!(self, Self::Protocol(message) if message == Self::BASELINE_CONTRIBUTION_UNCLEAR)
        {
            return None;
        }
        Some(serde_json::json!({
            "code":"InvalidInput","reason":Self::BASELINE_CONTRIBUTION_UNCLEAR,
            "message":"The declared Git contribution is incomplete or inconsistent. Nothing was recorded.",
            "invalid_field":"/args/baseline_transition/contribution_paths",
            "related_fields":["/args/baseline_transition/imported_revision","/args/baseline_transition/workspace_after_revision","/args/baseline_transition/contribution_trees"],
            "constraint":"consistent_git_contribution",
            "request_reserved":false,
            "next_step":"Use the imported commit I and result commit A. Run git diff --name-only --no-renames -z I A -- locally with the actual IDs. Only on success, read all NUL-separated paths into contribution_paths, including retained files and deletions. For an empty merge_no_ff diff across commits, use git rev-parse 'I^{tree}' 'A^{tree}' with those IDs to supply matching contribution_trees.imported and contribution_trees.result. Keep all workspace effects in observed_paths. This refusal did not reserve the request_id.",
            "action_guidance":{
                "condition":"A successful workspace report has an unexplained empty merge contribution or conflicting paths, commits or tree IDs.",
                "basis":"Identical commits have the same tree. Distinct commits can also have the same tree. Declared trees must match exactly when the path list is empty.",
                "action":"Correct the report using the local Git objects. Do not guess tree IDs or rerun the merge.",
                "recheck":"If execution, claim or lease changed, refresh execution.inspect before sending the corrected report. Existing authority and settlement checks apply."
            }
        }))
    }

    const SETTLEMENT_DECLARATION_INCOMPLETE: &'static str = "settlement_declaration_incomplete";

    /// Definite pre-persistence refusal of a terminal execution.report under a caller-managed
    /// workspace settlement policy that does not state both declarations as booleans. `field`
    /// is a fixed allowlisted label; caller values are never stored or echoed.
    pub fn settlement_declaration_incomplete(field: &'static str) -> Self {
        Self::Protocol(format!(
            "{}/{field}",
            Self::SETTLEMENT_DECLARATION_INCOMPLETE
        ))
    }

    pub fn is_settlement_declaration_incomplete(&self) -> bool {
        self.settlement_declaration_incomplete_diagnostic()
            .is_some()
    }

    /// Bounded refusal shared by HTTP and MCP. The field is allowlisted again so an unrelated
    /// Protocol error cannot echo input.
    pub fn settlement_declaration_incomplete_diagnostic(&self) -> Option<serde_json::Value> {
        // An unclear contribution is also an incomplete settlement declaration.
        // Keep its correction distinct from the missing-boolean diagnostic.
        if let Some(diagnostic) = self.baseline_contribution_diagnostic() {
            return Some(diagnostic);
        }
        let Self::Protocol(message) = self else {
            return None;
        };
        let field = message
            .strip_prefix(Self::SETTLEMENT_DECLARATION_INCOMPLETE)?
            .strip_prefix('/')?;
        let invalid_field = match field {
            "workspace_settlement" => "/args/workspace_settlement",
            "executor_stopped" => "/args/workspace_settlement/executor_stopped",
            "no_external_effects" => "/args/workspace_settlement/no_external_effects",
            _ => return None,
        };
        let action = "State both declarations in args.workspace_settlement as explicit JSON booleans, replacing the null placeholders of terminal_reporting. They are two independent facts. executor_stopped: write true when nothing of yours is still running for this execution; the AWR execution record stays running until you report, which does not matter. no_external_effects: write true when the run had no external effects. External effects are effects outside the admitted workspace paths: a push or other publication, an external review request, a merge into a shared target, a deployment, a call that changes another service, or an install outside the workspace. Local edits and commits, test runs and a local server you have stopped are workspace effects, not external effects. Write false only for the one you cannot truthfully assert, including prior or unknown external effects; false keeps the recovery path for an authorized operator. Omission or null is never treated as a declaration; to report that you do not know what happened, use outcome unknown. This refusal changed nothing and did not use the request_id: re-send with both declarations.";
        Some(serde_json::json!({
            "code":"InvalidInput","reason":Self::SETTLEMENT_DECLARATION_INCOMPLETE,
            "message":"a terminal execution.report for a caller-managed workspace run must state executor_stopped and no_external_effects explicitly",
            "invalid_field":invalid_field,
            "related_fields":["/args/workspace_settlement/executor_stopped","/args/workspace_settlement/no_external_effects","/args/outcome"],
            "constraint":"explicit_terminal_declarations",
            "request_reserved":false,
            "next_step":action,
            "action_guidance":{
                "condition":"execution.report with outcome succeeded, failed or cancelled omitted a settlement declaration or left it null.",
                "basis":"A missing declaration cannot be told apart from an accidental omission, and an unsettled terminal report blocks recovery until an authorized operator reconciles it. Nothing was recorded.",
                "action":"Follow next_step: state executor_stopped and no_external_effects as true or false, then re-send; this refusal changed nothing.",
                "recheck":"Before re-sending, refresh execution.inspect if the execution, claim or lease may have changed. Settlement still checks the exact admitted bindings; this advice grants no authority."
            }
        }))
    }

    const WORK_NEXT_SELECTORS: &'static str = "work.next does not accept work selectors";
    const MISSING_REVIEW_SESSION_VERSION: &'static str =
        "review command requires expected_session_version";
    const MISSING_SIMULATED_EVIDENCE_EXECUTION: &'static str =
        "simulated member evidence requires execution_id";
    const REVIEW_SUBMISSION_INCOMPLETE: &'static str =
        "neutral review submission is incomplete or no longer current";
    const MANIFEST_DIGEST_MISMATCH: &'static str =
        "candidate manifest digest does not match its canonical manifest";

    pub fn manifest_digest_mismatch() -> Self {
        Self::Protocol(Self::MANIFEST_DIGEST_MISMATCH.into())
    }

    pub fn is_manifest_digest_mismatch(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::MANIFEST_DIGEST_MISMATCH)
    }

    pub fn review_submission_incomplete() -> Self {
        Self::Protocol(Self::REVIEW_SUBMISSION_INCOMPLETE.into())
    }

    /// A rejected neutral review submission carrying the precise failed check
    /// on the caller-selected evidence. The reason is a fixed allowlisted
    /// label; caller values are never stored or echoed.
    pub fn review_submission_incomplete_reason(reason: &'static str) -> Self {
        Self::Protocol(format!("{}/{reason}", Self::REVIEW_SUBMISSION_INCOMPLETE))
    }

    pub fn is_review_submission_incomplete(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::REVIEW_SUBMISSION_INCOMPLETE
            || message
                .strip_prefix(Self::REVIEW_SUBMISSION_INCOMPLETE)
                .is_some_and(|rest| rest.starts_with('/')))
    }

    /// The allowlisted reason label of a rejected submission, re-validated so
    /// an unrelated Protocol error cannot echo input. `None` for the bare
    /// legacy form and for unknown labels.
    pub fn review_submission_reason(&self) -> Option<&'static str> {
        let Self::Protocol(message) = self else {
            return None;
        };
        let reason = message
            .strip_prefix(Self::REVIEW_SUBMISSION_INCOMPLETE)?
            .strip_prefix('/')?;
        [
            "candidate_missing",
            "evidence_missing",
            "candidate_not_bound_in_evidence",
            "evidence_binding_changed",
            "original_candidate_unavailable",
            "evidence_integrity_unavailable",
            "evidence_target_mismatch",
            "evidence_candidate_mismatch",
            "manifest_content_unavailable",
            "selection_changed",
            "submission_incomplete",
        ]
        .into_iter()
        .find(|known| *known == reason)
    }

    /// Bounded selected-evidence diagnosis shared by HTTP and MCP. Condition,
    /// basis, next step and recheck trigger name only the caller's own
    /// submitted evidence and current candidate state; they never reveal
    /// foreign existence, secret values or artifact bytes.
    pub fn review_submission_incomplete_diagnostic(&self) -> Option<serde_json::Value> {
        let reason = self.review_submission_reason()?;
        let (condition, basis, next_action) = match reason {
            "candidate_missing" => (
                "No current delivery candidate is selected for this work.",
                "This delivery chain requires a version-bound candidate before review.",
                "Select the exact candidate through delivery.candidate.select (discover its input with delivery.submission.describe), submit the primary report through delivery.evidence.submit with args.delivery_payload.delivery_candidate_digest set to the selection receipt's data.candidate_digest, then open the review with that new evidence_id.",
            ),
            "evidence_missing" => (
                "The submitted evidence_id is not recorded as this work's review evidence.",
                "A current candidate is selected, but the evidence under review is missing from this work's records.",
                "Inspect delivery.neutral.inspect for this work, submit readable bound evidence through delivery.evidence.submit and retry review.open with the newly returned evidence_id.",
            ),
            "candidate_not_bound_in_evidence" => (
                "The evidence_id you submitted does not bind the current delivery candidate.",
                "Its stored payload has no valid delivery_candidate_digest, so it cannot stand as the candidate's primary report even when the candidate and its manifest artifacts are readable.",
                "Resubmit the same report through delivery.evidence.submit with args.delivery_payload.delivery_candidate_digest set to the current selection receipt's data.candidate_digest, then open the review with the new evidence_id. A global delivery.neutral.inspect lookup reports overall submission state; it does not identify which evidence_id binds the candidate.",
            ),
            "evidence_binding_changed" => (
                "The evidence digest no longer matches the bundle under review.",
                "The submission being decided differs from the evidence's current stored digest.",
                "Refresh review.inspect for the round and delivery.neutral.inspect for the work, then reopen the review against the current evidence instead of replaying the stale bundle.",
            ),
            "original_candidate_unavailable" => (
                "The candidate bound by the submitted evidence is no longer available.",
                "Its recorded binding digest has no stored candidate on this work.",
                "Select the candidate again through delivery.candidate.select, resubmit bound evidence through delivery.evidence.submit and open the review with the new evidence_id.",
            ),
            "evidence_integrity_unavailable" => (
                "The submitted evidence no longer matches its immutable receipt.",
                "Its stored payload and digests diverged from the recorded evidence digest.",
                "Record fresh bound evidence through delivery.evidence.submit and open the review with the new evidence_id; do not replay the drifted one.",
            ),
            "evidence_target_mismatch" => (
                "The primary evidence has an invalid or conflicting delivery_payload.target.",
                "If present, target must be an object. Its resource, reference and precondition must match the selected candidate when supplied.",
                "Verify the selection. Omit the optional target or use the matching target object. Resubmit the corrected primary evidence through delivery.evidence.submit and request review with its new evidence_id. Keep unchanged valid attachments.",
            ),
            "evidence_candidate_mismatch" => (
                "The primary evidence contradicts the selected candidate.",
                "The declared candidate identity, manifest digest, source revision or target fields disagree with the selection.",
                "Check the primary delivery_payload against the selection. Correct the conflicting fields through delivery.evidence.submit and request review with the new evidence_id. Keep unchanged valid attachments.",
            ),
            "manifest_content_unavailable" => (
                "The original report or a manifest artifact is missing or its stored bytes changed.",
                "The pinned report and every manifest entry must match their stored bytes and bindings.",
                "Restore or republish the exact artifact bytes, verify readability through the delivery.neutral.inspect artifact queries, then resubmit bound evidence and reopen the review.",
            ),
            "selection_changed" => (
                "The submitted evidence binds a candidate that is not the current selection.",
                "Historical artifacts cannot approve a replacement selection; candidate, execution or contract versions drifted.",
                "Refresh work.prepare and claim.inspect, inspect the current selection through delivery.neutral.inspect, bind fresh evidence to its data.candidate_digest through delivery.evidence.submit and open a new review with that evidence_id.",
            ),
            _ => (
                "The original submission binding is unavailable.",
                "Candidate and evidence integrity must be established before review.",
                "Inspect delivery.neutral.inspect for submission context; refresh before retrying.",
            ),
        };
        Some(serde_json::json!({
            "code":"ReviewSubmissionIncomplete",
            "message":"review requires a current candidate and its readable manifest evidence",
            "reason":reason,
            "action_guidance":{
                "condition":condition,
                "basis":basis,
                "next_action":next_action,
                "recheck":"After the stated correction. Candidate, contract, selection, artifact and authority checks still apply; this advice does not authorize execution or command replay."
            }
        }))
    }

    pub(crate) fn evidence_input_binding(reason: &'static str) -> Self {
        Self::Protocol(format!("evidence_input_binding/{reason}"))
    }

    /// Closed labels only; neither payload text nor input digests are exposed.
    pub fn evidence_input_binding_diagnostic(&self) -> Option<serde_json::Value> {
        let Self::Protocol(message) = self else {
            return None;
        };
        let reason = message.strip_prefix("evidence_input_binding/")?;
        let condition = match reason {
            "evidence_input_digest_not_declared" => {
                "The review evidence has no top-level input binding."
            }
            "execution_input_digest_mismatch" => {
                "The evidence input differs from the settled execution input."
            }
            "execution_input_digest_not_recorded" => {
                "The settled execution has no recorded input binding."
            }
            _ => return None,
        };
        let action = "Submit new evidence with args.input_digest matching the input_digest used by execution.prepare. A payload.input_digest or delivery_payload field does not bind the input. If the execution has no recorded input, prepare and report a new correctly scoped execution. Open a new review on the corrected evidence; retain the old records.";
        Some(serde_json::json!({
            "code":"EvidenceInvalid","reason":reason,
            "message":"review evidence must bind the input of its settled execution",
            "invalid_field":"/args/input_digest","constraint":"execution_input_binding",
            "next_step":action,
            "action_guidance":{
                "condition":condition,
                "basis":"Completion and repository integration require the same execution input binding, so this evidence cannot be approved yet.",
                "next_action":action,
                "recheck":"After corrected evidence is submitted. Current contract, session, authority and independent review requirements still apply."
            }
        }))
    }

    /// Refusal shared by HTTP and MCP when evidence cannot satisfy the exact result binding of completion. It names every
    /// failing relation and the repair; only closed labels and validated digest prefixes are echoed.
    pub fn evidence_result_binding_diagnostic(&self) -> Option<serde_json::Value> {
        let Self::EvidenceResultBinding {
            stage,
            reasons,
            execution_result,
            declared,
            artifact,
        } = self
        else {
            return None;
        };
        let primary = reasons.first().copied()?;
        let conditions: Vec<&str> = reasons
            .iter()
            .filter_map(|reason| match *reason {
                "evidence_declares_no_output_digest" => {
                    Some("The evidence declares no output_digest in its payload.")
                }
                "declared_output_digest_differs_from_execution_result" => Some(
                    "The output_digest the evidence declares is not the output the execution reported.",
                ),
                "evidence_has_no_stored_artifact" => {
                    Some("The evidence stores no artifact, so there are no bytes to hash.")
                }
                "artifact_digest_differs_from_execution_result" => Some(
                    "The sha256 of the stored artifact is not the output the execution reported.",
                ),
                _ => None,
            })
            .collect();
        let next_action = match stage {
            BindingStage::Revalidate => {
                "The integration of this round is already prepared and holds the target guard, but its evidence no longer binds to the execution result. While the intent is still prepared or leased, reject it with delivery.integration.reject_prepared to release the guard, ask the author of this work for new evidence whose payload.output_digest and stored artifact both have the sha256 shown as execution_result_digest (or a new execution for the stored artifact), have it reviewed and approved again, then prepare again. Once the intent is dispatched, reject_prepared is refused: inspect it with delivery.integration.inspect and follow its guidance (a dispatched integration is reconciled from its original attempt and must not be redispatched)."
            }
            BindingStage::Prepare => {
                "Do not retry delivery.integration.prepare for this round: its evidence can never be integrated. Ask the author of this work to submit new evidence whose payload.output_digest and stored artifact both have the sha256 shown as execution_result_digest, or to report a new execution for the stored artifact, and have it reviewed and approved again."
            }
            BindingStage::Decide => {
                "Do not approve this round: its evidence can never complete. Return it with review.decide and decision reject, naming the failing digest relation, so the author can submit new evidence whose payload.output_digest and stored artifact both have the sha256 shown as execution_result_digest, or report a new execution for the stored artifact."
            }
            BindingStage::Open => {
                "Submit new evidence for this execution whose payload.output_digest and stored artifact (artifact_text or artifact_hex) both have the sha256 shown as execution_result_digest, or report a new execution whose output_digest is the sha256 of the artifact you stored and submit evidence for that execution. Then open the review on the new evidence."
            }
        };
        // The argument the caller can change: the round at the decision, the integration for the lease and dispatch of a
        // prepared intent, the evidence everywhere else.
        let invalid_field = match stage {
            BindingStage::Decide => "/args/round_id",
            BindingStage::Revalidate => "/args/integration_id",
            BindingStage::Open | BindingStage::Prepare => "/args/evidence_id",
        };
        Some(serde_json::json!({
            "code":"EvidenceInvalid",
            "reason":primary,
            "reasons":reasons,
            "message":"this evidence cannot complete the work: its digests do not match the output the settled execution reported",
            "invalid_field":invalid_field,
            "constraint":"exact_result_binding",
            "execution_result_digest":execution_result,
            "declared_output_digest":declared,
            "artifact_digest":artifact,
            "next_step":next_action,
            "action_guidance":{
                "condition":conditions,
                "basis":"A work completed under an agent review policy is verified against the workspace-settled execution it names: the evidence's declared output digest and the sha256 of its stored artifact must both equal the output the execution reported. Completion and repository integration refuse otherwise, so a review of this evidence would be wasted.",
                "next_action":next_action,
                "recheck":"After new evidence exists. Review, authority and contract checks still apply; this advice does not authorize execution or command replay."
            }
        }))
    }

    /// Bounded refusal shared by HTTP and MCP when completion needs a confirmed integration. It
    /// names the missing step and the next action; the reason is a closed label, so no caller
    /// value is ever echoed.
    pub fn integration_not_confirmed_diagnostic(&self) -> Option<serde_json::Value> {
        let Self::IntegrationNotConfirmed { reason } = self else {
            return None;
        };
        let (condition, next_action) = match *reason {
            "integration_not_prepared" => (
                "The selected candidate has no repository integration for its current selection.",
                "Prepare it with delivery.integration.prepare, using the candidate_digest and selection_version from delivery.neutral.inspect and the evidence, review round and approving decision from review.inspect. Wait until delivery.integration.inspect shows it confirmed, then finalize again. Integrations of earlier versions and of earlier selections do not count. If preparing is refused because the selection changed (for example after an unrelated source activation), the author selects the same candidate again with delivery.candidate.select, then prepare.",
            ),
            "integration_prepared" => (
                "An integration of the selected candidate is prepared, but the repository change has not been made.",
                "Wait for the configured integrator to make and confirm the change, and follow it with delivery.integration.inspect. Finalize again only when it shows confirmed. delivery.integration.reject_prepared withdraws it before it is dispatched.",
            ),
            "integration_dispatched" => (
                "The repository change was dispatched, but its outcome is not recorded yet.",
                "Wait for the original attempt to be reconciled and follow it with delivery.integration.inspect. Do not dispatch again. Finalize again only when it shows confirmed.",
            ),
            "integration_unknown" => (
                "The outcome of the repository change is unknown.",
                "Do not retry and do not finalize. The integrator resolves the original attempt by query; follow it with delivery.integration.inspect and finalize again only when it shows confirmed.",
            ),
            "integration_rejected" => (
                "The integration of the selected candidate was rejected: refused by the repository or withdrawn before dispatch.",
                "Inspect the recorded reason with delivery.integration.inspect and resolve it with the responsible member. Prepare a new integration once it is resolved, or change the candidate and obtain a fresh independent review. Do not finalize the rejected version.",
            ),
            "integration_target_changed" => (
                "The repository target changed after the candidate was built, so its integration was refused.",
                crate::delivery_guidance::TARGET_CHANGED_COMPLETION_ACTION,
            ),
            "integration_confirmation_not_current" => (
                "The integration was confirmed, but that confirmation is no longer current for the selected candidate.",
                "Inspect it with delivery.integration.inspect: a historical confirmation cannot complete the work. Prepare a new integration of the current candidate and wait until it is confirmed.",
            ),
            _ => return None,
        };
        Some(serde_json::json!({
            "code":"IntegrationNotConfirmed",
            "reason":reason,
            "message":"this work delivers a selected candidate into a repository, and the integration of that candidate is not confirmed",
            "next_step":next_action,
            "action_guidance":{
                "condition":condition,
                "basis":"A work that delivers a selected candidate is complete only after the integration of that candidate was confirmed for the current selection. A review approval or a prepared integration is not a confirmation.",
                "next_action":next_action,
                "recheck":"After the integration is confirmed (delivery.integration.inspect shows state confirmed with current_binding true) or the candidate changes. Review, evidence and authority checks still apply; this advice does not authorize execution or command replay."
            }
        }))
    }

    pub fn work_next_selectors() -> Self {
        Self::Protocol(Self::WORK_NEXT_SELECTORS.into())
    }

    pub fn is_work_next_selectors(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::WORK_NEXT_SELECTORS)
    }

    pub fn missing_review_session_version() -> Self {
        Self::Protocol(Self::MISSING_REVIEW_SESSION_VERSION.into())
    }

    pub fn is_missing_review_session_version(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::MISSING_REVIEW_SESSION_VERSION)
    }

    pub fn missing_simulated_evidence_execution() -> Self {
        Self::Protocol(Self::MISSING_SIMULATED_EVIDENCE_EXECUTION.into())
    }

    pub fn is_missing_simulated_evidence_execution(&self) -> bool {
        matches!(self, Self::Protocol(message) if message == Self::MISSING_SIMULATED_EVIDENCE_EXECUTION)
    }
}
