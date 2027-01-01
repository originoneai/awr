use super::*;
use crate::delegation_auth::{navigation_action_for_member, project_action_advisory};
use crate::workstream_command::task_intake::continuation;
use awr_team::Action;

pub(super) fn identity(auth: &ReaderAuthority) -> Value {
    let manages = auth.access.grants.iter().any(|g| {
        auth.access
            .authorize(&auth.catalog, g.workstream_id, WorkstreamAction::Manage)
            .is_ok()
    });
    // Only positive, project-level decisions. Task actions and directory
    // management have additional object-specific gates and are omitted.
    let mut actions = Vec::new();
    if project_action_advisory(auth, Action::WorkRead) {
        actions.push(Action::WorkRead);
    }
    if auth.project_status == "active" {
        for action in [
            Action::PlanningEditDraft,
            Action::PlanningApprove,
            Action::PlanningPublish,
        ] {
            if project_action_advisory(auth, action) {
                actions.push(action);
            }
        }
    }
    if manages && project_action_advisory(auth, Action::AccessManageProject) {
        actions.push(Action::AccessManageProject);
    }
    if project_action_advisory(auth, Action::AuditReadProject) {
        actions.push(Action::AuditReadProject);
    }
    let mut identity = json!({"actor_id":auth.actor_id,"client_id":auth.client_id,"role":auth.role,
        "membership_action_ceiling":auth.membership_actions(),
        "project_actions":actions,
        "can_manage_members":actions.contains(&Action::AccessManageProject),
        "can_read_project_audit":actions.contains(&Action::AuditReadProject)});
    if let Some(roles) = &auth.business_roles {
        identity["business_roles"] = json!(roles);
    }
    identity
}

/// Resolve only the authenticated viewer's own recorded person relationship.
/// This is the same read-only resolver used by audit attribution; no directory
/// permission is added and no person row is created for an unknown human.
pub(super) async fn identity_with_person(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
) -> PgResult<Value> {
    let actor_ids = [auth.actor_id.clone()];
    let people = crate::review::resolve_person_ids(tx, tenant, project, &actor_ids).await?;
    let (person_id, person_display_name) = people
        .get(&auth.actor_id)
        .and_then(|person| person.active_person())
        .map(|(id, name)| (json!(id), json!(name)))
        .unwrap_or((Value::Null, Value::Null));
    let mut identity = identity(auth);
    identity["tenant_id"] = json!(tenant);
    identity["project_id"] = json!(project);
    identity["person_id"] = person_id;
    identity["person_display_name"] = person_display_name;
    Ok(identity)
}

pub(super) fn visible_streams(auth: &ReaderAuthority) -> Vec<String> {
    auth.catalog
        .workstreams
        .iter()
        .filter(|s| {
            auth.access
                .authorize(&auth.catalog, s.id, WorkstreamAction::Read)
                .is_ok()
        })
        .map(|s| s.id.to_string())
        .collect()
}

pub(super) fn visible_work_scope(
    auth: &ReaderAuthority,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    match &auth.navigation_read_scope {
        Some(scope) => (
            scope.streams.iter().map(ToString::to_string).collect(),
            scope.tasks.keys().cloned().collect(),
            scope.tasks.values().map(ToString::to_string).collect(),
        ),
        None => (visible_streams(auth), Vec::new(), Vec::new()),
    }
}

pub(super) async fn next(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    q: &WorkstreamQuery,
) -> PgResult<Value> {
    let (streams, task_ids, task_streams) = visible_work_scope(auth);
    let binding = hash(
        &json!({"reader":auth.binding,"snapshot":auth.snapshot,"catalog":auth.catalog,
        "grants":auth.grant_versions,"op":"work.next"}),
    )?;
    let c = cursor(q, &binding)?;
    let limit = i64::from(q.limit.unwrap_or(20));
    // Definitions can be inactive before any runtime exists. Keep those out of
    // candidate selection; explicit observation remains available.
    let rows = tx.query("SELECT c.work_id,c.title,c.contract_json::text,o.workstream_id,r.state,r.recovery_blocked,o.ownership_version,c.definition_state,
          c.contract_hash,r.last_fence,s.status='active' AND r.selected_completion_id IS NULL AS scope_ready,
          EXISTS(SELECT 1 FROM awr_team.snapshot_governance WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3) AS governed
        FROM awr_team.work_contracts c JOIN awr_team.workstream_snapshot_ownership o
          USING(tenant_id,project_id,snapshot_id,scope_id,work_id)
        LEFT JOIN awr_team.work_runtime r USING(tenant_id,project_id,scope_id,work_id)
        JOIN awr_team.work_scopes s ON (s.tenant_id,s.project_id,s.id)=(c.tenant_id,c.project_id,c.scope_id)
        WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND c.scope_id='main'
          AND (o.workstream_id=ANY($4) OR EXISTS (
            SELECT 1 FROM unnest($7::text[], $8::text[]) allowed(work_id,workstream_id)
            WHERE allowed.work_id=c.work_id AND allowed.workstream_id=o.workstream_id))
          AND c.definition_state='enabled'
          AND c.work_id>$5 AND (r.state IS NULL OR r.state NOT IN ('completed','cancelled','archived'))
        ORDER BY c.work_id LIMIT $6", &[&tenant,&project,&auth.snapshot,&streams,&c.key,&(limit+1),&task_ids,&task_streams]).await?;
    let mut resume = Vec::new();
    let mut after_session = String::new();
    loop {
        let own = tx.query("SELECT s.id,s.work_id,s.workstream_id,s.session_version,c.title,o.ownership_version,c.definition_state,r.state FROM awr_team.sessions s
        JOIN awr_team.workstream_snapshot_ownership o ON o.tenant_id=s.tenant_id AND o.project_id=s.project_id
          AND o.snapshot_id=$3 AND o.scope_id=s.scope_id AND o.scope_id='main' AND o.work_id=s.work_id AND o.workstream_id=s.workstream_id AND o.ownership_version=s.ownership_version
        JOIN awr_team.work_contracts c
          ON (c.tenant_id,c.project_id,c.snapshot_id,c.scope_id,c.work_id)
            =(o.tenant_id,o.project_id,o.snapshot_id,o.scope_id,o.work_id)
        LEFT JOIN awr_team.work_runtime r
          ON (r.tenant_id,r.project_id,r.scope_id,r.work_id)
            =(o.tenant_id,o.project_id,o.scope_id,o.work_id)
        WHERE s.tenant_id=$1 AND s.project_id=$2 AND s.actor_id=$4 AND s.client_id=$5 AND s.state='active'
          AND s.id>$9
          AND (s.workstream_id=ANY($6) OR EXISTS (
            SELECT 1 FROM unnest($7::text[], $8::text[]) allowed(work_id,workstream_id)
            WHERE allowed.work_id=s.work_id AND allowed.workstream_id=s.workstream_id))
          ORDER BY s.id LIMIT 21", &[&tenant,&project,&auth.snapshot,&auth.actor_id,&auth.client_id,&streams,&task_ids,&task_streams,&after_session]).await?;
        for s in &own {
            let session: String = s.get(0);
            let work: String = s.get(1);
            let stream: String = s.get(2);
            after_session.clone_from(&session);
            let runtime_state: Option<String> = s.get(7);
            if s.get::<_, String>(6) != "enabled"
                || matches!(runtime_state.as_deref(), Some("cancelled" | "archived"))
            {
                let stream_id = stream.parse().map_err(|_| PgError::SourceDivergence)?;
                // Resolve one covering read delegation per row, matching work.inbox and
                // work.observe, so recovery and unresolved effects keep priority without
                // duplicating their predicates in navigation.
                let reader = crate::delegation_auth::navigation_authority(
                    auth,
                    awr_team::Action::WorkRead,
                    stream_id,
                    &work,
                )?;
                let current = super::observation::read(
                    tx,
                    tenant,
                    project,
                    &reader,
                    &work,
                    &stream,
                    s.get(5),
                    Some(&session),
                )
                .await?;
                if current["guidance"]["action"]["op"] == "work.next" {
                    continue;
                }
            }
            resume.push(
                json!({"session_id":session,"work_id":work,"title":s.get::<_,String>(4),
        "workstream_id":stream,"session_version":s.get::<_,i64>(3).to_string(),
        "next_query":{"protocol_version":1,"op":"work.observe","session_id":session,
            "work_id":work,"workstream_id":stream}}),
            );
            if resume.len() > 20 {
                break;
            }
        }
        // Apply the bound after filtering; inactive history must not hide a
        // later eligible session or make resume_truncated inaccurate.
        if resume.len() > 20 || own.len() < 21 {
            break;
        }
    }
    let resume_truncated = resume.len() > 20;
    resume.truncate(20);
    crate::workstream_command::continuity::mark_pending(tx, tenant, project, auth, &mut resume)
        .await?;
    let mut items = Vec::new();
    let mut specs = PageSpecs::default();
    let (page_work, page_contracts): (Vec<&str>, Vec<&str>) = rows
        .iter()
        .take(limit as usize)
        .map(|row| {
            (
                row.get::<_, &str>("work_id"),
                row.get::<_, &str>("contract_hash"),
            )
        })
        .unzip();
    let default_lines =
        crate::governance::default_lines(tx, tenant, project, &page_work, &page_contracts).await?;
    for row in rows.iter().take(limit as usize) {
        let work: String = row.get(0);
        let stream: String = row.get(3);
        let contract_text: String = row.get(2);
        let contract: WorkContract =
            serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
        contract.validate().map_err(|_| PgError::SourceDivergence)?;
        if contract.work_id.as_str() != work
            || contract.hash().map_err(|_| PgError::SourceDivergence)?
                != row.get::<_, String>("contract_hash")
        {
            return Err(PgError::SourceDivergence);
        }
        let blocked_deps = !crate::workstream_command::task_intake::dependencies_ready(
            tx, tenant, project, auth, &work, &stream,
        )
        .await?;
        let ownership: i64 = row.get(6);
        let fence: Option<i64> = row.get("last_fence");
        let claims = tx.query("SELECT c.expires_at>clock_timestamp(),c.actor_id,s.client_id,
                c.coordinator_epoch IS DISTINCT FROM $4 OR c.workstream_id IS DISTINCT FROM $5
                OR c.ownership_version IS DISTINCT FROM $6 OR c.fence IS DISTINCT FROM $7 AS binding_changed
            FROM awr_team.claims c JOIN awr_team.sessions s
              ON s.tenant_id=c.tenant_id AND s.project_id=c.project_id AND s.id=c.session_id
            WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.work_id=$3 AND c.state='active'",
            &[&tenant,&project,&work,&auth.epoch,&stream,&ownership,&fence]).await?;
        let binding_changed = claims.iter().any(|c| c.get::<_, bool>("binding_changed"));
        let held = claims.iter().any(|c| {
            c.get::<_, bool>(0)
                && (c.get::<_, String>(1) != auth.actor_id
                    || c.get::<_, String>(2) != auth.client_id)
        });
        let expired = claims.iter().any(|c| !c.get::<_, bool>(0));
        let stream_id = stream.parse().map_err(|_| PgError::SourceDivergence)?;
        let scoped = crate::delegation_auth::navigation_authority(
            auth,
            Action::ClaimManageOwn,
            stream_id,
            &work,
        );
        let responsibility = crate::workstream_command::task_intake::read_state(
            tx,
            tenant,
            project,
            scoped.as_ref().unwrap_or(auth),
            &work,
            &stream,
            None,
        )
        .await?;
        let writable = auth
            .access
            .authorize(&auth.catalog, stream_id, WorkstreamAction::Write)
            .is_ok()
            && scoped.is_ok();
        let pending = tx.query_one("SELECT
            EXISTS(SELECT 1 FROM awr_team.wait_items WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='open'),
            (SELECT count(*) FROM (SELECT 1 FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state NOT IN ('succeeded','failed','cancelled') LIMIT 2) unsettled),
            EXISTS(SELECT 1 FROM awr_team.resource_reservations WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='unknown')", &[&tenant,&project,&work]).await?;
        let recovery_blocked = row.get::<_, Option<bool>>(5).unwrap_or(false);
        let unsettled: i64 = pending.get(1);
        let unknown_resources: bool = pending.get(2);
        let can_continue = writable
            && auth.project_status == "active"
            && row.get::<_, bool>("scope_ready")
            && responsibility["coordination_allowed_advisory"] == true
            && responsibility["current_executor_matches_client"] == true
            && responsibility["member_person_id"]
                .as_str()
                .is_some_and(|member| {
                    [
                        Action::SessionMaintainOwn,
                        Action::ExecutionRequestAndReportOwn,
                    ]
                    .into_iter()
                    .all(|action| {
                        navigation_action_for_member(auth, action, stream_id, &work, member)
                    })
                });
        let transferred = responsibility["relation"] == "executed_by_other";
        let live = if unsettled == 1
            && !pending.get::<_, bool>(0)
            && !unknown_resources
            && !recovery_blocked
            && !binding_changed
            && !blocked_deps
            && ((can_continue && !held) || (transferred && held))
        {
            // Reuse the current observation's binding and lease checks. A
            // live run owned by this client is not an unresolved recovery.
            let current = super::observation::read(
                tx,
                tenant,
                project,
                auth,
                &work,
                &stream,
                row.get(6),
                None,
            )
            .await?;
            let execution = &current["execution"];
            let current = execution["lease_live"] == true
                && execution["epoch_matches_current"] == true
                && execution["contract_matches_current"] == true
                && execution["cancel_requested"] == false;
            match execution["state"].as_str() {
                Some("running" | "prepared") if current && transferred => Some("held"),
                Some("running") if current && execution["owned_by_client"] == true => {
                    Some("resume")
                }
                Some("prepared") if current && execution["owned_by_client"] == true => {
                    Some("prepare")
                }
                _ => None,
            }
        } else {
            None
        };
        let status = if let Some(navigation) = live {
            navigation
        } else if recovery_blocked || unsettled > 0 || unknown_resources {
            "recovery_required"
        } else if matches!(
            responsibility["relation"].as_str(),
            Some("handoff_required" | "responsibility_pending")
        ) {
            "handoff_required"
        } else if matches!(
            responsibility["relation"].as_str(),
            Some("owned_by_other" | "assigned_to_other" | "executed_by_other")
        ) {
            "held"
        } else if expired && responsibility["current_executor_matches_client"] != true {
            "recovery_required"
        } else if held {
            "held"
        } else if binding_changed {
            "recovery_required"
        } else if pending.get::<_, bool>(0) {
            "waiting_external"
        } else if blocked_deps {
            "waiting_dependency"
        } else if !writable {
            "observe"
        } else {
            "prepare"
        };
        let mut suggested =
            suggested_action(status, &responsibility, can_continue, !claims.is_empty());
        if status == "prepare" && matches!(suggested, "try_claim" | "accept_assignment" | "resume")
        {
            let policy_snapshot = row
                .get::<_, bool>("governed")
                .then_some(auth.snapshot.as_str());
            let default = default_lines.get(&work).ok_or(PgError::SourceDivergence)?;
            match crate::governance::require_for_navigation(
                tx,
                tenant,
                project,
                policy_snapshot,
                &work,
                default,
            )
            .await
            {
                Ok(()) => {}
                Err(PgError::AdmissionRequired { .. }) => suggested = "waiting_admission",
                Err(error) => return Err(error),
            }
        }
        if status == "prepare"
            && matches!(suggested, "try_claim" | "accept_assignment" | "resume")
            && (contract.goals.is_empty()
                || contract.hard_rules.is_empty()
                || !specs
                    .ready(tx, tenant, project, auth, stream_id, &work)
                    .await?)
        {
            suggested = "waiting_context";
        }
        let next_op = match suggested {
            "waiting_admission" => "work.admission",
            "recovery_required" | "waiting_external" | "handoff_required" => "work.recovery",
            "observe" => "work.observe",
            _ if status == "resume" => "work.observe",
            _ => "work.prepare",
        };
        items.push(json!({"work_id":work,"title":row.get::<_,String>(1),"workstream_id":stream,
            "state":row.get::<_,Option<String>>(4),"definition_state":row.get::<_,String>(7),"navigation":status,"responsibility":responsibility,
            "suggested_action":suggested,"dependency_blocked":blocked_deps,
            "next_query":{"protocol_version":1,"op":next_op,"work_id":work,"workstream_id":stream}}));
    }
    let next = if rows.len() > limit as usize {
        next_cursor(
            &binding,
            items.last().unwrap()["work_id"].as_str().unwrap(),
            0,
            -1,
        )
    } else {
        Value::Null
    };
    let identity = identity_with_person(tx, tenant, project, auth).await?;
    let recommendation = page_recommendation(&items);
    Ok(
        json!({"protocol_version":1,"project_revision":auth.revision.to_string(),"data":{
        "identity":identity,"resume":resume,"resume_truncated":resume_truncated,"items":items,"next_cursor":next,
        "coverage":{"items_complete":q.cursor.is_none() && next.is_null(),"resume_complete":!resume_truncated},
        "page_recommendation":recommendation,
        "execution_authorized":false,"next_action":"Check work.inbox and observe your listed sessions first. Compare pages before choosing work or concluding none is available. Prefer resume, then accept_assignment, then try_claim. Follow next_query for current guidance. Only try_claim suggests an open task. A prepare result never reserves it. Consume complete work.prepare and recheck admission before any authorized write. Stop automatic navigation on inspect_only until recheck_on changes.",
        "recheck_on":["progress","wait_resolved","claim_conflict","source_change","permission_change","unknown_outcome"]}}),
    )
}

/// Read published files at most once per page. Results never leave this
/// transaction or cross read delegations, even for the same workstream.
#[derive(Default)]
struct PageSpecs {
    files: Option<std::collections::BTreeMap<String, Value>>,
    readiness: std::collections::BTreeMap<(Id, Option<String>), bool>,
}

impl PageSpecs {
    async fn ready(
        &mut self,
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        stream: Id,
        work: &str,
    ) -> PgResult<bool> {
        if auth.catalog.get(stream)?.acceptance_contracts.is_empty() {
            return Ok(true);
        }
        let mut reader =
            crate::delegation_auth::navigation_authority(auth, Action::WorkRead, stream, work)?;
        let key = (stream, reader.delegation_id.clone());
        if let Some(ready) = self.readiness.get(&key) {
            return Ok(*ready);
        }
        // A page can span independent task or stream grants. A required shared
        // document must be readable with the selected task's single grant.
        let prepare = serde_json::from_value(json!({
            "protocol_version": 1, "op": "work.prepare", "work_id": work, "workstream_id":stream
        }))
        .map_err(|_| PgError::SourceDivergence)?;
        crate::delegation_auth::restrict_read_scope(tx, &mut reader, project, &prepare).await?;
        if self.files.is_none() {
            self.files = Some(active_files_by_path(tx, tenant, project).await?);
        }
        let files = self.files.as_ref().ok_or(PgError::SourceDivergence)?;
        let ready = prepare_specs(&reader, stream, files)?.2.is_empty();
        self.readiness.insert(key, ready);
        Ok(ready)
    }
}

/// A task with a prepare hint may be assigned, retained, or only inspectable.
fn suggested_action(
    navigation: &str,
    responsibility: &Value,
    can_continue: bool,
    active_claim: bool,
) -> &'static str {
    let relation = responsibility["relation"].as_str();
    match navigation {
        "recovery_required" => "recovery_required",
        "handoff_required" => "handoff_required",
        "waiting_external" => "waiting_external",
        "waiting_dependency" => "waiting_dependency",
        "resume" if can_continue && (continuation(responsibility) || relation == Some("pool")) => {
            "resume"
        }
        "prepare" if can_continue => match relation {
            _ if continuation(responsibility) => "resume",
            Some("assigned_to_me")
                if !active_claim
                    && responsibility["pending"]["person_id"]
                        == responsibility["member_person_id"]
                    && responsibility["pending"]["transfer_request_key"]
                        .as_str()
                        .is_some_and(|key| !key.is_empty()) =>
            {
                "accept_assignment"
            }
            Some("pool")
                if !active_claim
                    && responsibility["independent_reviewer"]
                        != responsibility["member_person_id"] =>
            {
                "try_claim"
            }
            _ => "observe",
        },
        _ => "observe",
    }
}

/// Selecting from the returned page (after visibility and admission checks)
/// keeps the cursor in work-id order and never ranks an unread candidate.
fn page_recommendation(items: &[Value]) -> Option<Value> {
    ["resume", "accept_assignment", "try_claim"]
        .into_iter()
        .find_map(|action| {
            items
                .iter()
                .find(|item| item["suggested_action"] == action)
                .map(|item| {
                    json!({
                        "work_id":item["work_id"],"workstream_id":item["workstream_id"],
                        "suggested_action":action,"relation":item["responsibility"]["relation"],
                        "next_query":item["next_query"]
                    })
                })
        })
}
