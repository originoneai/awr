//! Authenticated, scope-limited Team read operations. The transport binds the
//! tenant/project from operator configuration; request bodies contain selectors.
use crate::workstream_auth::{ReaderAuthority, authenticate, authorize_query};
use crate::{PgError, PgPool, PgResult};
use awr_core::{
    Id, ResolvedWorkstream, WorkstreamAction, WorkstreamSelection, WorkstreamSessionBinding,
    WorkstreamWorkBinding, resolve_workstream,
};
use awr_team::WorkContract;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};
use tokio_postgres::{IsolationLevel, Transaction};

mod acceptance_evidence;
mod activity;
mod approvals;
mod artifact_segments;
mod assignees;
mod decisions;
mod delivery;
mod dependencies;
mod documents;
mod goals;
mod graph;
mod guidance;
mod handoffs;
pub(crate) use guidance::inspect_only;
mod inbox;
mod lessons;
pub use lessons::{LessonOutcomeStats, LessonStats, MAX_PREPARE_LESSONS, ProjectLessonsRequest};
mod list;
pub use list::{WorkDeprecationRecord, record_work_deprecation};
mod navigation;
mod observation;
pub use observation::health::{
    DEFAULT_ACTIVE_STALE_MS, DEFAULT_PROGRESS_GAP_MS, DEFAULT_WAIT_REVIEW_MS,
    FalsePositiveObservation, FalsePositiveSummary, HealthThresholds, Signals as HealthSignals,
    summarize_false_positives,
};
mod planning;
mod portfolio;
pub use portfolio::{PORTFOLIO_PAGE_MAX, PortfolioOverviewRequest};
mod retained;
pub(crate) mod reviews;
mod sources;
mod updates;
mod usage;

pub(crate) const QUERIES: &[&str] = &[
    "capabilities",
    "workstreams.list",
    "work.list",
    "work.graph",
    "work.search",
    "work.next",
    "work.inbox",
    "task.assignees",
    "work.prepare",
    "work.admission",
    "work.snapshot",
    "work.observe",
    "events.list",
    "session.inspect",
    "work.recovery",
    "command.inspect",
    "claim.inspect",
    "execution.inspect",
    "handoff.inspect",
    "handoff.list",
    "dependencies.list",
    "evidence.inspect",
    "review.inspect",
    "review.rounds",
    "review.rounds.list",
    "review.queue",
    "team.reviewers",
    "approvals.list",
    "completion.inspect",
    "delivery.inspect",
    "delivery.neutral.inspect",
    "delivery.routes",
    "delivery.submission.describe",
    "delivery.neutral.outcome",
    "delivery.source.status",
    "delivery.integration.inspect",
    "source.content",
    "artifact.content",
    "artifact.segment",
    "delivery.exports",
    "planning.outcome",
    "planning.candidates",
    "sources.inspect",
    "documents.list",
    "document.history",
    "decisions.list",
    "lessons.list",
    "goals.list",
    "goal.inspect",
    "updates.list",
    "update.inspect",
    "usage.summary",
    "audit.history",
    "audit.export",
    "audit.count",
    "audit.requests",
    "audit.development",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkstreamQuery {
    pub protocol_version: u32,
    pub op: String,
    pub workstream_id: Option<Id>,
    pub work_id: Option<String>,
    pub session_id: Option<String>,
    pub search: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
    pub max_context_bytes: Option<usize>,
    pub request_id: Option<String>,
    pub claim_id: Option<String>,
    pub execution_id: Option<String>,
    pub handoff_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_person_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    pub evidence_id: Option<String>,
    pub review_round_id: Option<String>,
    /// Controlled source path relative to the active snapshot (TMCP-023).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// Controlled artifact id (TMCP-023).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// An explicitly published artifact for this consumer; never an upstream selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_id: Option<String>,
    /// Optional expected digest for content reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    /// Ops-audit filters (TMCP-040).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_actor_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_denies: Option<bool>,
}

impl WorkstreamQuery {
    pub const OPERATIONS: &'static [&'static str] = QUERIES;
    /// Used by validation and MCP discovery; other queries must omit the budget.
    pub const CONTEXT_BUDGET_OPERATIONS: &'static [&'static str] = &[
        "planning.candidates",
        "sources.inspect",
        "documents.list",
        "document.history",
        "decisions.list",
        "lessons.list",
        "goals.list",
        "goal.inspect",
        "updates.list",
        "usage.summary",
        "work.prepare",
        "work.snapshot",
        "work.observe",
        "work.inbox",
        "source.content",
        "artifact.content",
        "artifact.segment",
        "review.inspect",
        "review.rounds",
        "review.rounds.list",
        "review.queue",
        "team.reviewers",
        "approvals.list",
        "handoff.list",
        "dependencies.list",
        "delivery.neutral.inspect",
        "delivery.routes",
        "delivery.submission.describe",
    ];
    /// Operations scoped by one work or session; workstream_id alone is not a
    /// scope. Shared by validation and MCP discovery so the sets cannot drift.
    pub const WORK_SELECTION_OPERATIONS: &'static [&'static str] = &[
        "work.prepare",
        "work.admission",
        "work.snapshot",
        "work.observe",
        "work.recovery",
        "claim.inspect",
        "execution.inspect",
        "handoff.inspect",
        "evidence.inspect",
        "review.inspect",
        "review.rounds",
        "completion.inspect",
        "delivery.inspect",
        "artifact.content",
        "artifact.segment",
        "delivery.exports",
    ];
    /// Operations whose scope may be selected by `session_id` without `work_id`.
    /// Shared with read delegation resolution so operations that reject
    /// `session_id` still return input validation guidance instead of failing
    /// early in `session_binding`.
    pub(crate) fn supports_session_selection(&self) -> bool {
        self.op == "session.inspect"
            || self.op == "events.list"
            || self.op == "command.inspect"
            || Self::WORK_SELECTION_OPERATIONS.contains(&self.op.as_str())
    }
    /// Maximum explicit raw-byte budget for stored artifact reads and encodings.
    /// Command envelopes retain their separate, smaller transport bound.
    pub const MAX_ARTIFACT_BYTES: usize = 1_048_576;
    /// Raw bytes per page; the MCP wire envelope has an additional hard bound.
    pub const MAX_ARTIFACT_SEGMENT_BYTES: usize = 4096;
    pub const MAX_ARTIFACT_SEGMENT_WIRE_BYTES: usize = 18_432;

    pub fn validate(&self) -> PgResult<()> {
        if self.protocol_version != 1 {
            return Err(PgError::Unsupported(
                "workstream query protocol version".into(),
            ));
        }
        if !QUERIES.contains(&self.op.as_str()) {
            return Err(PgError::Unsupported("workstream query operation".into()));
        }
        for (field, id) in [
            ("work_id", &self.work_id),
            ("session_id", &self.session_id),
            ("request_id", &self.request_id),
            ("claim_id", &self.claim_id),
            ("execution_id", &self.execution_id),
            ("handoff_id", &self.handoff_id),
            ("update_id", &self.update_id),
            ("goal_id", &self.goal_id),
            ("recipient_person_id", &self.recipient_person_id),
            ("evidence_id", &self.evidence_id),
            ("review_round_id", &self.review_round_id),
            ("artifact_id", &self.artifact_id),
            ("export_id", &self.export_id),
            ("change_id", &self.change_id),
            ("member_actor_id", &self.member_actor_id),
            ("category", &self.category),
        ] {
            if id.as_ref().is_some_and(|id| {
                id.is_empty() || id.len() > 128 || id.chars().any(char::is_control)
            }) {
                return Err(PgError::query_field(field, "selector"));
            }
        }
        let max_bytes = if self.op == "artifact.segment" {
            Self::MAX_ARTIFACT_SEGMENT_BYTES
        } else if self.op == "artifact.content" {
            Self::MAX_ARTIFACT_BYTES
        } else {
            262144
        };
        if self.limit.is_some_and(|n| n == 0 || n > 100) {
            return Err(PgError::query_field("limit", "limit"));
        }
        if self.cursor.as_ref().is_some_and(|s| s.len() > 4096) {
            return Err(PgError::query_field("cursor", "cursor"));
        }
        if self
            .max_context_bytes
            .is_some_and(|n| n == 0 || n > max_bytes)
        {
            return Err(PgError::query_field(
                "max_context_bytes",
                if self.op == "artifact.segment" {
                    "segment_context"
                } else if self.op == "artifact.content" {
                    "artifact_context"
                } else {
                    "context"
                },
            ));
        }
        if self.op == "work.next"
            && (self.workstream_id.is_some() || self.work_id.is_some() || self.session_id.is_some())
        {
            return Err(PgError::work_next_selectors());
        }
        let paged = matches!(
            self.op.as_str(),
            "workstreams.list"
                | "work.list"
                | "work.graph"
                | "work.search"
                | "events.list"
                | "work.next"
                | "work.inbox"
                | "task.assignees"
                | "delivery.exports"
                | "delivery.routes"
                | "planning.candidates"
                | "sources.inspect"
                | "documents.list"
                | "decisions.list"
                | "lessons.list"
                | "goals.list"
                | "goal.inspect"
                | "updates.list"
                | "review.rounds"
                | "review.rounds.list"
                | "review.queue"
                | "team.reviewers"
                | "approvals.list"
                | "handoff.list"
                | "dependencies.list"
        );
        let audit = matches!(
            self.op.as_str(),
            "audit.history"
                | "audit.export"
                | "audit.count"
                | "audit.requests"
                | "audit.development"
        );
        let budgeted = Self::CONTEXT_BUDGET_OPERATIONS.contains(&self.op.as_str());
        for (field, rejected) in [
            (
                "cursor",
                !paged && !audit && self.op != "artifact.segment" && self.cursor.is_some(),
            ),
            ("limit", !paged && !audit && self.limit.is_some()),
            (
                "search",
                self.search.is_some()
                    && !matches!(
                        self.op.as_str(),
                        "work.search" | "task.assignees" | "documents.list"
                    ),
            ),
            (
                "max_context_bytes",
                self.max_context_bytes.is_some() && !budgeted,
            ),
            ("change_id", self.change_id.is_some() && !audit),
            (
                "member_actor_id",
                self.member_actor_id.is_some() && !audit && self.op != "usage.summary",
            ),
            ("category", self.category.is_some() && !audit),
            ("include_denies", self.include_denies.is_some() && !audit),
            (
                "decision_id",
                self.decision_id.is_some() && self.op != "decisions.list",
            ),
            (
                "decision_state",
                self.decision_state.is_some() && self.op != "decisions.list",
            ),
            (
                "recipient_person_id",
                self.recipient_person_id.is_some()
                    && !matches!(self.op.as_str(), "handoff.list" | "review.queue"),
            ),
            (
                "handoff_state",
                self.handoff_state.is_some() && self.op != "handoff.list",
            ),
            (
                "expected_sha256",
                self.expected_sha256.is_some()
                    && !matches!(
                        self.op.as_str(),
                        "source.content" | "artifact.content" | "artifact.segment"
                    ),
            ),
        ] {
            if rejected {
                return Err(PgError::query_field(field, "unsupported"));
            }
        }
        if self.op == "work.search" && self.search.is_none() {
            return Err(PgError::query_field("search", "required"));
        }
        if self.op == "decisions.list" && self.session_id.is_some() {
            return Err(PgError::query_field("session_id", "unsupported"));
        }
        if self
            .decision_id
            .as_deref()
            .is_some_and(|id| id.is_empty() || id.len() > 128 || id.chars().any(char::is_control))
        {
            return Err(PgError::query_field("decision_id", "selector"));
        }
        if self
            .decision_state
            .as_deref()
            .is_some_and(|state| !matches!(state, "open" | "replied" | "cancelled" | "all"))
        {
            return Err(PgError::query_field("decision_state", "selector"));
        }
        if self
            .handoff_state
            .as_deref()
            .is_some_and(|state| !matches!(state, "pending" | "history" | "all"))
        {
            return Err(PgError::query_field("handoff_state", "selector"));
        }
        if self
            .search
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 512 || s.chars().any(char::is_control))
        {
            return Err(PgError::query_field("search", "search"));
        }
        // These selectors are required by exactly one operation (request_id is
        // also an optional audit filter). Report one known field, never its value.
        for (field, present, required, allowed) in [
            (
                "request_id",
                self.request_id.is_some(),
                matches!(
                    self.op.as_str(),
                    "command.inspect"
                        | "planning.outcome"
                        | "delivery.neutral.outcome"
                        | "delivery.integration.inspect"
                ),
                audit,
            ),
            (
                "claim_id",
                self.claim_id.is_some(),
                self.op == "claim.inspect",
                false,
            ),
            (
                "execution_id",
                self.execution_id.is_some(),
                self.op == "execution.inspect",
                false,
            ),
            (
                "handoff_id",
                self.handoff_id.is_some(),
                self.op == "handoff.inspect",
                false,
            ),
            (
                "goal_id",
                self.goal_id.is_some(),
                self.op == "goal.inspect",
                false,
            ),
            (
                "update_id",
                self.update_id.is_some(),
                self.op == "update.inspect",
                false,
            ),
            (
                "evidence_id",
                self.evidence_id.is_some(),
                self.op == "evidence.inspect",
                false,
            ),
            (
                "review_round_id",
                self.review_round_id.is_some(),
                self.op == "review.inspect",
                false,
            ),
            (
                "source_path",
                self.source_path.is_some(),
                matches!(self.op.as_str(), "source.content" | "document.history"),
                false,
            ),
        ] {
            if present && !required && !allowed {
                return Err(PgError::query_field(field, "unsupported"));
            }
            if !present && required {
                return Err(PgError::query_field(field, "required"));
            }
        }
        if matches!(self.op.as_str(), "artifact.content" | "artifact.segment") {
            if self.artifact_id.is_some() == self.export_id.is_some() {
                return Err(PgError::query_field("artifact_id", "artifact_selection"));
            }
        } else {
            for (field, present) in [
                ("artifact_id", self.artifact_id.is_some()),
                ("export_id", self.export_id.is_some()),
            ] {
                if present {
                    return Err(PgError::query_field(field, "unsupported"));
                }
            }
        }
        if self.op == "artifact.segment" && self.expected_sha256.is_none() {
            return Err(PgError::query_field("expected_sha256", "required"));
        }
        if self.expected_sha256.as_ref().is_some_and(|s| {
            s.len() != 64
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) {
            return Err(PgError::query_field(
                "expected_sha256",
                if self.op == "artifact.segment" {
                    "required_digest"
                } else {
                    "digest"
                },
            ));
        }
        if self.source_path.as_ref().is_some_and(|path| {
            path.is_empty()
                || path.len() > 512
                || path.starts_with('/')
                || path.contains("..")
                || path.contains('\\')
                || path.contains(':')
                || path.chars().any(char::is_control)
        }) {
            return Err(PgError::query_field("source_path", "source_path"));
        }
        let project_wide = matches!(
            self.op.as_str(),
            "capabilities" | "workstreams.list" | "work.inbox" | "updates.list" | "update.inspect"
        );
        if matches!(
            self.op.as_str(),
            "goals.list" | "goal.inspect" | "approvals.list"
        ) && (self.work_id.is_some() || self.session_id.is_some())
        {
            return Err(PgError::query_field(
                if self.session_id.is_some() {
                    "session_id"
                } else {
                    "work_id"
                },
                "unsupported",
            ));
        }
        let work_list = matches!(
            self.op.as_str(),
            "work.list" | "work.graph" | "work.search" | "planning.outcome" | "planning.candidates"
        );
        let activity_audit = matches!(self.op.as_str(), "audit.requests" | "audit.development");
        let exact_work = matches!(
            self.op.as_str(),
            "task.assignees"
                | "lessons.list"
                | "delivery.neutral.inspect"
                | "delivery.routes"
                | "delivery.submission.describe"
                | "delivery.neutral.outcome"
                | "delivery.source.status"
                | "delivery.integration.inspect"
        );
        for (field, rejected) in [
            (
                "work_id",
                self.work_id.is_some() && (project_wide || work_list),
            ),
            (
                "session_id",
                self.session_id.is_some()
                    && (project_wide
                        || work_list
                        || activity_audit
                        || exact_work
                        || matches!(
                            self.op.as_str(),
                            "sources.inspect"
                                | "documents.list"
                                | "document.history"
                                | "handoff.list"
                                | "review.queue"
                                | "review.rounds.list"
                                | "team.reviewers"
                                | "approvals.list"
                                | "dependencies.list"
                                | "usage.summary"
                        )),
            ),
            (
                "workstream_id",
                self.workstream_id.is_some()
                    && (project_wide || activity_audit || self.op == "document.history"),
            ),
            ("change_id", self.change_id.is_some() && activity_audit),
            ("category", self.category.is_some() && activity_audit),
            ("request_id", self.request_id.is_some() && activity_audit),
            (
                "include_denies",
                self.include_denies.is_some() && activity_audit,
            ),
        ] {
            if rejected {
                return Err(PgError::query_field(field, "unsupported"));
            }
        }
        if self.op == "session.inspect" && self.session_id.is_none() {
            return Err(PgError::query_field("session_id", "required"));
        }
        if exact_work && self.work_id.is_none() {
            return Err(PgError::query_field("work_id", "required"));
        }
        if self.op == "command.inspect"
            && self.workstream_id.is_some()
            && self.work_id.is_none()
            && self.session_id.is_none()
        {
            return Err(PgError::query_field("work_id", "work_selection"));
        }
        if Self::WORK_SELECTION_OPERATIONS.contains(&self.op.as_str())
            && self.work_id.is_none()
            && self.session_id.is_none()
        {
            return Err(PgError::query_field("work_id", "work_selection"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectEntryIdentity {
    pub actor_id: String,
    pub client_id: String,
    pub can_manage_project: bool,
}

pub struct WorkstreamReadStore {
    pool: std::sync::Arc<PgPool>,
}

#[cfg(test)]
mod input_guidance_tests {
    use super::*;

    #[test]
    fn rejected_query_fields_have_bounded_diagnostics_and_correctable_reads() {
        let sentinel = "synthetic-private-value";
        let cases = [
            (
                json!({"op":"work.next"}),
                "max_context_bytes",
                json!(65536),
                "unsupported_for_operation",
                "Omit",
            ),
            (
                json!({"op":"evidence.inspect","work_id":"work","evidence_id":"evidence"}),
                "max_context_bytes",
                json!(65536),
                "unsupported_for_operation",
                "Omit",
            ),
            (
                json!({"op":"completion.inspect","work_id":"work"}),
                "max_context_bytes",
                json!(65536),
                "unsupported_for_operation",
                "Omit",
            ),
            (
                json!({"op":"source.content","source_path":"docs/spec.md"}),
                "limit",
                json!(1),
                "unsupported_for_operation",
                "Omit",
            ),
            (
                json!({"op":"source.content","source_path":"docs/spec.md"}),
                "source_path",
                json!(format!("../{sentinel}")),
                "relative_path",
                "registered source",
            ),
            (
                json!({"op":"work.next"}),
                "limit",
                json!(0),
                "bounds",
                "1 through 100",
            ),
            (
                json!({"op":"work.next"}),
                "limit",
                json!(101),
                "bounds",
                "1 through 100",
            ),
            (
                json!({"op":"work.list"}),
                "cursor",
                json!(sentinel.repeat(256)),
                "max_bytes",
                "4096 UTF-8 bytes",
            ),
            (
                json!({"op":"source.content","source_path":"docs/spec.md"}),
                "max_context_bytes",
                json!(262145),
                "bounds",
                "1 through 262144",
            ),
            (
                json!({"op":"artifact.content","work_id":"work","artifact_id":"artifact"}),
                "max_context_bytes",
                json!(1048577),
                "bounds",
                "1 through 1048576",
            ),
            (
                json!({"op":"work.prepare","work_id":"work"}),
                "work_id",
                json!(sentinel.repeat(8)),
                "selector_format",
                "128 UTF-8 bytes",
            ),
            (
                json!({"op":"handoff.inspect","work_id":"work","handoff_id":"handoff"}),
                "handoff_id",
                json!(sentinel.repeat(8)),
                "selector_format",
                "128 UTF-8 bytes",
            ),
            (
                json!({"op":"work.prepare","work_id":"work"}),
                "expected_sha256",
                json!("a".repeat(64)),
                "unsupported_for_operation",
                "Omit",
            ),
            (
                json!({"op":"source.content","source_path":"docs/spec.md"}),
                "expected_sha256",
                json!(sentinel),
                "sha256_format",
                "64 lowercase",
            ),
            (
                json!({"op":"work.search","search":"example"}),
                "search",
                json!(sentinel.repeat(32)),
                "search_format",
                "512 UTF-8 bytes",
            ),
        ];
        for (mut corrected, field, value, constraint, correction) in cases {
            corrected["protocol_version"] = json!(1);
            let query: WorkstreamQuery = serde_json::from_value(corrected.clone()).unwrap();
            query.validate().unwrap();
            let mut invalid = corrected;
            invalid[field] = value;
            let query: WorkstreamQuery = serde_json::from_value(invalid).unwrap();
            let error = query.validate().unwrap_err();
            let detail = error.query_input_diagnostic().unwrap();
            assert_eq!(detail["invalid_field"], format!("/{field}"));
            assert_eq!(detail["constraint"], constraint);
            assert!(
                detail["action_guidance"]["next_action"]
                    .as_str()
                    .unwrap()
                    .contains(correction)
            );
            assert!(!error.to_string().contains(sentinel));
            assert!(!detail.to_string().contains(sentinel));
            assert!(detail.to_string().len() < 900);
        }
    }

    #[test]
    fn query_diagnostics_never_classify_unknown_protocol_text_or_grant_authority() {
        for message in [
            "synthetic-private-value",
            "query_input/secret-name/limit",
            "query_input/limit/secret-value",
        ] {
            assert!(
                PgError::Protocol(message.into())
                    .query_input_diagnostic()
                    .is_none()
            );
        }
        assert!(PgError::Forbidden.query_input_diagnostic().is_none());
        for input in [
            json!({"protocol_version":1,"op":"synthetic-private-op"}),
            json!({"protocol_version":2,"op":"work.next"}),
        ] {
            let query: WorkstreamQuery = serde_json::from_value(input).unwrap();
            let error = query.validate().unwrap_err();
            assert!(matches!(error, PgError::Unsupported(_)));
            assert!(error.query_input_diagnostic().is_none());
            assert!(!error.to_string().contains("synthetic-private"));
        }
    }

    #[test]
    fn submission_description_requires_exact_work_without_runtime_or_history_selectors() {
        let base =
            json!({"protocol_version":1,"op":"delivery.submission.describe","work_id":"work"});
        let query: WorkstreamQuery = serde_json::from_value(base.clone()).unwrap();
        assert!(query.validate().is_ok());
        for (field, value) in [
            ("work_id", Value::Null),
            ("session_id", json!("session")),
            ("request_id", json!("request")),
            ("evidence_id", json!("evidence")),
            ("source_path", json!("private.toml")),
            ("limit", json!(1)),
            ("max_context_bytes", json!(262145)),
        ] {
            let mut input = base.clone();
            input[field] = value;
            let query: WorkstreamQuery = serde_json::from_value(input).unwrap();
            assert!(query.validate().is_err(), "unexpected selector {field}");
        }
    }

    #[test]
    fn task_assignees_requires_exact_work_and_only_bounded_directory_filters() {
        let base = json!({"protocol_version":1,"op":"task.assignees","work_id":"work"});
        for extra in [
            json!({}),
            json!({"search":"Mei%_","limit":25,"cursor":"opaque"}),
        ] {
            let mut input = base.clone();
            input
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(
                serde_json::from_value::<WorkstreamQuery>(input)
                    .unwrap()
                    .validate()
                    .is_ok()
            );
        }
        for extra in [
            json!({"work_id":null}),
            json!({"session_id":"session"}),
            json!({"search":""}),
            json!({"search":"bad\nname"}),
            json!({"search":"x".repeat(513)}),
            json!({"limit":0}),
            json!({"limit":101}),
            json!({"cursor":"x".repeat(4097)}),
            json!({"request_id":"unrelated"}),
            json!({"max_context_bytes":1000}),
            json!({"member_actor_id":"unrelated"}),
            json!({"expected_sha256":"a".repeat(64)}),
        ] {
            let mut input = base.clone();
            input
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(
                serde_json::from_value::<WorkstreamQuery>(input)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
        let missing_search: WorkstreamQuery =
            serde_json::from_value(json!({"protocol_version":1,"op":"work.search"})).unwrap();
        assert!(missing_search.validate().is_err());
    }

    #[test]
    fn document_history_requires_safe_source_path_and_rejects_unrelated_selectors() {
        for input in [
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","work_id":"work"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","max_context_bytes":262144}),
        ] {
            let query: WorkstreamQuery = serde_json::from_value(input.clone()).unwrap();
            assert!(query.validate().is_ok(), "{input}");
        }
        for input in [
            json!({"protocol_version":1,"op":"document.history"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"../secret.md"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"/etc/passwd"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","session_id":"session"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","workstream_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","limit":10}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","cursor":"opaque"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","search":"guide"}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","expected_sha256":"a".repeat(64)}),
            json!({"protocol_version":1,"op":"document.history","source_path":"docs/guide.md","max_context_bytes":262145}),
        ] {
            let query: WorkstreamQuery = serde_json::from_value(input.clone()).unwrap();
            assert!(query.validate().is_err(), "{input}");
        }
    }

    #[test]
    fn work_selection_operation_matrix_matches_runtime_validation() {
        let mut claimed_selectors = 0;
        for op in WorkstreamQuery::WORK_SELECTION_OPERATIONS {
            let mut input = json!({"protocol_version":1,"op":op});
            match *op {
                "command.inspect" => input["request_id"] = json!("request"),
                "claim.inspect" => input["claim_id"] = json!("claim"),
                "execution.inspect" => input["execution_id"] = json!("execution"),
                "handoff.inspect" => input["handoff_id"] = json!("handoff"),
                "evidence.inspect" => input["evidence_id"] = json!("evidence"),
                "review.inspect" => input["review_round_id"] = json!("round"),
                "artifact.content" => input["artifact_id"] = json!("artifact"),
                "artifact.segment" => {
                    input["artifact_id"] = json!("artifact");
                    input["expected_sha256"] = json!("a".repeat(64));
                }
                _ => {}
            }
            if *op == "claim.inspect" {
                claimed_selectors += 1;
            }
            let scoped = |mut input: Value, field: &str, value: Value| {
                input[field] = value;
                serde_json::from_value::<WorkstreamQuery>(input).unwrap()
            };
            let unscoped: WorkstreamQuery = serde_json::from_value(input.clone()).unwrap();
            let error = unscoped.validate().unwrap_err();
            let detail = error.query_input_diagnostic().unwrap();
            assert_eq!(detail["invalid_field"], "/work_id", "{op}");
            assert_eq!(detail["constraint"], "required_selection", "{op}");
            assert!(
                scoped(input.clone(), "work_id", json!("work"))
                    .validate()
                    .is_ok(),
                "{op} accepts work_id"
            );
            assert!(
                scoped(input.clone(), "session_id", json!("session"))
                    .validate()
                    .is_ok(),
                "{op} accepts session_id"
            );
            let mut stream_only = input.clone();
            stream_only["workstream_id"] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAV");
            let stream_only: WorkstreamQuery = serde_json::from_value(stream_only).unwrap();
            let detail = stream_only
                .validate()
                .unwrap_err()
                .query_input_diagnostic()
                .unwrap();
            assert_eq!(detail["invalid_field"], "/work_id", "{op}");
            assert_eq!(
                detail["constraint"], "required_selection",
                "{op}: workstream_id alone is not a scope"
            );
            let mut both = input.clone();
            both["work_id"] = json!("work");
            both["session_id"] = json!("session");
            let both: WorkstreamQuery = serde_json::from_value(both).unwrap();
            assert!(
                both.validate().is_ok(),
                "{op} accepts both consistent selectors at input validation"
            );
        }
        assert_eq!(
            claimed_selectors, 1,
            "claim.inspect appears exactly once in the shared set"
        );
    }

    #[test]
    fn command_inspect_allows_workless_project_scope_but_rejects_workstream_only() {
        for input in [
            json!({"protocol_version":1,"op":"command.inspect","request_id":"upd-1"}),
            json!({"protocol_version":1,"op":"command.inspect","request_id":"req-1","work_id":"work"}),
            json!({"protocol_version":1,"op":"command.inspect","request_id":"req-1","session_id":"session"}),
            json!({"protocol_version":1,"op":"command.inspect","request_id":"req-1","work_id":"work","session_id":"session"}),
        ] {
            let q: WorkstreamQuery = serde_json::from_value(input.clone()).unwrap();
            assert!(q.validate().is_ok(), "{input}");
        }
        let stream_only: WorkstreamQuery = serde_json::from_value(json!({
            "protocol_version":1,"op":"command.inspect","request_id":"req-1",
            "workstream_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"
        }))
        .unwrap();
        let detail = stream_only
            .validate()
            .unwrap_err()
            .query_input_diagnostic()
            .unwrap();
        assert_eq!(detail["invalid_field"], "/work_id");
        assert_eq!(detail["constraint"], "required_selection");
    }

    #[test]
    fn approved_export_discovery_is_an_ordinary_query() {
        let q: WorkstreamQuery = serde_json::from_value(json!({
            "protocol_version":1,"op":"delivery.exports","work_id":"consumer"
        }))
        .unwrap();
        assert!(
            q.validate().is_ok(),
            "Approved export discovery must use the ordinary query protocol"
        );
    }

    #[test]
    fn export_content_rejects_ambiguous_invalid_and_unrelated_selectors() {
        let base = json!({"protocol_version":1,"op":"artifact.content","work_id":"consumer","export_id":"approved-export"});
        let valid: WorkstreamQuery = serde_json::from_value(base.clone()).unwrap();
        assert!(valid.validate().is_ok());
        for extra in [
            json!({"artifact_id":"old-artifact"}),
            json!({"export_id":""}),
            json!({"export_id":"bad\nselector"}),
            json!({"export_id":"x".repeat(129)}),
            json!({"expected_sha256":"F".repeat(64)}),
            json!({"op":"work.prepare"}),
            json!({"max_context_bytes":WorkstreamQuery::MAX_ARTIFACT_BYTES + 1}),
            json!({"limit":1}),
        ] {
            let mut input = base.clone();
            input
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(
                serde_json::from_value::<WorkstreamQuery>(input)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
        let legacy: WorkstreamQuery=serde_json::from_value(json!({"protocol_version":1,"op":"artifact.content","work_id":"work","artifact_id":"artifact"})).unwrap();
        assert!(legacy.validate().is_ok());
        assert!(
            serde_json::to_value(legacy)
                .unwrap()
                .get("export_id")
                .is_none(),
            "Old queries must not serialize the new absent selector"
        );
    }

    #[test]
    fn artifact_segments_require_exact_digests_and_bounded_read_only_selectors() {
        let initial = json!({"protocol_version":1,"op":"artifact.segment","work_id":"work",
            "artifact_id":"artifact","expected_sha256":"a".repeat(64)});
        let q: WorkstreamQuery = serde_json::from_value(initial.clone()).unwrap();
        assert!(q.validate().is_ok());
        for bytes in [1, 2048, 4096] {
            let mut q = q.clone();
            q.max_context_bytes = Some(bytes);
            assert!(q.validate().is_ok());
        }
        for (field, value) in [
            ("limit", json!(1)),
            ("max_context_bytes", json!(0)),
            ("max_context_bytes", json!(4097)),
            ("export_id", json!("also-export")),
            ("source_path", json!("private.md")),
            ("request_id", json!("write-intent")),
            ("expected_sha256", json!("bad-digest")),
        ] {
            let mut input = initial.clone();
            input[field] = value;
            let invalid: WorkstreamQuery = serde_json::from_value(input).unwrap();
            assert!(invalid.validate().is_err());
        }
        let mut absent = q.clone();
        absent.expected_sha256 = None;
        assert_eq!(
            absent
                .validate()
                .unwrap_err()
                .query_input_diagnostic()
                .unwrap()["constraint"],
            "required"
        );
        let mut malformed = q;
        malformed.expected_sha256 = Some("bad".into());
        let correction = malformed
            .validate()
            .unwrap_err()
            .query_input_diagnostic()
            .unwrap();
        assert!(
            correction["action_guidance"]["next_action"]
                .as_str()
                .unwrap()
                .contains("requires this digest")
        );
    }

    #[test]
    fn only_explicit_artifact_reads_accept_the_full_stored_byte_budget() {
        for selector in ["artifact_id", "export_id"] {
            for bytes in [262145, WorkstreamQuery::MAX_ARTIFACT_BYTES] {
                let mut value = json!({"protocol_version":1,"op":"artifact.content",
                    "work_id":"work","max_context_bytes":bytes});
                value[selector] = json!("artifact");
                let q: WorkstreamQuery = serde_json::from_value(value).unwrap();
                assert!(q.validate().is_ok());
            }
        }
        for op in [
            "work.prepare",
            "work.snapshot",
            "work.observe",
            "work.inbox",
            "source.content",
            "review.inspect",
            "delivery.neutral.inspect",
            "delivery.submission.describe",
        ] {
            let mut value = json!({"protocol_version":1,"op":op,"max_context_bytes":262144});
            if op != "work.inbox" {
                value["work_id"] = json!("work");
            }
            if op == "source.content" {
                value["source_path"] = json!("docs/contract.md");
            }
            if op == "review.inspect" {
                value["review_round_id"] = json!("round");
            }
            let mut q: WorkstreamQuery = serde_json::from_value(value).unwrap();
            assert!(q.validate().is_ok(), "valid boundary for {op}");
            q.max_context_bytes = Some(262145);
            assert!(q.validate().is_err(), "ordinary bound for {op}");
        }
        for bytes in [0, WorkstreamQuery::MAX_ARTIFACT_BYTES + 1] {
            let q: WorkstreamQuery = serde_json::from_value(json!({
                "protocol_version":1,"op":"artifact.content","work_id":"work",
                "artifact_id":"artifact","max_context_bytes":bytes}))
            .unwrap();
            assert!(q.validate().is_err());
        }
    }

    #[test]
    fn work_next_rejects_selectors_with_specific_guidance() {
        for (field, value) in [
            ("workstream_id", "01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            ("work_id", "private-work-sentinel"),
            ("session_id", "private-session-sentinel"),
        ] {
            let mut input = json!({"protocol_version":1,"op":"work.next"});
            input[field] = json!(value);
            let query: WorkstreamQuery = serde_json::from_value(input).unwrap();
            let error = query.validate().unwrap_err();
            assert!(error.is_work_next_selectors());
            assert!(!error.to_string().contains(value));
        }
    }

    #[test]
    fn work_next_guidance_preserves_pagination_and_other_validation() {
        for input in [
            json!({"protocol_version":1,"op":"work.next"}),
            json!({"protocol_version":1,"op":"work.next","limit":1,"cursor":"opaque"}),
        ] {
            let query: WorkstreamQuery = serde_json::from_value(input).unwrap();
            assert!(query.validate().is_ok());
        }
        for input in [
            json!({"protocol_version":1,"op":"work.next","limit":0}),
            json!({"protocol_version":1,"op":"work.next","search":"unexpected"}),
            json!({"protocol_version":1,"op":"capabilities","work_id":"a"}),
            json!({"protocol_version":1,"op":"unsupported","work_id":"a"}),
        ] {
            let query: WorkstreamQuery = serde_json::from_value(input).unwrap();
            assert!(!query.validate().unwrap_err().is_work_next_selectors());
        }
    }

    #[test]
    fn project_update_queries_require_exact_selectors_and_bounded_pagination() {
        for input in [
            json!({"protocol_version":1,"op":"updates.list"}),
            json!({"protocol_version":1,"op":"updates.list","limit":1,"cursor":"opaque"}),
            json!({"protocol_version":1,"op":"update.inspect","update_id":"update"}),
        ] {
            let query: WorkstreamQuery = serde_json::from_value(input.clone()).unwrap();
            assert!(query.validate().is_ok(), "{input}");
        }
        for input in [
            json!({"protocol_version":1,"op":"update.inspect"}),
            json!({"protocol_version":1,"op":"updates.list","update_id":"update"}),
            json!({"protocol_version":1,"op":"updates.list","work_id":"work"}),
            json!({"protocol_version":1,"op":"updates.list","session_id":"session"}),
            json!({"protocol_version":1,"op":"update.inspect","update_id":"update","workstream_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"}),
            json!({"protocol_version":1,"op":"updates.list","limit":0}),
            json!({"protocol_version":1,"op":"update.inspect","update_id":"bad\nid"}),
        ] {
            let query: WorkstreamQuery = serde_json::from_value(input.clone()).unwrap();
            assert!(query.validate().is_err(), "{input}");
        }
    }

    #[test]
    fn session_selection_support_matches_query_validation() {
        for op in WorkstreamQuery::OPERATIONS {
            if matches!(
                *op,
                "source.content" | "audit.history" | "audit.export" | "audit.count"
            ) {
                continue;
            }
            let mut input = json!({"protocol_version":1,"op":op,"session_id":"session"});
            match *op {
                "command.inspect"
                | "planning.outcome"
                | "delivery.neutral.outcome"
                | "delivery.integration.inspect" => input["request_id"] = json!("request"),
                "claim.inspect" => input["claim_id"] = json!("claim"),
                "execution.inspect" => input["execution_id"] = json!("execution"),
                "handoff.inspect" => input["handoff_id"] = json!("handoff"),
                "goal.inspect" => input["goal_id"] = json!("goal"),
                "update.inspect" => input["update_id"] = json!("update"),
                "evidence.inspect" => input["evidence_id"] = json!("evidence"),
                "review.inspect" => input["review_round_id"] = json!("round"),
                "artifact.content" => input["artifact_id"] = json!("artifact"),
                "artifact.segment" => {
                    input["artifact_id"] = json!("artifact");
                    input["expected_sha256"] = json!("a".repeat(64));
                }
                "work.search" => input["search"] = json!("example"),
                "document.history" => input["source_path"] = json!("docs/spec.md"),
                _ => {}
            }
            let query: WorkstreamQuery = serde_json::from_value(input).unwrap();
            if query.supports_session_selection() {
                assert!(query.validate().is_ok(), "{op} should allow session_id");
            } else {
                let error = query
                    .validate()
                    .expect_err(&format!("{op} should reject session_id"));
                if *op == "work.next" {
                    assert!(error.is_work_next_selectors(), "{op}");
                } else {
                    let detail = error.query_input_diagnostic().expect(op);
                    assert_eq!(detail["invalid_field"], "/session_id", "{op}");
                    assert_eq!(detail["constraint"], "unsupported_for_operation", "{op}");
                }
            }
        }
    }

    #[test]
    fn shared_read_dispatch_futures_stay_bounded_off_nested_command_stacks() {
        fn read_future_size<'a, F: Future>(
            _: impl FnOnce(
                &'a Transaction<'a>,
                &'a str,
                &'a str,
                &'a ReaderAuthority,
                Option<&'a ReaderAuthority>,
                &'a WorkstreamQuery,
            ) -> F,
        ) -> usize {
            std::mem::size_of::<F>()
        }
        fn authenticated_read_future_size<'a, F: Future>(
            _: impl FnOnce(&'a Transaction<'a>, &'a str, &'a str, &'a str, &'a WorkstreamQuery) -> F,
        ) -> usize {
            std::mem::size_of::<F>()
        }
        let read_bytes = read_future_size(|tx, tenant, project, auth, directory_auth, q| {
            read(tx, tenant, project, auth, directory_auth, q)
        });
        let authenticated_read_bytes =
            authenticated_read_future_size(|tx, tenant, project, bearer, q| {
                authenticated_read(tx, tenant, project, bearer, q)
            });
        // Before boxing op sub-dispatchers off `read`, `read` was 8,976 bytes
        // (with a ~445 KiB unoptimized stack frame) and nested handoff MCP
        // commands overflowed the 2 MiB test thread stack on Linux CI.
        assert!(
            read_bytes <= 2048,
            "workstream_read::read future grew to {read_bytes} bytes; keep op handlers boxed off nested command stacks"
        );
        assert!(
            authenticated_read_bytes <= 6144,
            "workstream_read::authenticated_read future grew to {authenticated_read_bytes} bytes"
        );
    }
}

impl WorkstreamReadStore {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            pool: std::sync::Arc::new(PgPool::new(url)),
        }
    }
    pub fn from_config(config: tokio_postgres::Config) -> Self {
        Self {
            pool: std::sync::Arc::new(PgPool::from_config(config)),
        }
    }

    /// Use the same pool and authority boundary for durable session commands.
    pub fn commands(&self) -> crate::WorkstreamCommandStore {
        crate::WorkstreamCommandStore::from_pool(self.pool.clone())
    }

    /// Project-admin member/role/credential management (TMCP-012).
    pub fn project_access(&self) -> crate::ProjectAccessStore {
        crate::ProjectAccessStore::from_pool(self.pool.clone())
    }

    pub fn connections(&self) -> crate::ConnectionStore {
        crate::ConnectionStore::from_pool(self.pool.clone())
    }

    pub fn directory(&self) -> crate::DirectoryStore {
        crate::DirectoryStore::from_pool(self.pool.clone())
    }

    pub fn webhook_outbox(&self) -> crate::WebhookOutboxStore {
        crate::WebhookOutboxStore::from_pool(self.pool.clone())
    }

    pub fn web_sessions(&self) -> crate::WebSessionPgStore {
        crate::WebSessionPgStore::from_pool(self.pool.clone())
    }

    pub fn project_registry(&self) -> crate::ProjectRegistryStore {
        crate::ProjectRegistryStore::from_pool(self.pool.clone())
    }

    pub fn sso_credentials(&self) -> crate::SsoCredentialStore {
        crate::SsoCredentialStore::from_pool(self.pool.clone())
    }

    /// Transport admission accepts one live readable scope. Each domain read
    /// and mutation retains its own transaction and authority checks.
    pub async fn authorize_project_entry(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
    ) -> PgResult<()> {
        self.authorize_project_entry_identity(tenant, project, bearer)
            .await
            .map(|_| ())
    }

    /// Authenticate and authorize project entry, returning the resolved
    /// PostgreSQL actor and client identity for session attribution.
    pub async fn authorize_project_entry_identity(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
    ) -> PgResult<ProjectEntryIdentity> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = authenticate(&tx, tenant, project, bearer).await?;
        crate::delegation_auth::authorize_project_entry(&tx, &auth, project).await?;
        let can_manage_project = matches!(auth.actor_kind.as_str(), "human" | "system")
            && matches!(auth.role.as_str(), "admin" | "project_admin")
            && auth
                .membership_actions()
                .contains(&awr_team::Action::AccessManageProject);
        tx.commit().await?;
        Ok(ProjectEntryIdentity {
            actor_id: auth.actor_id,
            client_id: auth.client_id,
            can_manage_project,
        })
    }

    /// Authoritative source / planning domain entry (TMCP-021/022/023).
    pub fn source(&self) -> crate::SourceStore {
        crate::SourceStore::from_pool(self.pool.clone())
    }

    pub async fn check_schema(&self) -> PgResult<()> {
        let client = self.pool.get().await?;
        crate::check_schema(&client).await
    }

    pub fn ops_audit(&self) -> crate::OpsAuditStore {
        crate::OpsAuditStore::from_pool(self.pool.clone())
    }

    /// Authenticated `work.list` / `work.search` with explicit server-side
    /// `include_history` filtering. When `include_history` is `false`, `archived`
    /// and `cancelled` items are excluded from both page items and `total`.
    pub async fn list_work_with_history(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: WorkstreamQuery,
        include_history: bool,
    ) -> PgResult<Value> {
        if !matches!(request.op.as_str(), "work.list" | "work.search") {
            return Err(PgError::Unsupported(
                "list_work_with_history supports work.list and work.search only".into(),
            ));
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await?;
        let mut auth = authenticate(&tx, tenant, project, bearer).await?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        crate::delegation_auth::resolve_agent_read_delegation(
            &tx, &mut auth, project, &request, now_ms,
        )
        .await?;
        let has_visible = auth.catalog.workstreams.iter().any(|s| {
            auth.access
                .authorize(&auth.catalog, s.id, WorkstreamAction::Read)
                .is_ok()
        });
        if !has_visible {
            return Err(PgError::Forbidden);
        }
        request.validate()?;
        authorize_query(&auth, None, request.work_id.as_deref(), &request.op)?;
        let selection = WorkstreamSelection {
            explicit: request.workstream_id,
            ..Default::default()
        };
        let resolved = resolve_workstream(
            &auth.catalog,
            &auth.access,
            &selection,
            WorkstreamAction::Read,
        )?;
        authorize_query(
            &auth,
            Some(resolved.workstream_id),
            resolved
                .work_item_id
                .as_deref()
                .or(request.work_id.as_deref()),
            &request.op,
        )?;
        let stream = resolved.workstream_id.to_string();
        let binding = hash(&json!({
            "auth": auth.binding,
            "snapshot": auth.snapshot,
            "epoch": auth.epoch,
            "stream": stream,
            "authority": resolved.authority_version,
            "grant": auth.grant_versions[&resolved.workstream_id],
            "op": request.op,
            "work": resolved.work_item_id,
            "session": request.session_id,
            "search": request.search,
            "include_history": include_history
        }))?;
        let c = cursor(&request, &binding)?;
        let limit = i64::from(request.limit.unwrap_or(20));
        let data = list::read_with_history(
            &tx,
            tenant,
            project,
            &auth,
            &stream,
            &request,
            &binding,
            &c,
            limit,
            include_history,
        )
        .await?;
        tx.commit().await?;
        Ok(json!({
            "protocol_version": 1,
            "workstream_id": stream,
            "authority_version": resolved.authority_version.to_string(),
            "scope_id": "main",
            "selection_basis": resolved.basis,
            "coordinator_epoch": auth.epoch,
            "project_status": auth.project_status,
            "source_snapshot_id": auth.snapshot,
            "project_revision": auth.revision.to_string(),
            "include_history": include_history,
            "data": data
        }))
    }

    /// Project-wide paginated lesson listing across all workstreams the caller is
    /// authorized to read (avoids N per-work RPCs).
    pub async fn list_project_lessons(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: ProjectLessonsRequest,
    ) -> PgResult<Value> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await?;
        let mut auth = authenticate(&tx, tenant, project, bearer).await?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let discovery_query: WorkstreamQuery = serde_json::from_value(json!({
            "protocol_version": 1,
            "op": "decisions.list",
            "workstream_id": request.workstream_id
        }))
        .map_err(|_| PgError::SourceDivergence)?;
        crate::delegation_auth::resolve_agent_read_delegation(
            &tx,
            &mut auth,
            project,
            &discovery_query,
            now_ms,
        )
        .await?;
        authorize_query(&auth, request.workstream_id, None, "lessons.list")?;
        let result =
            lessons::list_project_lessons_in_tx(&tx, tenant, project, &auth, &request).await?;
        tx.commit().await?;
        Ok(result)
    }

    /// PPD-032 separated usage and outcome statistics for one authorized lesson or
    /// across all authorized lessons in the project (`use_for_personnel_evaluation: false`,
    /// zero member rankings).
    pub async fn lesson_stats(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        lesson_id: Option<&str>,
    ) -> PgResult<LessonStats> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await?;
        let mut auth = authenticate(&tx, tenant, project, bearer).await?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let discovery_query: WorkstreamQuery = serde_json::from_value(json!({
            "protocol_version": 1,
            "op": "decisions.list"
        }))
        .map_err(|_| PgError::SourceDivergence)?;
        crate::delegation_auth::resolve_agent_read_delegation(
            &tx,
            &mut auth,
            project,
            &discovery_query,
            now_ms,
        )
        .await?;
        authorize_query(&auth, None, None, "lessons.list")?;
        let stats = lessons::lesson_stats_in_tx(&tx, tenant, project, &auth, lesson_id).await?;
        tx.commit().await?;
        Ok(stats)
    }

    /// Read pilot-gated cross-project redacted lesson exports in a target project.
    /// Fails closed with silence (empty list) when no valid active grant matches.
    pub async fn read_cross_project_lesson_exports(
        &self,
        tenant: &str,
        target_project: &str,
        grant_id: Option<&str>,
    ) -> PgResult<Vec<crate::CrossProjectLessonExportView>> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await?;
        crate::tx::bind_workstream_scope(&tx, tenant, target_project).await?;
        let exports = crate::workstream_command::lessons::read_cross_project_exports(
            &tx,
            tenant,
            target_project,
            grant_id,
        )
        .await?;
        tx.commit().await?;
        Ok(exports)
    }

    /// Record decision-linked deprecation metadata on a retired work item in the
    /// active snapshot.
    pub async fn record_work_deprecation(
        &self,
        tenant: &str,
        project: &str,
        work_id: &str,
        decision_id: &str,
        superseded_by: Option<&str>,
    ) -> PgResult<WorkDeprecationRecord> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;
        let record = list::record_work_deprecation(
            &tx,
            tenant,
            project,
            work_id,
            decision_id,
            superseded_by,
        )
        .await?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn query(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: WorkstreamQuery,
    ) -> PgResult<Value> {
        if matches!(
            request.op.as_str(),
            "audit.history" | "audit.export" | "audit.count"
        ) {
            request.validate()?;
            let filter = crate::OpsHistoryFilter {
                work_id: request.work_id.clone(),
                change_id: request.change_id.clone(),
                member_actor_id: request.member_actor_id.clone(),
                request_id: request.request_id.clone(),
                category: request.category.clone(),
                include_denies: request.include_denies.unwrap_or(false),
                limit: request.limit.map(|n| n as i64),
            };
            let store = self.ops_audit();
            return match request.op.as_str() {
                "audit.history" => store.history(tenant, project, bearer, &filter).await,
                "audit.export" => store.export(tenant, project, bearer, &filter).await,
                "audit.count" => store.count(tenant, project, bearer, &filter).await,
                _ => unreachable!(),
            };
        }
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        // Short write bursts can span several authentication reads. Back off
        // exponentially, for at most eight complete attempts / 635ms of delay.
        for attempt in 0..8 {
            let result = async {
                let tx = client
                    .build_transaction()
                    .isolation_level(IsolationLevel::RepeatableRead)
                    .start()
                    .await?;
                let result = authenticated_read(&tx, tenant, project, bearer, &request).await?;
                // Explicit large artifact reads reserve worst-case JSON escaping
                // plus the existing bounded metadata allowance (at most 7 MiB).
                // Defaults and all other operations keep the original envelope.
                let response_limit = if request.op == "artifact.content" {
                    request
                        .max_context_bytes
                        .filter(|budget| *budget > 65_536)
                        .map_or(1_048_576, |budget| 1_048_576 + 6 * budget)
                } else {
                    1_048_576
                };
                if serde_json::to_vec(&result)
                    .map_err(|_| PgError::SourceDivergence)?
                    .len()
                    > response_limit
                {
                    return Err(PgError::ResponseTooLarge);
                }
                // No mutation or reusable authority escapes an attempt. A
                // serialization retry starts a new snapshot and reauthenticates.
                tx.commit().await?;
                Ok(result)
            }
            .await;
            match result {
                Err(PgError::Db(ref error))
                    if attempt < 7
                        && error.code()
                            == Some(
                                &tokio_postgres::error::SqlState::T_R_SERIALIZATION_FAILURE,
                            ) =>
                {
                    tokio::time::sleep(std::time::Duration::from_millis(5 << attempt)).await;
                }
                other => return other,
            }
        }
        unreachable!("the final read attempt always returns")
    }
}

/// Native reads and checkpoint verification use the identical read authority.
/// A command's action grant is enforced separately and must not replace the
/// WorkRead grant or broaden the source set used to compute consumed context.
pub(crate) async fn authenticated_read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    bearer: &str,
    request: &WorkstreamQuery,
) -> PgResult<Value> {
    let mut auth = authenticate(tx, tenant, project, bearer).await?;
    if request.op == "planning.outcome" {
        request.validate()?;
        let request_id = request.request_id.as_deref().ok_or(PgError::Forbidden)?;
        let receipt = crate::source::planning_ops::read_planning_command_receipt(
            tx, tenant, project, &mut auth, request_id,
        )
        .await?;
        let data = receipt.unwrap_or_else(|| json!({
            "protocol":"awr-team-planning-command-v1",
            "request_id":request_id,
            "already_recorded":false,
            "result":null,
            "next_step":"absent receipt is unknown — wait/retry inspect before submitting a new request_id"
        }));
        return Ok(json!({
            "protocol_version":1, "scope_id":"main", "selection_basis":"project",
            "coordinator_epoch":auth.epoch, "project_status":auth.project_status,
            "source_snapshot_id":auth.snapshot, "project_revision":auth.revision.to_string(),
            "data":data
        }));
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    // Identity disclosure judges directory-read authority on the
    // unrestricted reader. `resolve_agent_read_delegation` below narrows `auth`
    // to the query's own delegation (one workstream for a stream-scoped grant);
    // the disclosure gate must not inherit that narrowing, nor escape it.
    let directory_auth = matches!(
        request.op.as_str(),
        "audit.requests"
            | "audit.development"
            | "document.history"
            | "usage.summary"
            | "review.inspect"
    )
    .then(|| auth.clone());
    crate::delegation_auth::resolve_agent_read_delegation(tx, &mut auth, project, request, now_ms)
        .await?;
    // Keep shared read state off nested handoff and checkpoint command stacks.
    Box::pin(read(
        tx,
        tenant,
        project,
        &auth,
        directory_auth.as_ref(),
        request,
    ))
    .await
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Cursor {
    binding: String,
    key: String,
    revision: String,
    index: i32,
}

fn hash(value: &Value) -> PgResult<String> {
    awr_team::request_hash(value).map_err(|_| PgError::SourceDivergence)
}

fn cursor(request: &WorkstreamQuery, binding: &str) -> PgResult<Cursor> {
    let c = match &request.cursor {
        Some(raw) => serde_json::from_str::<Cursor>(raw).map_err(|_| PgError::CursorExpired)?,
        None => Cursor {
            binding: binding.into(),
            revision: "0".into(),
            index: -1,
            ..Default::default()
        },
    };
    if c.binding != binding || c.revision.parse::<i64>().is_err() {
        return Err(PgError::CursorExpired);
    }
    Ok(c)
}

fn next_cursor(binding: &str, key: &str, revision: i64, index: i32) -> Value {
    Value::String(
        serde_json::to_string(&Cursor {
            binding: binding.into(),
            key: key.into(),
            revision: revision.to_string(),
            index,
        })
        .expect("cursor serialization"),
    )
}

fn rework_decider(auth: &ReaderAuthority, stream: Id, work: &str) -> bool {
    auth.project_status == "active"
        && crate::workstream_auth::authorize_command(
            auth,
            stream,
            work,
            "work.rework.resolve",
            crate::workstream_auth::CommandAuthPhase::Effect,
        )
        .is_ok()
}

pub(crate) async fn work_binding(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
) -> PgResult<(WorkstreamWorkBinding, i64)> {
    let row = tx
        .query_opt(
            "SELECT workstream_id,ownership_version FROM awr_team.workstream_snapshot_ownership
        WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND work_id=$4",
            &[&tenant, &project, &auth.snapshot, &work],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let id: Id = row
        .get::<_, String>(0)
        .parse()
        .map_err(|_| PgError::SourceDivergence)?;
    auth.access
        .authorize(&auth.catalog, id, WorkstreamAction::Read)
        .map_err(|_| PgError::Forbidden)?;
    Ok((
        WorkstreamWorkBinding {
            project_id: project.into(),
            work_item_id: work.into(),
            workstream_id: id,
        },
        row.get(1),
    ))
}

pub(crate) async fn session_binding(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    session: &str,
) -> PgResult<WorkstreamSessionBinding> {
    let row = tx
        .query_opt(
            "SELECT work_id,workstream_id,ownership_version FROM awr_team.sessions
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND scope_id='main'",
            &[&tenant, &project, &session],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let work: String = row.get(0);
    let (binding, generation) = work_binding(tx, tenant, project, auth, &work).await?;
    if row.get::<_, Option<String>>(1) != Some(binding.workstream_id.to_string())
        || row.get::<_, Option<i64>>(2) != Some(generation)
    {
        return Err(PgError::Forbidden);
    }
    Ok(WorkstreamSessionBinding {
        session_id: session.into(),
        work: binding,
    })
}

type BoxReadFuture<'a> = Pin<Box<dyn Future<Output = PgResult<Value>> + Send + 'a>>;

fn is_unscoped_read_op(q: &WorkstreamQuery) -> bool {
    (q.op == "command.inspect" && q.work_id.is_none() && q.session_id.is_none())
        || matches!(
            q.op.as_str(),
            "work.next"
                | "work.inbox"
                | "planning.candidates"
                | "sources.inspect"
                | "documents.list"
                | "document.history"
                | "lessons.list"
                | "decisions.list"
                | "updates.list"
                | "update.inspect"
                | "usage.summary"
                | "goals.list"
                | "goal.inspect"
                | "dependencies.list"
                | "review.queue"
                | "review.rounds.list"
                | "team.reviewers"
                | "approvals.list"
                | "handoff.list"
                | "audit.requests"
                | "audit.development"
                | "capabilities"
                | "workstreams.list"
                | "source.content"
        )
}

pub(crate) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    directory_auth: Option<&ReaderAuthority>,
    q: &WorkstreamQuery,
) -> PgResult<Value> {
    let has_visible = auth.catalog.workstreams.iter().any(|s| {
        auth.access
            .authorize(&auth.catalog, s.id, WorkstreamAction::Read)
            .is_ok()
    });
    if !has_visible {
        return Err(PgError::Forbidden);
    }
    q.validate()?;
    // TMCP-011: every query shares the work.read decision; invisible streams stay filtered above.
    authorize_query(auth, None, q.work_id.as_deref(), &q.op)?;
    // Keep unrelated read branches (including document.history and capabilities)
    // off the shared dispatch stack so nested handoff/checkpoint work.prepare
    // reads stay well within the default thread stack budget.
    if is_unscoped_read_op(q) {
        return read_unscoped_op(tx, tenant, project, auth, directory_auth, q).await;
    }
    let mut selection = WorkstreamSelection {
        explicit: q.workstream_id,
        ..Default::default()
    };
    if let Some(work) = &q.work_id {
        selection.work = Some(work_binding(tx, tenant, project, auth, work).await?.0);
    }
    if let Some(session) = &q.session_id {
        selection.session = Some(session_binding(tx, tenant, project, auth, session).await?);
    }
    let resolved = resolve_workstream(
        &auth.catalog,
        &auth.access,
        &selection,
        WorkstreamAction::Read,
    )?;
    authorize_query(
        auth,
        Some(resolved.workstream_id),
        resolved.work_item_id.as_deref().or(q.work_id.as_deref()),
        &q.op,
    )?;
    let stream = resolved.workstream_id.to_string();
    if matches!(q.op.as_str(), "work.prepare" | "work.snapshot") {
        return read_prepare_or_snapshot(tx, tenant, project, auth, resolved, stream, q).await;
    }
    let mut response = read_scoped_op(tx, tenant, project, auth, resolved, stream, q).await?;
    if q.op == "review.inspect"
        && let Some(reader) = directory_auth
    {
        Box::pin(reviews::add_decision_names(
            tx,
            tenant,
            project,
            reader,
            &mut response["data"],
            q.max_context_bytes.unwrap_or(65_536),
        ))
        .await?;
    }
    Ok(response)
}

#[inline(never)]
fn read_unscoped_op<'a>(
    tx: &'a Transaction<'a>,
    tenant: &'a str,
    project: &'a str,
    auth: &'a ReaderAuthority,
    directory_auth: Option<&'a ReaderAuthority>,
    q: &'a WorkstreamQuery,
) -> BoxReadFuture<'a> {
    Box::pin(async move {
        if q.op == "work.next" {
            return navigation::next(tx, tenant, project, auth, q).await;
        }
        if q.op == "work.inbox" {
            return inbox::read(tx, tenant, project, auth, q).await;
        }
        if q.op == "planning.candidates" {
            return planning::read(tx, tenant, project, auth, q).await;
        }
        if q.op == "sources.inspect" {
            return sources::read(tx, tenant, project, auth, q).await;
        }
        if q.op == "documents.list" {
            return documents::read(tx, tenant, project, auth, q).await;
        }
        if q.op == "document.history" {
            return Box::pin(documents::history(
                tx,
                tenant,
                project,
                auth,
                directory_auth,
                q,
            ))
            .await;
        }
        if q.op == "lessons.list" {
            return Box::pin(lessons::read(tx, tenant, project, auth, q)).await;
        }
        if q.op == "decisions.list" {
            return decisions::read(tx, tenant, project, auth, q).await;
        }
        if matches!(q.op.as_str(), "updates.list" | "update.inspect") {
            return updates::read(tx, tenant, project, auth, q).await;
        }
        if q.op == "usage.summary" {
            return Box::pin(usage::read(tx, tenant, project, auth, directory_auth, q)).await;
        }
        if matches!(q.op.as_str(), "goals.list" | "goal.inspect") {
            return Box::pin(goals::read(tx, tenant, project, auth, q)).await;
        }
        if q.op == "dependencies.list" {
            return dependencies::read(tx, tenant, project, auth, q).await;
        }
        if q.op == "review.rounds.list" {
            return Box::pin(reviews::list_project(tx, tenant, project, auth, q)).await;
        }
        if q.op == "approvals.list" {
            return Box::pin(approvals::read(tx, tenant, project, auth, q)).await;
        }
        if matches!(q.op.as_str(), "review.queue" | "team.reviewers") {
            return Box::pin(reviews::queue(tx, tenant, project, auth, q)).await;
        }
        if q.op == "handoff.list" {
            return handoffs::read(tx, tenant, project, auth, q).await;
        }
        if matches!(q.op.as_str(), "audit.requests" | "audit.development") {
            return activity::read(tx, tenant, project, auth, directory_auth, q).await;
        }
        if q.op == "command.inspect" {
            let request_id = q.request_id.as_deref().ok_or(PgError::Forbidden)?;
            let data = crate::workstream_command::inspect_project_command(
                tx, tenant, project, auth, request_id,
            )
            .await?;
            return Ok(json!({
                "protocol_version": 1,
                "scope_id": "main",
                "selection_basis": "project",
                "coordinator_epoch": auth.epoch,
                "project_status": auth.project_status,
                "source_snapshot_id": auth.snapshot,
                "project_revision": auth.revision.to_string(),
                "data": data
            }));
        }
        if q.op == "capabilities" {
            let identity = navigation::identity_with_person(tx, tenant, project, auth).await?;
            return Ok(capabilities_response(identity));
        }
        if q.op == "workstreams.list" {
            let visible: Vec<_> = auth
                .catalog
                .workstreams
                .iter()
                .filter(|s| {
                    auth.access
                        .authorize(&auth.catalog, s.id, WorkstreamAction::Read)
                        .is_ok()
                })
                .collect();
            let binding = hash(
                &json!({"auth":auth.binding,"snapshot":auth.snapshot,"op":q.op,
                "grants":visible.iter().map(|s|(s.id,s.authority_version,auth.grant_versions[&s.id])).collect::<Vec<_>>()}),
            )?;
            let c = cursor(q, &binding)?;
            let limit = usize::from(q.limit.unwrap_or(50));
            let mut sorted = visible.clone();
            sorted.sort_by_key(|s| s.id);
            let rows: Vec<_> = sorted
                .into_iter()
                .filter(|s| s.id.to_string() > c.key)
                .take(limit + 1)
                .collect();
            let more = rows.len() > limit;
            let items: Vec<_> = rows.into_iter().take(limit).collect();
            let next = if more {
                next_cursor(&binding, &items.last().expect("page").id.to_string(), 0, -1)
            } else {
                Value::Null
            };
            return Ok(json!({"items":items,"total":visible.len(),"next_cursor":next}));
        }
        if q.op == "source.content" {
            let path = q.source_path.as_deref().ok_or(PgError::Forbidden)?;
            let data = read_controlled_source_content(
                tx,
                tenant,
                project,
                auth,
                path,
                q.expected_sha256.as_deref(),
                q.max_context_bytes,
            )
            .await?;
            return Ok(json!({
                "protocol_version":1,
                "scope_id":"main",
                "selection_basis":"project",
                "coordinator_epoch":auth.epoch,
                "project_status":auth.project_status,
                "source_snapshot_id":auth.snapshot,
                "project_revision":auth.revision.to_string(),
                "data":data
            }));
        }
        Err(PgError::Unsupported("workstream query operation".into()))
    })
}

#[inline(never)]
fn capabilities_response(identity: Value) -> Value {
    let mut caps = json!({
        "protocol":"awr-team-workstream","protocol_version":1,"queries":QUERIES,
        "commands":crate::workstream_command::COMMANDS,
        "authentication":"bearer_per_request",
        "command_preconditions":"project_revision_v1","command_status_query":"command.inspect",
        "claim_semantics":"coordination_only","lease_ttl_seconds":{"min":1,"max":3600},
        "execution_intents":true,"execution_dispatch":false,"execution_start":true,"execution_reports":true,
        "execution_modes":["caller_managed","reference_write_v1"],"execution_report_authority":"caller_asserted",
        "reference_runner":{"transport":"operator_local_cli_or_library","effects":"bounded_file_writes",
            "requires":"system_actor_with_explicit_attestation_grant","fencing_class":"uncontrolled","max_plan_bytes":1048576},
        "execution_reconciliation":true,"trusted_execution_results":true,
        "previous_epoch_reconciliation":true,"unattributed_history_adoption":false,"operator_history_migration":"schema_owner_cli_sessions_inactive_claims_events_v1",
        "execution_trust_authority":"explicit_operator_grant_and_actor_kind",
        "dependency_exports":false,"execution_admission":true,
        "execution_admission_scope":"same_client_current_lease_lexical_project_resources",
        "artifact_content":true,
        "session_feedback":{
            "version":1,"start_optional_fields":["client_info"],
            "checkpoint_optional_fields":["client_info","progress","usage"],
            "read":"work.observe","visibility":"work_read_business_summary",
            "snapshot_read":"work.snapshot","snapshot_consistency":"repeatable_read",
            "declared_phases":crate::feedback::PROGRESS_PHASES,
            "provenance":"caller_declared","nonterminal":true,
            "usage_scope":"host_session","usage_aggregation":"none",
            "billing_collected":false,"stale_after_ms":crate::feedback::STALE_AFTER_MS
        },
        "source_content":true,
        "controlled_content_reads":true,
        "planning": crate::SourceStore::planning_capabilities(),
        "planning_writeback": crate::SourceStore::planning_writeback_capabilities(),
        "planning_mcp": {
            "tools": [
                "awr_team_planning_suggest",
                "awr_team_planning_draft",
                "awr_team_planning_preview",
                "awr_team_planning_approve",
                "awr_team_planning_reject",
                "awr_team_planning_publish",
                "awr_team_planning_outcome"
            ],
            "sql_tools": false,
            "arbitrary_file_edit": false,
            "direct_done": false,
            "idempotent_request_id": true,
            "outcome_query": "planning.outcome"
        },
        "ops_audit": {
            "protocol": "awr-ops-audit-v1",
            "queries": ["audit.history", "audit.export", "audit.count"],
            "project_wide_action": "audit.read_project",
            "deny_capacity_per_project": crate::DENY_CAPACITY_PER_PROJECT,
            "chat_text_collected": false,
            "tool_io_collected": false,
            "token_billing_collected": false,
            "non_repudiation": "not_claimed_against_db_owner"
        }
    });
    caps["session_feedback"]["structured_waits"] = json!({
        "field":"progress.waits",
        "party_kinds":crate::feedback::WAIT_PARTY_KINDS,
        "max_items":crate::feedback::MAX_STRUCTURED_WAITS,
        "max_name_chars":crate::feedback::MAX_WAIT_PARTY_NAME_CHARS,
        "max_text_chars":crate::feedback::MAX_WAIT_TEXT_CHARS,
        "reads":["work.snapshot","work.observe","work.graph"],
        "legacy_status":"not_provided",
        "external_party_requires_membership":false,
        "grants_authority":false
    });
    caps["semantic_layers"] = crate::semantic_layers::report();
    caps["work_inbox"] = json!({"version":1,"query":"work.inbox","basis":"current_persistent_facts",
            "deduplication":"semantic_item_key","handled_items":"disappear_on_refresh",
            "pagination":"last_evaluated_visible_work","max_basis_items":3,
            "default_max_bytes":65536,"advisory_only":true,"provider_webhook_required":false});
    caps["work_guidance"] = json!({"version":1,"queries":["work.prepare","work.snapshot","work.observe","work.inbox"],
            "basis":"shared_current_collaboration_facts","max_basis_items":3,"action_permissions":"one_current_covering_grant",
            "optional_advice_in_context_hash":false,"observe_default_max_bytes":65536,"provider_webhook_required":false});
    caps["neutral_delivery"] = json!({
        "protocol":"awr-delivery-sync-v1",
        "facts_query":"delivery.neutral.inspect",
        "submission_query":"delivery.submission.describe",
        "outcome_query":"delivery.neutral.outcome",
        "source_status_query":"delivery.source.status",
        "command_source_snapshot":"args.source_snapshot_id",
        "outcome_identity":"current_actor_client_and_actual_work",
        "management":"eligible_human_or_system_with_explicit_scope",
        "background_scheduling":false,"repository_effects":false,
        "domain_finalization":false,"read_consistency":"repeatable_read"
    });
    caps["neutral_delivery"]["review_submission"] = json!({
        "queries":["delivery.neutral.inspect","review.inspect"],
        "requires":"configured_delivery_or_selected_candidate",
        "opening_and_approval":"current_candidate_and_readable_bound_manifest",
        "evidence_command":"delivery.evidence.submit",
        "evidence_binding":"args.delivery_payload.delivery_candidate_digest",
        "artifact_read":"submission.artifacts[].query",
        "peer_paths_allowed":false,"inspectability_is_acceptance":false
    });
    caps["handoff"] = json!({
        "protocol":"awr-team-handoff-consumption-v1","clock":"database",
        "package_source":"current_recorded_checkpoint_and_scoped_facts",
        "inspection_command":"handoff.inspect","accept_selector":"inspection_request_id",
        "query_is_consumption_receipt":false,"caller_assurances_are_authority":false,
        "consumption_proof":"delivered_to_authenticated_client_not_model_cognition",
        "acceptance_rechecks":["actual_settlement","member_client_session","package_version",
            "current_context","artifact_and_dependency_versions","authority","fence"],
        "handoff_starts_execution":false,
    });
    caps["neutral_delivery"]["integration"] = json!({
        "commands":["delivery.integration.prepare","delivery.integration.reject_prepared"],
        "query":"delivery.integration.inspect","action":"delivery.finalize",
        "query_request_id":"IntegrationRequest.request_id; also returned as data.integration_id",
        "retry_outcome":"delivery.neutral.outcome with the original client command request_id",
        "worker_dispatch_exposed":false,"preparation_executes_repository":false,
        "decision_id":"review.decide receipt or review.inspect decisions",
        "connector_versions":"delivery.neutral.inspect connectors"
    });
    caps["approved_artifact_exports"] = json!({
        "commands":["delivery.export.publish","delivery.export.revoke"],"query":"delivery.exports",
        "content_query":"artifact.content","segment_query":"artifact.segment","content_selector":"export_id",
        "publication_action":"delivery.finalize","requires":"current_selected_receipt_and_exact_original_review",
        "read_scope":"exact_consumer_work","upstream_source_access":false,"adoption_available":true,
        "current_contract_only":false,"historical_fixed_delivery_available":true,
        "adoption_command":"delivery.adopt","adoption_action":"execution.request_and_report_own",
        "adoption_args":["session_id","expected_session_version","expected_responsibility_version","export_id","expected_export_version","expected_disclosure_sha256","expected_adoption_version"],
        "publish_args":["session_id","expected_session_version","consumer_work_id","expected_consumer_contract_hash","expected_consumer_ownership_version","receipt_id","expected_artifact_sha256"],
        "revoke_args":["session_id","expected_session_version","export_id","expected_export_version"]
    });
    // Fixed history requires the explicit source-pinned export codec.
    caps["planning"]["cross_workstream_policy"]["declaration_only"] = json!(false);
    caps["planning"]["cross_workstream_policy"]["adoption_available"] = json!(true);
    caps["planning"]["cross_workstream_policy"]["adoption_version_policies"] =
        json!(["current_contract", "fixed_delivery"]);
    caps["planning"]["cross_workstream_policy"]["historical_fixed_delivery_available"] =
        json!(true);
    caps["agent_review"] = json!({
        "command":"review.decide", "policy":crate::review::AGENT_REVIEW_POLICY,
        "requires":["agent_actor","agent_review_membership_grant","live_review_delegation","distinct_author_actor_and_client"],
        "approval_basis":"agent_review", "human_approval":false,
        "team_independent_acceptance":false, "completion_supported":true,
        "execution_basis":"caller_asserted_reconciled", "dependency_adoption":"explicit_v2_same_stream_per_predecessor",
        "dependency_acceptance_mode":"agent_reviewed_caller_asserted_reconciled",
        "unmapped_agent_dependencies":"blocked",
        "cross_workstream_adoption":"human_independent_only", "existing_same_stream_policies":"unchanged",
        "legacy_human_review_aliases":["review.accept","review.return"]
    });
    caps["simulated_member_review"] = json!({
        "policy":crate::review::simulated_member::POLICY,"command":"review.decide",
        "requires":["explicit_simulated_members","unique_active_agent_binding",
            "active_member_actor_and_membership","agent_review_membership_grant",
            "live_review_delegation","distinct_original_member_actor_and_client"],
        "origin_capture":["execution.prepare","evidence.submit","review.open"],
        "admission_rechecks_origin":true,"historical_origin_backfill":false,
        "approval_basis":crate::review::simulated_member::APPROVAL_BASIS,
        "human_approval":false,"team_independent_acceptance":false,
        "completion_supported":true,"repository_integration_supported":true,
        "finalization_action":"delivery.finalize","finalizer_requires":"current_explicit_delivery_authority",
        "integration_operation":"fast_forward","preparation_executes_repository":false,
        "completion_requires":["artifact_bytes","successful_execution","workspace_settlement","exact_immutable_review_basis","confirmed_integration_when_a_candidate_is_selected"],
        "details":"review.inspect","default_receipt":"member_summary_and_basis_digest",
        "shared_controller_allowed":true,
        "dependency_acceptance_mode":"simulated_member_independent",
        "dependency_adoption":"explicit_v5_same_stream_per_predecessor",
        "unmapped_dependencies":"blocked",
        "cross_workstream_adoption_supported":true,
        "v5_dependency_scope":"same_workstream",
        "cross_workstream_adoption_policy":"explicit_v6_version_policy"
    });
    caps["artifact_segments"] = json!({"query":"artifact.segment", "expected_sha256_required":true,
            "default_raw_bytes":2048,"max_raw_bytes":WorkstreamQuery::MAX_ARTIFACT_SEGMENT_BYTES,
            "max_mcp_result_bytes":WorkstreamQuery::MAX_ARTIFACT_SEGMENT_WIRE_BYTES,
            "encoding":"base64","complete_read":"Follow next_query until end_of_artifact; concatenate contiguous ranges from 0 and verify the full length and sha256."});
    caps["identity"] = identity;
    caps["lessons"] = json!({"version":1,"query":"lessons.list","work_id_required":true,
            "commands":["lesson.propose","lesson.confirm","lesson.revoke","lesson.mark_not_applicable","lesson.promote"],
            "original_words_provenance":"recorded_by_authors_agent","candidate_visibility":"author_person_only",
            "use_for_personnel_evaluation":false,"confirmation_inbox_type":"confirm_lesson"});
    caps["ordinary_decisions"] = json!({"version":1,"query":"decisions.list",
            "commands":["decision.request","decision.respond","decision.cancel"],
            "request_authority":"current_owned_live_claim","response_authority":"selected_current_member_and_owned_session",
            "context_field":"ordinary_decisions","one_open_question_per_work":true,
            "response_guidance":"Use decisions.list response_session on the question's work_id. No claim is needed.",
            "execution_permission_granted":false,"formal_acceptance_granted":false});
    caps["project_period_updates"] = json!({"version":1,"queries":["updates.list","update.inspect"],
            "record_tool":"awr_team_update_record","command":"update.record",
            "record_authority":"supervisor_duty_and_project_scoped_edit_planning_delegation",
            "read_authority":"current_project_or_workstream_read_delegation_no_task_promotion",
            "sentence_provenance":"caller_supplied","fact_snapshots":"immutable_task_counts_with_authorized_projection",
            "history":"immutable_versions_with_separate_current_pointer"});
    caps["usage_summary"] = json!({"version":1,"query":"usage.summary",
            "personal_ledger_collected":false,"billing_collected":false,"cost_status":"not_collected",
            "usage_scope":"host_session","usage_provenance":"caller_declared",
            "duration_basis":"recorded_session_events","missing_value":"not_collected",
            "personal_comparison_ranking":false,"member_ordering":"identifier_asc",
            "member_visibility":"self_or_audit_read_project",
            "is_historical_observation":true,"is_not_estimated_remaining_time":true});
    caps["business_role_presets"] = json!({
        "roles":awr_team::BusinessRole::all(), "explicit_combined_duties":true,
        "semantics":"membership_grants_intersect_declared_ceiling_then_one_live_delegation",
        "omitted_on_update":"preserve_existing_declaration", "role_names_grant_authority":false
    });
    // AWR-PPD-061: publish each duty's ceiling from the same
    // BusinessRole::action_ceiling the authorization path intersects, so
    // the listed definitions stay identical to the enforced policy; a
    // second copy would drift. Stable identifiers only — pages own the
    // human wording (docs/dev/reference/business-duty-actions.md).
    let ceilings: serde_json::Map<String, Value> = awr_team::BusinessRole::all()
        .into_iter()
        .map(|role| {
            let name = serde_json::to_value(role)
                .expect("business role serializes to its snake_case name");
            (
                name.as_str()
                    .expect("business role serializes to a string")
                    .to_owned(),
                json!(role.action_ceiling()),
            )
        })
        .collect();
    caps["business_role_presets"]["action_ceilings"] = Value::Object(ceilings);
    caps["project_entry"] = json!("work.next");
    caps["receipt_contract"] = json!({
        "version": 2,
        "command_status_query": "command.inspect",
        "retention_seconds": crate::workstream_command::RECEIPT_RETENTION_SECONDS,
        "historical_receipt_inspection": true,
        "same_member_cross_client_minimal_inspect": true,
        "workless_project_command_inspect": true
    });
    // WS-014: explicit scope=main / old-client / local-file boundaries.
    if let Some(obj) = caps.as_object_mut() {
        obj.extend(
            crate::workstream_auth::workstream_boundary_capabilities()
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
    }
    caps
}

#[inline(never)]
fn read_scoped_op<'a>(
    tx: &'a Transaction<'a>,
    tenant: &'a str,
    project: &'a str,
    auth: &'a ReaderAuthority,
    resolved: ResolvedWorkstream,
    stream: String,
    q: &'a WorkstreamQuery,
) -> BoxReadFuture<'a> {
    Box::pin(async move {
        if q.op == "task.assignees" {
            let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
            let (_, ownership) = work_binding(tx, tenant, project, auth, work).await?;
            let data = assignees::read(
                tx,
                tenant,
                project,
                auth,
                q,
                resolved.workstream_id,
                resolved.authority_version,
                ownership,
            )
            .await?;
            return Ok(json!({"protocol_version":1,"workstream_id":stream,
            "authority_version":resolved.authority_version.to_string(),"scope_id":"main",
            "selection_basis":resolved.basis,"coordinator_epoch":auth.epoch,
            "project_status":auth.project_status,"source_snapshot_id":auth.snapshot,
            "project_revision":auth.revision.to_string(),"data":data}));
        }
        if q.op == "artifact.segment" {
            let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
            let data = artifact_segments::read(
                tx,
                tenant,
                project,
                auth,
                q,
                work,
                resolved.authority_version,
            )
            .await?;
            return Ok(json!({"protocol_version":1,"workstream_id":stream,
            "authority_version":resolved.authority_version.to_string(),"scope_id":"main",
            "selection_basis":resolved.basis,"coordinator_epoch":auth.epoch,
            "project_status":auth.project_status,"source_snapshot_id":auth.snapshot,
            "project_revision":auth.revision.to_string(),"data":data}));
        }
        if q.op == "delivery.exports" {
            // Export discovery owns a consumer-bound cursor. Do not parse it as a
            // legacy work/event cursor before its own authority checks.
            let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
            let data =
                crate::cross_workstream_exports::list(tx, tenant, project, auth, work, q).await?;
            return Ok(
                json!({"protocol_version":1,"workstream_id":stream,"authority_version":resolved.authority_version.to_string(),"scope_id":"main","selection_basis":resolved.basis,
            "coordinator_epoch":auth.epoch,"project_status":auth.project_status,"source_snapshot_id":auth.snapshot,"project_revision":auth.revision.to_string(),"data":data}),
            );
        }
        let binding = hash(
            &json!({"auth":auth.binding,"snapshot":auth.snapshot,"epoch":auth.epoch,"stream":stream,
        "authority":resolved.authority_version,"grant":auth.grant_versions[&resolved.workstream_id],"op":q.op,
        "work":resolved.work_item_id,"session":q.session_id,"search":q.search}),
        )?;
        if q.op == "review.rounds" {
            let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
            let data = reviews::read(tx, tenant, project, auth, work, q, &binding).await?;
            let result = json!({"protocol_version":1,"workstream_id":stream,
            "authority_version":resolved.authority_version.to_string(),"scope_id":"main",
            "selection_basis":resolved.basis,"coordinator_epoch":auth.epoch,
            "project_status":auth.project_status,"source_snapshot_id":auth.snapshot,
            "project_revision":auth.revision.to_string(),"data":data});
            if serde_json::to_vec(&result)
                .map_err(|_| PgError::SourceDivergence)?
                .len()
                > q.max_context_bytes.unwrap_or(262144)
            {
                return Err(PgError::ResponseTooLarge);
            }
            return Ok(result);
        }
        let c = cursor(q, &binding)?;
        let limit = i64::from(q.limit.unwrap_or(50));
        let data = match q.op.as_str() {
            "delivery.routes" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let mut items = crate::DeliverySyncStore::route_templates_in_tx(
                    tx,
                    tenant,
                    project,
                    auth,
                    work,
                    &c.key,
                    limit + 1,
                )
                .await?;
                let more = items.len() > limit as usize;
                items.truncate(limit as usize);
                let next = if more {
                    next_cursor(
                        &binding,
                        items.last().expect("nonempty route page")["template_id"]
                            .as_str()
                            .ok_or(PgError::SourceDivergence)?,
                        0,
                        -1,
                    )
                } else {
                    Value::Null
                };
                let state = crate::DeliverySyncStore::task_route_state_in_tx(
                    tx,
                    tenant,
                    project,
                    work,
                    &stream,
                    &auth.epoch,
                )
                .await?;
                let guidance = state.guidance(!items.is_empty(), q.cursor.is_some());
                let value = json!({"items":items,"next_cursor":next,"registration_only":true,
                "execution_authorized":false,"grants_created":false,
                "task_route_state":state.label(),"guidance":guidance});
                if serde_json::to_vec(&value)
                    .map_err(|_| PgError::SourceDivergence)?
                    .len()
                    > q.max_context_bytes.unwrap_or(262144)
                {
                    return Err(PgError::ResponseTooLarge);
                }
                value
            }
            "delivery.neutral.inspect"
            | "delivery.submission.describe"
            | "delivery.neutral.outcome"
            | "delivery.source.status"
            | "delivery.integration.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let value = delivery::read(tx, tenant, project, auth, q, work).await?;
                if q.max_context_bytes.is_some_and(|budget| {
                    serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > budget)
                }) {
                    return Err(PgError::ResponseTooLarge);
                }
                value
            }
            "work.admission" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let (binding, ownership) = work_binding(tx, tenant, project, auth, work).await?;
                let crate::governance::AdmissionRead {
                    mut data,
                    escalation,
                } = crate::governance::read(tx, tenant, project, &auth.snapshot, work).await?;
                data["ownership_version"] = json!(ownership.to_string());
                data["can_resolve_rework"] = json!(false);
                if let Some(open) = escalation {
                    data["rework_escalation"] = json!(open);
                    let can_resolve = if rework_decider(auth, binding.workstream_id, work) {
                        let contract_hash = data["contract_hash"]
                            .as_str()
                            .ok_or(PgError::SourceDivergence)?;
                        let check = async {
                            crate::workstream_command::task_intake::require_enabled(
                                tx, tenant, project, auth, work,
                            )
                            .await?;
                            crate::workstream_command::checked_command_contract(
                                tx,
                                auth,
                                binding.workstream_id,
                                work,
                                contract_hash,
                                "work.rework.resolve",
                                &Value::Null,
                            )
                            .await
                        }
                        .await;
                        match check {
                            Ok(_) => true,
                            Err(PgError::PreconditionsChanged | PgError::ProjectNotAvailable) => {
                                false
                            }
                            Err(e) => return Err(e),
                        }
                    } else {
                        false
                    };
                    data["can_resolve_rework"] = json!(can_resolve);
                    data["next_step"] = if can_resolve {
                        json!(
                            "Review the returns and record your decision with work.rework.resolve. Only increasing the budget permits another round. Review and approval remain required."
                        )
                    } else {
                        json!(
                            "Keep work paused. An authorized human supervisor must review the returns and record a decision with their own access."
                        )
                    };
                }
                data
            }
            "work.observe" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let (_, ownership) = work_binding(tx, tenant, project, auth, work).await?;
                let mut observed = observation::read(
                    tx,
                    tenant,
                    project,
                    auth,
                    work,
                    &stream,
                    ownership,
                    q.session_id.as_deref(),
                )
                .await?;
                if let Some(five_facts) =
                    crate::delivery_releases::DeliveryReleaseStore::five_fact_projection_for_snapshot_in_tx(
                        tx,
                        tenant,
                        project,
                        &auth.snapshot,
                        work,
                    )
                    .await?
                {
                    observed["five_facts"] = json!(five_facts);
                }
                observed
            }
            "execution.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let (_, ownership) = work_binding(tx, tenant, project, auth, work).await?;
                crate::workstream_command::executions::inspect(
                    tx,
                    tenant,
                    project,
                    auth,
                    work,
                    &stream,
                    ownership,
                    q.execution_id.as_deref().ok_or(PgError::Forbidden)?,
                    q.session_id.as_deref(),
                )
                .await?
            }
            "claim.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let (_, ownership) = work_binding(tx, tenant, project, auth, work).await?;
                crate::workstream_command::claims::inspect(
                    tx,
                    tenant,
                    project,
                    auth,
                    work,
                    &stream,
                    ownership,
                    q.claim_id.as_deref().ok_or(PgError::Forbidden)?,
                    q.session_id.as_deref(),
                )
                .await?
            }
            "handoff.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let _ = work_binding(tx, tenant, project, auth, work).await?;
                let handoff_id = q.handoff_id.as_deref().ok_or(PgError::Forbidden)?;
                crate::workstream_command::handoffs::inspect_query(
                    tx, tenant, project, work, handoff_id,
                )
                .await?
            }
            "evidence.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let evidence_id = q.evidence_id.as_deref().ok_or(PgError::Forbidden)?;
                let value = crate::workstream_command::reviews::inspect_evidence(
                    tx,
                    tenant,
                    project,
                    auth,
                    work,
                    evidence_id,
                )
                .await?;
                value
            }
            "review.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let _ = work_binding(tx, tenant, project, auth, work).await?;
                let round_id = q.review_round_id.as_deref().ok_or(PgError::Forbidden)?;
                let value = crate::workstream_command::reviews::inspect_review(
                    tx, tenant, project, auth, work, round_id,
                )
                .await?;
                if value["review"]["work_id"] != work {
                    return Err(PgError::Forbidden);
                }
                if serde_json::to_vec(&value)
                    .map_err(|_| PgError::SourceDivergence)?
                    .len()
                    > q.max_context_bytes.unwrap_or(65_536)
                {
                    return Err(PgError::ResponseTooLarge);
                }
                value
            }
            "completion.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let _ = work_binding(tx, tenant, project, auth, work).await?;
                let mut value = crate::workstream_command::reviews::inspect_completion(
                    tx, tenant, project, work,
                )
                .await?;
                if let Some(five_facts) =
                    crate::delivery_releases::DeliveryReleaseStore::five_fact_projection_for_snapshot_in_tx(
                        tx,
                        tenant,
                        project,
                        &auth.snapshot,
                        work,
                    )
                    .await?
                {
                    if matches!(
                        five_facts.verified.status,
                        crate::delivery_releases::VerifiedFactStatus::Missing
                            | crate::delivery_releases::VerifiedFactStatus::Failed
                    ) && !five_facts.verified.missing_required_checks.is_empty()
                    {
                        value["verification_guidance"] = json!({
                            "basis": "A completion or approval does not verify individual checks. A summary_only run label is not a check name.",
                            "next_action": "Compare missing_required_checks and failed_checks with current requirements. Recheck failures. For workspace reports, an authorized executor can append evidence for the same execution, input and artifact with a new request using payload.check or payload.verified_checks for actual passes. Use the configured delivery route for repository work. Recheck completion.inspect. Changed work needs fresh review."
                        });
                    }
                    value["five_facts"] = json!(five_facts);
                }
                value
            }
            "delivery.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let _ = work_binding(tx, tenant, project, auth, work).await?;
                crate::delegation_auth::authorize_navigation_action(
                    auth,
                    awr_team::Action::WorkRead,
                    stream.parse().map_err(|_| PgError::SourceDivergence)?,
                    work,
                )?;
                let mut value =
                    crate::workstream_command::reviews::inspect_delivery(tx, tenant, project, work)
                        .await?;
                let row = tx.query_one("SELECT contract_json::text,contract_hash FROM awr_team.work_contracts
                WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
                &[&tenant,&project,&auth.snapshot,&work]).await?;
                let contract_text: String = row.get(0);
                let contract: WorkContract =
                    serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
                if contract.work_id.as_str() != work
                    || contract.hash().map_err(|_| PgError::SourceDivergence)?
                        != row.get::<_, String>(1)
                {
                    return Err(PgError::SourceDivergence);
                }
                value["delivery"]["dependencies"] = json!(
                    dependencies::for_work(tx, tenant, project, auth, work, &stream, &contract)
                        .await?
                );
                if let Some(five_facts) =
                    crate::delivery_releases::DeliveryReleaseStore::five_fact_projection_for_snapshot_in_tx(
                        tx,
                        tenant,
                        project,
                        &auth.snapshot,
                        work,
                    )
                    .await?
                {
                    value["delivery"]["five_facts"] = json!(five_facts);
                }
                value
            }
            "command.inspect" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let (_, ownership) = work_binding(tx, tenant, project, auth, work).await?;
                crate::workstream_command::inspect(
                    tx,
                    tenant,
                    project,
                    auth,
                    q.request_id.as_deref().ok_or(PgError::Forbidden)?,
                    work,
                    &stream,
                    ownership,
                )
                .await?
            }
            "work.graph" => {
                graph::read(tx, tenant, project, auth, &stream, q, &binding, &c, limit).await?
            }
            "work.list" | "work.search" => {
                list::read(tx, tenant, project, auth, &stream, q, &binding, &c, limit).await?
            }
            "events.list" => {
                let after: i64 = c.revision.parse().map_err(|_| PgError::CursorExpired)?;
                let work = resolved.work_item_id.as_deref();
                let rows=tx.query("SELECT e.id,e.project_revision,e.event_index,e.event_type,e.work_id FROM awr_team.events e
                WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.workstream_id=$3
                AND ($4::text IS NULL OR e.work_id=$4) AND (e.project_revision,e.event_index)>($5,$6)
                AND (e.work_id IS NULL OR EXISTS(SELECT 1 FROM awr_team.workstream_snapshot_ownership o
                    WHERE o.tenant_id=e.tenant_id AND o.project_id=e.project_id AND o.snapshot_id=$8
                    AND o.work_id=e.work_id AND o.workstream_id=e.workstream_id))
                ORDER BY e.project_revision,e.event_index LIMIT $7", &[&tenant,&project,&stream,&work,&after,&c.index,&(limit+1),&auth.snapshot]).await?;
                let more = rows.len() > limit as usize;
                let items:Vec<_>=rows.iter().take(limit as usize).map(|r|json!({"id":r.get::<_,String>(0),"project_revision":r.get::<_,i64>(1).to_string(),
                "event_index":r.get::<_,i32>(2),"event_type":r.get::<_,String>(3),"work_id":r.get::<_,Option<String>>(4)})).collect();
                let next = if more {
                    let r = &rows[limit as usize - 1];
                    next_cursor(&binding, "", r.get(1), r.get(2))
                } else {
                    Value::Null
                };
                json!({"items":items,"next_cursor":next,"payloads_included":false})
            }
            "session.inspect" | "work.recovery" => {
                let work = resolved.work_item_id.as_ref().ok_or(PgError::Forbidden)?;
                let session = q.session_id.as_deref();
                // The reopen belongs to the work, even when a session has no checkpoint.
                let boundary = crate::workstream_command::reopen::LAST_REOPEN_SQL;
                let contract = tx.query_one(&format!("SELECT contract_hash,({boundary}) FROM awr_team.work_contracts
                WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND scope_id='main' AND snapshot_id=$4"),
                &[&tenant,&project,&work,&auth.snapshot]).await?;
                let current_contract: String = contract.get(0);
                let latest_reopen_revision: Option<i64> = contract.get(1);
                let rows=tx.query("SELECT s.id,s.state,s.session_version,c.id,c.context_hash,c.contract_hash,c.next_action,c.open_loops_json,
                  COALESCE(c.observed_revision<$7::bigint,false)
                FROM awr_team.sessions s JOIN awr_team.workstream_snapshot_ownership o
                  ON o.tenant_id=s.tenant_id AND o.project_id=s.project_id AND o.work_id=s.work_id AND o.snapshot_id=$5
                  AND o.workstream_id=s.workstream_id AND o.ownership_version=s.ownership_version AND o.scope_id=s.scope_id
                LEFT JOIN awr_team.checkpoints c ON c.tenant_id=s.tenant_id AND c.project_id=s.project_id
                  AND c.session_id=s.id AND c.id=s.latest_checkpoint_id
                WHERE s.tenant_id=$1 AND s.project_id=$2 AND s.workstream_id=$4 AND s.work_id=$3
                  AND ($6::text IS NULL OR s.id=$6) ORDER BY c.created_at DESC NULLS LAST,s.id DESC LIMIT 2",
                &[&tenant,&project,&work,&stream,&auth.snapshot,&session,&latest_reopen_revision]).await?;
                let items:Vec<_>=rows.iter().map(|r|json!({"session_id":r.get::<_,String>(0),"state":r.get::<_,String>(1),"session_version":r.get::<_,i64>(2).to_string(),
                "checkpoint_predates_reopen":r.get::<_,bool>(8),
                "checkpoint_id":r.get::<_,Option<String>>(3),"context_hash":r.get::<_,Option<String>>(4),"contract_hash":r.get::<_,Option<String>>(5),
                "contract_matches_current":r.get::<_,Option<String>>(5).map(|hash| hash==current_contract),
                "next_action":r.get::<_,Option<String>>(6),"open_loops":r.get::<_,Option<Value>>(7)})).collect();
                let (_, ownership) = work_binding(tx, tenant, project, auth, work).await?;
                let current =
                    observation::read(tx, tenant, project, auth, work, &stream, ownership, session)
                        .await?;
                // Checkpoints remain historical. Share the same current, scoped
                // advice as work.observe without returning duplicate report bodies.
                let mut result = json!({"items":items,"current_contract_hash":current_contract,"automatic_resume":false,
                "latest_reopen_revision":latest_reopen_revision.map(|rev| rev.to_string()),
                "checkpoint_actions_are_historical":true,"guidance":current["guidance"]});
                if q.op == "work.recovery" {
                    result["reconciliation_coverage"] =
                        if current["reconciliation_coverage"].is_object() {
                            current["reconciliation_coverage"].clone()
                        } else {
                            let stream_id = stream.parse().map_err(|_| PgError::Forbidden)?;
                            crate::workstream_auth::reconciliation_coverage(
                                tx, tenant, project, auth, stream_id,
                            )
                            .await?
                        };
                }
                result
            }
            "source.content" => {
                let path = q.source_path.as_deref().ok_or(PgError::Forbidden)?;
                read_controlled_source_content(
                    tx,
                    tenant,
                    project,
                    auth,
                    path,
                    q.expected_sha256.as_deref(),
                    q.max_context_bytes,
                )
                .await?
            }
            "artifact.content" => {
                let work = resolved.work_item_id.as_deref().ok_or(PgError::Forbidden)?;
                let _ = work_binding(tx, tenant, project, auth, work).await?;
                if q.export_id.is_some() {
                    crate::cross_workstream_exports::content(tx, tenant, project, auth, work, q)
                        .await?
                } else {
                    let artifact_id = q.artifact_id.as_deref().ok_or(PgError::Forbidden)?;
                    read_controlled_artifact_content(
                        tx,
                        tenant,
                        project,
                        work,
                        artifact_id,
                        q.expected_sha256.as_deref(),
                        q.max_context_bytes,
                    )
                    .await?
                }
            }
            _ => return Err(PgError::Unsupported("workstream query operation".into())),
        };
        let result = json!({"protocol_version":1,"workstream_id":stream,"authority_version":resolved.authority_version.to_string(),"scope_id":"main","selection_basis":resolved.basis,
        "coordinator_epoch":auth.epoch,"project_status":auth.project_status,"source_snapshot_id":auth.snapshot,"project_revision":auth.revision.to_string(),"data":data});
        if q.op == "work.observe"
            && serde_json::to_vec(&result)
                .map_err(|_| PgError::SourceDivergence)?
                .len()
                > q.max_context_bytes.unwrap_or(65_536)
        {
            return Err(PgError::ResponseTooLarge);
        }
        Ok(result)
    })
}

#[inline(never)]
fn read_prepare_or_snapshot<'a>(
    tx: &'a Transaction<'a>,
    tenant: &'a str,
    project: &'a str,
    auth: &'a ReaderAuthority,
    resolved: ResolvedWorkstream,
    stream: String,
    q: &'a WorkstreamQuery,
) -> BoxReadFuture<'a> {
    Box::pin(async move {
        let work = resolved
            .work_item_id
            .as_ref()
            .ok_or_else(|| PgError::Protocol("work required".into()))?;
        let row = tx.query_one("SELECT contract_json::text,contract_hash,definition_state,title FROM awr_team.work_contracts
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant,&project,&auth.snapshot,&work]).await?;
        let contract_text: String = row.get(0);
        let mut contract: WorkContract =
            serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
        let contract_hash: String = row.get(1);
        if contract.work_id.as_str() != work
            || contract.hash().map_err(|_| PgError::SourceDivergence)? != contract_hash
        {
            return Err(PgError::SourceDivergence);
        }
        let adoptions = crate::cross_workstream_adoption::view(
            tx,
            tenant,
            project,
            &auth.snapshot,
            work,
            &contract,
        )
        .await?;
        let allowed = tx.query("SELECT work_id FROM awr_team.workstream_snapshot_ownership
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND workstream_id=$4 AND work_id=ANY($5)",
            &[&tenant,&project,&auth.snapshot,&stream,&contract.required_dependencies]).await?;
        let mut ids: std::collections::BTreeSet<String> =
            allowed.iter().map(|r| r.get(0)).collect();
        // Explicit upstream references belong to the consumer's own contract.
        // Showing an edge or adoption selector grants no upstream source access.
        ids.extend(
            adoptions
                .iter()
                .filter_map(|a| a["provider_work_id"].as_str().map(str::to_owned)),
        );
        let missing = adoptions.iter().any(|a| a["valid"] != true)
            || contract
                .required_dependencies
                .iter()
                .any(|d| !ids.contains(d));
        contract.required_dependencies.retain(|d| ids.contains(d));
        contract
            .dependency_acceptance
            .retain(|d, _| ids.contains(d));
        let mut reasons = Vec::new();
        let definition_state: String = row.get(2);
        if definition_state != "enabled" {
            reasons.push("work_definition_inactive");
        }
        if missing {
            reasons.push("dependency_export_unavailable");
        }
        if contract.goals.is_empty() {
            reasons.push("missing_goals");
        }
        if contract.hard_rules.is_empty() {
            reasons.push("missing_hard_rules");
        }
        let runtime = tx.query_opt("SELECT state,work_version,last_fence,recovery_blocked,selected_completion_id
            FROM awr_team.work_runtime WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
            &[&tenant,&project,&work]).await?.map(|r| json!({"state":r.get::<_,String>(0),
                "work_version":r.get::<_,i64>(1).to_string(),"last_fence":r.get::<_,i64>(2).to_string(),
                "recovery_blocked":r.get::<_,bool>(3),"selected_completion_id":r.get::<_,Option<String>>(4)}));
        let (_, ownership) = work_binding(tx, tenant, project, auth, work).await?;
        let work_title: String = row.get(3);
        let active_files = active_files_by_path(tx, tenant, project).await?;
        let (required_specs, readable_refs, spec_reasons) =
            prepare_specs(auth, resolved.workstream_id, &active_files)?;
        reasons.extend(spec_reasons);
        let mut data = json!({
            "work_id":work,
            "contract_hash":contract_hash,
            "definition_state":definition_state,
            "title":work_title,
            "visible_contract":contract,
            "published_contract":contract,
            "required_specs":required_specs,
            "authorized_readable_refs":readable_refs,
            "runtime":runtime,
            "responsibility":crate::workstream_command::task_intake::read_state(tx,tenant,project,auth,work,&stream,q.session_id.as_deref()).await?,
            "ownership_version":ownership.to_string(),
            "dependency_export_unavailable":missing,
            "adopted_dependencies":adoptions,
            "context_complete":reasons.is_empty(),
            "completeness_reasons":reasons,
            "execution_admission":"not_evaluated",
            "next_step": if reasons.is_empty() {
                Value::Null
            } else {
                json!("re-prepare after restoring missing authorized specs/deps, or raise max_context_bytes / use source.content")
            }
        });
        data["ordinary_decisions"] = decisions::context(tx, tenant, project, auth, work).await?;
        // Source snapshots and project audit revisions may advance because
        // of unrelated work. Bind actual selected facts, not those cursors.
        let context_hash = hash(&json!({"domain":"awr-team-workstream-context-v1",
            "reader":auth.binding,"epoch":auth.epoch,"project_status":auth.project_status,
            "workstream":auth.catalog.get(resolved.workstream_id)?,
            "grant_version":auth.grant_versions[&resolved.workstream_id],"data":data}))?;
        data["context_hash"] = json!(context_hash);
        data["context_hash_protocol"] = json!("awr-team-workstream-context-v1");
        // Advice is not consumed context or execution admission. Preserve the
        // original context hash and fit optional advice inside the read budget.
        let (mut observed, prepare_inputs) = if q.op == "work.prepare" {
            observation::read_for_prepare(
                tx,
                tenant,
                project,
                auth,
                work,
                &stream,
                ownership,
                q.session_id.as_deref(),
            )
            .await?
        } else {
            (
                observation::read(
                    tx,
                    tenant,
                    project,
                    auth,
                    work,
                    &stream,
                    ownership,
                    q.session_id.as_deref(),
                )
                .await?,
                None,
            )
        };
        let mut hint = observed["guidance"].clone();
        if !reasons.is_empty() {
            hint = guidance::select(&observed, false, false);
        }
        hint = crate::workstream_command::task_intake::guidance(&observed, hint);
        hint = guidance::authorized(auth, resolved.workstream_id, work, hint);
        let fallback_hint = hint.clone();
        if q.op == "work.prepare" {
            if let Some(inputs) = prepare_inputs {
                hint = guidance::with_command_base(hint, inputs, &context_hash);
            }
        }
        let budget = q.max_context_bytes.unwrap_or(65536);
        let mut selected_hint = None;
        for candidate in [hint, fallback_hint.clone()] {
            let mut with_hint = data.clone();
            with_hint["guidance"] = candidate.clone();
            if serde_json::to_vec(&with_hint)
                .map_err(|_| PgError::SourceDivergence)?
                .len()
                <= budget
            {
                data = with_hint;
                selected_hint = Some(candidate);
                break;
            }
        }
        let hint = selected_hint.unwrap_or(fallback_hint);

        if q.op == "work.prepare" {
            let active_digests = digests_from_active_files(&active_files);
            let matched_lessons = Box::pin(lessons::match_for_prepare(
                tx,
                tenant,
                project,
                auth,
                work,
                &work_title,
                &contract,
                &context_hash,
                &active_digests,
            ))
            .await?;
            lessons::inject_within_budget(&mut data, matched_lessons, budget)?;
            // Optional selectors follow all existing context, guidance and lessons.
            // They must never change the consumed hash or displace other fields.
            if let Some(refs) =
                crate::review_findings::FindingReferences::new(&contract, &contract_hash)
            {
                data["finding_references"] = json!(refs);
                if serde_json::to_vec(&data)
                    .map_err(|_| PgError::SourceDivergence)?
                    .len()
                    > budget
                {
                    data.as_object_mut().unwrap().remove("finding_references");
                }
            }
        }

        if q.op == "work.snapshot" {
            // Context and observations come from this same authenticated
            // RepeatableRead transaction. Metadata and feedback never enter
            // the consumed-context hash or grant execution authority.
            // Full context completeness takes priority over a standalone
            // observation's advice. Both sections must give the same action.
            observed["guidance"] = hint;
            if let Some(five_facts) =
                crate::delivery_releases::DeliveryReleaseStore::five_fact_projection_for_snapshot_in_tx(
                    tx,
                    tenant,
                    project,
                    &auth.snapshot,
                    work,
                )
                .await?
            {
                observed["five_facts"] = json!(five_facts);
            }
            data["snapshot"] = json!({
                "version":1,
                "consistency":"repeatable_read",
                "project_revision":auth.revision.to_string(),
                "source_snapshot_id":auth.snapshot,
                "coordinator_epoch":auth.epoch,
                "queried_at_unix_ms":observed["observed_at_unix_ms"]
            });
            data["observation"] = observed;
            data["acceptance_evidence"] =
                acceptance_evidence::evaluate(&contract, &data["observation"]);
            if serde_json::to_vec(&data)
                .map_err(|_| PgError::SourceDivergence)?
                .len()
                > q.max_context_bytes.unwrap_or(65536)
            {
                // Keep the complete observation (and its guidance). Only
                // omit the optional duplicate hint outside that section.
                data.as_object_mut().unwrap().remove("guidance");
            }
        }

        if serde_json::to_vec(&data)
            .map_err(|_| PgError::SourceDivergence)?
            .len()
            > q.max_context_bytes.unwrap_or(65536)
        {
            return Err(PgError::ContextIncomplete);
        }
        Ok(json!({
            "protocol_version":1,"workstream_id":stream,
            "authority_version":resolved.authority_version.to_string(),"scope_id":"main",
            "selection_basis":resolved.basis,"coordinator_epoch":auth.epoch,
            "project_status":auth.project_status,"source_snapshot_id":auth.snapshot,
            "project_revision":auth.revision.to_string(),"data":data
        }))
    })
}

fn safe_relative_source_path(path: &str) -> PgResult<()> {
    if path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.contains("..")
        || path.contains('\\')
        || path.contains(':')
        || path.contains("://")
        || path.chars().any(char::is_control)
    {
        return Err(PgError::UnsafeSourcePath(path.into()));
    }
    Ok(())
}

async fn active_source_ref(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
) -> PgResult<Option<Value>> {
    let row = tx
        .query_opt(
            "SELECT s.source_ref_json
             FROM awr_team.projects p
             JOIN awr_team.source_snapshots s
               ON s.tenant_id=p.tenant_id AND s.project_id=p.id AND s.id=p.active_snapshot_id
             WHERE p.tenant_id=$1 AND p.id=$2",
            &[&tenant, &project],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

async fn active_source_files(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
) -> PgResult<Vec<Value>> {
    let Some(source_ref) = active_source_ref(tx, tenant, project).await? else {
        return Ok(Vec::new());
    };
    Ok(source_ref
        .get("files")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default())
}

pub(crate) async fn controlled_prepare_context(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    stream_id: awr_core::Id,
) -> PgResult<(Vec<Value>, Vec<Value>, Vec<&'static str>)> {
    let files = active_files_by_path(tx, tenant, project).await?;
    prepare_specs(auth, stream_id, &files)
}

pub(crate) fn visible_work_scope_for(
    auth: &ReaderAuthority,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    navigation::visible_work_scope(auth)
}

fn digests_from_active_files(
    by_path: &std::collections::BTreeMap<String, Value>,
) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for (path, file) in by_path {
        let computed = file
            .get("text")
            .and_then(Value::as_str)
            .map(|text| crate::source::sha256_hex(text.as_bytes()));
        let recorded = file.get("sha256").and_then(Value::as_str);
        match (computed, recorded) {
            (Some(c), Some(r)) if !r.is_empty() && c != r => {
                // Keep mismatched digest distinguishable from any legitimate expected hash.
                out.insert(path.clone(), c);
            }
            (Some(c), _) => {
                out.insert(path.clone(), c);
            }
            (None, Some(r)) if !r.is_empty() => {
                out.insert(path.clone(), r.to_owned());
            }
            _ => {}
        }
    }
    out
}

pub(crate) async fn active_source_digests(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
) -> PgResult<std::collections::BTreeMap<String, String>> {
    let files = active_files_by_path(tx, tenant, project).await?;
    Ok(digests_from_active_files(&files))
}

async fn active_files_by_path(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
) -> PgResult<std::collections::BTreeMap<String, Value>> {
    let mut by_path = std::collections::BTreeMap::new();
    for file in active_source_files(tx, tenant, project).await? {
        if let Some(path) = file.get("path").and_then(Value::as_str) {
            by_path.insert(path.to_owned(), file);
        }
    }
    Ok(by_path)
}

fn prepare_specs(
    auth: &ReaderAuthority,
    stream_id: awr_core::Id,
    by_path: &std::collections::BTreeMap<String, Value>,
) -> PgResult<(Vec<Value>, Vec<Value>, Vec<&'static str>)> {
    let mut required_specs = Vec::new();
    let mut readable_refs = Vec::new();
    let mut reasons: Vec<&'static str> = Vec::new();
    // Code scope includes directories and files that a contributor has yet to
    // create. Required input documents belong to the selected workstream.
    let stream = auth.catalog.get(stream_id)?;
    for path in &stream.acceptance_contracts {
        if safe_relative_source_path(path).is_err() {
            reasons.push("spec_path_rejected");
            continue;
        }
        // Missing bytes do not weaken the activated shared-document boundary.
        if authorize_source_file_streams(auth, path).is_err() {
            reasons.push("required_spec_forbidden");
            continue;
        }
        match by_path.get(path) {
            Some(file) => {
                let sha = file.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
                let bytes = file.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                let text = file.get("text").and_then(|v| v.as_str()).unwrap_or("");
                // Re-hash text to prevent digest bypass via mutated JSON.
                let digest = crate::source::sha256_hex(text.as_bytes());
                if !sha.is_empty() && digest != sha {
                    reasons.push("spec_digest_mismatch");
                    continue;
                }
                required_specs.push(json!({
                    "path": path,
                    "sha256": digest,
                    "byte_length": bytes,
                    "content_included": bytes <= 16384,
                    "text": if bytes <= 16384 { Value::String(text.to_string()) } else { Value::Null },
                    "next_step": if bytes > 16384 {
                        json!("fetch via source.content with max_context_bytes")
                    } else {
                        Value::Null
                    }
                }));
                readable_refs.push(json!({
                    "kind":"source",
                    "path":path,
                    "sha256":digest,
                    "byte_length":bytes
                }));
            }
            None => {
                reasons.push("required_spec_missing");
                readable_refs.push(json!({
                    "kind":"source",
                    "path":path,
                    "available":false,
                    "next_step":"restore the published source path under the active snapshot; historical versions and external URLs are not accepted"
                }));
            }
        }
    }
    Ok((required_specs, readable_refs, reasons))
}

async fn read_controlled_source_content(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    path: &str,
    expected_sha256: Option<&str>,
    max_bytes: Option<usize>,
) -> PgResult<Value> {
    safe_relative_source_path(path)?;
    // Bind access before examining bytes or reporting their availability.
    authorize_source_file_streams(auth, path)?;
    let files = active_source_files(tx, tenant, project).await?;
    let file = files
        .into_iter()
        .find(|f| f.get("path").and_then(|v| v.as_str()) == Some(path))
        .ok_or_else(|| PgError::query_field("source_path", "source_unavailable"))?;
    let text = file
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| PgError::Protocol("source file text unavailable".into()))?;
    let digest = crate::source::sha256_hex(text.as_bytes());
    let recorded = file.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
    if !recorded.is_empty() && recorded != digest {
        return Err(PgError::SnapshotDrift(path.into()));
    }
    if let Some(expected) = expected_sha256 {
        if expected != digest {
            return Err(PgError::SnapshotDrift(path.into()));
        }
    }
    let max = max_bytes.unwrap_or(65536);
    if text.len() > max {
        return Err(PgError::ContextIncomplete);
    }
    let _ = (tenant, project);
    Ok(json!({
        "kind":"source",
        "path":path,
        "sha256":digest,
        "byte_length":text.len(),
        "text":text,
        "snapshot":"active",
        "history_bypass":false,
        "url_bypass":false,
        "next_step":null
    }))
}

pub(crate) fn source_file_workstreams(
    auth: &ReaderAuthority,
    path: &str,
) -> PgResult<std::collections::BTreeSet<awr_core::Id>> {
    use awr_core::Id;
    use std::collections::BTreeSet;

    let mut required: BTreeSet<Id> = BTreeSet::new();
    if path == "workstreams.json" || path.ends_with("/workstreams.json") {
        // Authorization follows the activated catalog, never source bytes whose
        // integrity is still being checked. Missing or tampered text cannot
        // reduce the scope of a shared catalog file.
        required.extend(auth.catalog.workstreams.iter().map(|stream| stream.id));
    } else {
        // Spec / other snapshot files: only readable when referenced by a
        // workstream the caller can already read.
        for stream in &auth.catalog.workstreams {
            if stream.acceptance_contracts.iter().any(|p| p == path) {
                required.insert(stream.id);
            }
        }
        if required.is_empty() {
            // Unscoped paths in the shared snapshot are not readable via a
            // partial stream grant.
            return Err(PgError::Forbidden);
        }
    }

    if required.is_empty() {
        return Err(PgError::Forbidden);
    }
    Ok(required)
}

/// Resolve the workstreams required to inspect a path's registered history and
/// whether that path is registered in the active workstream catalog. An
/// unregistered path requires full project read access before reporting
/// absence, preventing partial-stream callers from probing hidden streams.
pub(crate) fn document_history_workstreams(
    auth: &ReaderAuthority,
    path: &str,
) -> PgResult<(std::collections::BTreeSet<awr_core::Id>, bool)> {
    use awr_core::Id;
    use std::collections::BTreeSet;

    let mut required: BTreeSet<Id> = BTreeSet::new();
    let registered = if path == "workstreams.json" || path.ends_with("/workstreams.json") {
        required.extend(auth.catalog.workstreams.iter().map(|stream| stream.id));
        !required.is_empty()
    } else {
        for stream in &auth.catalog.workstreams {
            if stream.acceptance_contracts.iter().any(|p| p == path) {
                required.insert(stream.id);
            }
        }
        if required.is_empty() {
            required.extend(auth.catalog.workstreams.iter().map(|stream| stream.id));
            false
        } else {
            true
        }
    };

    if required.is_empty() {
        return Err(PgError::Forbidden);
    }
    Ok((required, registered))
}

fn authorize_source_file_streams(auth: &ReaderAuthority, path: &str) -> PgResult<()> {
    for id in source_file_workstreams(auth, path)? {
        auth.access
            .authorize(&auth.catalog, id, WorkstreamAction::Read)
            .map_err(|_| PgError::Forbidden)?;
    }
    Ok(())
}

async fn controlled_artifact_bytes(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    artifact_id: &str,
    expected_sha256: Option<&str>,
) -> PgResult<(Vec<u8>, Value)> {
    // Bind artifact to evidence for the authorized work — refuse free-floating IDs.
    let row = tx
        .query_opt(
            "SELECT a.sha256, a.state, a.content, a.byte_length, a.media_type
             FROM awr_team.artifacts a
             JOIN awr_team.evidence e
               ON e.tenant_id=a.tenant_id AND e.project_id=a.project_id AND e.artifact_id=a.id
             WHERE a.tenant_id=$1 AND a.project_id=$2 AND a.id=$3 AND e.work_id=$4",
            &[&tenant, &project, &artifact_id, &work],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let sha: String = row.get(0);
    let state: String = row.get(1);
    let content: Option<Vec<u8>> = row.get(2);
    let byte_length: i64 = row.get(3);
    let media: Option<String> = row.get(4);
    let content = content.ok_or_else(|| {
        PgError::Protocol(
            "artifact content not persisted; metadata-only records cannot be read via MCP".into(),
        )
    })?;
    let digest = crate::source::sha256_hex(&content);
    if state != "finalized"
        || digest != sha
        || byte_length != content.len() as i64
        || content.len() > WorkstreamQuery::MAX_ARTIFACT_BYTES
    {
        return Err(PgError::SnapshotDrift(artifact_id.into()));
    }
    if let Some(expected) = expected_sha256 {
        if expected != digest {
            return Err(PgError::SnapshotDrift(artifact_id.into()));
        }
    }
    Ok((
        content,
        json!({"kind":"artifact", "artifact_id":artifact_id, "work_id":work,
        "sha256":digest,"byte_length":byte_length,"media_type":media,
        "path_bypass":false,"url_bypass":false,"history_bypass":false,"next_step":null}),
    ))
}

async fn read_controlled_artifact_content(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    artifact_id: &str,
    expected_sha256: Option<&str>,
    max_bytes: Option<usize>,
) -> PgResult<Value> {
    let (bytes, metadata) =
        controlled_artifact_bytes(tx, tenant, project, work, artifact_id, expected_sha256).await?;
    render_artifact_content(bytes, metadata, max_bytes)
}

pub(crate) fn render_artifact_content(
    bytes: Vec<u8>,
    mut metadata: Value,
    max_bytes: Option<usize>,
) -> PgResult<Value> {
    if bytes.len() > max_bytes.unwrap_or(65536) {
        return Err(PgError::ContextIncomplete);
    }
    let text = String::from_utf8(bytes.clone()).ok();
    metadata["content_base64"] = if text.is_none() {
        json!(base64_encode(&bytes))
    } else {
        Value::Null
    };
    metadata["text"] = json!(text);
    Ok(metadata)
}

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    // Minimal base64 without extra deps: use a simple alphabet encoder.
    const ALPH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = if i + 1 < bytes.len() {
            bytes[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < bytes.len() {
            bytes[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPH[((triple >> 18) & 63) as usize] as char);
        out.push(ALPH[((triple >> 12) & 63) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(ALPH[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < bytes.len() {
            out.push(ALPH[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}
