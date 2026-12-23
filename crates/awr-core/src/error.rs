use crate::secrets::SensitiveCategory;
use serde::Serialize;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    /// Attach operation-specific recovery facts while retaining the original error code.
    #[error("{error}")]
    WithDetails {
        error: Box<Error>,
        details: serde_json::Value,
    },
    #[error(transparent)]
    Workstream(#[from] crate::WorkstreamError),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("source unavailable: {0}")]
    SourceUnavailable(String),
    #[error("source is stale: {0}")]
    SourceStale(String),
    #[error("source preflight rejected this mapping; inspect the source issues before applying")]
    IntakePreflightRejected {
        issues: serde_json::Value,
        intake_staged: bool,
    },
    #[error("source fingerprint conflict: {0}")]
    SourceConflict(String),
    #[error("revision conflict: expected {expected}, actual {actual}")]
    RevisionConflict { expected: u64, actual: u64 },
    #[error(
        "project revision conflict: expected {expected}, actual {actual}; checkpoint requires project_revision, not session.revision. Read session show or awr_session_get, review intervening changes and retry with the project revision (CLI: --expected-project-revision; MCP: expected_revision)"
    )]
    CheckpointRevisionConflict { expected: u64, actual: u64 },
    #[error("dependency blocked: {0}")]
    DependencyBlocked(String),
    /// A work's goal section changed after the work was claimed. `drifts` maps each
    /// drifted goal key to its claimed and current section fingerprints (either side
    /// may be null when the fingerprint is unknown or the goal disappeared).
    #[error(
        "goal drift detected for work {work}: {} re-confirm the current goal by releasing and re-claiming the work, then retry",
        .drifts.iter().map(|(goal, expected, actual)| format!("goal {goal} changed since the work was claimed (claimed fingerprint: {expected}, current fingerprint: {actual});")).collect::<Vec<_>>().join(" ")
    )]
    GoalDrift {
        work: String,
        drifts: Vec<(String, String, String)>,
    },
    #[error("claim conflict: {0}")]
    ClaimConflict(String),
    /// Governed work needs a current approved admission decision. `code` is the primary reason;
    /// `diagnostics` lists every reason as `{code, detail}`.
    #[error("admission required ({code}): {message}")]
    Admission {
        code: &'static str,
        message: String,
        diagnostics: serde_json::Value,
    },
    #[error("rule violation: {0}")]
    RuleViolation(String),
    #[error("rule violation: {message}")]
    SensitiveSource {
        message: String,
        location: DiagnosticLocation,
    },
    #[error("required evidence missing: {0}")]
    EvidenceMissing(String),
    #[error("required evidence missing: {}", .0.message)]
    EvidenceDiagnostic(Box<SourceDiagnostic>),
    #[error("mutation unsupported: {0}")]
    MutationUnsupported(String),
    #[error("proposal {proposal_id} requires manual handling: {reason}")]
    ProposalRequired {
        proposal_id: crate::Id,
        reason: String,
    },
    #[error(
        "mutation application {attempt_event_id} for proposal {proposal_id} needs recovery: {reason}"
    )]
    MutationIncomplete {
        proposal_id: crate::Id,
        attempt_event_id: crate::Id,
        reason: String,
    },
    #[error(
        "work action proposal {proposal_id} stopped during {stage}: {reason}; inspect `awr doctor` findings and, for an interrupted application, close it with `awr proposal recover {proposal_id} --actor <actor> --reason <reason> --expected-revision <current revision>` before retrying"
    )]
    WorkActionIncomplete {
        proposal_id: crate::Id,
        stage: String,
        reason: String,
    },
    #[error("mutation conflict: {0}")]
    MutationConflict(String),
    #[error("workspace conflict: {0}")]
    WorkspaceConflict(String),
    #[error("workspace contended: {0}")]
    WorkspaceContended(String),
    #[error(
        "checkpoint attempt {attempt_id} did not complete: {reason}; inspect session show before retrying"
    )]
    CheckpointIncomplete {
        attempt_id: crate::Id,
        reason: String,
    },
    #[error("context incomplete: {0}. {guidance}", guidance = crate::INCOMPLETE_CONTEXT_GUIDANCE)]
    ContextIncomplete(String),
    #[error("context budget exceeded: required {required}, budget {budget}")]
    BudgetExceeded { required: usize, budget: usize },
    #[error("invalid transition: {0}")]
    InvalidTransition(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("invalid source: {}", .0.message)]
    InvalidSource(Box<SourceDiagnostic>),
    #[error("operation is not implemented: {0}")]
    Unsupported(String),
    #[error("host protocol version {requested} is not supported")]
    ProtocolUnsupported { requested: u32, supported: Vec<u32> },
    #[error("required host capabilities are unavailable")]
    CapabilityUnavailable {
        unknown: Vec<String>,
        unsupported: Vec<String>,
    },
    #[error("storage error: {0}")]
    Storage(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Serialize)]
pub struct ErrorReport {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// A source location is exact when supplied. Missing coordinates must not be guessed.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DiagnosticLocation {
    pub locator: Option<String>,
    pub pointer: Option<String>,
    /// One-based line and Unicode character column.
    pub line: Option<usize>,
    pub column: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceDiagnostic {
    pub message: String,
    pub location: DiagnosticLocation,
    pub rule: String,
    pub repair: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// Render the same structured diagnostic carried by JSON and MCP responses.
pub fn render_diagnostic_details(details: Option<&serde_json::Value>) -> String {
    let Some(details) = details else {
        return String::new();
    };
    let mut output = String::new();
    if let Some(location) = details.get("location") {
        if let Some(locator) = location["locator"].as_str() {
            output.push_str(&format!("\n  Source: {locator}"));
            if let Some(line) = location["line"].as_u64() {
                output.push_str(&format!(":{line}"));
                if let Some(column) = location["column"].as_u64() {
                    output.push_str(&format!(":{column}"));
                }
            }
        }
        if let Some(pointer) = location["pointer"].as_str() {
            output.push_str(&format!("\n  Field: {pointer}"));
            if location["locator"].is_null()
                && let Some(line) = location["line"].as_u64()
            {
                output.push_str(&format!(" (line {line}"));
                if let Some(column) = location["column"].as_u64() {
                    output.push_str(&format!(", column {column}"));
                }
                output.push(')');
            }
        } else if location["locator"].is_null()
            && let Some(line) = location["line"].as_u64()
        {
            output.push_str(&format!("\n  Position: line {line}"));
            if let Some(column) = location["column"].as_u64() {
                output.push_str(&format!(", column {column}"));
            }
        }
    }
    // A stop at the secret boundary can name every file with a finding; list them, bounded, never their content.
    if let Some(findings) = details["findings"]
        .as_array()
        .filter(|items| items.len() > 1)
    {
        let total = details["finding_total"]
            .as_u64()
            .unwrap_or(findings.len() as u64);
        output.push_str(&format!("\n  Files with findings: {total}"));
        for finding in findings.iter().take(10) {
            let locator = finding["location"]["locator"].as_str().unwrap_or("?");
            let line = finding["location"]["line"]
                .as_u64()
                .map(|line| format!(":{line}"))
                .unwrap_or_default();
            let category = finding["category"].as_str().unwrap_or("?");
            output.push_str(&format!("\n    {locator}{line} ({category})"));
        }
        if total > 10 {
            output.push_str(&format!("\n    and {} more", total - 10));
        }
    }
    for (key, label) in [("rule", "Rule"), ("repair", "Repair")] {
        if let Some(value) = details[key].as_str() {
            output.push_str(&format!("\n  {label}: {value}"));
        }
    }
    crate::safe_diagnostic(&output)
}

fn project_locator_mismatch_details(message: &str) -> Option<serde_json::Value> {
    let rest = message.strip_prefix("project locator identity mismatch: locator_key ")?;
    let (locator_key, current_key) = rest.split_once(", current_key ")?;
    Some(serde_json::json!({
        "locator_key": locator_key,
        "current_key": current_key
    }))
}

impl Error {
    pub fn with_details(self, details: serde_json::Value) -> Self {
        Self::WithDetails {
            error: Box::new(self),
            details,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::WithDetails { error, .. } => error.code(),
            Self::Workstream(error) => error.code(),
            Self::NotFound(_) => "NotFound",
            Self::SourceUnavailable(_) => "SourceUnavailable",
            Self::SourceStale(_) => "SourceStale",
            Self::IntakePreflightRejected { .. } => "SourceStale",
            Self::SourceConflict(_) => "SourceConflict",
            Self::RevisionConflict { .. } | Self::CheckpointRevisionConflict { .. } => {
                "RevisionConflict"
            }
            Self::DependencyBlocked(_) => "DependencyBlocked",
            Self::GoalDrift { .. } => "GoalDrift",
            Self::ClaimConflict(_) => "ClaimConflict",
            Self::Admission { .. } => "AdmissionRequired",
            Self::RuleViolation(_) | Self::SensitiveSource { .. } => "RuleViolation",
            Self::EvidenceMissing(_) | Self::EvidenceDiagnostic(_) => "EvidenceMissing",
            Self::MutationUnsupported(_) => "MutationUnsupported",
            Self::ProposalRequired { .. } => "proposal_required",
            Self::MutationIncomplete { .. } => "MutationIncomplete",
            Self::WorkActionIncomplete { .. } => "WorkActionIncomplete",
            Self::MutationConflict(_) => "MutationConflict",
            Self::WorkspaceConflict(_) => "WorkspaceConflict",
            Self::WorkspaceContended(_) => "WorkspaceContended",
            Self::CheckpointIncomplete { .. } => "CheckpointIncomplete",
            Self::ContextIncomplete(_) => "ContextIncomplete",
            Self::BudgetExceeded { .. } => "BudgetExceeded",
            Self::InvalidTransition(_) => "InvalidTransition",
            Self::InvalidInput(_) => "InvalidInput",
            Self::InvalidSource(_) => "InvalidInput",
            Self::Unsupported(_) => "Unsupported",
            Self::ProtocolUnsupported { .. } => "ProtocolUnsupported",
            Self::CapabilityUnavailable { .. } => "CapabilityUnavailable",
            Self::Storage(_) => "Storage",
            Self::Io(_) => "Io",
            Self::Json(_) => "Json",
        }
    }
    pub fn report(&self) -> ErrorReport {
        if let Self::WithDetails { error, details } = self {
            let mut report = error.report();
            let mut merged = report.details.unwrap_or_else(|| serde_json::json!({}));
            if let Some(extra) = details.as_object() {
                merged
                    .as_object_mut()
                    .expect("error details object")
                    .extend(extra.clone());
            }
            report.details = Some(crate::redact_sensitive_value(merged));
            return report;
        }
        ErrorReport {
            code: self.code(),
            message: crate::safe_diagnostic(&self.to_string()),
            details: (match self {
                Self::SensitiveSource { message, location } => {
                    let mut details = crate::secrets::sensitive_rejection_details(message).unwrap_or_default();
                    details["location"] = serde_json::json!(location);
                    details["rule"] = serde_json::json!("source.public_content");
                    details["repair"] = serde_json::json!(
                        crate::secrets::sensitive_category_for_message(message)
                            .map_or("Inspect the indicated source locally.", SensitiveCategory::repair)
                    );
                    Some(details)
                }
                Self::InvalidSource(diagnostic) | Self::EvidenceDiagnostic(diagnostic) => {
                    let mut details = serde_json::json!({
                        "location":diagnostic.location,"rule":diagnostic.rule,"repair":diagnostic.repair
                    });
                    if let Some(extra) = diagnostic.details.as_ref().and_then(serde_json::Value::as_object) {
                        details.as_object_mut().unwrap().extend(extra.clone());
                    }
                    Some(details)
                },
                Self::IntakePreflightRejected { issues, intake_staged } => Some(serde_json::json!({
                    "can_apply":false,"source_issues":issues,"source_write_performed":intake_staged,
                    "configuration_write_performed":false,"runtime_write_performed":intake_staged,
                    "intake_staged":intake_staged
                })),
                Self::RuleViolation(message) => crate::secrets::sensitive_rejection_details(message),
                Self::Admission { code, diagnostics, .. } => Some(serde_json::json!({
                    "reason": code, "diagnostics": diagnostics,
                    "next_action": diagnostics.as_array().and_then(|items| items.iter()
                        .find(|item| matches!(item["code"].as_str(), Some(crate::BASELINE_UNRUNNABLE | crate::BASELINE_UNCLASSIFIED)))
                        .and_then(|item| item["next_action"].as_str()))
                        .unwrap_or("Read work prepare for the admission state, repair the listed reasons, then request a decision with work admit; recovery operations stay available.")
                })),
                Self::RevisionConflict { expected, actual } => {
                    Some(serde_json::json!({"expected": expected, "actual": actual}))
                }
                Self::CheckpointRevisionConflict { expected, actual } => Some(serde_json::json!({
                    "expected": expected, "actual": actual, "revision_scope": "project",
                    "next_action": "Read project_revision from session show or awr_session_get, review intervening changes and retry with the project revision (CLI: --expected-project-revision; MCP: expected_revision); session.revision is not the write precondition."
                })),
                Self::ContextIncomplete(_) => Some(serde_json::json!({
                    "next_action": crate::INCOMPLETE_CONTEXT_GUIDANCE,
                    "incomplete_checkpoint_allowed": true, "checkpoint_updates_source_work": false
                })),
                Self::BudgetExceeded { required, budget } => {
                    Some(serde_json::json!({"required": required, "budget": budget}))
                }
                Self::DependencyBlocked(message) => dependency_details(message),
                Self::ClaimConflict(message) => claim_details(message),
                Self::Unsupported(capability) => {
                    let is_capability_key = !capability.is_empty()
                        && capability
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
                    let next_action = if is_capability_key {
                        let command =
                            cli_next_action(&["awr", "capabilities", "--require", capability]);
                        if command.len() <= 300 && !command.chars().any(char::is_control) {
                            command
                        } else {
                            "awr capabilities".into()
                        }
                    } else {
                        "awr capabilities".into()
                    };
                    Some(serde_json::json!({
                        "next_action": next_action
                    }))
                },
                Self::ProtocolUnsupported { requested, supported } => Some(serde_json::json!({
                    "requested": requested, "supported": supported,
                    "source_write_performed": false, "runtime_write_performed": false
                })),
                Self::CapabilityUnavailable { unknown, unsupported } => Some(serde_json::json!({
                    "unknown": unknown, "unsupported": unsupported,
                    "source_write_performed": false, "runtime_write_performed": false
                })),
                Self::CheckpointIncomplete { attempt_id, reason } => {
                    Some(serde_json::json!({"attempt_id":attempt_id,"reason":reason}))
                }
                Self::ProposalRequired {
                    proposal_id,
                    reason,
                } => Some(
                    serde_json::json!({"proposal_id":proposal_id,"reason":reason,"source_write_performed":false}),
                ),
                Self::MutationIncomplete {
                    proposal_id,
                    attempt_event_id,
                    reason,
                } => Some(
                    serde_json::json!({"proposal_id":proposal_id,"attempt_event_id":attempt_event_id,"reason":reason}),
                ),
                Self::WorkActionIncomplete {
                    proposal_id,
                    stage,
                    reason,
                } => Some(
                    serde_json::json!({"proposal_id":proposal_id,"stage":stage,"reason":reason,"source_write_performed":null}),
                ),
                Self::GoalDrift { work, drifts } => Some(serde_json::json!({
                    "work": work,
                    "drifts": drifts.iter().map(|(goal, expected, actual)| serde_json::json!({
                        "goal": goal, "claimed_fingerprint": expected, "current_fingerprint": actual,
                    })).collect::<Vec<_>>(),
                    "source_write_performed": false,
                })),
                Self::SourceConflict(message) => project_locator_mismatch_details(message),
                _ => None,
            }).map(crate::redact_sensitive_value),
        }
    }

    /// Add checkpoint-specific guidance without changing the public conflict code.
    pub fn for_checkpoint(self) -> Self {
        match self {
            Self::WithDetails { error, details } => error.for_checkpoint().with_details(details),
            Self::RevisionConflict { expected, actual } => {
                Self::CheckpointRevisionConflict { expected, actual }
            }
            other => other,
        }
    }
}

/// Quote literal argv values for a POSIX command line; never interpolate source text as code.
pub fn cli_next_action(args: &[&str]) -> String {
    args.iter()
        .map(|arg| {
            if !arg.is_empty()
                && arg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_=./:".contains(&b))
            {
                (*arg).to_owned()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Require caller-supplied business facts before previewing a draft repair.
pub fn draft_repair_error(error: Error, work: &crate::WorkItem, fields: &[&str]) -> Error {
    let request = format!("repair-{}", crate::Id::new());
    let command = |key: &str| {
        let mut command = cli_next_action(&[
            "awr",
            "work",
            "edit",
            key,
            "--request-key",
            &request,
            "--actor",
            "awr-cli",
            "--reason",
            "Complete draft fields",
        ]);
        for field in fields {
            command.push_str(match *field {
                "title" => " --title \"${AWR_TITLE:?}\"",
                "acceptance" => " --acceptance \"${AWR_ACCEPTANCE:?}\"",
                "goal" => " --goal \"${AWR_GOAL:?}\"",
                "kind" => " --kind \"${AWR_KIND:?}\"",
                "milestone" => " --milestone \"${AWR_MILESTONE:?}\"",
                "next_action" => " --next-action \"${AWR_NEXT_ACTION:?}\"",
                _ => unreachable!("draft repair fields are defined by activation checks"),
            });
        }
        command
    };
    let mut next = command(&work.meta.external_key);
    if next.len() > 300 || next.chars().any(char::is_control) {
        next = command(&work.meta.id.to_string());
    }
    error.with_details(serde_json::json!({"missing":fields,"next_action":next,
        "repair":"Set the named AWR_* variables to the missing business facts, execute the edit preview, accept its reviewed values, then activate the repaired draft."}))
}

fn dependency_details(message: &str) -> Option<serde_json::Value> {
    let diagnostics: serde_json::Value = serde_json::from_str(message).ok()?;
    let draft = diagnostics.as_array()?.iter().find(|d| {
        d["code"] == "status_not_selectable" && d["detail"] == "source status is draft"
    })?;
    let key = draft["work_item_key"].as_str()?;
    let request = format!("activate-{}", crate::Id::new());
    Some(serde_json::json!({"diagnostics":diagnostics,
        "next_action":cli_next_action(&["awr", "work", "activate", key, "--request-key", &request])}))
}

fn claim_details(message: &str) -> Option<serde_json::Value> {
    let claims: serde_json::Value = serde_json::from_str(message).ok()?;
    let holder = claims.as_array()?.first()?;
    let session = holder["session_id"].as_str()?;
    let next = if let Some(expiry) = holder["expires_at"].as_i64() {
        format!(
            "Wait until Unix time {expiry} ms, or ask holding session {session} to hand off its claim."
        )
    } else {
        format!("Ask holding session {session} to hand off its claim; this claim has no expiry.")
    };
    Some(
        serde_json::json!({"holding_session":session,"expires_at":holder["expires_at"],"claims":claims,"next_action":next}),
    )
}

#[cfg(test)]
mod findings_rendering {
    use super::render_diagnostic_details;
    use serde_json::json;

    fn finding(path: &str, line: u64, category: &str) -> serde_json::Value {
        json!({ "category": category, "location": { "locator": path, "line": line } })
    }

    #[test]
    fn several_findings_are_listed_without_content_and_bounded() {
        let listed: Vec<_> = (1..=12)
            .map(|n| finding(&format!("docs/{n}.md"), n, "credential"))
            .collect();
        let details = json!({
            "category": "credential",
            "location": { "locator": "docs/1.md", "line": 1 },
            "findings": listed,
            "finding_total": 60,
        });
        let text = render_diagnostic_details(Some(&details));
        assert!(text.contains("Files with findings: 60"), "{text}");
        assert!(
            text.contains("docs/1.md:1 (credential)")
                && text.contains("docs/10.md:10 (credential)"),
            "{text}"
        );
        assert!(!text.contains("docs/11.md"), "only ten are listed: {text}");
        assert!(text.contains("and 50 more"), "{text}");
    }

    #[test]
    fn a_single_finding_renders_as_before() {
        let one = json!({
            "category": "credential",
            "location": { "locator": "README.md", "line": 4 },
            "findings": [finding("README.md", 4, "credential")],
            "finding_total": 1,
        });
        assert!(!render_diagnostic_details(Some(&one)).contains("Files with findings"));
        let plain =
            json!({ "category": "credential", "location": { "locator": "README.md", "line": 4 } });
        assert!(render_diagnostic_details(Some(&plain)).contains("Source: README.md:4"));
    }

    #[test]
    fn unsupported_next_action_only_passes_capability_keys_to_require() {
        let key_err = super::Error::Unsupported("intake.takeover".into());
        assert_eq!(
            key_err.report().details.unwrap()["next_action"],
            json!("awr capabilities --require intake.takeover")
        );
        let prose_err = super::Error::Unsupported(
            "team features are disabled; enable them with `[team] enabled = true` in .awr/project.toml or AWR_TEAM_ENABLED=1".into(),
        );
        assert_eq!(
            prose_err.report().details.unwrap()["next_action"],
            json!("awr capabilities")
        );
    }
}
