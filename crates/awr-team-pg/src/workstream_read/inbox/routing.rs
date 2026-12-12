//! One live condition per work. Inspection reminders belong to discovery only:
//! they must not replace a member's actual next command in work.prepare.
use super::*;

pub(super) fn current(
    auth: &ReaderAuthority,
    data: &Value,
    stream: Id,
    work: &str,
) -> Option<Value> {
    let ready = data["dependencies_ready_advisory"] == true;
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
    let supervisor = permits(auth, Action::WorkAssign, "task.assign", stream, work);
    let owner = own
        && permits(
            auth,
            Action::ClaimManageOwn,
            "task.claim_available",
            stream,
            work,
        );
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
            json!({"runtime":data["runtime"],"phase":data["progress"]["phase"],
                "blockers":data["progress"]["blockers"],"waiting_user":data["waiting_user"],
                "collaboration":collaboration,"dependencies_ready":data["dependencies_ready_advisory"]})
        }
    };
    hash(
        &json!({"work":data["work_id"],"stream":data["workstream_id"],"ownership":ownership,
        "contract":data["contract_hash"],"event_kind":kind,"code":hint["code"],
        "responsibility":data["responsibility"]["version"],"basis":basis}),
    )
}
