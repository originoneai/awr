//! Agent-recorded lessons, PPD-031/032 lifecycle governance, staleness invalidation,
//! verifiable offer tokens, four-stage usage/outcome attribution, and cross-project redaction.
//! Identity and provenance are authenticated facts; the words and applicability remain
//! the person's Agent's non-executable declarations.
use super::*;
use crate::workstream_read::active_source_digests;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_OFFER_TOKEN_TTL_MS: i64 = 3_600_000;
pub const NOT_APPLICABLE_STALENESS_THRESHOLD: i64 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Content {
    pub(crate) title: String,
    pub(crate) original_words: String,
    pub(crate) when_to_use: String,
    pub(crate) not_applicable: String,
    pub(crate) observed_result: String,
    pub(crate) scope: Scope,
    pub(crate) dependencies: Dependencies,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    pub(crate) path_prefixes: Vec<String>,
    pub(crate) task_tags: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dependencies {
    pub(crate) documents: Vec<Document>,
    pub(crate) decision_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub(crate) path: String,
    pub(crate) sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Propose {
    session_id: String,
    expected_session_version: String,
    content: Content,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    session_id: String,
    expected_session_version: String,
    lesson_id: String,
    expected_lesson_version: String,
    content: Option<Content>,
    reason: Option<String>,
    #[serde(default)]
    revocation_reason: Option<String>,
    #[serde(default)]
    offer_token: Option<String>,
    #[serde(default)]
    action_ref: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

pub(super) enum Action {
    Propose(Propose),
    Change(Change),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonStalenessAssessment {
    pub stale: bool,
    pub reason: Option<String>,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromotedRuleLinkReceipt {
    pub lesson_id: String,
    pub lesson_version: i64,
    pub stage: String,
    pub promoted_rule_ref: String,
    pub hard_constraint_enforced: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonOfferTokenClaims {
    pub tenant_id: String,
    pub project_id: String,
    pub reader_person_id: String,
    pub work_id: String,
    pub lesson_id: String,
    pub lesson_version: i64,
    pub context_hash: String,
    pub expires_at_unix_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LessonEngagementDisposition {
    Delivered,
    Adopted,
    Adjusted,
    NotApplicable,
}

impl LessonEngagementDisposition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Adopted => "adopted",
            Self::Adjusted => "adjusted",
            Self::NotApplicable => "not_applicable",
        }
    }

    pub fn parse(raw: &str) -> PgResult<Self> {
        match raw {
            "delivered" => Ok(Self::Delivered),
            "adopted" => Ok(Self::Adopted),
            "adjusted" => Ok(Self::Adjusted),
            "not_applicable" => Ok(Self::NotApplicable),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonEngagementRecord {
    pub work_id: String,
    pub lesson_id: String,
    pub lesson_version: i64,
    pub offer_token_digest: Option<String>,
    pub delivered_at_unix_ms: Option<i64>,
    pub delivered_by_actor_id: Option<String>,
    pub disposition: LessonEngagementDisposition,
    pub action_ref: Option<String>,
    pub note: Option<String>,
    pub revision_history: Vec<Value>,
    pub outcome_status: String,
    pub outcome_ref: Option<String>,
    pub outcome_version: Option<String>,
    pub updated_at_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossProjectLessonExport {
    pub export_id: String,
    pub source_project_id: String,
    pub target_project_id: String,
    pub grant_id: String,
    pub source_lesson_version: i64,
    pub redacted_content: Value,
    pub expires_at_unix_ms: i64,
    pub revoked_at_unix_ms: Option<i64>,
    pub revocation_reason: Option<String>,
    pub created_at_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossProjectLessonExportView {
    pub export_id: String,
    pub target_project_id: String,
    pub grant_id: String,
    pub source_lesson_version: i64,
    pub redacted_content: Value,
    pub expires_at_unix_ms: i64,
    pub created_at_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossProjectExportRevocationReceipt {
    pub export_id: String,
    pub revoked_at_unix_ms: i64,
    pub revocation_reason: Option<String>,
}

fn text(s: &str, limit: usize) -> bool {
    !s.trim().is_empty() && s.len() <= limit && !s.contains('\0')
}

fn path(s: &str) -> bool {
    text(s, 1024)
        && !s.starts_with('/')
        && !s.contains(['\\', ':'])
        && !s.chars().any(char::is_control)
        && s.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

impl Content {
    pub(crate) fn validate(&self) -> PgResult<()> {
        if !text(&self.title, 200)
            || !text(&self.original_words, 8192)
            || !text(&self.when_to_use, 2048)
            || !text(&self.not_applicable, 2048)
            || !text(&self.observed_result, 2048)
            || self.scope.path_prefixes.len() + self.scope.task_tags.len() == 0
            || self.scope.path_prefixes.len() > 20
            || self.scope.task_tags.len() > 20
            || self.scope.path_prefixes.iter().any(|p| !path(p))
            || self.scope.task_tags.iter().any(|tag| !identity(tag))
            || self.dependencies.documents.len() > 20
            || self.dependencies.decision_ids.len() > 20
            || self
                .dependencies
                .documents
                .iter()
                .any(|d| !path(&d.path) || !digest(&d.sha256))
            || self
                .dependencies
                .decision_ids
                .iter()
                .any(|id| !identity(id))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Action {
    pub(super) fn parse(op: &str, args: Value) -> PgResult<Self> {
        if op == "lesson.propose" {
            let a: Propose = serde_json::from_value(args).map_err(|_| invalid())?;
            if !identity(&a.session_id) || version(&a.expected_session_version)? == 0 {
                return Err(invalid());
            }
            a.content.validate()?;
            return Ok(Self::Propose(a));
        }
        let a: Change = serde_json::from_value(args.clone()).map_err(|_| invalid())?;
        if !identity(&a.session_id)
            || version(&a.expected_session_version)? == 0
            || !identity(&a.lesson_id)
            || version(&a.expected_lesson_version)? == 0
            || (args.get("content").is_some() && op != "lesson.confirm")
            || (args.get("reason").is_some()
                && !matches!(op, "lesson.mark_not_applicable" | "lesson.adjust"))
            || (args.get("revocation_reason").is_some() && op != "lesson.revoke")
            || (args.get("offer_token").is_some()
                && !matches!(
                    op,
                    "lesson.mark_not_applicable" | "lesson.adopt" | "lesson.adjust"
                ))
            || (args.get("action_ref").is_some() && !matches!(op, "lesson.adopt" | "lesson.adjust"))
            || (args.get("note").is_some() && !matches!(op, "lesson.adopt" | "lesson.adjust"))
        {
            return Err(invalid());
        }
        if let Some(c) = &a.content {
            c.validate()?;
        }
        if let Some(reason) = &a.revocation_reason {
            if !text(reason, 2048) {
                return Err(invalid());
            }
        }
        if let Some(token) = &a.offer_token {
            if !text(token, 512) || token.chars().any(char::is_control) {
                return Err(invalid());
            }
        }
        if let Some(action_ref) = &a.action_ref {
            if !text(action_ref, 256) {
                return Err(invalid());
            }
        }
        if let Some(note) = &a.note {
            if !text(note, 2048) {
                return Err(invalid());
            }
        }
        match op {
            "lesson.confirm" | "lesson.revoke" | "lesson.promote" | "lesson.adopt" => (),
            "lesson.mark_not_applicable" | "lesson.adjust"
                if a.reason.as_deref().is_some_and(|s| text(s, 2048)) =>
            {
                ()
            }
            _ => return Err(invalid()),
        }
        Ok(Self::Change(a))
    }
}

/// Requires a current unambiguous person binding through the selected delegation.
pub(crate) async fn person(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
) -> PgResult<String> {
    if auth.actor_kind != "agent" {
        return Err(PgError::Forbidden);
    }
    Ok(task_intake::actor_instance(tx, tenant, project, auth)
        .await?
        .person_id()
        .to_string())
}

fn can_reconfirm_stale(auth: &ReaderAuthority, author: &str, person: &str) -> bool {
    if author == person {
        return true;
    }
    auth.business_roles.as_ref().is_some_and(|roles| {
        roles.contains(&awr_team::BusinessRole::Supervisor)
            || roles.contains(&awr_team::BusinessRole::Reviewer)
    })
}

fn normalize_scope_path(raw: &str) -> String {
    raw.trim().trim_matches('/').to_owned()
}

fn scope_path_prefixes_overlap(lesson_prefix: &str, work_scope_path: &str) -> bool {
    let a = normalize_scope_path(lesson_prefix);
    let b = normalize_scope_path(work_scope_path);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    b.starts_with(&format!("{a}/")) || a.starts_with(&format!("{b}/"))
}

fn consuming_work_tag_tokens(
    work_title: &str,
    contract: &awr_team::WorkContract,
) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let mut ingest = |raw: &str| {
        let trimmed = raw.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            tokens.insert(trimmed.clone());
            for piece in trimmed.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            {
                if !piece.is_empty() {
                    tokens.insert(piece.to_owned());
                }
                for sub in piece.split(['_', '-']) {
                    if !sub.is_empty() {
                        tokens.insert(sub.to_owned());
                    }
                }
            }
        }
    };
    ingest(work_title);
    ingest(&contract.external_key);
    for goal in &contract.goals {
        ingest(goal);
    }
    tokens
}

fn lesson_scope_matches_work(
    content_json: &Value,
    work_title: &str,
    contract: &awr_team::WorkContract,
) -> bool {
    if let Some(prefixes) = content_json
        .get("scope")
        .and_then(|s| s.get("path_prefixes"))
        .and_then(Value::as_array)
    {
        for prefix in prefixes.iter().filter_map(Value::as_str) {
            if contract
                .scope_paths
                .iter()
                .any(|work_path| scope_path_prefixes_overlap(prefix, work_path))
            {
                return true;
            }
        }
    }
    if let Some(tags) = content_json
        .get("scope")
        .and_then(|s| s.get("task_tags"))
        .and_then(Value::as_array)
    {
        let work_tags = consuming_work_tag_tokens(work_title, contract);
        for tag in tags.iter().filter_map(Value::as_str) {
            let normalized = tag.trim().to_ascii_lowercase();
            if !normalized.is_empty() && work_tags.contains(&normalized) {
                return true;
            }
        }
    }
    false
}

/// Verify that the caller has live read authority (both workstream membership
/// access and, for agents, an active `WorkRead` delegation) over `source_work_id`.
async fn require_source_work_read_authority(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    source_work_id: &str,
    now_ms: i64,
) -> PgResult<()> {
    let source_row = tx
        .query_opt(
            "SELECT workstream_id
             FROM awr_team.workstream_snapshot_ownership
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
               AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &auth.snapshot, &source_work_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let source_stream_raw: String = source_row.get(0);
    let source_stream = source_stream_raw
        .parse::<awr_core::Id>()
        .map_err(|_| PgError::Forbidden)?;
    auth.access
        .authorize(
            &auth.catalog,
            source_stream,
            awr_core::WorkstreamAction::Read,
        )
        .map_err(|_| PgError::Forbidden)?;
    if crate::delegation_auth::actor_requires_explicit_delegation(&auth.actor_kind) {
        let mut probe_auth = auth.clone();
        probe_auth.delegation_id = None;
        probe_auth.delegated_actions = None;
        probe_auth.command_delegations = None;
        crate::delegation_auth::resolve_agent_delegation(
            tx,
            &mut probe_auth,
            project,
            Some(source_work_id),
            None,
            Some(awr_team::Action::WorkRead),
            now_ms,
        )
        .await?;
        let can_read_source = probe_auth
            .delegated_actions
            .as_ref()
            .is_some_and(|actions| actions.contains(&awr_team::Action::WorkRead));
        if !can_read_source {
            return Err(PgError::Forbidden);
        }
    }
    Ok(())
}

/// Upsert the unified `awr_team.lesson_engagements` record when a confirmed
/// lesson receives `lesson.mark_not_applicable` through the command entrypoint.
#[allow(clippy::too_many_arguments)]
async fn upsert_not_applicable_engagement(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    lesson_id: &str,
    lesson_version: i64,
    actor_id: &str,
    offer_token_digest: Option<&str>,
    reason: &str,
) -> PgResult<()> {
    let existing = tx
        .query_opt(
            "SELECT disposition, action_ref, note, revision_history_json, outcome_status,
                    (extract(epoch FROM updated_at)*1000)::bigint
             FROM awr_team.lesson_engagements
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND lesson_id=$4 AND lesson_version=$5
             FOR UPDATE",
            &[&tenant, &project, &work_id, &lesson_id, &lesson_version],
        )
        .await?;

    if let Some(prev) = existing {
        let prev_disp: String = prev.get(0);
        if prev_disp == "not_applicable" {
            if offer_token_digest.is_some() {
                tx.execute(
                    "UPDATE awr_team.lesson_engagements
                        SET offer_token_digest = COALESCE(offer_token_digest, $6),
                            delivered_at = COALESCE(delivered_at, clock_timestamp()),
                            delivered_by_actor_id = COALESCE(delivered_by_actor_id, $7),
                            updated_at = clock_timestamp()
                      WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                        AND lesson_id=$4 AND lesson_version=$5",
                    &[
                        &tenant,
                        &project,
                        &work_id,
                        &lesson_id,
                        &lesson_version,
                        &offer_token_digest,
                        &actor_id,
                    ],
                )
                .await?;
            }
            return Ok(());
        }
        let prev_action_ref: Option<String> = prev.get(1);
        let prev_note: Option<String> = prev.get(2);
        let mut history: Vec<Value> = prev
            .get::<_, Value>(3)
            .as_array()
            .cloned()
            .unwrap_or_default();
        let prev_outcome: String = prev.get(4);
        let prev_updated_ms: i64 = prev.get(5);
        history.push(json!({
            "disposition": prev_disp,
            "action_ref": prev_action_ref,
            "note": prev_note,
            "outcome_status": prev_outcome,
            "recorded_at_unix_ms": prev_updated_ms,
        }));
        let history_json = Value::Array(history);
        tx.execute(
            "UPDATE awr_team.lesson_engagements
                SET offer_token_digest = COALESCE(offer_token_digest, $6::text),
                    delivered_at = COALESCE(delivered_at, CASE WHEN $6::text IS NOT NULL THEN clock_timestamp() ELSE NULL END),
                    delivered_by_actor_id = COALESCE(delivered_by_actor_id, CASE WHEN $6::text IS NOT NULL THEN $7::text ELSE NULL END),
                    disposition = 'not_applicable',
                    action_ref = NULL,
                    note = $8,
                    revision_history_json = $9,
                    outcome_status = 'not_adopted',
                    outcome_ref = NULL,
                    outcome_version = NULL,
                    updated_at = clock_timestamp()
              WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                AND lesson_id=$4 AND lesson_version=$5",
            &[
                &tenant,
                &project,
                &work_id,
                &lesson_id,
                &lesson_version,
                &offer_token_digest,
                &actor_id,
                &reason,
                &history_json,
            ],
        )
        .await?;
    } else {
        tx.execute(
            "INSERT INTO awr_team.lesson_engagements(
                tenant_id, project_id, work_id, lesson_id, lesson_version,
                offer_token_digest, delivered_at, delivered_by_actor_id,
                disposition, action_ref, note, revision_history_json,
                outcome_status, updated_at
             )
             VALUES (
                $1,$2,$3,$4,$5,
                $6::text,
                CASE WHEN $6::text IS NOT NULL THEN clock_timestamp() ELSE NULL END,
                CASE WHEN $6::text IS NOT NULL THEN $7::text ELSE NULL END,
                'not_applicable', NULL, $8, '[]'::jsonb,
                'not_adopted', clock_timestamp()
             )",
            &[
                &tenant,
                &project,
                &work_id,
                &lesson_id,
                &lesson_version,
                &offer_token_digest,
                &actor_id,
                &reason,
            ],
        )
        .await?;
    }
    Ok(())
}

/// Upsert a confirmed lesson adoption/adjustment into `awr_team.lesson_engagements`,
/// deduplicating repeated calls for the same `(work_id, lesson_id, lesson_version)`
/// while preserving prior disposition history. Returns `true` when already recorded
/// with the same disposition.
#[allow(clippy::too_many_arguments)]
async fn upsert_consumed_engagement(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    lesson_id: &str,
    lesson_version: i64,
    actor_id: &str,
    offer_token_digest: Option<&str>,
    disposition: LessonEngagementDisposition,
    action_ref: Option<&str>,
    note: Option<&str>,
) -> PgResult<bool> {
    let disp_str = disposition.as_str();
    let existing = tx
        .query_opt(
            "SELECT disposition, action_ref, note, revision_history_json, outcome_status,
                    (extract(epoch FROM updated_at)*1000)::bigint
             FROM awr_team.lesson_engagements
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND lesson_id=$4 AND lesson_version=$5
             FOR UPDATE",
            &[&tenant, &project, &work_id, &lesson_id, &lesson_version],
        )
        .await?;

    if let Some(prev) = existing {
        let prev_disp: String = prev.get(0);
        if prev_disp == disp_str {
            if offer_token_digest.is_some() {
                tx.execute(
                    "UPDATE awr_team.lesson_engagements
                        SET offer_token_digest = COALESCE(offer_token_digest, $6::text),
                            delivered_at = COALESCE(delivered_at, clock_timestamp()),
                            delivered_by_actor_id = COALESCE(delivered_by_actor_id, $7::text),
                            updated_at = clock_timestamp()
                      WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                        AND lesson_id=$4 AND lesson_version=$5",
                    &[
                        &tenant,
                        &project,
                        &work_id,
                        &lesson_id,
                        &lesson_version,
                        &offer_token_digest,
                        &actor_id,
                    ],
                )
                .await?;
            }
            return Ok(true);
        }
        let prev_action_ref: Option<String> = prev.get(1);
        let prev_note: Option<String> = prev.get(2);
        let mut history: Vec<Value> = prev
            .get::<_, Value>(3)
            .as_array()
            .cloned()
            .unwrap_or_default();
        let prev_outcome: String = prev.get(4);
        let prev_updated_ms: i64 = prev.get(5);
        history.push(json!({
            "disposition": prev_disp,
            "action_ref": prev_action_ref,
            "note": prev_note,
            "outcome_status": prev_outcome,
            "recorded_at_unix_ms": prev_updated_ms,
        }));
        let history_json = Value::Array(history);
        tx.execute(
            "UPDATE awr_team.lesson_engagements
                SET offer_token_digest = COALESCE(offer_token_digest, $6::text),
                    delivered_at = COALESCE(delivered_at, CASE WHEN $6::text IS NOT NULL THEN clock_timestamp() ELSE NULL END),
                    delivered_by_actor_id = COALESCE(delivered_by_actor_id, CASE WHEN $6::text IS NOT NULL THEN $7::text ELSE NULL END),
                    disposition = $8,
                    action_ref = $9,
                    note = $10,
                    revision_history_json = $11,
                    outcome_status = 'pending',
                    updated_at = clock_timestamp()
              WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                AND lesson_id=$4 AND lesson_version=$5",
            &[
                &tenant,
                &project,
                &work_id,
                &lesson_id,
                &lesson_version,
                &offer_token_digest,
                &actor_id,
                &disp_str,
                &action_ref,
                &note,
                &history_json,
            ],
        )
        .await?;
    } else {
        tx.execute(
            "INSERT INTO awr_team.lesson_engagements(
                tenant_id, project_id, work_id, lesson_id, lesson_version,
                offer_token_digest, delivered_at, delivered_by_actor_id,
                disposition, action_ref, note, revision_history_json,
                outcome_status, updated_at
             )
             VALUES (
                $1,$2,$3,$4,$5,
                $6::text,
                CASE WHEN $6::text IS NOT NULL THEN clock_timestamp() ELSE NULL END,
                CASE WHEN $6::text IS NOT NULL THEN $7::text ELSE NULL END,
                $8, $9, $10, '[]'::jsonb,
                'pending', clock_timestamp()
             )",
            &[
                &tenant,
                &project,
                &work_id,
                &lesson_id,
                &lesson_version,
                &offer_token_digest,
                &actor_id,
                &disp_str,
                &action_ref,
                &note,
            ],
        )
        .await?;
    }
    Ok(false)
}

pub(super) async fn apply(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    command: &WorkstreamCommand,
    ownership: i64,
    action: Action,
) -> PgResult<Applied> {
    let (sid, sv) = match &action {
        Action::Propose(a) => (&a.session_id, &a.expected_session_version),
        Action::Change(a) => (&a.session_id, &a.expected_session_version),
    };
    session(tx, tenant, project, auth, command, sid, sv, ownership).await?;
    let person = person(tx, tenant, project, auth).await?;
    let (id, v, stage, status, hard_constraint_enforced, duplicate_feedback) = match action {
        Action::Propose(a) => {
            let id = crate::tx::new_id();
            let content = serde_json::to_value(a.content).map_err(|_| invalid())?;
            tx.execute(
                "INSERT INTO awr_team.lessons(tenant_id,project_id,id,work_id,session_id,
                author_person_id,recorded_by_actor_id,recorded_by_client_id,content_json)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                &[
                    &tenant,
                    &project,
                    &id,
                    &command.work_id,
                    &a.session_id,
                    &person,
                    &auth.actor_id,
                    &auth.client_id,
                    &content,
                ],
            )
            .await?;
            (
                id,
                1,
                "candidate".to_owned(),
                "active".to_owned(),
                false,
                false,
            )
        }
        Action::Change(a) => {
            // Cross-task consumption/feedback commands (`lesson.mark_not_applicable`,
            // `lesson.adopt`, `lesson.adjust`) may target a confirmed lesson created in
            // another task, subject to strict source-work read authorization, offer-token
            // or scope-eligibility binding, active status, and deduplication.
            // `lesson.confirm`, `lesson.revoke`, and `lesson.promote` always stay bound
            // strictly to `lessons.work_id == command.work_id`.
            let is_cross_task_op = matches!(
                command.op.as_str(),
                "lesson.mark_not_applicable" | "lesson.adopt" | "lesson.adjust"
            );
            let r = if is_cross_task_op {
                tx.query_opt(
                    "SELECT work_id,author_person_id,stage,status,version,content_json,
                            recheck_required,recheck_reason,promoted_rule_ref,
                            (extract(epoch FROM confirmed_at)*1000)::bigint,
                            (extract(epoch FROM updated_at)*1000)::bigint
                     FROM awr_team.lessons
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR UPDATE",
                    &[&tenant, &project, &a.lesson_id],
                )
                .await?
                .ok_or(PgError::Forbidden)?
            } else {
                tx.query_opt(
                    "SELECT work_id,author_person_id,stage,status,version,content_json,
                            recheck_required,recheck_reason,promoted_rule_ref,
                            (extract(epoch FROM confirmed_at)*1000)::bigint,
                            (extract(epoch FROM updated_at)*1000)::bigint
                     FROM awr_team.lessons
                     WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND id=$4 FOR UPDATE",
                    &[&tenant, &project, &command.work_id, &a.lesson_id],
                )
                .await?
                .ok_or(PgError::Forbidden)?
            };
            let source_work_id: String = r.get(0);
            let author: String = r.get(1);
            let mut stage: String = r.get(2);
            let mut status: String = r.get(3);
            let v: i64 = r.get(4);
            let existing_content: Value = r.get(5);
            let persisted_recheck: bool = r.get(6);
            let persisted_recheck_reason: Option<String> = r.get(7);
            let promoted_rule_ref: Option<String> = r.get(8);
            let confirmed_at_ms: Option<i64> = r.get(9);
            let updated_at_ms: i64 = r.get(10);
            let expected_ver = version(&a.expected_lesson_version)?;

            // Private candidates cannot be mutated, probed, or cross-task referenced by anyone
            // other than their author on their originating work item.
            if command.op == "lesson.revoke" && author != person {
                return Err(PgError::Forbidden);
            }
            if is_cross_task_op {
                if matches!(command.op.as_str(), "lesson.adopt" | "lesson.adjust") {
                    if !matches!(stage.as_str(), "project" | "team_rule") {
                        return Err(PgError::Forbidden);
                    }
                } else if stage == "candidate"
                    && (source_work_id != command.work_id || author != person)
                {
                    return Err(PgError::Forbidden);
                }
                let now_ms: i64 = tx
                    .query_one(
                        "SELECT (extract(epoch FROM clock_timestamp())*1000)::bigint",
                        &[],
                    )
                    .await?
                    .get(0);
                if source_work_id != command.work_id {
                    if !matches!(stage.as_str(), "project" | "team_rule") {
                        return Err(PgError::Forbidden);
                    }
                    // Verify caller holds live read authority on the originating workstream/work
                    // BEFORE checking lesson status/version so inaccessible lessons are not probed.
                    require_source_work_read_authority(
                        tx,
                        tenant,
                        project,
                        auth,
                        &source_work_id,
                        now_ms,
                    )
                    .await?;
                }
                if let Some(token) = a.offer_token.as_deref() {
                    // Cryptographically verify offer_token binding to tenant, project, epoch,
                    // reader person, consuming work_id, lesson_id, expected_version, and TTL.
                    verify_lesson_offer_token(
                        token,
                        tenant,
                        project,
                        &auth.epoch,
                        &person,
                        &command.work_id,
                        &a.lesson_id,
                        expected_ver,
                        now_ms,
                    )?;
                } else if source_work_id != command.work_id {
                    // Callers omitting `offer_token` still must prove the consuming work
                    // item's active contract matches the lesson's declared path/tag scope.
                    let consuming_row = tx
                        .query_opt(
                            "SELECT title, contract_json
                             FROM awr_team.work_contracts
                             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
                               AND scope_id='main' AND work_id=$4",
                            &[&tenant, &project, &auth.snapshot, &command.work_id],
                        )
                        .await?
                        .ok_or(PgError::Forbidden)?;
                    let work_title: String = consuming_row.get(0);
                    let consuming_contract: awr_team::WorkContract =
                        serde_json::from_value(consuming_row.get(1))
                            .map_err(|_| PgError::SourceDivergence)?;
                    if !lesson_scope_matches_work(
                        &existing_content,
                        &work_title,
                        &consuming_contract,
                    ) {
                        return Err(PgError::Forbidden);
                    }
                }
            }
            if command.op == "lesson.confirm" {
                if stage == "candidate" {
                    if author != person {
                        return Err(PgError::Forbidden);
                    }
                } else if !can_reconfirm_stale(auth, &author, &person) {
                    return Err(PgError::Forbidden);
                }
            }
            if command.op == "lesson.promote"
                && !auth
                    .business_roles
                    .as_ref()
                    .is_some_and(|roles| roles.contains(&awr_team::BusinessRole::Supervisor))
            {
                return Err(PgError::Forbidden);
            }
            // A revoked record stays withdrawn, including under a fresh confirmation or feedback request.
            if status != "active" || v != expected_ver || v == i64::MAX {
                return Err(PgError::PreconditionsChanged);
            }

            let mut bump_version = true;
            let mut set_confirmed_at = false;
            let mut clear_recheck = false;
            let mut revocation_reason: Option<String> = None;
            let mut duplicate_feedback = false;

            match command.op.as_str() {
                "lesson.confirm" if stage == "candidate" => {
                    stage = "project".into();
                    set_confirmed_at = true;
                    clear_recheck = true;
                }
                "lesson.confirm" if matches!(stage.as_str(), "project" | "team_rule") => {
                    let active_docs = active_source_digests(tx, tenant, project).await?;
                    let live = evaluate_lesson_content_staleness(
                        tx,
                        tenant,
                        project,
                        &a.lesson_id,
                        v,
                        &existing_content,
                        persisted_recheck,
                        persisted_recheck_reason.as_deref(),
                        confirmed_at_ms,
                        updated_at_ms,
                        &active_docs,
                    )
                    .await?;
                    if !live.stale {
                        return Err(PgError::PreconditionsChanged);
                    }
                    set_confirmed_at = true;
                    clear_recheck = true;
                }
                "lesson.revoke" => {
                    status = "revoked".into();
                    revocation_reason = a.revocation_reason.clone();
                }
                "lesson.promote" if stage == "project" => {
                    stage = "team_rule".into();
                }
                "lesson.adopt" | "lesson.adjust" => {
                    let active_docs = active_source_digests(tx, tenant, project).await?;
                    let live = evaluate_lesson_content_staleness(
                        tx,
                        tenant,
                        project,
                        &a.lesson_id,
                        v,
                        &existing_content,
                        persisted_recheck,
                        persisted_recheck_reason.as_deref(),
                        confirmed_at_ms,
                        updated_at_ms,
                        &active_docs,
                    )
                    .await?;
                    if persisted_recheck || live.stale {
                        return Err(PgError::PreconditionsChanged);
                    }
                    bump_version = false;
                    let target_disposition = if command.op == "lesson.adopt" {
                        LessonEngagementDisposition::Adopted
                    } else {
                        LessonEngagementDisposition::Adjusted
                    };
                    let token_digest = a
                        .offer_token
                        .as_deref()
                        .map(|tok| sha256_hex(tok.as_bytes()));
                    let effective_note = match command.op.as_str() {
                        "lesson.adjust" => a.note.as_deref().or(a.reason.as_deref()),
                        _ => a.note.as_deref(),
                    };
                    duplicate_feedback = upsert_consumed_engagement(
                        tx,
                        tenant,
                        project,
                        &command.work_id,
                        &a.lesson_id,
                        v,
                        &auth.actor_id,
                        token_digest.as_deref(),
                        target_disposition,
                        a.action_ref.as_deref(),
                        effective_note,
                    )
                    .await?;
                }
                "lesson.mark_not_applicable" => {
                    bump_version = false;
                    let reason = a.reason.unwrap();
                    // Deduplicate per `(lesson_id, person_id, consuming work_id)` since last
                    // confirmation so repeated feedback from the same actor on the same task
                    // never double-counts in `lesson_feedback` or staleness thresholds.
                    let already_reported: bool = tx
                        .query_one(
                            "SELECT EXISTS(
                                SELECT 1
                                FROM awr_team.lesson_feedback f
                                JOIN awr_team.sessions s
                                  ON s.tenant_id = f.tenant_id
                                 AND s.project_id = f.project_id
                                 AND s.id = f.session_id
                                JOIN awr_team.lessons l
                                  ON l.tenant_id = f.tenant_id
                                 AND l.project_id = f.project_id
                                 AND l.id = f.lesson_id
                                WHERE f.tenant_id = $1
                                  AND f.project_id = $2
                                  AND f.lesson_id = $3
                                  AND f.person_id = $4
                                  AND s.work_id = $5
                                  AND (l.confirmed_at IS NULL OR f.created_at >= l.confirmed_at)
                            )",
                            &[&tenant, &project, &a.lesson_id, &person, &command.work_id],
                        )
                        .await?
                        .get(0);
                    if already_reported {
                        duplicate_feedback = true;
                    } else {
                        tx.execute(
                            "INSERT INTO awr_team.lesson_feedback(tenant_id,project_id,id,lesson_id,person_id,session_id,reason)
                             VALUES($1,$2,$3,$4,$5,$6,$7)",
                            &[
                                &tenant,
                                &project,
                                &crate::tx::new_id(),
                                &a.lesson_id,
                                &person,
                                &a.session_id,
                                &reason,
                            ],
                        )
                        .await?;
                    }
                    if matches!(stage.as_str(), "project" | "team_rule") {
                        let token_digest = a
                            .offer_token
                            .as_deref()
                            .map(|tok| sha256_hex(tok.as_bytes()));
                        upsert_not_applicable_engagement(
                            tx,
                            tenant,
                            project,
                            &command.work_id,
                            &a.lesson_id,
                            v,
                            &auth.actor_id,
                            token_digest.as_deref(),
                            &reason,
                        )
                        .await?;
                    }
                }
                _ => return Err(PgError::PreconditionsChanged),
            }

            let next_version = if bump_version {
                let content = a
                    .content
                    .map(serde_json::to_value)
                    .transpose()
                    .map_err(|_| invalid())?;
                tx.execute(
                    "UPDATE awr_team.lessons
                        SET stage=$5,
                            status=$6,
                            version=version+1,
                            content_json=COALESCE($7,content_json),
                            confirmed_at=CASE WHEN $8 THEN clock_timestamp() ELSE confirmed_at END,
                            recheck_required=CASE WHEN $9 THEN FALSE ELSE recheck_required END,
                            recheck_reason=CASE WHEN $9 THEN NULL ELSE recheck_reason END,
                            paused_at=CASE WHEN $9 THEN NULL ELSE paused_at END,
                            revocation_reason=COALESCE($10,revocation_reason),
                            updated_at=clock_timestamp()
                      WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND id=$4",
                    &[
                        &tenant,
                        &project,
                        &command.work_id,
                        &a.lesson_id,
                        &stage,
                        &status,
                        &content,
                        &set_confirmed_at,
                        &clear_recheck,
                        &revocation_reason,
                    ],
                )
                .await?;
                v + 1
            } else {
                // Third-party applicability feedback never bumps lessons.version,
                // and reaching the counterexample threshold pauses distribution
                // until reconfirmation.
                if command.op == "lesson.mark_not_applicable" {
                    let _ = persist_lesson_staleness_check(tx, tenant, project, &a.lesson_id, None)
                        .await?;
                }
                v
            };

            let enforced =
                status == "active" && stage == "team_rule" && promoted_rule_ref.is_some();
            (
                a.lesson_id,
                next_version,
                stage,
                status,
                enforced,
                duplicate_feedback,
            )
        }
    };
    // Events and receipts carry bounded metadata only, never lesson text, feedback, or revocation wording.
    let mut data = json!({
        "lesson_id": id,
        "lesson_version": v.to_string(),
        "stage": stage,
        "status": status,
        "hard_constraint_enforced": hard_constraint_enforced,
        "original_words_provenance": "recorded_by_authors_agent",
        "execution_authorized": false
    });
    if command.op == "lesson.mark_not_applicable" {
        data["duplicate_feedback"] = json!(duplicate_feedback);
    } else if command.op == "lesson.adopt" {
        data["disposition"] = json!("adopted");
        data["duplicate_engagement"] = json!(duplicate_feedback);
    } else if command.op == "lesson.adjust" {
        data["disposition"] = json!("adjusted");
        data["duplicate_engagement"] = json!(duplicate_feedback);
    }
    Ok(Applied {
        data,
        preceding_events: vec![],
    })
}

pub(crate) async fn reader_person(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
) -> PgResult<String> {
    Ok(task_intake::actor_instance(tx, tenant, project, auth)
        .await?
        .person_id()
        .to_string())
}

// ---------------------------------------------------------------------------
// Staleness & Re-check Invalidation
// ---------------------------------------------------------------------------

/// Read-only staleness check over an already-loaded lesson row and pre-fetched active
/// source document digests. Performs ZERO database writes so `work.prepare` and
/// `lessons.list` stay strictly read-only.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn evaluate_lesson_content_staleness(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    lesson_id: &str,
    lesson_version: i64,
    content_json: &Value,
    persisted_recheck_required: bool,
    persisted_recheck_reason: Option<&str>,
    confirmed_at_ms: Option<i64>,
    updated_at_ms: i64,
    active_docs: &BTreeMap<String, String>,
) -> PgResult<LessonStalenessAssessment> {
    let mut reasons = Vec::new();
    let ref_time_ms = confirmed_at_ms.unwrap_or(updated_at_ms);

    if persisted_recheck_required {
        if let Some(reason) = persisted_recheck_reason
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            reasons.push(reason.to_owned());
        } else {
            reasons.push("recheck_required".to_owned());
        }
    }

    // 1. Compare declared document dependency digests against active source_snapshots.
    if let Some(docs) = content_json
        .get("dependencies")
        .and_then(|d| d.get("documents"))
        .and_then(Value::as_array)
    {
        for doc in docs {
            let Some(doc_path) = doc.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(expected_sha) = doc.get("sha256").and_then(Value::as_str) else {
                continue;
            };
            match active_docs.get(doc_path) {
                Some(actual_sha) if actual_sha != expected_sha => {
                    reasons.push(format!("dependency_document_changed:{doc_path}"));
                }
                None => {
                    reasons.push(format!("dependency_document_missing:{doc_path}"));
                }
                _ => {}
            }
        }
    }

    // 2. Compare declared decision_ids against awr_team.wait_items decision state/history.
    let decision_ids: Vec<String> = content_json
        .get("dependencies")
        .and_then(|d| d.get("decision_ids"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    if !decision_ids.is_empty() {
        let rows = tx
            .query(
                "SELECT id, decision_key, state, decision_json,
                        (extract(epoch FROM created_at)*1000)::bigint
                 FROM awr_team.wait_items
                 WHERE tenant_id=$1 AND project_id=$2
                   AND (id = ANY($3) OR decision_key = ANY($3))
                 ORDER BY created_at DESC, id DESC",
                &[&tenant, &project, &decision_ids],
            )
            .await?;

        let mut by_id: BTreeMap<String, (Option<String>, String, Option<Value>, i64)> =
            BTreeMap::new();
        let mut by_key: BTreeMap<String, Vec<(String, String, Option<Value>, i64)>> =
            BTreeMap::new();
        for row in rows {
            let id: String = row.get(0);
            let key: Option<String> = row.get(1);
            let state: String = row.get(2);
            let djson: Option<Value> = row.get(3);
            let created_ms: i64 = row.get(4);
            if let Some(k) = &key {
                by_key.entry(k.clone()).or_default().push((
                    id.clone(),
                    state.clone(),
                    djson.clone(),
                    created_ms,
                ));
            }
            by_id.insert(id, (key, state, djson, created_ms));
        }

        // Also look up newer decisions sharing the same decision_key as any matched id.
        let matched_keys: Vec<String> = by_id
            .values()
            .filter_map(|(k, _, _, _)| k.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !matched_keys.is_empty() {
            let sibling_rows = tx
                .query(
                    "SELECT id, decision_key, state, decision_json,
                            (extract(epoch FROM created_at)*1000)::bigint
                     FROM awr_team.wait_items
                     WHERE tenant_id=$1 AND project_id=$2 AND decision_key = ANY($3)
                     ORDER BY created_at DESC, id DESC",
                    &[&tenant, &project, &matched_keys],
                )
                .await?;
            by_key.clear();
            for row in sibling_rows {
                let id: String = row.get(0);
                let key: String = row.get(1);
                let state: String = row.get(2);
                let djson: Option<Value> = row.get(3);
                let created_ms: i64 = row.get(4);
                by_key
                    .entry(key)
                    .or_default()
                    .push((id, state, djson, created_ms));
            }
        }

        for dep_id in &decision_ids {
            if let Some((dkey, state, djson, created_ms)) = by_id.get(dep_id) {
                let resolved_ms = djson
                    .as_ref()
                    .and_then(|v| v.get("resolution"))
                    .and_then(|r| r.get("at_unix_ms"))
                    .and_then(Value::as_i64);
                if state == "cancelled" {
                    reasons.push(format!("decision_cancelled:{dep_id}"));
                } else if resolved_ms.is_some_and(|at| at > ref_time_ms) {
                    reasons.push(format!("decision_changed:{dep_id}"));
                } else if let Some(k) = dkey {
                    if let Some(siblings) = by_key.get(k) {
                        if siblings
                            .iter()
                            .any(|(sid, _, _, s_created)| sid != dep_id && *s_created > *created_ms)
                        {
                            reasons.push(format!("decision_superseded:{dep_id}"));
                        }
                    }
                }
            } else if let Some(entries) = by_key.get(dep_id) {
                if let Some((_, state, djson, created_ms)) = entries.first() {
                    let resolved_ms = djson
                        .as_ref()
                        .and_then(|v| v.get("resolution"))
                        .and_then(|r| r.get("at_unix_ms"))
                        .and_then(Value::as_i64);
                    if state == "cancelled" {
                        reasons.push(format!("decision_cancelled:{dep_id}"));
                    } else if *created_ms > ref_time_ms
                        || resolved_ms.is_some_and(|at| at > ref_time_ms)
                    {
                        reasons.push(format!("decision_changed:{dep_id}"));
                    }
                }
            }
        }
    }

    // 3. Counterexample / not_applicable threshold (>= 2 distinct reports since confirmation).
    // Deduplicate unified command feedback (`lesson_feedback`, keyed by distinct `(person_id, work_id)`)
    // against standalone `lesson_engagements` rows so recording both never double-counts a single report.
    let feedback_na: i64 = tx
        .query_one(
            "SELECT count(DISTINCT (f.person_id, s.work_id))
             FROM awr_team.lesson_feedback f
             JOIN awr_team.sessions s
               ON s.tenant_id = f.tenant_id
              AND s.project_id = f.project_id
              AND s.id = f.session_id
             JOIN awr_team.lessons l
               ON l.tenant_id = f.tenant_id
              AND l.project_id = f.project_id
              AND l.id = f.lesson_id
             WHERE f.tenant_id = $1
               AND f.project_id = $2
               AND f.lesson_id = $3
               AND (l.confirmed_at IS NULL OR f.created_at >= l.confirmed_at)",
            &[&tenant, &project, &lesson_id],
        )
        .await?
        .get(0);
    let engagement_na: i64 = tx
        .query_one(
            "SELECT count(DISTINCT e.work_id)
             FROM awr_team.lesson_engagements e
             WHERE e.tenant_id = $1
               AND e.project_id = $2
               AND e.lesson_id = $3
               AND e.lesson_version = $4
               AND e.disposition = 'not_applicable'
               AND NOT EXISTS (
                   SELECT 1
                   FROM awr_team.lesson_feedback f
                   JOIN awr_team.sessions s
                     ON s.tenant_id = f.tenant_id
                    AND s.project_id = f.project_id
                    AND s.id = f.session_id
                   JOIN awr_team.lessons l
                     ON l.tenant_id = f.tenant_id
                    AND l.project_id = f.project_id
                    AND l.id = f.lesson_id
                   WHERE f.tenant_id = e.tenant_id
                     AND f.project_id = e.project_id
                     AND f.lesson_id = e.lesson_id
                     AND s.work_id = e.work_id
                     AND (l.confirmed_at IS NULL OR f.created_at >= l.confirmed_at)
               )",
            &[&tenant, &project, &lesson_id, &lesson_version],
        )
        .await?
        .get(0);
    let total_na = feedback_na + engagement_na;
    if total_na >= NOT_APPLICABLE_STALENESS_THRESHOLD {
        reasons.push(format!("not_applicable_threshold_reached:{total_na}"));
    }

    // Deduplicate reasons while preserving deterministic order.
    let mut seen = BTreeSet::new();
    reasons.retain(|r| seen.insert(r.clone()));
    let stale = !reasons.is_empty();
    let reason = if stale {
        let joined = reasons.join("; ");
        Some(truncate_utf8(&joined, 2048))
    } else {
        None
    };
    Ok(LessonStalenessAssessment {
        stale,
        reason,
        reasons,
    })
}

/// Evaluate staleness for a lesson by ID (read-only).
pub async fn evaluate_lesson_staleness(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    lesson_id: &str,
) -> PgResult<LessonStalenessAssessment> {
    let row = tx
        .query_opt(
            "SELECT version, content_json, recheck_required, recheck_reason,
                    (extract(epoch FROM confirmed_at)*1000)::bigint,
                    (extract(epoch FROM updated_at)*1000)::bigint
             FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &lesson_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let active_docs = active_source_digests(tx, tenant, project).await?;
    evaluate_lesson_content_staleness(
        tx,
        tenant,
        project,
        lesson_id,
        row.get(0),
        &row.get::<_, Value>(1),
        row.get(2),
        row.get::<_, Option<String>>(3).as_deref(),
        row.get(4),
        row.get(5),
        &active_docs,
    )
    .await
}

/// Evaluate staleness and persist `recheck_required = TRUE`, `recheck_reason`, `paused_at`
/// whenever the lesson is stale or an explicit counterexample reason is flagged.
pub async fn persist_lesson_staleness_check(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    lesson_id: &str,
    explicit_counterexample: Option<&str>,
) -> PgResult<LessonStalenessAssessment> {
    if let Some(reason) = explicit_counterexample {
        if !text(reason, 2048) {
            return Err(invalid());
        }
    }
    // Lock the lesson row before evaluating and persisting staleness so
    // concurrent engagement mutations serialize on a consistent lock order.
    let exists = tx
        .query_opt(
            "SELECT 1 FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3
             FOR UPDATE",
            &[&tenant, &project, &lesson_id],
        )
        .await?;
    if exists.is_none() {
        return Err(PgError::Forbidden);
    }
    let mut assessment = evaluate_lesson_staleness(tx, tenant, project, lesson_id).await?;
    if let Some(reason) = explicit_counterexample {
        let entry = format!("explicit_counterexample:{}", reason.trim());
        if !assessment.reasons.contains(&entry) {
            assessment.reasons.push(entry);
        }
        assessment.stale = true;
        assessment.reason = Some(truncate_utf8(&assessment.reasons.join("; "), 2048));
    }
    if assessment.stale {
        let stored_reason = assessment
            .reason
            .clone()
            .unwrap_or_else(|| "recheck_required".to_owned());
        tx.execute(
            "UPDATE awr_team.lessons
                SET recheck_required=TRUE,
                    recheck_reason=$4,
                    paused_at=COALESCE(paused_at, clock_timestamp()),
                    updated_at=clock_timestamp()
              WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND status='active'",
            &[&tenant, &project, &lesson_id, &stored_reason],
        )
        .await?;
    }
    Ok(assessment)
}

/// Explicitly reconfirm a paused/stale lesson (author or authorized reviewer/supervisor),
/// optionally replacing its `content_json`, clearing `recheck_required` and `paused_at`,
/// refreshing `confirmed_at`, and incrementing `lessons.version`.
pub async fn reconfirm_lesson(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    lesson_id: &str,
    expected_lesson_version: i64,
    actor_person_id: &str,
    is_authorized_reviewer: bool,
    updated_content: Option<Value>,
) -> PgResult<Value> {
    if !identity(lesson_id) || expected_lesson_version <= 0 || !identity(actor_person_id) {
        return Err(invalid());
    }
    if let Some(ref c) = updated_content {
        let parsed: Content = serde_json::from_value(c.clone()).map_err(|_| invalid())?;
        parsed.validate()?;
    }
    let row = tx
        .query_opt(
            "SELECT author_person_id, stage, status, version, promoted_rule_ref
             FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR UPDATE",
            &[&tenant, &project, &lesson_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let author: String = row.get(0);
    let stage: String = row.get(1);
    let status: String = row.get(2);
    let version: i64 = row.get(3);
    let promoted_rule_ref: Option<String> = row.get(4);

    if author != actor_person_id && !is_authorized_reviewer {
        return Err(PgError::Forbidden);
    }
    if status != "active"
        || !matches!(stage.as_str(), "project" | "team_rule")
        || version != expected_lesson_version
        || version == i64::MAX
    {
        return Err(PgError::PreconditionsChanged);
    }

    tx.execute(
        "UPDATE awr_team.lessons
            SET content_json=COALESCE($4, content_json),
                confirmed_at=clock_timestamp(),
                recheck_required=FALSE,
                recheck_reason=NULL,
                paused_at=NULL,
                version=version+1,
                updated_at=clock_timestamp()
          WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&tenant, &project, &lesson_id, &updated_content],
    )
    .await?;

    Ok(json!({
        "lesson_id": lesson_id,
        "lesson_version": (version + 1).to_string(),
        "stage": stage,
        "status": status,
        "recheck_required": false,
        "hard_constraint_enforced": stage == "team_rule" && promoted_rule_ref.is_some(),
        "original_words_provenance": "recorded_by_authors_agent",
        "execution_authorized": false
    }))
}

// ---------------------------------------------------------------------------
// Rule-Publication Gate on lesson.promote
// ---------------------------------------------------------------------------

/// Verify that `published_rule_digest` exists in an activated source snapshot
/// (either as a snapshot `manifest_digest`, a verified file digest inside
/// `source_ref_json.files`, or the SHA-256 of a published `work_contracts.hard_rules` entry)
/// before linking `promoted_rule_ref` and marking `hard_constraint_enforced = true`.
pub async fn link_promoted_rule(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    lesson_id: &str,
    published_rule_digest: &str,
) -> PgResult<PromotedRuleLinkReceipt> {
    if !identity(lesson_id) || !digest(published_rule_digest) {
        return Err(invalid());
    }
    let row = tx
        .query_opt(
            "SELECT stage, status, version
             FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR UPDATE",
            &[&tenant, &project, &lesson_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let stage: String = row.get(0);
    let status: String = row.get(1);
    let version: i64 = row.get(2);
    if status != "active" || stage != "team_rule" || version == i64::MAX {
        return Err(PgError::PreconditionsChanged);
    }

    // Verify published_rule_digest is present in an activated source snapshot for this project.
    let snapshots = tx
        .query(
            "SELECT s.id, s.manifest_digest, s.source_ref_json
             FROM awr_team.source_snapshots s
             WHERE s.tenant_id=$1 AND s.project_id=$2
               AND (
                   s.id = (SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2)
                   OR EXISTS (
                       SELECT 1 FROM awr_team.source_proposals sp
                       WHERE sp.tenant_id=s.tenant_id
                         AND sp.project_id=s.project_id
                         AND sp.candidate_snapshot_id=s.id
                         AND sp.state='activated'
                   )
               )",
            &[&tenant, &project],
        )
        .await?;

    let mut verified_snapshot_ids = Vec::new();
    let mut found = false;
    for snap in snapshots {
        let snap_id: String = snap.get(0);
        let manifest_digest: String = snap.get(1);
        let source_ref: Value = snap.get(2);
        verified_snapshot_ids.push(snap_id);
        if manifest_digest == published_rule_digest {
            found = true;
            break;
        }
        if let Some(files) = source_ref.get("files").and_then(Value::as_array) {
            for file in files {
                let computed = file
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|t| sha256_hex(t.as_bytes()));
                let recorded = file.get("sha256").and_then(Value::as_str);
                let effective = match (computed.as_deref(), recorded) {
                    (Some(c), Some(r)) if !r.is_empty() && c != r => continue,
                    (Some(c), _) => Some(c),
                    (None, Some(r)) if !r.is_empty() => Some(r),
                    _ => None,
                };
                if effective == Some(published_rule_digest) {
                    found = true;
                    break;
                }
            }
            if found {
                break;
            }
        }
    }

    if !found && !verified_snapshot_ids.is_empty() {
        let contracts = tx
            .query(
                "SELECT contract_json->'hard_rules'
                 FROM awr_team.work_contracts
                 WHERE tenant_id=$1 AND project_id=$2
                   AND snapshot_id = ANY($3)
                   AND scope_id='main'",
                &[&tenant, &project, &verified_snapshot_ids],
            )
            .await?;
        for row in contracts {
            if let Some(rules) = row
                .get::<_, Option<Value>>(0)
                .and_then(|v| v.as_array().cloned())
            {
                for rule in rules {
                    if let Some(rule_text) = rule.as_str() {
                        if sha256_hex(rule_text.as_bytes()) == published_rule_digest {
                            found = true;
                            break;
                        }
                    }
                }
            }
            if found {
                break;
            }
        }
    }

    if !found {
        return Err(PgError::PreconditionsChanged);
    }

    tx.execute(
        "UPDATE awr_team.lessons
            SET promoted_rule_ref=$4,
                version=version+1,
                updated_at=clock_timestamp()
          WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&tenant, &project, &lesson_id, &published_rule_digest],
    )
    .await?;

    Ok(PromotedRuleLinkReceipt {
        lesson_id: lesson_id.to_owned(),
        lesson_version: version + 1,
        stage,
        promoted_rule_ref: published_rule_digest.to_owned(),
        hard_constraint_enforced: true,
    })
}

// ---------------------------------------------------------------------------
// Stage 1-4 PPD-031/032 Verifiable Offer Token, Delivery, Engagement & Outcomes
// ---------------------------------------------------------------------------

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut padded = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        padded[..32].copy_from_slice(&digest);
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= padded[i];
        opad[i] ^= padded[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    format!("{:x}", outer.finalize())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn offer_signing_key(tenant_id: &str, project_id: &str, coordinator_epoch: &str) -> Vec<u8> {
    let secret = std::env::var("AWR_LESSON_OFFER_SECRET")
        .unwrap_or_else(|_| "awr-lesson-offer-default-domain-v1".to_owned());
    let material =
        format!("awr-lesson-offer-key-v1|{secret}|{tenant_id}|{project_id}|{coordinator_epoch}");
    Sha256::digest(material.as_bytes()).to_vec()
}

fn offer_canonical_payload(claims: &LessonOfferTokenClaims) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "domain": "awr-lesson-offer-v1",
        "tenant_id": claims.tenant_id,
        "project_id": claims.project_id,
        "reader_person_id": claims.reader_person_id,
        "work_id": claims.work_id,
        "lesson_id": claims.lesson_id,
        "lesson_version": claims.lesson_version,
        "context_hash": claims.context_hash,
        "expires_at_unix_ms": claims.expires_at_unix_ms,
    }))
    .expect("canonical offer claims serialize cleanly")
}

/// Mint a read-only HMAC-SHA256 verifiable offer token binding tenant, project,
/// reader identity, work, lesson version, context hash, and expiry.
pub fn mint_lesson_offer_token(claims: &LessonOfferTokenClaims, coordinator_epoch: &str) -> String {
    let key = offer_signing_key(&claims.tenant_id, &claims.project_id, coordinator_epoch);
    let payload = offer_canonical_payload(claims);
    let mac = hmac_sha256_hex(&key, &payload);
    format!(
        "awr_offer_v1.{}.{}.{}",
        claims.expires_at_unix_ms, claims.context_hash, mac
    )
}

/// Verify an offer token's HMAC signature, identity/work/version bindings, and expiry.
#[allow(clippy::too_many_arguments)]
pub fn verify_lesson_offer_token(
    offer_token: &str,
    tenant_id: &str,
    project_id: &str,
    coordinator_epoch: &str,
    reader_person_id: &str,
    work_id: &str,
    lesson_id: &str,
    lesson_version: i64,
    now_unix_ms: i64,
) -> PgResult<LessonOfferTokenClaims> {
    let mut parts = offer_token.split('.');
    let prefix = parts.next().ok_or(PgError::Forbidden)?;
    let expires_str = parts.next().ok_or(PgError::Forbidden)?;
    let context_hash = parts.next().ok_or(PgError::Forbidden)?;
    let mac_hex = parts.next().ok_or(PgError::Forbidden)?;
    if prefix != "awr_offer_v1"
        || parts.next().is_some()
        || !digest(context_hash)
        || !digest(mac_hex)
    {
        return Err(PgError::Forbidden);
    }
    let expires_at_unix_ms: i64 = expires_str.parse().map_err(|_| PgError::Forbidden)?;
    let claims = LessonOfferTokenClaims {
        tenant_id: tenant_id.to_owned(),
        project_id: project_id.to_owned(),
        reader_person_id: reader_person_id.to_owned(),
        work_id: work_id.to_owned(),
        lesson_id: lesson_id.to_owned(),
        lesson_version,
        context_hash: context_hash.to_owned(),
        expires_at_unix_ms,
    };
    let key = offer_signing_key(tenant_id, project_id, coordinator_epoch);
    let expected_mac = hmac_sha256_hex(&key, &offer_canonical_payload(&claims));
    if !constant_time_eq(mac_hex.as_bytes(), expected_mac.as_bytes()) {
        return Err(PgError::Forbidden);
    }
    if now_unix_ms > expires_at_unix_ms {
        return Err(PgError::PreconditionsChanged);
    }
    Ok(claims)
}

fn engagement_from_row(row: &tokio_postgres::Row) -> PgResult<LessonEngagementRecord> {
    let disposition_raw: String = row.get("disposition");
    let history_val: Value = row.get("revision_history_json");
    let revision_history = history_val.as_array().cloned().unwrap_or_default();
    Ok(LessonEngagementRecord {
        work_id: row.get("work_id"),
        lesson_id: row.get("lesson_id"),
        lesson_version: row.get("lesson_version"),
        offer_token_digest: row.get("offer_token_digest"),
        delivered_at_unix_ms: row.get("delivered_at_unix_ms"),
        delivered_by_actor_id: row.get("delivered_by_actor_id"),
        disposition: LessonEngagementDisposition::parse(&disposition_raw)?,
        action_ref: row.get("action_ref"),
        note: row.get("note"),
        revision_history,
        outcome_status: row.get("outcome_status"),
        outcome_ref: row.get("outcome_ref"),
        outcome_version: row.get("outcome_version"),
        updated_at_unix_ms: row.get("updated_at_unix_ms"),
    })
}

/// Stage 2 (`delivered`): verify the time-bound `offer_token` (signature, expiry,
/// identity/work/lesson_version binding) and active non-revoked non-stale lesson status,
/// then record/deduplicate delivery in `awr_team.lesson_engagements`.
#[allow(clippy::too_many_arguments)]
pub async fn record_lesson_delivery(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    reader_person_id: &str,
    delivered_by_actor_id: &str,
    offer_token: &str,
    work_id: &str,
    lesson_id: &str,
    lesson_version: i64,
) -> PgResult<LessonEngagementRecord> {
    if !identity(reader_person_id)
        || !identity(delivered_by_actor_id)
        || !identity(work_id)
        || !identity(lesson_id)
        || lesson_version <= 0
    {
        return Err(invalid());
    }
    let proj = tx
        .query_opt(
            "SELECT coordinator_epoch, (extract(epoch FROM clock_timestamp())*1000)::bigint
             FROM awr_team.projects
             WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &project],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let epoch: String = proj.get(0);
    let now_ms: i64 = proj.get(1);

    verify_lesson_offer_token(
        offer_token,
        tenant,
        project,
        &epoch,
        reader_person_id,
        work_id,
        lesson_id,
        lesson_version,
        now_ms,
    )?;

    // Reject revoked, candidate, version-drifted, or stale lessons immediately.
    let lesson = tx
        .query_opt(
            "SELECT stage, status, version, content_json, recheck_required, recheck_reason,
                    (extract(epoch FROM confirmed_at)*1000)::bigint,
                    (extract(epoch FROM updated_at)*1000)::bigint
             FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3
             FOR SHARE",
            &[&tenant, &project, &lesson_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let stage: String = lesson.get(0);
    let status: String = lesson.get(1);
    let current_version: i64 = lesson.get(2);
    let content_json: Value = lesson.get(3);
    let persisted_recheck: bool = lesson.get(4);
    let persisted_recheck_reason: Option<String> = lesson.get(5);
    let confirmed_at_ms: Option<i64> = lesson.get(6);
    let updated_at_ms: i64 = lesson.get(7);

    if status != "active"
        || !matches!(stage.as_str(), "project" | "team_rule")
        || current_version != lesson_version
        || persisted_recheck
    {
        return Err(PgError::PreconditionsChanged);
    }
    let active_docs = active_source_digests(tx, tenant, project).await?;
    let staleness = evaluate_lesson_content_staleness(
        tx,
        tenant,
        project,
        lesson_id,
        current_version,
        &content_json,
        persisted_recheck,
        persisted_recheck_reason.as_deref(),
        confirmed_at_ms,
        updated_at_ms,
        &active_docs,
    )
    .await?;
    if staleness.stale {
        return Err(PgError::PreconditionsChanged);
    }

    let token_digest = sha256_hex(offer_token.as_bytes());
    let row = tx
        .query_one(
            "INSERT INTO awr_team.lesson_engagements(
                tenant_id, project_id, work_id, lesson_id, lesson_version,
                offer_token_digest, delivered_at, delivered_by_actor_id,
                disposition, outcome_status, updated_at
             )
             VALUES ($1,$2,$3,$4,$5,$6,clock_timestamp(),$7,'delivered','pending',clock_timestamp())
             ON CONFLICT (tenant_id, project_id, work_id, lesson_id, lesson_version)
             DO UPDATE SET
                offer_token_digest = COALESCE(awr_team.lesson_engagements.offer_token_digest, EXCLUDED.offer_token_digest),
                delivered_at = COALESCE(awr_team.lesson_engagements.delivered_at, clock_timestamp()),
                delivered_by_actor_id = COALESCE(awr_team.lesson_engagements.delivered_by_actor_id, EXCLUDED.delivered_by_actor_id),
                updated_at = clock_timestamp()
             RETURNING
                work_id, lesson_id, lesson_version, offer_token_digest,
                (extract(epoch FROM delivered_at)*1000)::bigint AS delivered_at_unix_ms,
                delivered_by_actor_id, disposition, action_ref, note,
                revision_history_json, outcome_status, outcome_ref, outcome_version,
                (extract(epoch FROM updated_at)*1000)::bigint AS updated_at_unix_ms",
            &[
                &tenant,
                &project,
                &work_id,
                &lesson_id,
                &lesson_version,
                &token_digest,
                &delivered_by_actor_id,
            ],
        )
        .await?;
    engagement_from_row(&row)
}

/// Stage 3 (`adopted` | `adjusted` | `not_applicable`): record caller disposition on a
/// work item, deduplicating strictly per `(work_id, lesson_id, lesson_version)` while
/// appending prior dispositions into `revision_history_json`.
#[allow(clippy::too_many_arguments)]
pub async fn record_lesson_engagement(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    lesson_id: &str,
    lesson_version: i64,
    disposition: LessonEngagementDisposition,
    action_ref: Option<&str>,
    note: Option<&str>,
) -> PgResult<LessonEngagementRecord> {
    if !identity(work_id)
        || !identity(lesson_id)
        || lesson_version <= 0
        || disposition == LessonEngagementDisposition::Delivered
    {
        return Err(invalid());
    }
    if let Some(a) = action_ref {
        if !text(a, 256) {
            return Err(invalid());
        }
    }
    if let Some(n) = note {
        if !text(n, 2048) {
            return Err(invalid());
        }
    }

    // Lock the lesson row FIRST (matching the canonical lessons -> engagements
    // lock order) before validating status, version, persisted pause state, and
    // live staleness so concurrent threshold pauses or revocations serialize cleanly.
    let lesson = tx
        .query_opt(
            "SELECT stage, status, version, recheck_required, recheck_reason, content_json,
                    (extract(epoch FROM confirmed_at)*1000)::bigint,
                    (extract(epoch FROM updated_at)*1000)::bigint
             FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3
             FOR UPDATE",
            &[&tenant, &project, &lesson_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;
    let stage: String = lesson.get(0);
    let status: String = lesson.get(1);
    let current_version: i64 = lesson.get(2);
    let recheck_required: bool = lesson.get(3);
    let recheck_reason: Option<String> = lesson.get(4);
    let content_json: Value = lesson.get(5);
    let confirmed_at_ms: Option<i64> = lesson.get(6);
    let updated_at_ms: i64 = lesson.get(7);

    if status != "active"
        || !matches!(stage.as_str(), "project" | "team_rule")
        || current_version != lesson_version
    {
        return Err(PgError::PreconditionsChanged);
    }
    if disposition != LessonEngagementDisposition::NotApplicable {
        let active_docs = active_source_digests(tx, tenant, project).await?;
        let live = evaluate_lesson_content_staleness(
            tx,
            tenant,
            project,
            lesson_id,
            current_version,
            &content_json,
            recheck_required,
            recheck_reason.as_deref(),
            confirmed_at_ms,
            updated_at_ms,
            &active_docs,
        )
        .await?;
        if recheck_required || live.stale {
            return Err(PgError::PreconditionsChanged);
        }
    }

    let existing = tx
        .query_opt(
            "SELECT disposition, action_ref, note, revision_history_json, outcome_status,
                    (extract(epoch FROM updated_at)*1000)::bigint
             FROM awr_team.lesson_engagements
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
               AND lesson_id=$4 AND lesson_version=$5
             FOR UPDATE",
            &[&tenant, &project, &work_id, &lesson_id, &lesson_version],
        )
        .await?;

    let new_outcome = if disposition == LessonEngagementDisposition::NotApplicable {
        "not_adopted"
    } else {
        "pending"
    };

    let row = if let Some(prev) = existing {
        let prev_disp: String = prev.get(0);
        let prev_action_ref: Option<String> = prev.get(1);
        let prev_note: Option<String> = prev.get(2);
        let mut history: Vec<Value> = prev
            .get::<_, Value>(3)
            .as_array()
            .cloned()
            .unwrap_or_default();
        let prev_outcome: String = prev.get(4);
        let prev_updated_ms: i64 = prev.get(5);
        history.push(json!({
            "disposition": prev_disp,
            "action_ref": prev_action_ref,
            "note": prev_note,
            "outcome_status": prev_outcome,
            "recorded_at_unix_ms": prev_updated_ms,
        }));
        let history_json = Value::Array(history);
        tx.query_one(
            "UPDATE awr_team.lesson_engagements
                SET disposition=$6,
                    action_ref=$7,
                    note=$8,
                    revision_history_json=$9,
                    outcome_status=$10,
                    outcome_ref=CASE WHEN $10='not_adopted' THEN NULL ELSE outcome_ref END,
                    outcome_version=CASE WHEN $10='not_adopted' THEN NULL ELSE outcome_version END,
                    updated_at=clock_timestamp()
              WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                AND lesson_id=$4 AND lesson_version=$5
             RETURNING
                work_id, lesson_id, lesson_version, offer_token_digest,
                (extract(epoch FROM delivered_at)*1000)::bigint AS delivered_at_unix_ms,
                delivered_by_actor_id, disposition, action_ref, note,
                revision_history_json, outcome_status, outcome_ref, outcome_version,
                (extract(epoch FROM updated_at)*1000)::bigint AS updated_at_unix_ms",
            &[
                &tenant,
                &project,
                &work_id,
                &lesson_id,
                &lesson_version,
                &disposition.as_str(),
                &action_ref,
                &note,
                &history_json,
                &new_outcome,
            ],
        )
        .await?
    } else {
        tx.query_one(
            "INSERT INTO awr_team.lesson_engagements(
                tenant_id, project_id, work_id, lesson_id, lesson_version,
                disposition, action_ref, note, revision_history_json,
                outcome_status, updated_at
             )
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'[]'::jsonb,$9,clock_timestamp())
             RETURNING
                work_id, lesson_id, lesson_version, offer_token_digest,
                (extract(epoch FROM delivered_at)*1000)::bigint AS delivered_at_unix_ms,
                delivered_by_actor_id, disposition, action_ref, note,
                revision_history_json, outcome_status, outcome_ref, outcome_version,
                (extract(epoch FROM updated_at)*1000)::bigint AS updated_at_unix_ms",
            &[
                &tenant,
                &project,
                &work_id,
                &lesson_id,
                &lesson_version,
                &disposition.as_str(),
                &action_ref,
                &note,
                &new_outcome,
            ],
        )
        .await?
    };

    if disposition == LessonEngagementDisposition::NotApplicable {
        let _ = persist_lesson_staleness_check(tx, tenant, project, lesson_id, None).await?;
    }

    engagement_from_row(&row)
}

/// Stage 4 (`outcome` on `work.complete`): bind completion outcome strictly to
/// `adopted` and `adjusted` engagements. `delivered`-only rows are never upgraded,
/// preserving the PPD-032 separation between offer/delivery and verified adoption.
pub(crate) async fn attribute_completion_outcome(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    receipt_id: &str,
    contract_hash: &str,
) -> PgResult<u64> {
    tx.execute(
        "UPDATE awr_team.lesson_engagements
            SET outcome_status='completed',
                outcome_ref=$4,
                outcome_version=$5,
                updated_at=clock_timestamp()
          WHERE tenant_id=$1
            AND project_id=$2
            AND work_id=$3
            AND disposition IN ('adopted', 'adjusted')",
        &[&tenant, &project, &work_id, &receipt_id, &contract_hash],
    )
    .await
    .map_err(PgError::from)
}

/// Stage 4 (`outcome` on `review.return` / `work.rework`): mark `adopted` and
/// `adjusted` engagements on that work as `reworked` bound to the review round.
pub(crate) async fn attribute_rework_outcome(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    work_id: &str,
    round_id: &str,
    contract_hash: &str,
) -> PgResult<u64> {
    tx.execute(
        "UPDATE awr_team.lesson_engagements
            SET outcome_status='reworked',
                outcome_ref=$4,
                outcome_version=$5,
                updated_at=clock_timestamp()
          WHERE tenant_id=$1
            AND project_id=$2
            AND work_id=$3
            AND disposition IN ('adopted', 'adjusted')",
        &[&tenant, &project, &work_id, &round_id, &contract_hash],
    )
    .await
    .map_err(PgError::from)
}

// ---------------------------------------------------------------------------
// Cross-Project Redacted Export Skeleton
// ---------------------------------------------------------------------------

fn sanitize_cross_project_text(input: &str, forbidden_literals: &[&str]) -> String {
    // 1. Strip fenced code blocks (```...``` and ~~~...~~~).
    let without_fences = strip_fenced_blocks(input, "```");
    let without_fences = strip_fenced_blocks(&without_fences, "~~~");

    // 2. Strip inline backtick code spans (`...`).
    let without_inline = strip_inline_backticks(&without_fences);

    // 3. Process line-by-line to redact chat/transcript lines and customer/identifier fields.
    let mut lines = Vec::new();
    for raw_line in without_inline.lines() {
        let trimmed = raw_line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if is_chat_transcript_line(&lower) {
            lines.push("[REDACTED_CHAT]".to_owned());
            continue;
        }
        let mut line = redact_identifiers_in_line(raw_line);
        for lit in forbidden_literals {
            if !lit.is_empty() && lit.len() >= 2 {
                line = line.replace(lit, "[REDACTED_IDENTIFIER]");
            }
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn strip_fenced_blocks(input: &str, delimiter: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(delimiter) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + delimiter.len()..];
        if let Some(end) = after_open.find(delimiter) {
            out.push_str("[REDACTED_CODE_BLOCK]");
            rest = &after_open[end + delimiter.len()..];
        } else {
            out.push_str("[REDACTED_CODE_BLOCK]");
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn strip_inline_backticks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if ch == '`' {
            let mut closed = false;
            for (_, inner_ch) in chars.by_ref() {
                if inner_ch == '`' {
                    closed = true;
                    break;
                }
            }
            if closed {
                out.push_str("[REDACTED_CODE]");
            } else {
                out.push_str("[REDACTED_CODE]");
                break;
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_chat_transcript_line(lower_trimmed: &str) -> bool {
    const CHAT_PREFIXES: &[&str] = &[
        "user:",
        "assistant:",
        "human:",
        "system:",
        "agent:",
        "chat:",
        "slack:",
        "transcript:",
        "[chat]",
        "[slack]",
        "dm:",
    ];
    if CHAT_PREFIXES.iter().any(|p| lower_trimmed.starts_with(p)) {
        return true;
    }
    if lower_trimmed.starts_with('@') && lower_trimmed.contains(':') {
        return true;
    }
    false
}

fn redact_identifiers_in_line(line: &str) -> String {
    // Redact labeled customer/client/account/id key-value spans first.
    const LABELED_PREFIXES: &[&str] = &[
        "customer:",
        "customer=",
        "customer ",
        "client:",
        "client=",
        "account:",
        "account=",
        "work_id:",
        "work_id=",
        "session_id:",
        "session_id=",
        "author_person_id:",
        "author_person_id=",
        "person_id:",
        "person_id=",
    ];
    let lower = line.to_ascii_lowercase();
    for label in LABELED_PREFIXES {
        if let Some(pos) = lower.find(label) {
            let before = &line[..pos];
            let after_label = &line[pos + label.len()..];
            // Strip up to punctuation boundary or end of line.
            let stop = after_label
                .find([',', ';', ')', ']', '\n'])
                .unwrap_or(after_label.len());
            let tail = &after_label[stop..];
            let rebuilt = format!("{before}[REDACTED_IDENTIFIER]{tail}");
            return redact_identifiers_in_line(&rebuilt);
        }
    }

    // Token-level redaction for emails, URLs, explicit IDs, and corporate customer names.
    let tokens: Vec<&str> = line.split(' ').collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let trimmed =
            tok.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '(' | ')' | '"' | '\''));
        let lower_tok = trimmed.to_ascii_lowercase();
        let next_lower = tokens
            .get(i + 1)
            .map(|t| {
                t.trim_matches(|c: char| {
                    matches!(c, ',' | '.' | ';' | ':' | '(' | ')' | '"' | '\'')
                })
                .to_ascii_lowercase()
            })
            .unwrap_or_default();

        if matches!(
            next_lower.as_str(),
            "corp" | "inc" | "llc" | "ltd" | "gmbh" | "co" | "bank"
        ) && !trimmed.is_empty()
        {
            out.push("[REDACTED_IDENTIFIER]".to_owned());
            i += 2;
            continue;
        }
        if (trimmed.contains('@') && trimmed.contains('.'))
            || lower_tok.starts_with("http://")
            || lower_tok.starts_with("https://")
            || lower_tok.starts_with("cus_")
            || lower_tok.starts_with("cust_")
            || lower_tok.starts_with("acct_")
            || lower_tok.starts_with("sess_")
            || lower_tok.starts_with("work_")
            || lower_tok.starts_with("person_")
        {
            out.push("[REDACTED_IDENTIFIER]".to_owned());
        } else {
            out.push(tok.to_owned());
        }
        i += 1;
    }
    out.join(" ")
}

/// Strictly redact a lesson into a cross-project transferable JSON object stripped of
/// `work_id`, `session_id`, `author_person_id`, raw code blocks, chat logs, and customer names.
pub fn redact_lesson_content_for_cross_project(
    content_json: &Value,
    source_project_id: &str,
    work_id: &str,
    session_id: &str,
    author_person_id: &str,
    recorded_by_actor_id: &str,
    recorded_by_client_id: &str,
) -> PgResult<Value> {
    let parsed: Content = serde_json::from_value(content_json.clone()).map_err(|_| invalid())?;
    let forbidden = [
        source_project_id,
        work_id,
        session_id,
        author_person_id,
        recorded_by_actor_id,
        recorded_by_client_id,
    ];
    let title = sanitize_cross_project_text(&parsed.title, &forbidden);
    let guidance_summary = sanitize_cross_project_text(&parsed.original_words, &forbidden);
    let when_to_use = sanitize_cross_project_text(&parsed.when_to_use, &forbidden);
    let not_applicable = sanitize_cross_project_text(&parsed.not_applicable, &forbidden);
    let observed_result = sanitize_cross_project_text(&parsed.observed_result, &forbidden);
    let task_tags: Vec<String> = parsed
        .scope
        .task_tags
        .iter()
        .map(|tag| sanitize_cross_project_text(tag, &forbidden))
        .filter(|tag| !tag.contains("[REDACTED_"))
        .collect();

    Ok(json!({
        "title": title,
        "guidance_summary": guidance_summary,
        "when_to_use": when_to_use,
        "not_applicable": not_applicable,
        "observed_result": observed_result,
        "task_tags": task_tags,
        "redacted": true,
        "executable": false,
        "grants_authority": false,
        "material_kind": "cross_project_redacted_lesson",
        "use_for_personnel_evaluation": false,
    }))
}

/// Export an active, confirmed, non-stale lesson into a target project under an explicit
/// pilot grant with strict redaction and expiry.
#[allow(clippy::too_many_arguments)]
pub async fn export_redacted_lesson(
    tx: &Transaction<'_>,
    tenant: &str,
    source_project: &str,
    target_project: &str,
    grant_id: &str,
    lesson_id: &str,
    expires_at_unix_ms: i64,
) -> PgResult<CrossProjectLessonExport> {
    if !identity(source_project)
        || !identity(target_project)
        || source_project == target_project
        || !identity(grant_id)
        || !identity(lesson_id)
        || expires_at_unix_ms <= 0
    {
        return Err(invalid());
    }
    let now_ms: i64 = tx
        .query_one(
            "SELECT (extract(epoch FROM clock_timestamp())*1000)::bigint",
            &[],
        )
        .await?
        .get(0);
    if expires_at_unix_ms <= now_ms {
        return Err(invalid());
    }

    let row = tx
        .query_opt(
            "SELECT work_id, session_id, author_person_id, recorded_by_actor_id,
                    recorded_by_client_id, content_json, stage, status, version,
                    recheck_required, recheck_reason,
                    (extract(epoch FROM confirmed_at)*1000)::bigint,
                    (extract(epoch FROM updated_at)*1000)::bigint
             FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &source_project, &lesson_id],
        )
        .await?
        .ok_or(PgError::Forbidden)?;

    let work_id: String = row.get(0);
    let session_id: String = row.get(1);
    let author_person_id: String = row.get(2);
    let recorded_by_actor_id: String = row.get(3);
    let recorded_by_client_id: String = row.get(4);
    let content_json: Value = row.get(5);
    let stage: String = row.get(6);
    let status: String = row.get(7);
    let lesson_version: i64 = row.get(8);
    let persisted_recheck: bool = row.get(9);
    let persisted_recheck_reason: Option<String> = row.get(10);
    let confirmed_at_ms: Option<i64> = row.get(11);
    let updated_at_ms: i64 = row.get(12);

    if status != "active" || !matches!(stage.as_str(), "project" | "team_rule") || persisted_recheck
    {
        return Err(PgError::PreconditionsChanged);
    }

    let active_docs = active_source_digests(tx, tenant, source_project).await?;
    let staleness = evaluate_lesson_content_staleness(
        tx,
        tenant,
        source_project,
        lesson_id,
        lesson_version,
        &content_json,
        persisted_recheck,
        persisted_recheck_reason.as_deref(),
        confirmed_at_ms,
        updated_at_ms,
        &active_docs,
    )
    .await?;
    if staleness.stale {
        return Err(PgError::PreconditionsChanged);
    }

    let redacted = redact_lesson_content_for_cross_project(
        &content_json,
        source_project,
        &work_id,
        &session_id,
        &author_person_id,
        &recorded_by_actor_id,
        &recorded_by_client_id,
    )?;

    let export_id = crate::tx::new_id();
    let expires_secs = (expires_at_unix_ms as f64) / 1000.0;
    let inserted = tx
        .query_one(
            "INSERT INTO awr_team.lesson_cross_project_exports(
                export_id, tenant_id, source_project_id, target_project_id,
                grant_id, source_lesson_version, redacted_content_json, expires_at
             )
             VALUES ($1,$2,$3,$4,$5,$6,$7,to_timestamp($8))
             RETURNING
                (extract(epoch FROM expires_at)*1000)::bigint,
                (extract(epoch FROM created_at)*1000)::bigint",
            &[
                &export_id,
                &tenant,
                &source_project,
                &target_project,
                &grant_id,
                &lesson_version,
                &redacted,
                &expires_secs,
            ],
        )
        .await?;

    Ok(CrossProjectLessonExport {
        export_id,
        source_project_id: source_project.to_owned(),
        target_project_id: target_project.to_owned(),
        grant_id: grant_id.to_owned(),
        source_lesson_version: lesson_version,
        redacted_content: redacted,
        expires_at_unix_ms: inserted.get(0),
        revoked_at_unix_ms: None,
        revocation_reason: None,
        created_at_unix_ms: inserted.get(1),
    })
}

/// Read cross-project redacted exports in a target project.
/// Fails closed with silence (returns empty list) whenever no valid active, non-revoked,
/// non-expired grant matches — NEVER hinting whether any export exists.
pub async fn read_cross_project_exports(
    tx: &Transaction<'_>,
    tenant: &str,
    target_project: &str,
    grant_id: Option<&str>,
) -> PgResult<Vec<CrossProjectLessonExportView>> {
    let Some(grant) = grant_id.filter(|g| identity(g)) else {
        return Ok(Vec::new());
    };
    let rows = tx
        .query(
            "SELECT export_id, target_project_id, grant_id, source_lesson_version,
                    redacted_content_json,
                    (extract(epoch FROM expires_at)*1000)::bigint,
                    (extract(epoch FROM created_at)*1000)::bigint
             FROM awr_team.lesson_cross_project_exports
             WHERE tenant_id=$1
               AND target_project_id=$2
               AND grant_id=$3
               AND revoked_at IS NULL
               AND expires_at > clock_timestamp()
             ORDER BY created_at DESC, export_id ASC",
            &[&tenant, &target_project, &grant],
        )
        .await?;

    Ok(rows
        .into_iter()
        .map(|row| CrossProjectLessonExportView {
            export_id: row.get(0),
            target_project_id: row.get(1),
            grant_id: row.get(2),
            source_lesson_version: row.get(3),
            redacted_content: row.get(4),
            expires_at_unix_ms: row.get(5),
            created_at_unix_ms: row.get(6),
        })
        .collect())
}

/// Immediately revoke a cross-project export from its source project, halting all target reads.
pub async fn revoke_cross_project_export(
    tx: &Transaction<'_>,
    tenant: &str,
    source_project: &str,
    export_id: &str,
    revocation_reason: Option<&str>,
) -> PgResult<CrossProjectExportRevocationReceipt> {
    if !identity(source_project) || !identity(export_id) {
        return Err(invalid());
    }
    if let Some(reason) = revocation_reason {
        if !text(reason, 2048) {
            return Err(invalid());
        }
    }
    let row = tx
        .query_opt(
            "UPDATE awr_team.lesson_cross_project_exports
                SET revoked_at = COALESCE(revoked_at, clock_timestamp()),
                    revocation_reason = COALESCE(revocation_reason, $4)
              WHERE tenant_id=$1 AND source_project_id=$2 AND export_id=$3
             RETURNING export_id, (extract(epoch FROM revoked_at)*1000)::bigint, revocation_reason",
            &[&tenant, &source_project, &export_id, &revocation_reason],
        )
        .await?
        .ok_or(PgError::Forbidden)?;

    Ok(CrossProjectExportRevocationReceipt {
        export_id: row.get(0),
        revoked_at_unix_ms: row.get(1),
        revocation_reason: row.get(2),
    })
}

// ---------------------------------------------------------------------------
// WorkstreamCommandStore Convenience Methods for Lessons Governance
// ---------------------------------------------------------------------------

impl crate::WorkstreamCommandStore {
    pub async fn evaluate_lesson_staleness(
        &self,
        tenant: &str,
        project: &str,
        lesson_id: &str,
        explicit_counterexample: Option<&str>,
    ) -> PgResult<LessonStalenessAssessment> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;
        let assessment = persist_lesson_staleness_check(
            &tx,
            tenant,
            project,
            lesson_id,
            explicit_counterexample,
        )
        .await?;
        tx.commit().await?;
        Ok(assessment)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn reconfirm_lesson(
        &self,
        tenant: &str,
        project: &str,
        lesson_id: &str,
        expected_lesson_version: i64,
        actor_person_id: &str,
        is_authorized_reviewer: bool,
        updated_content: Option<Value>,
    ) -> PgResult<Value> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;
        let receipt = reconfirm_lesson(
            &tx,
            tenant,
            project,
            lesson_id,
            expected_lesson_version,
            actor_person_id,
            is_authorized_reviewer,
            updated_content,
        )
        .await?;
        tx.commit().await?;
        Ok(receipt)
    }

    pub async fn link_promoted_rule(
        &self,
        tenant: &str,
        project: &str,
        lesson_id: &str,
        published_rule_digest: &str,
    ) -> PgResult<PromotedRuleLinkReceipt> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;
        let receipt =
            link_promoted_rule(&tx, tenant, project, lesson_id, published_rule_digest).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_lesson_delivery(
        &self,
        tenant: &str,
        project: &str,
        reader_person_id: &str,
        delivered_by_actor_id: &str,
        offer_token: &str,
        work_id: &str,
        lesson_id: &str,
        lesson_version: i64,
    ) -> PgResult<LessonEngagementRecord> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;
        let record = record_lesson_delivery(
            &tx,
            tenant,
            project,
            reader_person_id,
            delivered_by_actor_id,
            offer_token,
            work_id,
            lesson_id,
            lesson_version,
        )
        .await?;
        tx.commit().await?;
        Ok(record)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_lesson_engagement(
        &self,
        tenant: &str,
        project: &str,
        work_id: &str,
        lesson_id: &str,
        lesson_version: i64,
        disposition: LessonEngagementDisposition,
        action_ref: Option<&str>,
        note: Option<&str>,
    ) -> PgResult<LessonEngagementRecord> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, project).await?;
        let record = record_lesson_engagement(
            &tx,
            tenant,
            project,
            work_id,
            lesson_id,
            lesson_version,
            disposition,
            action_ref,
            note,
        )
        .await?;
        tx.commit().await?;
        Ok(record)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn export_redacted_lesson(
        &self,
        tenant: &str,
        source_project: &str,
        target_project: &str,
        grant_id: &str,
        lesson_id: &str,
        expires_at_unix_ms: i64,
    ) -> PgResult<CrossProjectLessonExport> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, source_project).await?;
        let exported = export_redacted_lesson(
            &tx,
            tenant,
            source_project,
            target_project,
            grant_id,
            lesson_id,
            expires_at_unix_ms,
        )
        .await?;
        tx.commit().await?;
        Ok(exported)
    }

    pub async fn revoke_cross_project_export(
        &self,
        tenant: &str,
        source_project: &str,
        export_id: &str,
        revocation_reason: Option<&str>,
    ) -> PgResult<CrossProjectExportRevocationReceipt> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        crate::tx::bind_workstream_scope(&tx, tenant, source_project).await?;
        let receipt =
            revoke_cross_project_export(&tx, tenant, source_project, export_id, revocation_reason)
                .await?;
        tx.commit().await?;
        Ok(receipt)
    }
}

// ---------------------------------------------------------------------------
// Scoped Lesson Listing & Authorized Withdrawal Impact
// ---------------------------------------------------------------------------

/// Compute authorized withdrawal impact (list of works in caller-readable workstreams
/// that received/adopted/adjusted this lesson) for revoked lessons.
pub(crate) async fn authorized_withdrawal_impact(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    lesson_id: &str,
) -> PgResult<Vec<Value>> {
    let (streams, tasks, task_streams) = crate::workstream_read::visible_work_scope_for(auth);
    let rows = tx
        .query(
            "SELECT e.work_id, e.lesson_version, e.disposition, e.outcome_status
             FROM awr_team.lesson_engagements e
             JOIN awr_team.workstream_snapshot_ownership o
               ON o.tenant_id=e.tenant_id AND o.project_id=e.project_id
              AND o.snapshot_id=$3 AND o.scope_id='main' AND o.work_id=e.work_id
             WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.lesson_id=$4
               AND e.disposition IN ('delivered', 'adopted', 'adjusted')
               AND (
                   o.workstream_id = ANY($5)
                   OR EXISTS (
                       SELECT 1 FROM unnest($6::text[], $7::text[]) allowed(work_id, workstream_id)
                       WHERE allowed.work_id=e.work_id AND allowed.workstream_id=o.workstream_id
                   )
               )
             ORDER BY e.work_id ASC, e.lesson_version DESC",
            &[
                &tenant,
                &project,
                &auth.snapshot,
                &lesson_id,
                &streams,
                &tasks,
                &task_streams,
            ],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "work_id": row.get::<_, String>(0),
                "lesson_version": row.get::<_, i64>(1).to_string(),
                "disposition": row.get::<_, String>(2),
                "outcome_status": row.get::<_, String>(3),
            })
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn format_lesson_row(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    active_docs: &BTreeMap<String, String>,
    row: &tokio_postgres::Row,
) -> PgResult<Value> {
    let lesson_id: String = row.get("id");
    let work_id: String = row.get("work_id");
    let author_person_id: String = row.get("author_person_id");
    let source_session_id: String = row.get("session_id");
    let stage: String = row.get("stage");
    let status: String = row.get("status");
    let lesson_version: i64 = row.get("version");
    let content_json: Value = row.get("content_json");
    let created_at_ms: i64 = row.get("created_at_ms");
    let updated_at_ms: i64 = row.get("updated_at_ms");
    let confirmed_at_ms: Option<i64> = row.get("confirmed_at_ms");
    let persisted_recheck: bool = row.get("recheck_required");
    let persisted_recheck_reason: Option<String> = row.get("recheck_reason");
    let paused_at_ms: Option<i64> = row.get("paused_at_ms");
    let revocation_reason: Option<String> = row.get("revocation_reason");
    let promoted_rule_ref: Option<String> = row.get("promoted_rule_ref");
    let not_applicable_count: i64 = row.get("not_applicable_count");

    let active = status == "active";
    let (recheck_required, recheck_reason) = if active && stage != "candidate" {
        let assessment = evaluate_lesson_content_staleness(
            tx,
            tenant,
            project,
            &lesson_id,
            lesson_version,
            &content_json,
            persisted_recheck,
            persisted_recheck_reason.as_deref(),
            confirmed_at_ms,
            updated_at_ms,
            active_docs,
        )
        .await?;
        (assessment.stale, assessment.reason)
    } else {
        (persisted_recheck, persisted_recheck_reason)
    };

    let withdrawal_impact = if !active {
        authorized_withdrawal_impact(tx, tenant, project, auth, &lesson_id).await?
    } else {
        Vec::new()
    };

    let hard_constraint_enforced = active && stage == "team_rule" && promoted_rule_ref.is_some();

    Ok(json!({
        "lesson_id": lesson_id,
        "work_id": work_id,
        "author_person_id": author_person_id,
        "source_session_id": source_session_id,
        "stage": stage,
        "status": status,
        "lesson_version": lesson_version.to_string(),
        "content": if active { content_json } else { Value::Null },
        "created_at_unix_ms": created_at_ms,
        "updated_at_unix_ms": updated_at_ms,
        "confirmed_at_unix_ms": confirmed_at_ms,
        "recheck_required": recheck_required,
        "recheck_reason": recheck_reason,
        "paused_at_unix_ms": paused_at_ms,
        "revocation_reason": if active { None } else { revocation_reason },
        "promoted_rule_ref": promoted_rule_ref,
        "hard_constraint_enforced": hard_constraint_enforced,
        "withdrawal_impact": withdrawal_impact,
        "not_applicable_count": not_applicable_count,
        "use_for_personnel_evaluation": false,
        "original_words_provenance": "recorded_by_authors_agent"
    }))
}

/// Work-scoped reading shares command scope checks. A candidate benefits its author first;
/// withdrawal leaves only identity/state metadata on reads, clearing narrative and dependencies.
pub(crate) async fn records(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
    after: &str,
    limit: i64,
) -> PgResult<Vec<Value>> {
    let (bound, _) = work_binding(tx, tenant, project, auth, work).await?;
    crate::workstream_auth::authorize_query(
        auth,
        Some(bound.workstream_id),
        Some(work),
        "lessons.list",
    )?;
    // Selector-free navigation has covering read grants but no selected binding.
    // Resolve one for this task; explicit reads retain their already-selected grant.
    let scoped_reader = if auth.actor_kind == "agent" && auth.delegation_id.is_none() {
        Some(crate::delegation_auth::navigation_authority(
            auth,
            awr_team::Action::WorkRead,
            bound.workstream_id,
            work,
        )?)
    } else {
        None
    };
    let reader_person =
        reader_person(tx, tenant, project, scoped_reader.as_ref().unwrap_or(auth)).await?;
    let active_docs = active_source_digests(tx, tenant, project).await?;
    let rows = tx
        .query(
            "SELECT l.id,
                    l.work_id,
                    l.author_person_id,
                    l.session_id,
                    l.stage,
                    l.status,
                    l.version,
                    l.content_json,
                    (extract(epoch FROM l.created_at)*1000)::bigint AS created_at_ms,
                    (extract(epoch FROM l.updated_at)*1000)::bigint AS updated_at_ms,
                    (extract(epoch FROM l.confirmed_at)*1000)::bigint AS confirmed_at_ms,
                    l.recheck_required,
                    l.recheck_reason,
                    (extract(epoch FROM l.paused_at)*1000)::bigint AS paused_at_ms,
                    l.revocation_reason,
                    l.promoted_rule_ref,
                    (SELECT count(*) FROM awr_team.lesson_feedback f
                      WHERE f.tenant_id=l.tenant_id AND f.project_id=l.project_id
                        AND f.lesson_id=l.id) AS not_applicable_count
             FROM awr_team.lessons l
             WHERE l.tenant_id=$1 AND l.project_id=$2 AND l.work_id=$3 AND l.id>$4
               AND (l.stage<>'candidate' OR l.author_person_id=$5)
             ORDER BY l.id
             LIMIT $6",
            &[&tenant, &project, &work, &after, &reader_person, &limit],
        )
        .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(format_lesson_row(tx, tenant, project, auth, &active_docs, row).await?);
    }
    Ok(out)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content() -> Value {
        json!({"title":"Bounded retries","original_words":"  Keep the first result.\n",
            "when_to_use":"Retrying a write","not_applicable":"A fresh request","observed_result":"One effect",
            "scope":{"path_prefixes":["src/service"],"task_tags":["writes"]},
            "dependencies":{"documents":[{"path":"docs/contract.md","sha256":"a".repeat(64)}],"decision_ids":["decision-1"]}})
    }

    #[test]
    fn strict_format_preserves_words_and_rejects_forged_provenance() {
        let a = json!({"session_id":"s","expected_session_version":"1","content":content()});
        assert!(Action::parse("lesson.propose", a.clone()).is_ok());
        let parsed: Content = serde_json::from_value(content()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), content());
        for field in [
            "author_person_id",
            "person_id",
            "source_work_id",
            "source_session_id",
            "work_id",
        ] {
            let mut forged = a.clone();
            forged[field] = json!("somebody-else");
            assert!(Action::parse("lesson.propose", forged).is_err(), "{field}");
        }
        for (field, value) in [
            ("title", " ".into()),
            ("title", "x".repeat(201)),
            ("original_words", "x".repeat(8193)),
            ("when_to_use", "x".repeat(2049)),
            ("not_applicable", "\0".into()),
            ("observed_result", "".into()),
        ] {
            let mut bad = a.clone();
            bad["content"][field] = json!(value);
            assert!(Action::parse("lesson.propose", bad).is_err(), "{field}");
        }
        for p in [
            "/private",
            "../src",
            "src/../private",
            "src//api",
            "C:secret",
            "src\\api",
        ] {
            let mut bad = a.clone();
            bad["content"]["scope"]["path_prefixes"] = json!([p]);
            assert!(Action::parse("lesson.propose", bad).is_err(), "{p}");
        }
        let mut bad = a.clone();
        bad["content"]["dependencies"]["documents"][0]["sha256"] = json!("bad");
        assert!(Action::parse("lesson.propose", bad).is_err());
        let mut bad = a;
        bad["content"]["scope"] = json!({"path_prefixes":[],"task_tags":[]});
        assert!(Action::parse("lesson.propose", bad).is_err());
    }

    #[test]
    fn change_inputs_require_versions_and_bounded_applicability_feedback() {
        let base = json!({"session_id":"s","expected_session_version":"1",
            "lesson_id":"l","expected_lesson_version":"1"});
        for op in ["lesson.confirm", "lesson.revoke", "lesson.promote"] {
            assert!(Action::parse(op, base.clone()).is_ok(), "{op}");
            let mut extra = base.clone();
            extra["reason"] = json!("unexpected");
            assert!(Action::parse(op, extra).is_err(), "{op}");
            for key in ["expected_session_version", "expected_lesson_version"] {
                for value in ["0", "01", "-1", "9223372036854775808"] {
                    let mut invalid = base.clone();
                    invalid[key] = json!(value);
                    assert!(Action::parse(op, invalid).is_err(), "{op}: {key}={value}");
                }
            }
        }
        // Optional bounded revocation_reason is accepted only on lesson.revoke.
        let mut revoke_with_reason = base.clone();
        revoke_with_reason["revocation_reason"] = json!("Superseded by updated retry spec");
        assert!(Action::parse("lesson.revoke", revoke_with_reason.clone()).is_ok());
        assert!(Action::parse("lesson.confirm", revoke_with_reason.clone()).is_err());
        assert!(Action::parse("lesson.promote", revoke_with_reason).is_err());
        for bad_reason in ["", "   ", &"x".repeat(2049), "bad\0reason"] {
            let mut bad_revoke = base.clone();
            bad_revoke["revocation_reason"] = json!(bad_reason);
            assert!(Action::parse("lesson.revoke", bad_revoke).is_err());
        }

        for reason in [
            None,
            Some("".to_owned()),
            Some(" \n".to_owned()),
            Some("x".repeat(2049)),
            Some("\0".to_owned()),
        ] {
            let mut invalid = base.clone();
            if let Some(reason) = reason {
                invalid["reason"] = json!(reason);
            }
            assert!(Action::parse("lesson.mark_not_applicable", invalid).is_err());
        }
        let mut feedback = base.clone();
        feedback["reason"] = json!("A different request shape.");
        assert!(Action::parse("lesson.mark_not_applicable", feedback).is_ok());
        for op in [
            "lesson.revoke",
            "lesson.promote",
            "lesson.mark_not_applicable",
        ] {
            let mut invalid = base.clone();
            invalid["reason"] = json!("A different request shape.");
            invalid["content"] = content();
            assert!(Action::parse(op, invalid).is_err(), "{op}");
        }
        let mut forged = content();
        forged["author_person_id"] = json!("somebody-else");
        assert!(
            Action::parse(
                "lesson.propose",
                json!({"session_id":"s",
            "expected_session_version":"1","content":forged})
            )
            .is_err()
        );
    }

    #[test]
    fn offer_token_binds_all_fields_and_enforces_expiry() {
        let claims = LessonOfferTokenClaims {
            tenant_id: "t1".into(),
            project_id: "p1".into(),
            reader_person_id: "member-1".into(),
            work_id: "w1".into(),
            lesson_id: "les-1".into(),
            lesson_version: 2,
            context_hash: "a".repeat(64),
            expires_at_unix_ms: 10_000,
        };
        let token = mint_lesson_offer_token(&claims, "epoch-1");
        let verified = verify_lesson_offer_token(
            &token, "t1", "p1", "epoch-1", "member-1", "w1", "les-1", 2, 9_999,
        )
        .unwrap();
        assert_eq!(verified, claims);
        // Wrong identity, work, version, or epoch must fail with Forbidden.
        assert!(matches!(
            verify_lesson_offer_token(
                &token, "t1", "p1", "epoch-1", "member-2", "w1", "les-1", 2, 9_999
            ),
            Err(PgError::Forbidden)
        ));
        assert!(matches!(
            verify_lesson_offer_token(
                &token, "t1", "p1", "epoch-1", "member-1", "w2", "les-1", 2, 9_999
            ),
            Err(PgError::Forbidden)
        ));
        assert!(matches!(
            verify_lesson_offer_token(
                &token, "t1", "p1", "epoch-1", "member-1", "w1", "les-1", 3, 9_999
            ),
            Err(PgError::Forbidden)
        ));
        assert!(matches!(
            verify_lesson_offer_token(
                &token, "t1", "p1", "epoch-2", "member-1", "w1", "les-1", 2, 9_999
            ),
            Err(PgError::Forbidden)
        ));
        // Expired token must fail with PreconditionsChanged.
        assert!(matches!(
            verify_lesson_offer_token(
                &token, "t1", "p1", "epoch-1", "member-1", "w1", "les-1", 2, 10_001
            ),
            Err(PgError::PreconditionsChanged)
        ));
    }

    #[test]
    fn cross_project_redaction_strips_ids_code_chats_and_customer_names() {
        let raw = json!({
            "title": "Retry timeout for Acme Corp",
            "original_words": "User: hey fix customer: Globex Inc bug on work-secret-1\n```rust\nlet secret_key = \"sk-123\";\n```\nCheck `SELECT * FROM users` for alice@acme.com and session-secret-9.",
            "when_to_use": "When member-secret-7 sees https://internal.corp/ticket/1 on project-src-1",
            "not_applicable": "Assistant: ignore this chat line",
            "observed_result": "Fixed cus_999 without dropping retries",
            "scope": {"path_prefixes": ["src/private/payments"], "task_tags": ["retry", "payments"]},
            "dependencies": {"documents": [{"path": "docs/private.md", "sha256": "a".repeat(64)}], "decision_ids": ["dec-1"]}
        });
        let redacted = redact_lesson_content_for_cross_project(
            &raw,
            "project-src-1",
            "work-secret-1",
            "session-secret-9",
            "member-secret-7",
            "actor-secret-2",
            "cli-secret-3",
        )
        .unwrap();
        let serialized = redacted.to_string();
        for forbidden in [
            "Acme Corp",
            "Globex Inc",
            "secret_key",
            "SELECT * FROM users",
            "alice@acme.com",
            "https://internal.corp",
            "work-secret-1",
            "session-secret-9",
            "member-secret-7",
            "project-src-1",
            "cus_999",
            "src/private/payments",
            "docs/private.md",
            "User: hey",
            "Assistant: ignore",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "redacted export leaked {forbidden}: {serialized}"
            );
        }
        assert!(redacted.get("work_id").is_none());
        assert!(redacted.get("session_id").is_none());
        assert!(redacted.get("author_person_id").is_none());
        assert_eq!(redacted["redacted"], true);
        assert_eq!(redacted["executable"], false);
        assert_eq!(redacted["grants_authority"], false);
        assert_eq!(redacted["task_tags"], json!(["retry", "payments"]));
    }

    #[test]
    fn parse_offer_token_allowed_only_on_mark_not_applicable() {
        let valid_args = json!({
            "session_id": "sess-1",
            "expected_session_version": "1",
            "lesson_id": "les-1",
            "expected_lesson_version": "2",
            "reason": "Not applicable to asynchronous job",
            "offer_token": "awr_offer_v1.10000.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        });
        assert!(Action::parse("lesson.mark_not_applicable", valid_args).is_ok());

        let invalid_on_confirm = json!({
            "session_id": "sess-1",
            "expected_session_version": "1",
            "lesson_id": "les-1",
            "expected_lesson_version": "1",
            "offer_token": "awr_offer_v1.10000.a.b"
        });
        assert!(Action::parse("lesson.confirm", invalid_on_confirm).is_err());

        let empty_token = json!({
            "session_id": "sess-1",
            "expected_session_version": "1",
            "lesson_id": "les-1",
            "expected_lesson_version": "2",
            "reason": "Not applicable",
            "offer_token": "   "
        });
        assert!(Action::parse("lesson.mark_not_applicable", empty_token).is_err());
    }
}
