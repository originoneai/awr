//! Scoped ordinary questions and their recorded answers, including session-independent continuation.
use super::*;
use crate::workstream_auth::{CommandAuthPhase, authorize_command};
use crate::workstream_command::decisions::{basis, record};

pub(super) async fn guidance(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
    data: &Value,
    previous: Value,
) -> PgResult<Value> {
    let waiting = matches!(
        previous["code"].as_str(),
        Some("wait_for_change" | "blocked")
    );
    if !waiting
        && !matches!(
            previous["code"].as_str(),
            Some("other_client_session" | "task_intake")
        )
    {
        return Ok(previous);
    }
    let Some(question) = data["ordinary_decisions"]["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["state"] == "open"))
    else {
        return Ok(previous);
    };
    if let Some(route) = response_session(tx, tenant, project, auth, work, question).await? {
        let op = &route["next_command"];
        let note = if op == "session.start" {
            "Start your own session here for the reply only. Refresh work.prepare with the returned session_id. Leave the owner's claim unchanged."
        } else {
            "Use the listed response_session and this question's version to answer. No claim or change of ownership is required."
        };
        return Ok(
            json!({"code":"answer_ordinary_decision","when":"you are invited to answer a current question",
            "because":["the question is open and its basis is still current"],
            "action":{"op":op,"decision_id":question["decision_id"],"expected_decision_version":question["decision_version"],
                "response_session":route,"note":note},
            "recheck_on":"reply, withdrawal, session, baseline or permission change"}),
        );
    }
    if !waiting {
        return Ok(previous);
    }
    Ok(
        json!({"code":"inspect_ordinary_decision","when":"a persisted ordinary question is open",
        "because":["the selected question has no confirmed reply"],
        "action":{"op":"decisions.list","query":{"protocol_version":1,"op":"decisions.list",
            "work_id":data["work_id"],"decision_id":question["decision_id"]},
            "note":"The question's session_id identifies the requester. For decision.respond, follow response_session to reuse or start your own active session on the question's work_id. No claim is required. Leave other work unchanged. Withdraw and reissue a changed baseline."},
        "recheck_on":"reply, withdrawal, baseline or permission change"}),
    )
}

// Use the action's covering delegation to identify the responder. A reader
// may represent a different person when maintaining their own sessions.
async fn selected_responder(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
    item: &Value,
) -> PgResult<bool> {
    let stream: Id = serde_json::from_value(item["workstream_id"].clone())
        .map_err(|_| PgError::SourceDivergence)?;
    let Ok(writer) = crate::delegation_auth::navigation_authority(
        auth,
        awr_team::Action::SessionMaintainOwn,
        stream,
        work,
    ) else {
        return Ok(false);
    };
    if authorize_command(
        &writer,
        stream,
        work,
        "decision.respond",
        CommandAuthPhase::Effect,
    )
    .is_err()
    {
        return Ok(false);
    }
    let actor =
        match crate::workstream_command::task_intake::actor_instance(tx, tenant, project, &writer)
            .await
        {
            Ok(actor) => actor,
            Err(PgError::Forbidden) => return Ok(false),
            Err(error) => return Err(error),
        };
    Ok(item["allowed_responder_person_ids"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == actor.person_id().as_str())))
}

// Resolve the same destination in discovery and preparation. Do not add
// viewer-specific navigation to the shared question or its context hash.
async fn response_session(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
    item: &Value,
) -> PgResult<Option<Value>> {
    if item["state"] != "open"
        || item["baseline_matches_current"] != true
        || auth.project_status != "active"
        || !selected_responder(tx, tenant, project, auth, work, item).await?
    {
        return Ok(None);
    }
    let own = tx
        .query_opt(
            "SELECT s.id,s.session_version FROM awr_team.sessions s
         JOIN awr_team.workstream_snapshot_ownership o
           USING(tenant_id,project_id,scope_id,work_id,workstream_id,ownership_version)
         WHERE s.tenant_id=$1 AND s.project_id=$2 AND o.snapshot_id=$3 AND s.scope_id='main'
           AND s.work_id=$4 AND s.actor_id=$5 AND s.client_id=$6 AND s.state='active'
         ORDER BY s.id DESC LIMIT 1",
            &[
                &tenant,
                &project,
                &auth.snapshot,
                &work,
                &auth.actor_id,
                &auth.client_id,
            ],
        )
        .await?;
    let mut route = json!({"next_command":"session.start","claim_required":false,
        "next_query":{"protocol_version":1,"op":"work.prepare","work_id":work}});
    if let Some(row) = own {
        route["next_command"] = json!("decision.respond");
        route["session_id"] = json!(row.get::<_, String>(0));
        route["session_version"] = json!(row.get::<_, i64>(1).to_string());
        route["next_query"]["session_id"] = route["session_id"].clone();
    }
    Ok(Some(route))
}

pub(super) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    q: &WorkstreamQuery,
) -> PgResult<Value> {
    let bound = if let Some(work) = q.work_id.as_deref() {
        let (binding, _) = work_binding(tx, tenant, project, auth, work).await?;
        if q.workstream_id
            .is_some_and(|id| id != binding.workstream_id)
        {
            return Err(PgError::Forbidden);
        }
        Some(binding.workstream_id.to_string())
    } else {
        q.workstream_id.map(|id| id.to_string())
    };
    let (streams, tasks, task_streams) = navigation::visible_work_scope(auth);
    let binding = hash(
        &json!({"domain":"awr-ordinary-decisions-v1","reader":auth.binding,
        "snapshot":auth.snapshot,"epoch":auth.epoch,"catalog":auth.catalog,"grants":auth.grant_versions,
        "work":q.work_id,"stream":bound,"decision":q.decision_id,"state":q.decision_state}),
    )?;
    let cursor = cursor(q, &binding)?;
    if cursor.index != -1 {
        return Err(PgError::CursorExpired);
    }
    let limit = i64::from(q.limit.unwrap_or(20));
    let state = q.decision_state.as_deref().unwrap_or("open");
    let rows = tx.query("SELECT w.id,w.work_id,c.title
        FROM awr_team.wait_items w
        JOIN awr_team.workstream_snapshot_ownership o ON o.tenant_id=w.tenant_id AND o.project_id=w.project_id
          AND o.snapshot_id=$3 AND o.scope_id='main' AND o.work_id=w.work_id
        JOIN awr_team.work_contracts c ON c.tenant_id=w.tenant_id AND c.project_id=w.project_id
          AND c.snapshot_id=o.snapshot_id AND c.scope_id=o.scope_id AND c.work_id=w.work_id
        WHERE w.tenant_id=$1 AND w.project_id=$2 AND w.decision_key IS NOT NULL
          AND (o.workstream_id=ANY($4) OR EXISTS(SELECT 1 FROM unnest($5::text[],$6::text[]) allowed(work_id,workstream_id)
            WHERE allowed.work_id=w.work_id AND allowed.workstream_id=o.workstream_id))
          AND ($7::text IS NULL OR w.work_id=$7) AND ($8::text IS NULL OR o.workstream_id=$8)
          AND ($9::text IS NULL OR w.id=$9) AND ($10='all' OR w.state=$10)
          AND ($11='' OR w.id<$11) ORDER BY w.id DESC LIMIT $12",
        &[&tenant,&project,&auth.snapshot,&streams,&tasks,&task_streams,&q.work_id,&bound,
          &q.decision_id,&state,&cursor.key,&(limit+1)]).await?;
    let more = rows.len() > limit as usize;
    let mut items = Vec::new();
    for row in rows.iter().take(limit as usize) {
        let id: String = row.get(0);
        let work: String = row.get(1);
        let current = basis(tx, tenant, project, auth, &work).await?;
        let mut item = record(tx, tenant, project, &work, &id, &current).await?;
        item["work_title"] = json!(row.get::<_, String>(2));
        item["session_id_role"] = json!("requester");
        if let Some(route) = response_session(tx, tenant, project, auth, &work, &item).await? {
            item["response_session"] = route;
        }
        items.push(item);
    }
    let next = if more {
        next_cursor(
            &binding,
            items.last().unwrap()["decision_id"].as_str().unwrap(),
            0,
            -1,
        )
    } else {
        Value::Null
    };
    let at: i64 = tx
        .query_one(
            "SELECT (extract(epoch FROM transaction_timestamp())*1000)::bigint",
            &[],
        )
        .await?
        .get(0);
    let mut result = json!({"protocol_version":1,"scope_id":"main","selection_basis":"project",
        "coordinator_epoch":auth.epoch,"project_status":auth.project_status,
        "source_snapshot_id":auth.snapshot,"project_revision":auth.revision.to_string(),
        "data":{"work_id":q.work_id,"decision_id":q.decision_id,"decision_state":state,
            "items":items,"next_cursor":next,"truncated":more,"execution_authorized":false,
            "as_of":{"at_unix_ms":at,"source_snapshot_id":auth.snapshot,"project_revision":auth.revision.to_string()}}});
    if let Some(stream) = bound.as_deref() {
        let stream = stream.parse().map_err(|_| PgError::SourceDivergence)?;
        result["workstream_id"] = json!(stream);
        result["authority_version"] =
            json!(auth.catalog.get(stream)?.authority_version.to_string());
        result["selection_basis"] = json!(if q.work_id.is_some() {
            "work"
        } else {
            "explicit"
        });
    }
    if serde_json::to_vec(&result)
        .map_err(|_| PgError::SourceDivergence)?
        .len()
        > q.max_context_bytes.unwrap_or(262144)
    {
        return Err(PgError::ResponseTooLarge);
    }
    Ok(result)
}

/// Stable selected facts enter consumed context. Read timestamps and audit cursors stay outside it.
pub(super) async fn context(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
) -> PgResult<Value> {
    let rows = tx
        .query(
            "SELECT id FROM awr_team.wait_items
        WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND decision_key IS NOT NULL
        ORDER BY (state='open') DESC,id DESC LIMIT 4",
            &[&tenant, &project, &work],
        )
        .await?;
    if rows.is_empty() {
        return Ok(json!({"items":[],"truncated":false}));
    }
    let current = basis(tx, tenant, project, auth, work).await?;
    let mut items = Vec::new();
    for row in rows.iter().take(3) {
        items.push(
            record(
                tx,
                tenant,
                project,
                work,
                &row.get::<_, String>(0),
                &current,
            )
            .await?,
        );
    }
    Ok(json!({"items":items,"truncated":rows.len()>3,
        "next_query":{"protocol_version":1,"op":"decisions.list","work_id":work,"decision_state":"all"}}))
}
