//! One live condition per work. Inspection reminders belong to discovery only:
//! they must not replace a member's actual next command in work.prepare.
use super::*;

pub(super) const REVALIDATION_EVENT_KIND: &str = "dependency_revalidation_required";

/// Construct a read-only proactive dependency revalidation guidance item.
/// Never starts any agent, mutates state, or grants execution authority.
pub(super) fn revalidation_notice(
    stream: Id,
    work: &str,
    provider_work_id: Option<&str>,
    invalidation_reason: &str,
) -> Value {
    let basis = match invalidation_reason {
        "export_revoked" => "the pinned cross-workstream export was revoked",
        "upstream_contract_changed" => "the upstream current_contract work changed its contract",
        "upstream_selection_changed" => {
            "the adopted version is no longer available as the current upstream delivery"
        }
        "artifact_unavailable" => "the adopted artifact bytes or digest are no longer verifiable",
        _ => "a previously satisfied dependency requires explicit revalidation",
    };
    let note = if invalidation_reason == "upstream_selection_changed" {
        "Check the current upstream delivery. If no approved export is available, wait for the provider. Verify and adopt the current export before continuing."
    } else {
        "Inspect the exact dependency invalidation reason and explicitly re-adopt a current approved export before continuing."
    };
    json!({
        "code": REVALIDATION_EVENT_KIND,
        "when": "a dependent work item requires cross-workstream dependency revalidation",
        "because": [basis],
        "invalidation_reason": invalidation_reason,
        "provider_work_id": provider_work_id,
        "execution_authorized": false,
        "automatic_resume": false,
        "action": {
            "op": "dependencies.list",
            "query": {
                "protocol_version": 1,
                "op": "dependencies.list",
                "work_id": work,
                "workstream_id": stream
            },
            "note": note
        },
        "recheck_on": "dependency, export, adoption, source or permission changes"
    })
}

fn explicit_revalidation_signal(data: &Value) -> Option<(Option<&str>, &str)> {
    if let Some(reason) = data["dependency_revalidation"]["invalidation_reason"].as_str() {
        return Some((
            data["dependency_revalidation"]["provider_work_id"].as_str(),
            reason,
        ));
    }
    if let Some(reason) = data["dependency_invalidation_reason"].as_str() {
        return Some((None, reason));
    }
    None
}

fn reopened_with_invalid_dependency(data: &Value) -> bool {
    data["definition_state"] == "enabled"
        && data["has_required_dependencies"] == true
        && data["dependencies_ready_advisory"] == false
        && data["runtime"]["state"] == "unclaimed"
        && data["runtime"]["selected_completion_id"].is_null()
        && (data["execution"]["state"] == "succeeded"
            || data["collaboration"]["review"]["state"] == "approved")
}

pub(super) fn current(
    auth: &ReaderAuthority,
    data: &Value,
    stream: Id,
    work: &str,
) -> Option<Value> {
    let ready = data["dependencies_ready_advisory"] == true;
    let supervisor = permits(auth, Action::WorkAssign, "task.assign", stream, work);
    let developer = permits(
        auth,
        Action::ClaimManageOwn,
        "task.claim_available",
        stream,
        work,
    );
    let open = data["definition_state"] == "enabled"
        && !matches!(
            data["runtime"]["state"].as_str(),
            Some("completed" | "cancelled" | "archived")
        );
    if open && (supervisor || developer) {
        if let Some((provider, reason)) = explicit_revalidation_signal(data) {
            return Some(revalidation_notice(stream, work, provider, reason));
        }
        if reopened_with_invalid_dependency(data) {
            return Some(revalidation_notice(
                stream,
                work,
                None,
                "dependency_revalidation_required",
            ));
        }
    }
    let hint = condition(auth, data, stream, work, ready);
    let health = &data["execution_health"];
    if data["definition_state"] != "enabled"
        || matches!(
            data["runtime"]["state"].as_str(),
            Some("completed" | "cancelled" | "archived")
        )
        || hint.as_ref().is_some_and(|h| {
            !matches!(
                h["code"].as_str(),
                Some("blocked" | "dependency" | "assignment" | "intake")
            )
        })
    {
        return hint;
    }
    let own = data["responsibility"]["relation"] == "owned_by_me";
    let released = ready
        && data["has_required_dependencies"] == true
        && health["reason"] == "reported_dependency"
        && data["waiting_user"] != true;
    // A prior wait must not replace current assignment/intake guidance when
    // the gate has cleared and responsibility has since changed.
    if released && !own {
        return hint;
    }
    if !released && health["needs_attention"] != true {
        return hint;
    }
    let owner = own && developer;
    if !supervisor && !owner {
        return hint;
    }
    let (code, when, basis, op, note) = if released {
        (
            "dependency_ready",
            "the dependency gate now passes for work reported as waiting",
            "current required receipts and adoption checks are satisfied",
            "work.prepare",
            "Refresh the task context and check remaining blockers and ownership before continuing.",
        )
    } else if health["wait_review_due"] == true {
        (
            "wait_review_due",
            "a recorded wait needs follow-up",
            "the recorded wait has lasted at least one day",
            "work.observe",
            "Check whether the blocker still applies and who can resolve it. Keep the wait until its release condition is verified.",
        )
    } else if health["state"] == "silent" || health["state"] == "activity_without_progress" {
        (
            "stalled",
            "current work lacks recent recorded progress",
            if health["state"] == "silent" {
                "no recent activity was recorded"
            } else {
                "recent activity has no corresponding progress report"
            },
            "work.observe",
            "Check the current executor and latest result before following up. Silence alone cannot establish disconnection or permit another run.",
        )
    } else {
        return hint;
    };
    Some(json!({"code":code,"when":when,"because":[basis],
        "action":{"op":op,"query":{"protocol_version":1,"op":op,"work_id":work,
            "workstream_id":stream},"note":note},
        "recheck_on":"progress, wait, responsibility, dependency or authority changes"}))
}

pub(super) fn event_kind<'a>(code: &'a str, data: &Value) -> &'a str {
    match code {
        REVALIDATION_EVENT_KIND => REVALIDATION_EVENT_KIND,
        "dependency" if explicit_revalidation_signal(data).is_some() => REVALIDATION_EVENT_KIND,
        "assignment" | "intake" if data["has_required_dependencies"] == true => "dependency_ready",
        "review" => "review_opened",
        "rework" if data["collaboration"]["review"]["state"] == "rejected" => "review_returned",
        "review_escalation" => "repeated_return",
        "stalled" if data["execution_health"]["state"] == "silent" => "execution_silent",
        "stalled" => "activity_without_progress",
        code => code,
    }
}

/// A new read, lease renewal or repeated activity is not a new stall. An
/// unrelated task event must not reissue a person's lesson confirmation.
pub(super) fn item_key(data: &Value, ownership: i64, hint: &Value, kind: &str) -> PgResult<String> {
    let health = &data["execution_health"];
    let basis = match kind {
        REVALIDATION_EVENT_KIND => json!([
            hint["provider_work_id"],
            hint["invalidation_reason"],
            data["runtime"]
        ]),
        "confirm_lesson" => json!([hint["lesson_id"], hint["lesson_version"]]),
        "execution_silent" | "activity_without_progress" => {
            json!([data["claim"]["id"], health["last_progress_at_unix_ms"]])
        }
        "wait_review_due" => json!([health["wait_since_unix_ms"], health["reason"]]),
        "review_opened" | "review_returned" | "repeated_return" => {
            data["collaboration"]["review"].clone()
        }
        _ => {
            let mut collaboration = data["collaboration"].clone();
            if let Some(source_state) = collaboration["source_state"].as_object_mut() {
                source_state.remove("query_started_at_unix_ms");
            }
            let progress = crate::feedback::effective_progress(data);
            json!({"runtime":data["runtime"],"phase":progress["phase"],
                "blockers":progress["blockers"],"waiting_user":data["waiting_user"],
                "collaboration":collaboration,"dependencies_ready":data["dependencies_ready_advisory"]})
        }
    };
    hash(
        &json!({"work":data["work_id"],"stream":data["workstream_id"],"ownership":ownership,
        "contract":data["contract_hash"],"event_kind":kind,"code":hint["code"],
        "responsibility":data["responsibility"]["version"],"basis":basis}),
    )
}

impl crate::WorkstreamReadStore {
    /// Surface proactive `dependency_revalidation_required` notices for authorized
    /// consumers whose adopted cross-workstream dependencies became invalid
    /// (`export_revoked`, `upstream_contract_changed`, `upstream_selection_changed`,
    /// `artifact_unavailable`), without starting any agent or touching unaffected streams.
    pub async fn dependency_revalidation_notices(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
    ) -> PgResult<Value> {
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .start()
            .await?;
        let mut auth = authenticate(&tx, tenant, project, bearer).await?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let inbox_query: WorkstreamQuery =
            serde_json::from_value(json!({"protocol_version": 1, "op": "work.inbox"}))
                .map_err(|_| PgError::SourceDivergence)?;
        crate::delegation_auth::resolve_agent_read_delegation(
            &tx,
            &mut auth,
            project,
            &inbox_query,
            now_ms,
        )
        .await?;
        authorize_query(&auth, None, None, "work.inbox")?;

        let (streams, tasks, owners) = navigation::visible_work_scope(&auth);
        let rows = tx
            .query(
                "SELECT c.work_id, c.title, c.contract_json::text, c.contract_hash,
                        o.workstream_id, o.ownership_version
                 FROM awr_team.work_contracts c
                 JOIN awr_team.workstream_snapshot_ownership o
                   USING(tenant_id, project_id, snapshot_id, scope_id, work_id)
                 WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3
                   AND c.scope_id='main' AND c.definition_state='enabled'
                   AND (o.workstream_id=ANY($4) OR EXISTS(
                       SELECT 1 FROM unnest($5::text[], $6::text[]) allowed(work_id, workstream_id)
                       WHERE allowed.work_id=c.work_id AND allowed.workstream_id=o.workstream_id))
                 ORDER BY c.work_id",
                &[&tenant, &project, &auth.snapshot, &streams, &tasks, &owners],
            )
            .await?;

        let mut items = Vec::new();
        for row in rows {
            let work: String = row.get(0);
            let title: String = row.get(1);
            let contract_text: String = row.get(2);
            let contract: WorkContract =
                serde_json::from_str(&contract_text).map_err(|_| PgError::SourceDivergence)?;
            let contract_hash: String = row.get(3);
            let stream: String = row.get(4);
            let ownership: i64 = row.get(5);
            let stream_id: Id = stream.parse().map_err(|_| PgError::SourceDivergence)?;
            if !contract
                .dependency_acceptance
                .values()
                .any(|m| matches!(m, awr_team::DependencyAcceptanceMode::CrossWorkstream(_)))
            {
                continue;
            }
            let reader = crate::delegation_auth::navigation_authority(
                &auth,
                Action::WorkRead,
                stream_id,
                &work,
            )?;
            let edges =
                dependencies::for_work(&tx, tenant, project, &reader, &work, &stream, &contract)
                    .await?;
            for edge in edges {
                if edge["adoption_valid"] != false {
                    continue;
                }
                let Some(invalidation_reason) = edge["invalidation_reason"].as_str() else {
                    continue;
                };
                let provider = edge["provider_work_id"].as_str();
                let hint = revalidation_notice(stream_id, &work, provider, invalidation_reason);
                let stub_data = json!({
                    "work_id": work,
                    "workstream_id": stream,
                    "contract_hash": contract_hash,
                    "runtime": Value::Null,
                    "responsibility": {"version": "0"},
                });
                let key = item_key(&stub_data, ownership, &hint, REVALIDATION_EVENT_KIND)?;
                items.push(json!({
                    "item_key": key,
                    "event_kind": REVALIDATION_EVENT_KIND,
                    "work_id": work,
                    "workstream_id": stream,
                    "provider_work_id": provider,
                    "version_policy": edge["version_policy"],
                    "invalidation_reason": invalidation_reason,
                    "contract_hash": contract_hash,
                    "title": title.chars().take(160).collect::<String>(),
                    "guidance": hint,
                    "next_query": hint["action"]["query"],
                    "execution_authorized": false,
                    "automatic_resume": false,
                }));
            }
        }
        tx.commit().await?;
        Ok(json!({
            "protocol_version": 1,
            "scope_id": "main",
            "source_snapshot_id": auth.snapshot,
            "project_revision": auth.revision.to_string(),
            "coordinator_epoch": auth.epoch,
            "data": {
                "identity": navigation::identity(&auth),
                "items": items,
                "execution_authorized": false,
                "automatic_resume": false,
                "state_basis": "current_persistent_facts",
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revalidation_notice_classifies_exact_event_kind_and_never_authorizes_execution() {
        let notice = revalidation_notice(
            Id::from(2),
            "consumer-current",
            Some("provider-a"),
            "upstream_selection_changed",
        );
        assert_eq!(notice["code"], REVALIDATION_EVENT_KIND);
        assert_eq!(notice["invalidation_reason"], "upstream_selection_changed");
        assert_eq!(notice["provider_work_id"], "provider-a");
        assert_eq!(notice["execution_authorized"], false);
        assert_eq!(notice["automatic_resume"], false);
        assert_eq!(notice["action"]["op"], "dependencies.list");
        let basis = notice["because"][0].as_str().unwrap();
        let note = notice["action"]["note"].as_str().unwrap();
        assert!(basis.contains("no longer available"));
        assert!(note.contains("wait for the provider"));

        let data = json!({
            "work_id": "consumer-current",
            "workstream_id": Id::from(2).to_string(),
            "contract_hash": "a".repeat(64),
            "runtime": {"state": "unclaimed", "selected_completion_id": null, "work_version": "2"},
            "responsibility": {"version": "1"},
            "dependency_revalidation": {
                "provider_work_id": "provider-a",
                "invalidation_reason": "export_revoked"
            }
        });
        assert_eq!(
            event_kind(REVALIDATION_EVENT_KIND, &data),
            REVALIDATION_EVENT_KIND
        );
        assert_eq!(event_kind("dependency", &data), REVALIDATION_EVENT_KIND);
        let k1 = item_key(&data, 1, &notice, REVALIDATION_EVENT_KIND).unwrap();
        let notice2 = revalidation_notice(
            Id::from(2),
            "consumer-current",
            Some("provider-a"),
            "export_revoked",
        );
        let k2 = item_key(&data, 1, &notice2, REVALIDATION_EVENT_KIND).unwrap();
        assert_ne!(k1, k2);
    }
}
