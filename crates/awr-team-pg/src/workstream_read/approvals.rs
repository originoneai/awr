//! Project-wide pending human approvals (current-baseline plan drafts and own candidate lessons).
//! Read-only discovery: grants neither planning approval nor lesson confirmation authority.
use super::*;
use std::collections::BTreeSet;

/// Active human project members whose membership ceiling includes `Action::PlanningApprove`.
async fn planning_approvers(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
) -> PgResult<Vec<String>> {
    let rows = tx
        .query(
            "SELECT m.actor_id, m.role, a.kind, m.independent_review, m.agent_review,
                    m.business_roles, m.assignment_grant
             FROM awr_team.project_memberships m
             JOIN awr_team.actors a ON a.tenant_id = m.tenant_id AND a.id = m.actor_id
             WHERE m.tenant_id = $1 AND m.project_id = $2
               AND a.status = 'active' AND a.kind = 'human'
             ORDER BY m.actor_id",
            &[&tenant, &project],
        )
        .await?;
    let ids: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    let people = crate::review::resolve_person_ids(tx, tenant, project, &ids).await?;
    let mut approvers = BTreeSet::new();
    for row in rows {
        let role: String = row.get(1);
        let kind: String = row.get(2);
        let duties = crate::workstream_auth::decode_business_roles(row.get(5))?;
        let Some(mapped_role) = crate::workstream_auth::map_membership_role(&role) else {
            continue;
        };
        let ceiling = crate::workstream_auth::membership_action_ceiling(
            &role,
            mapped_role,
            &kind,
            row.get(3),
            row.get(4),
            row.get(6),
            duties.as_ref(),
        );
        if ceiling.contains(&awr_team::Action::PlanningApprove) {
            let actor_id: String = row.get(0);
            if let Some((person_id, _)) = people.get(&actor_id).and_then(|p| p.active_person()) {
                approvers.insert(person_id.to_owned());
            }
        }
    }
    Ok(approvers.into_iter().collect())
}

fn resolve_plan_recipient(
    approvers: &[String],
    author_person_id: &str,
    self_approve_allowed: bool,
) -> Option<String> {
    let eligible: Vec<&String> = approvers
        .iter()
        .filter(|person| self_approve_allowed || person.as_str() != author_person_id)
        .collect();
    if eligible.len() == 1 {
        Some(eligible[0].clone())
    } else {
        None
    }
}

pub(super) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    q: &WorkstreamQuery,
) -> PgResult<Value> {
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
    let selected = if let Some(id) = q.workstream_id {
        Some(
            *visible
                .iter()
                .find(|s| s.id == id)
                .ok_or(PgError::Forbidden)?,
        )
    } else {
        None
    };
    let selected_id = selected.map(|s| s.id.to_string());
    let selected_key = selected.map(|s| s.external_key.clone());

    let (nav_streams, nav_tasks, nav_task_streams) = navigation::visible_work_scope(auth);
    let stamp_row = tx
        .query_one(
            "SELECT (extract(epoch FROM transaction_timestamp())*1000)::bigint,
                    (SELECT authority_epoch::text FROM awr_team.projects WHERE tenant_id=$1 AND id=$2),
                    (SELECT manifest_digest FROM awr_team.source_snapshots
                      WHERE tenant_id=$1 AND project_id=$2 AND id=$3)",
            &[&tenant, &project, &auth.snapshot],
        )
        .await?;
    let observed_at_unix_ms: i64 = stamp_row.get(0);
    let current_epoch: Option<String> = stamp_row.get(1);
    let current_manifest_digest: Option<String> = stamp_row.get(2);

    // 1) Own candidate lessons awaiting human confirmation (author_person_only visibility).
    let lesson_rows = tx
        .query(
            "SELECT l.id,
                    l.author_person_id,
                    l.content_json->>'title' AS title,
                    (extract(epoch FROM l.created_at)*1000)::bigint AS since_unix_ms
             FROM awr_team.lessons l
             JOIN awr_team.work_contracts c
               ON c.tenant_id = l.tenant_id AND c.project_id = l.project_id
              AND c.snapshot_id = $3 AND c.scope_id = 'main' AND c.work_id = l.work_id
             JOIN awr_team.workstream_snapshot_ownership o
               ON o.tenant_id = c.tenant_id AND o.project_id = c.project_id
              AND o.snapshot_id = c.snapshot_id AND o.scope_id = c.scope_id AND o.work_id = c.work_id
             WHERE l.tenant_id = $1 AND l.project_id = $2
               AND l.stage = 'candidate' AND l.status = 'active'
               AND $8 IN ('agent', 'human')
               AND (
                 ($8 = 'human' AND l.author_person_id = $9)
                 OR EXISTS (
                   SELECT 1 FROM awr_team.person_agent_bindings b
                   JOIN awr_team.persons p
                     ON (p.tenant_id, p.project_id, p.id) = (b.tenant_id, b.project_id, b.person_id)
                   WHERE b.tenant_id = l.tenant_id AND b.project_id = l.project_id
                     AND b.agent_id = $9 AND b.person_id = l.author_person_id
                     AND b.status = 'active' AND p.status = 'active'
                 )
               )
               AND (o.workstream_id = ANY($4) OR EXISTS (
                 SELECT 1 FROM unnest($5::text[], $6::text[]) allowed(work_id, workstream_id)
                 WHERE allowed.work_id = l.work_id AND allowed.workstream_id = o.workstream_id
               ))
               AND ($7::text IS NULL OR o.workstream_id = $7)
             ORDER BY l.created_at, l.id",
            &[
                &tenant,
                &project,
                &auth.snapshot,
                &nav_streams,
                &nav_tasks,
                &nav_task_streams,
                &selected_id,
                &auth.actor_kind,
                &auth.actor_id,
            ],
        )
        .await?;

    // 2) Current-baseline drafting plan candidates within caller's readable workstreams.
    let mut items: Vec<Value> = Vec::new();
    for row in &lesson_rows {
        let lesson_id: String = row.get(0);
        items.push(json!({
            "approval_id": format!("lesson:{lesson_id}"),
            "source_id": lesson_id,
            "kind": "lesson-confirmation",
            "recipient_person_id": row.get::<_, String>(1),
            "title": row.get::<_, Option<String>>(2),
            "since_unix_ms": row.get::<_, i64>(3),
        }));
    }

    if let (Some(epoch), Some(digest)) =
        (current_epoch.as_deref(), current_manifest_digest.as_deref())
    {
        let streams: Vec<String> = visible.iter().map(|s| s.id.to_string()).collect();
        let keys: Vec<String> = visible
            .iter()
            .flat_map(|s| [s.id.to_string(), s.external_key.clone()])
            .collect();
        let active_streams = auth
            .catalog
            .workstreams
            .iter()
            .filter(|s| s.state == awr_core::WorkstreamState::Active)
            .count();
        let all_readable = active_streams > 0
            && visible
                .iter()
                .filter(|s| s.state == awr_core::WorkstreamState::Active)
                .count()
                == active_streams;
        let filter = planning::FILTER;
        let plan_rows = tx
            .query(
                &format!(
                    "SELECT c.id,
                            c.author_person_id,
                            c.changes_json->0->'after'->>'title' AS first_title,
                            (extract(epoch FROM c.created_at)*1000)::bigint AS since_unix_ms,
                            c.self_approve_policy_json
                     FROM awr_team.planning_candidates c
                     WHERE {filter}
                       AND c.state = 'drafting'
                       AND c.baseline_digest = $9
                       AND c.baseline_epoch = $10
                     ORDER BY c.created_at, c.id"
                ),
                &[
                    &tenant,
                    &project,
                    &auth.snapshot,
                    &streams,
                    &keys,
                    &all_readable,
                    &selected_id,
                    &selected_key,
                    &digest,
                    &epoch,
                ],
            )
            .await?;
        if !plan_rows.is_empty() {
            let approvers = planning_approvers(tx, tenant, project).await?;
            for row in &plan_rows {
                let candidate_id: String = row.get(0);
                let author_person_id: String = row.get(1);
                let policy_json: Option<Value> = row.get(4);
                let self_approve_allowed = policy_json
                    .and_then(|v| {
                        serde_json::from_value::<awr_team::OrdinaryPlanningSelfApprovePolicy>(v)
                            .ok()
                    })
                    .is_some_and(|p| p.allow_self_approve_ordinary);
                let recipient =
                    resolve_plan_recipient(&approvers, &author_person_id, self_approve_allowed);
                items.push(json!({
                    "approval_id": format!("plan:{candidate_id}"),
                    "source_id": candidate_id,
                    "kind": "plan-approval",
                    "recipient_person_id": recipient,
                    "title": row.get::<_, Option<String>>(2),
                    "since_unix_ms": row.get::<_, i64>(3),
                }));
            }
        }
    }

    items.sort_by(|a, b| {
        let a_ts = a["since_unix_ms"].as_i64().unwrap_or(0);
        let b_ts = b["since_unix_ms"].as_i64().unwrap_or(0);
        a_ts.cmp(&b_ts)
            .then_with(|| a["approval_id"].as_str().cmp(&b["approval_id"].as_str()))
    });

    let revision = hash(&json!(&items))?;
    let binding = hash(&json!({
        "domain": "awr-approvals-list-v1",
        "reader": auth.binding,
        "snapshot": auth.snapshot,
        "epoch": auth.epoch,
        "grants": auth.grant_versions,
        "scope": auth.navigation_read_scope,
        "stream": selected_id,
        "revision": revision,
    }))?;
    let c = cursor(q, &binding)?;
    if !c.key.is_empty() || c.index < -1 {
        return Err(PgError::CursorExpired);
    }
    let offset = usize::try_from(i64::from(c.index) + 1).map_err(|_| PgError::CursorExpired)?;
    let total = items.len();
    if offset > total {
        return Err(PgError::CursorExpired);
    }
    let limit = usize::try_from(q.limit.unwrap_or(50)).map_err(|_| PgError::CursorExpired)?;
    let page_items: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    let more = offset + page_items.len() < total;
    let next = if more {
        next_cursor(
            &binding,
            "",
            0,
            i32::try_from(offset + limit - 1).map_err(|_| PgError::ResponseTooLarge)?,
        )
    } else {
        Value::Null
    };

    let response = json!({
        "protocol_version": 1,
        "scope_id": "main",
        "selection_basis": if selected.is_some() { "explicit" } else { "project" },
        "coordinator_epoch": auth.epoch,
        "project_status": auth.project_status,
        "source_snapshot_id": auth.snapshot,
        "project_revision": auth.revision.to_string(),
        "data": {
            "workstream_id": selected_id,
            "items": page_items,
            "total": total as i64,
            "next_cursor": next,
            "truncated": more,
            "count_scope": "authorized_matches",
            "execution_authorized": false,
            "as_of": {
                "at_unix_ms": observed_at_unix_ms,
                "source_snapshot_id": auth.snapshot,
                "project_revision": auth.revision.to_string(),
                "approvals_revision": revision,
            }
        }
    });
    if serde_json::to_vec(&response)
        .map_err(|_| PgError::SourceDivergence)?
        .len()
        > q.max_context_bytes.unwrap_or(262144)
    {
        return Err(PgError::ResponseTooLarge);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_list_rejects_work_and_session_selectors() {
        let valid: WorkstreamQuery =
            serde_json::from_value(json!({"protocol_version":1,"op":"approvals.list"})).unwrap();
        valid.validate().unwrap();
        for field in ["work_id", "session_id", "recipient_person_id"] {
            let invalid: WorkstreamQuery = serde_json::from_value(
                json!({"protocol_version":1,"op":"approvals.list",field:"unexpected"}),
            )
            .unwrap();
            assert!(invalid.validate().is_err(), "expected {field} to fail");
        }
    }

    #[test]
    fn resolve_plan_recipient_requires_single_unambiguous_approver() {
        let one = vec!["owner".to_string()];
        assert_eq!(
            resolve_plan_recipient(&one, "author", false).as_deref(),
            Some("owner")
        );
        assert_eq!(resolve_plan_recipient(&one, "owner", false), None);
        assert_eq!(
            resolve_plan_recipient(&one, "owner", true).as_deref(),
            Some("owner")
        );
        let two = vec!["alice".to_string(), "bob".to_string()];
        assert_eq!(resolve_plan_recipient(&two, "carol", false), None);
        assert_eq!(
            resolve_plan_recipient(&two, "alice", false).as_deref(),
            Some("bob")
        );
    }
}
