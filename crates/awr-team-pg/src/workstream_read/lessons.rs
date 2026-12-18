//! Scoped lesson records, authorized cross-task matching for `work.prepare`,
//! project-wide paginated lesson listing, and PPD-032 separated usage/outcome stats.
//! Reads grant neither confirmation nor execution authority and perform ZERO DB writes.
use super::*;
use crate::workstream_command::lessons::{
    DEFAULT_OFFER_TOKEN_TTL_MS, LessonOfferTokenClaims, evaluate_lesson_content_staleness,
    format_lesson_row, mint_lesson_offer_token,
};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_PREPARE_LESSONS: usize = 5;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProjectLessonsRequest {
    pub workstream_id: Option<Id>,
    pub stage: Option<String>,
    pub status: Option<String>,
    pub recheck_only: Option<bool>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
    pub max_context_bytes: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonOutcomeStats {
    pub pending: i64,
    pub completed: i64,
    pub reworked: i64,
    pub failed: i64,
    pub not_adopted: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonStats {
    pub lesson_id: Option<String>,
    pub delivered_count: i64,
    pub adopted_count: i64,
    pub adjusted_count: i64,
    pub not_applicable_count: i64,
    pub outcomes: LessonOutcomeStats,
    pub use_for_personnel_evaluation: bool,
}

pub(super) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    q: &WorkstreamQuery,
) -> PgResult<Value> {
    let work = q.work_id.as_deref().ok_or(PgError::Forbidden)?;
    let (bound, _) = work_binding(tx, tenant, project, auth, work).await?;
    if q.workstream_id.is_some_and(|id| id != bound.workstream_id) {
        return Err(PgError::Forbidden);
    }
    let binding = hash(&json!({"domain":"awr-lessons-v1","reader":auth.binding,
        "snapshot":auth.snapshot,"epoch":auth.epoch,"grants":auth.grant_versions,
        "catalog":auth.catalog,"work":work}))?;
    let page = cursor(q, &binding)?;
    if page.index != -1 {
        return Err(PgError::CursorExpired);
    }
    let limit = i64::from(q.limit.unwrap_or(20));
    let mut items = crate::workstream_command::lessons::records(
        tx,
        tenant,
        project,
        auth,
        work,
        &page.key,
        limit + 1,
    )
    .await?;
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    let next = if more {
        next_cursor(
            &binding,
            items.last().unwrap()["lesson_id"].as_str().unwrap(),
            0,
            -1,
        )
    } else {
        Value::Null
    };
    let result = json!({"protocol_version":1,"scope_id":"main","selection_basis":"work",
        "source_snapshot_id":auth.snapshot,"project_revision":auth.revision.to_string(),
        "coordinator_epoch":auth.epoch,"workstream_id":bound.workstream_id,
        "authority_version":auth.catalog.get(bound.workstream_id)?.authority_version.to_string(),
        "data":{"work_id":work,"items":items,"next_cursor":next,"truncated":more,
            "use_for_personnel_evaluation":false,"execution_authorized":false}});
    if serde_json::to_vec(&result)
        .map_err(|_| PgError::SourceDivergence)?
        .len()
        > q.max_context_bytes.unwrap_or(262144)
    {
        return Err(PgError::ResponseTooLarge);
    }
    Ok(result)
}

pub(super) async fn context(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
) -> PgResult<Value> {
    let mut items =
        crate::workstream_command::lessons::records(tx, tenant, project, auth, work, "", 4).await?;
    let more = items.len() > 3;
    items.truncate(3);
    Ok(json!({"items":items,"truncated":more,
        "next_query":{"protocol_version":1,"op":"lessons.list","work_id":work}}))
}

fn normalize_path(raw: &str) -> String {
    raw.trim().trim_matches('/').to_owned()
}

pub(crate) fn path_prefixes_overlap(lesson_prefix: &str, work_scope_path: &str) -> bool {
    let a = normalize_path(lesson_prefix);
    let b = normalize_path(work_scope_path);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    b.starts_with(&format!("{a}/")) || a.starts_with(&format!("{b}/"))
}

pub(crate) fn extract_work_tag_tokens(
    work_title: &str,
    contract: &WorkContract,
) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let mut ingest = |text: &str| {
        let trimmed = text.trim().to_ascii_lowercase();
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

async fn resolve_reader_person_for_read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
) -> String {
    if let Ok(person) =
        crate::workstream_command::lessons::reader_person(tx, tenant, project, auth).await
    {
        return person;
    }
    crate::review::resolve_person_id(tx, tenant, project, &auth.actor_id)
        .await
        .unwrap_or_else(|_| auth.actor_id.clone())
}

/// Authorized cross-task lesson matching for `work.prepare`.
///
/// Invariants:
/// - Performs ZERO database writes (refreshing `work.prepare` N times creates 0 engagement rows).
/// - Queries ONLY confirmed (`project` / `team_rule`), active, non-paused lessons owned by
///   workstreams the caller is currently authorized to read.
/// - Matches by `scope.path_prefixes` overlap OR `scope.task_tags` overlap.
/// - Performs live staleness verification against active `source_snapshots`, `wait_items`,
///   and `not_applicable` reports, silently suspending stale lessons from distribution.
/// - Ranks deterministically by `(stage: team_rule > project, confirmed_at DESC NULLS LAST, id ASC)`
///   and caps at `MAX_PREPARE_LESSONS` (5).
/// - Frames every injected lesson as non-executable reference material with a time-bound
///   HMAC-SHA256 `offer_token` (Stage 1 `offered`).
#[allow(clippy::too_many_arguments)]
pub(super) async fn match_for_prepare(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work_id: &str,
    work_title: &str,
    contract: &WorkContract,
    context_hash: &str,
    active_docs: &BTreeMap<String, String>,
) -> PgResult<Vec<Value>> {
    let (streams, tasks, task_streams) = navigation::visible_work_scope(auth);
    if streams.is_empty() && tasks.is_empty() {
        return Ok(Vec::new());
    }

    let rows = tx
        .query(
            "SELECT l.id,
                    l.work_id,
                    l.author_person_id,
                    l.stage,
                    l.version,
                    l.content_json,
                    l.recheck_required,
                    l.recheck_reason,
                    l.promoted_rule_ref,
                    (extract(epoch FROM l.confirmed_at)*1000)::bigint AS confirmed_at_ms,
                    (extract(epoch FROM l.updated_at)*1000)::bigint AS updated_at_ms
             FROM awr_team.lessons l
             JOIN awr_team.workstream_snapshot_ownership o
               ON o.tenant_id=l.tenant_id AND o.project_id=l.project_id
              AND o.snapshot_id=$3 AND o.scope_id='main' AND o.work_id=l.work_id
             WHERE l.tenant_id=$1
               AND l.project_id=$2
               AND l.stage IN ('project', 'team_rule')
               AND l.status='active'
               AND l.recheck_required=FALSE
               AND (
                   o.workstream_id = ANY($4)
                   OR EXISTS (
                       SELECT 1 FROM unnest($5::text[], $6::text[]) allowed(work_id, workstream_id)
                       WHERE allowed.work_id=l.work_id AND allowed.workstream_id=o.workstream_id
                   )
               )
             ORDER BY
               CASE WHEN l.stage='team_rule' THEN 0 ELSE 1 END ASC,
               l.confirmed_at DESC NULLS LAST,
               l.id ASC",
            &[
                &tenant,
                &project,
                &auth.snapshot,
                &streams,
                &tasks,
                &task_streams,
            ],
        )
        .await?;

    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let work_tag_tokens = extract_work_tag_tokens(work_title, contract);
    let reader_person_id = resolve_reader_person_for_read(tx, tenant, project, auth).await;
    let now_ms: i64 = tx
        .query_one(
            "SELECT (extract(epoch FROM transaction_timestamp())*1000)::bigint",
            &[],
        )
        .await?
        .get(0);
    let expires_at_unix_ms = now_ms.saturating_add(DEFAULT_OFFER_TOKEN_TTL_MS);

    let mut offered = Vec::new();
    for row in rows {
        if offered.len() >= MAX_PREPARE_LESSONS {
            break;
        }
        let lesson_id: String = row.get(0);
        let source_work_id: String = row.get(1);
        let author_person_id: String = row.get(2);
        let stage: String = row.get(3);
        let lesson_version: i64 = row.get(4);
        let content_json: Value = row.get(5);
        let persisted_recheck: bool = row.get(6);
        let persisted_recheck_reason: Option<String> = row.get(7);
        let promoted_rule_ref: Option<String> = row.get(8);
        let confirmed_at_ms: Option<i64> = row.get(9);
        let updated_at_ms: i64 = row.get(10);

        // Scope matching: path_prefixes overlap OR task_tags overlap.
        let mut matched_paths = Vec::new();
        if let Some(prefixes) = content_json
            .get("scope")
            .and_then(|s| s.get("path_prefixes"))
            .and_then(Value::as_array)
        {
            for prefix in prefixes.iter().filter_map(Value::as_str) {
                if contract
                    .scope_paths
                    .iter()
                    .any(|work_path| path_prefixes_overlap(prefix, work_path))
                {
                    matched_paths.push(prefix.to_owned());
                }
            }
        }
        let mut matched_tags = Vec::new();
        if let Some(tags) = content_json
            .get("scope")
            .and_then(|s| s.get("task_tags"))
            .and_then(Value::as_array)
        {
            for tag in tags.iter().filter_map(Value::as_str) {
                let normalized = tag.trim().to_ascii_lowercase();
                if !normalized.is_empty() && work_tag_tokens.contains(&normalized) {
                    matched_tags.push(tag.to_owned());
                }
            }
        }
        if matched_paths.is_empty() && matched_tags.is_empty() {
            continue;
        }

        // Live staleness check (read-only); skip distribution immediately if stale.
        let staleness = evaluate_lesson_content_staleness(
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
        if staleness.stale {
            continue;
        }

        let claims = LessonOfferTokenClaims {
            tenant_id: tenant.to_owned(),
            project_id: project.to_owned(),
            reader_person_id: reader_person_id.clone(),
            work_id: work_id.to_owned(),
            lesson_id: lesson_id.clone(),
            lesson_version,
            context_hash: context_hash.to_owned(),
            expires_at_unix_ms,
        };
        let offer_token = mint_lesson_offer_token(&claims, &auth.epoch);
        let hard_constraint_enforced = stage == "team_rule" && promoted_rule_ref.is_some();

        offered.push(json!({
            "lesson_id": lesson_id,
            "lesson_version": lesson_version.to_string(),
            "stage": stage,
            "source_work_id": source_work_id,
            "author_person_id": author_person_id,
            "confirmed_at_unix_ms": confirmed_at_ms,
            "promoted_rule_ref": promoted_rule_ref,
            "hard_constraint_enforced": hard_constraint_enforced,
            "executable": false,
            "grants_authority": false,
            "material_kind": "reference_only_lesson",
            "original_words_provenance": "recorded_by_authors_agent",
            "use_for_personnel_evaluation": false,
            "matched_by": {
                "path_prefixes": matched_paths,
                "task_tags": matched_tags
            },
            "content": content_json,
            "offer_token": offer_token,
            "offer_expires_at_unix_ms": expires_at_unix_ms
        }));
    }

    Ok(offered)
}

/// Append optional Tier-3 matched lessons strictly AFTER mandatory contract/hard_rules/
/// acceptance/required_specs/guidance and `context_hash` are budgeted.
/// Never causes `ContextIncomplete`: if remaining budget cannot fit all matched lessons,
/// trailing lessons are omitted cleanly with `lessons_omitted_reason: "budget"`.
pub(super) fn inject_within_budget(
    data: &mut Value,
    matched_lessons: Vec<Value>,
    budget: usize,
) -> PgResult<()> {
    let total = matched_lessons.len();
    if total == 0 {
        return Ok(());
    }

    for keep in (0..=total).rev() {
        let mut trial = data.clone();
        trial["lessons"] = Value::Array(matched_lessons[..keep].to_vec());
        if keep < total {
            trial["lessons_omitted_count"] = json!(total - keep);
            trial["lessons_omitted_reason"] = json!("budget");
        }
        if serde_json::to_vec(&trial)
            .map_err(|_| PgError::SourceDivergence)?
            .len()
            <= budget
        {
            *data = trial;
            return Ok(());
        }
    }

    // Even the minimal empty array exceeded a tight budget pinned to mandatory fields;
    // try recording only the omission marker if it fits, otherwise leave mandatory context intact.
    let mut marker_only = data.clone();
    marker_only["lessons_omitted_reason"] = json!("budget");
    if serde_json::to_vec(&marker_only)
        .map_err(|_| PgError::SourceDivergence)?
        .len()
        <= budget
    {
        *data = marker_only;
    }
    Ok(())
}

/// Project-wide paginated lesson listing across all workstreams the caller is authorized
/// to read, avoiding N per-work RPCs.
pub(super) async fn list_project_lessons_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    req: &ProjectLessonsRequest,
) -> PgResult<Value> {
    if let Some(limit) = req.limit {
        if limit == 0 || limit > 100 {
            return Err(PgError::query_field("limit", "limit"));
        }
    }
    if let Some(ref c) = req.cursor {
        if c.len() > 4096 {
            return Err(PgError::query_field("cursor", "cursor"));
        }
    }
    if let Some(max) = req.max_context_bytes {
        if max == 0 || max > 262_144 {
            return Err(PgError::query_field("max_context_bytes", "context"));
        }
    }
    if let Some(ref stage) = req.stage {
        if !matches!(stage.as_str(), "candidate" | "project" | "team_rule") {
            return Err(PgError::Protocol("invalid lesson stage filter".into()));
        }
    }
    if let Some(ref status) = req.status {
        if !matches!(status.as_str(), "active" | "revoked") {
            return Err(PgError::Protocol("invalid lesson status filter".into()));
        }
    }

    let (streams, tasks, task_streams) = navigation::visible_work_scope(auth);
    if streams.is_empty() && tasks.is_empty() {
        return Err(PgError::Forbidden);
    }
    let workstream_filter = req.workstream_id.map(|id| id.to_string());
    if let Some(ref ws) = workstream_filter {
        if !streams.iter().any(|s| s == ws) && !task_streams.iter().any(|s| s == ws) {
            return Err(PgError::Forbidden);
        }
    }

    let binding = hash(&json!({
        "domain": "awr-project-lessons-v1",
        "reader": auth.binding,
        "snapshot": auth.snapshot,
        "epoch": auth.epoch,
        "grants": auth.grant_versions,
        "catalog": auth.catalog,
        "workstream_id": workstream_filter,
        "stage": req.stage,
        "status": req.status,
        "recheck_only": req.recheck_only
    }))?;
    let c = match &req.cursor {
        Some(raw) => serde_json::from_str::<Cursor>(raw).map_err(|_| PgError::CursorExpired)?,
        None => Cursor {
            binding: binding.clone(),
            revision: "0".into(),
            index: -1,
            ..Default::default()
        },
    };
    if c.binding != binding || c.index != -1 {
        return Err(PgError::CursorExpired);
    }

    let limit = i64::from(req.limit.unwrap_or(20));
    let reader_person = resolve_reader_person_for_read(tx, tenant, project, auth).await;
    let active_docs = active_source_digests(tx, tenant, project).await?;

    // Fetch candidate rows across authorized workstreams. When recheck_only is requested,
    // fetch in batches or evaluate live staleness so live-stale lessons are included too.
    let fetch_limit = if req.recheck_only == Some(true) {
        1000i64
    } else {
        limit + 1
    };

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
             JOIN awr_team.workstream_snapshot_ownership o
               ON o.tenant_id=l.tenant_id AND o.project_id=l.project_id
              AND o.snapshot_id=$3 AND o.scope_id='main' AND o.work_id=l.work_id
             WHERE l.tenant_id=$1
               AND l.project_id=$2
               AND l.id > $4
               AND (l.stage<>'candidate' OR l.author_person_id=$5)
               AND (
                   o.workstream_id = ANY($6)
                   OR EXISTS (
                       SELECT 1 FROM unnest($7::text[], $8::text[]) allowed(work_id, workstream_id)
                       WHERE allowed.work_id=l.work_id AND allowed.workstream_id=o.workstream_id
                   )
               )
               AND ($9::text IS NULL OR o.workstream_id=$9)
               AND ($10::text IS NULL OR l.stage=$10)
               AND ($11::text IS NULL OR l.status=$11)
             ORDER BY l.id ASC
             LIMIT $12",
            &[
                &tenant,
                &project,
                &auth.snapshot,
                &c.key,
                &reader_person,
                &streams,
                &tasks,
                &task_streams,
                &workstream_filter,
                &req.stage,
                &req.status,
                &fetch_limit,
            ],
        )
        .await?;

    let mut items = Vec::new();
    for row in &rows {
        let formatted = format_lesson_row(tx, tenant, project, auth, &active_docs, row).await?;
        if req.recheck_only == Some(true) && formatted["recheck_required"] != true {
            continue;
        }
        items.push(formatted);
        if items.len() > limit as usize {
            break;
        }
    }

    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    let next = if more {
        next_cursor(
            &binding,
            items.last().unwrap()["lesson_id"].as_str().unwrap(),
            0,
            -1,
        )
    } else {
        Value::Null
    };

    let result = json!({
        "protocol_version": 1,
        "scope_id": "main",
        "selection_basis": "project",
        "source_snapshot_id": auth.snapshot,
        "project_revision": auth.revision.to_string(),
        "coordinator_epoch": auth.epoch,
        "data": {
            "items": items,
            "next_cursor": next,
            "truncated": more,
            "use_for_personnel_evaluation": false,
            "execution_authorized": false
        }
    });
    if serde_json::to_vec(&result)
        .map_err(|_| PgError::SourceDivergence)?
        .len()
        > req.max_context_bytes.unwrap_or(262_144)
    {
        return Err(PgError::ResponseTooLarge);
    }
    Ok(result)
}

/// PPD-032 separated usage and outcome statistics.
/// Strictly separates `delivered`, `adopted`, `adjusted`, `not_applicable`, and `outcomes`
/// with `use_for_personnel_evaluation: false` and ZERO member rankings.
pub(super) async fn lesson_stats_in_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    lesson_id: Option<&str>,
) -> PgResult<LessonStats> {
    let (streams, tasks, task_streams) = navigation::visible_work_scope(auth);
    if streams.is_empty() && tasks.is_empty() {
        return Err(PgError::Forbidden);
    }
    let reader_person = resolve_reader_person_for_read(tx, tenant, project, auth).await;

    if let Some(lid) = lesson_id {
        let authorized: bool = tx
            .query_one(
                "SELECT EXISTS(
                    SELECT 1
                    FROM awr_team.lessons l
                    JOIN awr_team.workstream_snapshot_ownership o
                      ON o.tenant_id=l.tenant_id AND o.project_id=l.project_id
                     AND o.snapshot_id=$3 AND o.scope_id='main' AND o.work_id=l.work_id
                    WHERE l.tenant_id=$1 AND l.project_id=$2 AND l.id=$4
                      AND (l.stage<>'candidate' OR l.author_person_id=$5)
                      AND (
                          o.workstream_id = ANY($6)
                          OR EXISTS (
                              SELECT 1 FROM unnest($7::text[], $8::text[]) allowed(work_id, workstream_id)
                              WHERE allowed.work_id=l.work_id AND allowed.workstream_id=o.workstream_id
                          )
                      )
                 )",
                &[
                    &tenant,
                    &project,
                    &auth.snapshot,
                    &lid,
                    &reader_person,
                    &streams,
                    &tasks,
                    &task_streams,
                ],
            )
            .await?
            .get(0);
        if !authorized {
            return Err(PgError::Forbidden);
        }
    }

    let row = tx
        .query_one(
            "SELECT
                count(*) FILTER (WHERE e.delivered_at IS NOT NULL OR e.disposition = 'delivered')::bigint,
                count(*) FILTER (WHERE e.disposition = 'adopted')::bigint,
                count(*) FILTER (WHERE e.disposition = 'adjusted')::bigint,
                count(*) FILTER (WHERE e.disposition = 'not_applicable')::bigint,
                count(*) FILTER (WHERE e.outcome_status = 'pending')::bigint,
                count(*) FILTER (WHERE e.outcome_status = 'completed')::bigint,
                count(*) FILTER (WHERE e.outcome_status = 'reworked')::bigint,
                count(*) FILTER (WHERE e.outcome_status = 'failed')::bigint,
                count(*) FILTER (WHERE e.outcome_status = 'not_adopted')::bigint
             FROM awr_team.lesson_engagements e
             JOIN awr_team.lessons l
               ON l.tenant_id=e.tenant_id AND l.project_id=e.project_id AND l.id=e.lesson_id
             JOIN awr_team.workstream_snapshot_ownership o
               ON o.tenant_id=l.tenant_id AND o.project_id=l.project_id
              AND o.snapshot_id=$3 AND o.scope_id='main' AND o.work_id=l.work_id
             WHERE e.tenant_id=$1
               AND e.project_id=$2
               AND ($4::text IS NULL OR e.lesson_id=$4)
               AND (l.stage<>'candidate' OR l.author_person_id=$5)
               AND (
                   o.workstream_id = ANY($6)
                   OR EXISTS (
                       SELECT 1 FROM unnest($7::text[], $8::text[]) allowed(work_id, workstream_id)
                       WHERE allowed.work_id=l.work_id AND allowed.workstream_id=o.workstream_id
                   )
               )",
            &[
                &tenant,
                &project,
                &auth.snapshot,
                &lesson_id,
                &reader_person,
                &streams,
                &tasks,
                &task_streams,
            ],
        )
        .await?;

    Ok(LessonStats {
        lesson_id: lesson_id.map(str::to_owned),
        delivered_count: row.get(0),
        adopted_count: row.get(1),
        adjusted_count: row.get(2),
        not_applicable_count: row.get(3),
        outcomes: LessonOutcomeStats {
            pending: row.get(4),
            completed: row.get(5),
            reworked: row.get(6),
            failed: row.get(7),
            not_adopted: row.get(8),
        },
        use_for_personnel_evaluation: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_prefix_matching_enforces_segment_boundaries() {
        assert!(path_prefixes_overlap("src/service", "src/service"));
        assert!(path_prefixes_overlap("src/service", "src/service/retry.rs"));
        assert!(path_prefixes_overlap("src/service/retry.rs", "src/service"));
        assert!(path_prefixes_overlap("src/service/", "src"));
        assert!(!path_prefixes_overlap("src/auth", "src/authz"));
        assert!(!path_prefixes_overlap("src/auth", "docs/auth"));
        assert!(!path_prefixes_overlap("", "src/auth"));
    }

    #[test]
    fn budget_injection_never_crowds_out_mandatory_context() {
        let mut data = json!({"work_id": "w1", "hard_rules": ["must keep tests green"]});
        let base_len = serde_json::to_vec(&data).unwrap().len();
        let lessons = (0..5)
            .map(|i| {
                json!({
                    "lesson_id": format!("l-{i}"),
                    "content": {"title": format!("Lesson {i}"), "original_words": "x".repeat(200)}
                })
            })
            .collect::<Vec<_>>();
        // Tight budget that fits mandatory data + 2 lessons + omission reason, not all 5.
        let mut two_sample = data.clone();
        two_sample["lessons"] = Value::Array(lessons[..2].to_vec());
        two_sample["lessons_omitted_count"] = json!(3);
        two_sample["lessons_omitted_reason"] = json!("budget");
        let two_len = serde_json::to_vec(&two_sample).unwrap().len();

        inject_within_budget(&mut data, lessons.clone(), two_len).unwrap();
        assert_eq!(data["lessons"].as_array().unwrap().len(), 2);
        assert_eq!(data["lessons_omitted_count"], 3);
        assert_eq!(data["lessons_omitted_reason"], "budget");
        assert_eq!(data["hard_rules"], json!(["must keep tests green"]));
        assert!(serde_json::to_vec(&data).unwrap().len() <= two_len);

        // Ultra-tight budget equal to exact mandatory size never fails or drops hard_rules.
        let mut ultra_tight = json!({"work_id": "w1", "hard_rules": ["must keep tests green"]});
        inject_within_budget(&mut ultra_tight, lessons, base_len).unwrap();
        assert_eq!(ultra_tight["hard_rules"], json!(["must keep tests green"]));
        assert!(serde_json::to_vec(&ultra_tight).unwrap().len() <= base_len);
    }
}
