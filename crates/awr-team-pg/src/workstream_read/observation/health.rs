//! Visibility into recorded work. A lease, session or recent event is never a
//! connectivity probe. These intervals trigger inspection only, never a write.
use super::*;
use crate::feedback::STALE_AFTER_MS;
use crate::workstream_command::reopen::REOPEN_BOUNDARIES_SQL;
use std::collections::BTreeMap;

// Allow two full feedback windows before asking about missing progress.
const PROGRESS_GAP_MS: i64 = 2 * STALE_AFTER_MS;
const WAIT_REVIEW_MS: i64 = 24 * 60 * 60 * 1000;

pub const DEFAULT_ACTIVE_STALE_MS: i64 = STALE_AFTER_MS;
pub const DEFAULT_PROGRESS_GAP_MS: i64 = PROGRESS_GAP_MS;
pub const DEFAULT_WAIT_REVIEW_MS: i64 = WAIT_REVIEW_MS;

/// Configurable observation thresholds (in milliseconds). Threshold evaluation is
/// read-only and never releases claims, resumes sessions, or authorizes execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthThresholds {
    pub active_stale_ms: i64,
    pub progress_gap_ms: i64,
    pub wait_review_ms: i64,
}

impl Default for HealthThresholds {
    fn default() -> Self {
        Self {
            active_stale_ms: DEFAULT_ACTIVE_STALE_MS,
            progress_gap_ms: DEFAULT_PROGRESS_GAP_MS,
            wait_review_ms: DEFAULT_WAIT_REVIEW_MS,
        }
    }
}

impl HealthThresholds {
    pub fn validate(&self) -> PgResult<()> {
        if self.active_stale_ms <= 0
            || self.progress_gap_ms <= 0
            || self.wait_review_ms <= 0
            || self.progress_gap_ms < self.active_stale_ms
        {
            return Err(PgError::Protocol(
                "health thresholds must be positive with progress_gap_ms >= active_stale_ms".into(),
            ));
        }
        Ok(())
    }
}

/// False-positive tracking record so teams can measure healthy-work alerts before
/// tuning [`HealthThresholds`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FalsePositiveObservation {
    pub work_id: String,
    pub observed_state: String,
    pub confirmed_healthy: bool,
    pub dismissed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_by_actor_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Aggregate false-positive telemetry derived from recorded observations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FalsePositiveSummary {
    pub total: usize,
    pub confirmed_healthy: usize,
    pub dismissed: usize,
    pub false_positive_rate: f64,
}

pub fn summarize_false_positives(
    observations: &[FalsePositiveObservation],
) -> FalsePositiveSummary {
    let total = observations.len();
    let confirmed_healthy = observations.iter().filter(|o| o.confirmed_healthy).count();
    let dismissed = observations
        .iter()
        .filter(|o| o.dismissed_at_ms.is_some())
        .count();
    let false_positive_rate = if total == 0 {
        0.0
    } else {
        confirmed_healthy as f64 / total as f64
    };
    FalsePositiveSummary {
        total,
        confirmed_healthy,
        dismissed,
        false_positive_rate,
    }
}

#[derive(Serialize)]
pub(in crate::workstream_read) struct Scope<'a> {
    pub(in crate::workstream_read) work_id: &'a str,
    pub(in crate::workstream_read) session_id: Option<&'a str>,
    pub(in crate::workstream_read) contract_hash: &'a str,
    pub(in crate::workstream_read) ownership_version: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Signals {
    pub work_activity: Option<i64>,
    pub open_wait: Option<i64>,
    pub review: Option<i64>,
    pub reported_wait: Option<(&'static str, i64)>,
    pub runtime: Option<String>,
    pub session: Option<String>,
    pub recovery: bool,
    pub terminal: bool,
    pub lease_live: Option<bool>,
    pub claimed: Option<i64>,
    pub started: Option<i64>,
    pub activity: Option<i64>,
    pub report: Option<i64>,
    pub progress: Option<i64>,
    pub result: Option<i64>,
}

pub(in crate::workstream_read) struct Reading {
    pub(in crate::workstream_read) signals: Signals,
    row: tokio_postgres::Row,
}

impl Reading {
    /// Use the last report, including repeats, rather than the last change of content.
    pub(in crate::workstream_read) fn current_progress(
        &self,
        contract: &str,
        observed: i64,
    ) -> Option<Value> {
        (self.signals.lease_live == Some(true)).then(|| {
            if self.signals.report.is_some() {
                crate::feedback::report_value(&self.row, "progress", contract, observed)
            } else {
                Value::Null
            }
        })
    }
}

/// Callers supply the already authorized page (without its look-ahead row)
/// or the explicitly selected observation. Never borrow a newer participant's
/// feedback to assess the selected session. Open questions are work-wide.
pub(in crate::workstream_read) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    stream: &str,
    scopes: &[Scope<'_>],
) -> PgResult<BTreeMap<String, Reading>> {
    if scopes.is_empty() {
        return Ok(BTreeMap::new());
    }
    // Compare reports in commit order. Repeated reports, empty checkpoints,
    // usage, lease renewals and changes to wait metadata do not reset progress.
    let rows = tx.query(
        &format!("WITH selected AS MATERIALIZED (
          SELECT b.work_id,b.contract_hash,s.id AS session_id,s.actor_id,s.client_id,s.state AS session_state,
            cp.created_at AS checkpoint_at,r.state AS runtime,r.recovery_blocked,boundary.reopened_at,
            cl.id AS claim_id,cl.acquired_at,
            cl.expires_at>statement_timestamp() AND cl.coordinator_epoch IS NOT DISTINCT FROM $5
              AND cl.fence=r.last_fence AS lease_live,
            x.id AS execution_id,x.state AS execution_state
          FROM jsonb_to_recordset($4) b(work_id text,session_id text,contract_hash text,ownership_version bigint)
          LEFT JOIN ({REOPEN_BOUNDARIES_SQL}) boundary ON boundary.work_id=b.work_id
          LEFT JOIN awr_team.work_runtime r ON r.tenant_id=$1 AND r.project_id=$2
            AND r.scope_id='main' AND r.work_id=b.work_id
          LEFT JOIN awr_team.sessions s ON s.tenant_id=$1 AND s.project_id=$2 AND s.scope_id='main'
            AND s.work_id=b.work_id AND s.workstream_id=$3 AND s.ownership_version=b.ownership_version AND s.id=b.session_id
          LEFT JOIN awr_team.checkpoints cp ON cp.tenant_id=$1 AND cp.project_id=$2
            AND cp.session_id=s.id AND cp.id=s.latest_checkpoint_id
            AND (boundary.reopened_at IS NULL OR cp.observed_revision>=boundary.reopened_at)
          LEFT JOIN awr_team.claims cl ON cl.tenant_id=$1 AND cl.project_id=$2 AND cl.scope_id='main'
            AND cl.work_id=b.work_id AND cl.workstream_id=$3 AND cl.ownership_version=b.ownership_version
            AND cl.session_id=s.id AND cl.actor_id=s.actor_id AND cl.state='active'
          LEFT JOIN LATERAL (SELECT id,state FROM awr_team.executions e
            WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.scope_id='main' AND e.work_id=b.work_id
              AND e.workstream_id=$3 AND e.ownership_version=b.ownership_version AND e.session_id=s.id
              AND e.claim_id=cl.id AND e.fence=cl.fence AND e.contract_hash=b.contract_hash
              AND e.coordinator_epoch=$5 ORDER BY e.id DESC LIMIT 1) x ON true
        ), reports AS (
          SELECT s.work_id,c.id,c.observed_revision,c.created_at,c.progress_json->'waits' AS waits,
            c.progress_json - ARRAY['waits','blockers'] AS content,
            CASE WHEN c.progress_json->>'phase' IN ('blocked','waiting_user')
                     OR c.progress_json->'blockers'->0 IS NOT NULL THEN 'reported_blocker'
                 WHEN c.progress_json->>'phase'='waiting_dependency' THEN 'reported_dependency'
                 WHEN c.progress_json->>'phase' IN ('ready_for_review','delivered') THEN 'reported_ready' END AS blocker
          FROM selected s JOIN awr_team.checkpoints c ON c.tenant_id=$1 AND c.project_id=$2
            AND c.session_id=s.session_id AND c.contract_hash=s.contract_hash
            AND (s.acquired_at IS NULL OR c.created_at>=s.acquired_at)
          WHERE c.progress_json IS NOT NULL
            AND (s.reopened_at IS NULL OR c.observed_revision>=s.reopened_at)
        ), changes AS (
          SELECT work_id,id,observed_revision,created_at,waits,blocker,
            content IS DISTINCT FROM lag(content) OVER w AS changed,
            blocker IS DISTINCT FROM lag(blocker) OVER w AS wait_changed
          FROM reports WINDOW w AS (PARTITION BY work_id ORDER BY observed_revision,created_at,id)
        ), activity AS (
          SELECT s.work_id,max(ev.created_at) AS work_activity,
            max(ev.created_at) FILTER (WHERE ev.actor_id=s.actor_id AND ev.payload_json->>'session_id'=s.session_id) AS session_activity,
            max(ev.created_at) FILTER (WHERE ev.event_type='execution.start' AND ev.payload_json->>'execution_id'=s.execution_id) AS started,
            max(ev.created_at) FILTER (WHERE ev.event_type IN ('execution.report','execution.attest')
              AND ev.payload_json->>'execution_id'=s.execution_id) AS result
          FROM selected s JOIN awr_team.events ev ON ev.tenant_id=$1 AND ev.project_id=$2
            AND ev.work_id=s.work_id AND ev.workstream_id=$3 GROUP BY s.work_id
        )
        SELECT s.work_id,s.runtime,s.session_state,s.recovery_blocked,s.execution_state,
          CASE WHEN s.claim_id IS NOT NULL THEN s.lease_live END AS lease_live,
          (extract(epoch FROM s.acquired_at)*1000)::bigint AS claimed,
          (extract(epoch FROM a.started)*1000)::bigint AS started,
          (extract(epoch FROM a.result)*1000)::bigint AS result,
          (extract(epoch FROM a.work_activity)*1000)::bigint AS work_activity,
          (extract(epoch FROM greatest(a.session_activity,s.checkpoint_at,s.acquired_at,a.result))*1000)::bigint AS activity,
          (extract(epoch FROM w.created_at)*1000)::bigint AS open_wait,
          (extract(epoch FROM rev.created_at)*1000)::bigint AS review,
          (extract(epoch FROM p.created_at)*1000)::bigint AS report,p.id,p.waits,p.blocker,
          cp.progress_json AS report_body,cp.next_action,cp.observed_revision,s.contract_hash,
          s.session_id,s.actor_id,s.client_id,actor.display_name,
          (extract(epoch FROM progress.created_at)*1000)::bigint AS progress,
          (extract(epoch FROM blocked.created_at)*1000)::bigint AS blocked
        FROM selected s LEFT JOIN activity a USING(work_id)
        LEFT JOIN awr_team.wait_items w ON w.tenant_id=$1 AND w.project_id=$2 AND w.work_id=s.work_id AND w.state='open'
        LEFT JOIN LATERAL (SELECT created_at,state FROM awr_team.review_rounds
          WHERE tenant_id=$1 AND project_id=$2 AND work_id=s.work_id AND contract_hash=s.contract_hash
          ORDER BY round_index DESC LIMIT 1) rev ON rev.state='open'
        LEFT JOIN (SELECT DISTINCT ON (work_id) work_id,id,waits,blocker,created_at FROM changes
          ORDER BY work_id,observed_revision DESC,created_at DESC,id DESC) p ON p.work_id=s.work_id
        LEFT JOIN awr_team.checkpoints cp ON s.lease_live AND cp.tenant_id=$1 AND cp.project_id=$2
          AND cp.session_id=s.session_id AND cp.id=p.id
        LEFT JOIN awr_team.actors actor ON actor.tenant_id=$1 AND actor.id=s.actor_id AND cp.id IS NOT NULL
        LEFT JOIN (SELECT DISTINCT ON (work_id) work_id,created_at FROM changes WHERE changed
          ORDER BY work_id,observed_revision DESC,created_at DESC,id DESC) progress ON progress.work_id=s.work_id
        LEFT JOIN (SELECT DISTINCT ON (work_id) work_id,created_at FROM changes WHERE wait_changed
          ORDER BY work_id,observed_revision DESC,created_at DESC,id DESC) blocked ON blocked.work_id=s.work_id"),
        &[&tenant,&project,&stream,&json!(scopes),&auth.epoch]).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let execution: Option<&str> = row.get("execution_state");
            let lease_live: Option<bool> = row.get("lease_live");
            let report: Option<i64> = row.get("report");
            let structured = report.and_then(|at| {
                let waits = crate::feedback::structured_waits_from_waits_value(
                    row.get::<_, Option<Value>>("waits").as_ref(),
                    row.get("id"),
                    at,
                    true,
                );
                waits["items"]
                    .as_array()?
                    .iter()
                    .filter_map(|item| item["since_unix_ms"].as_i64())
                    .min()
            });
            let reported_wait = structured
                .map(|since| ("structured_wait", since))
                .or_else(|| {
                    let kind = match row.get::<_, Option<&str>>("blocker")? {
                        "reported_dependency" => "reported_dependency",
                        "reported_ready" => "reported_ready",
                        _ => "reported_blocker",
                    };
                    Some((kind, row.get::<_, Option<i64>>("blocked")?))
                });
            let signals = Signals {
                work_activity: row.get("work_activity"),
                open_wait: row.get("open_wait"),
                review: row.get("review"),
                reported_wait,
                runtime: row.get("runtime"),
                session: row.get("session_state"),
                recovery: row.get::<_, Option<bool>>("recovery_blocked") == Some(true)
                    || execution == Some("unknown")
                    || (matches!(execution, Some("prepared" | "running"))
                        && lease_live != Some(true)),
                terminal: matches!(execution, Some("succeeded" | "cancelled" | "failed")),
                lease_live,
                claimed: row.get("claimed"),
                started: row.get("started"),
                activity: row.get("activity"),
                report,
                progress: row.get("progress"),
                result: row.get("result"),
            };
            (row.get("work_id"), Reading { signals, row })
        })
        .collect())
}

impl Signals {
    fn progress_at(&self) -> Option<i64> {
        self.progress.max(self.result)
    }

    pub(in crate::workstream_read) fn summary(&self, now: i64, definition: &str) -> Value {
        self.summary_with_thresholds(now, definition, &HealthThresholds::default())
    }

    pub fn summary_with_thresholds(
        &self,
        now: i64,
        definition: &str,
        thresholds: &HealthThresholds,
    ) -> Value {
        let wait = self
            .open_wait
            .map(|t| ("open_wait", t))
            .or_else(|| self.review.map(|t| ("review_pending", t)))
            .or(self.reported_wait);
        let progress = self.progress_at();
        // A fresh claim or start gets its own grace period, even if the
        // previous attempt never left a progress report.
        let baseline = self.claimed.max(self.started).max(progress);
        let (state, reason) = if self.recovery {
            ("recovery", "unresolved_effects")
        } else if self.runtime.as_deref() == Some("completed") {
            ("completed", "recorded_completion")
        } else if definition != "enabled"
            || matches!(self.runtime.as_deref(), Some("cancelled" | "archived"))
        {
            ("inactive", "work_inactive")
        } else if let Some((kind, _)) = wait {
            ("waiting", kind)
        } else if self.terminal {
            ("inactive", "execution_ended")
        } else if self.session.as_deref() != Some("active") {
            ("inactive", "no_active_session")
        } else if self.lease_live == Some(false) {
            ("inactive", "claim_not_live")
        } else if baseline.is_some_and(|t| t > now) || self.activity.is_some_and(|t| t > now) {
            ("unknown", "clock_mismatch")
        } else if progress.is_some_and(|t| now.saturating_sub(t) < thresholds.progress_gap_ms) {
            ("progressing", "recent_progress_report")
        } else if self.lease_live != Some(true) {
            ("unknown", "no_live_claim")
        } else if baseline.is_none_or(|t| now.saturating_sub(t) < thresholds.progress_gap_ms) {
            ("unknown", "awaiting_progress_report")
        } else if self
            .activity
            .is_some_and(|t| now.saturating_sub(t) <= thresholds.active_stale_ms)
        {
            ("activity_without_progress", "recent_activity_only")
        } else {
            ("silent", "no_recent_activity")
        };
        let since = wait.filter(|_| state == "waiting").map(|(_, t)| t);
        let due = since.is_some_and(|t| now.saturating_sub(t) >= thresholds.wait_review_ms);
        json!({"state":state,"reason":reason,"wait_since_unix_ms":since,"wait_review_due":due,
            "needs_attention":due || matches!(state,"recovery"|"activity_without_progress"|"silent")})
    }

    /// Evaluate recorded execution health signals under explicit configurable
    /// thresholds and optional false-positive dismissal metadata. Always preserves
    /// read-only governance flags (`automatic_release: false`,
    /// `automatic_resume: false`, `execution_authorized: false`).
    pub fn evaluate_with_thresholds(
        &self,
        now: i64,
        definition: &str,
        thresholds: &HealthThresholds,
        false_positive: Option<&FalsePositiveObservation>,
    ) -> PgResult<Value> {
        thresholds.validate()?;
        let mut result = self.summary_with_thresholds(now, definition, thresholds);
        result["report_stale"] = json!(
            self.report
                .map(|t| now.saturating_sub(t) > thresholds.active_stale_ms)
        );
        result["thresholds_ms"] = json!({
            "activity": thresholds.active_stale_ms,
            "progress": thresholds.progress_gap_ms,
            "wait_review": thresholds.wait_review_ms,
        });
        if let Some(fp) = false_positive {
            result["false_positive"] = json!(fp);
            if fp.confirmed_healthy && fp.dismissed_at_ms.is_some() {
                result["dismissed_as_healthy"] = json!(true);
            }
        }
        result["automatic_release"] = json!(false);
        result["automatic_resume"] = json!(false);
        result["execution_authorized"] = json!(false);
        Ok(result)
    }

    pub(super) fn detail(self, data: &Value, requested_session: Option<&str>) -> Value {
        self.detail_with_thresholds(data, requested_session, &HealthThresholds::default())
    }

    pub fn detail_with_thresholds(
        mut self,
        data: &Value,
        requested_session: Option<&str>,
        thresholds: &HealthThresholds,
    ) -> Value {
        // A detailed read also has the work-wide recovery and delivery guards.
        let collaboration = &data["collaboration"];
        self.recovery |= data["execution"]["state"] == "unknown"
            || collaboration["recovery"].as_object().is_some_and(|guards| {
                guards
                    .iter()
                    .any(|(k, v)| k != "expired_claim" && v == true)
            });
        if collaboration["review"]["current_candidate"] == false {
            self.review = None;
        }
        let now = data["observed_at_unix_ms"].as_i64().unwrap_or_default();
        let mut result = self.summary_with_thresholds(
            now,
            data["definition_state"].as_str().unwrap_or_default(),
            thresholds,
        );
        if data["dependencies_ready_advisory"] == false
            && !matches!(
                result["state"].as_str(),
                Some("waiting" | "inactive" | "completed" | "recovery")
            )
        {
            result["state"] = json!("waiting");
            result["reason"] = json!("dependency");
            result["needs_attention"] = json!(false);
        }
        let next = if result["needs_attention"] == true || result["reason"] == "claim_not_live" {
            let op = if result["state"] == "waiting" {
                "work.observe"
            } else {
                "work.recovery"
            };
            let mut query = json!({"protocol_version":1,"op":op,
                "work_id":data["work_id"],"workstream_id":data["workstream_id"]});
            if let Some(session) = requested_session {
                query["session_id"] = json!(session);
            }
            query
        } else {
            Value::Null
        };
        result["last_progress_at_unix_ms"] = json!(self.progress_at());
        result["scope"] = json!("selected_session");
        result["progress_basis"] = json!(self.progress_at().map(|at| if self.result == Some(at) {
            "recorded_execution_result"
        } else {
            "changed_caller_report"
        }));
        result["last_activity_at_unix_ms"] = json!(self.activity);
        result["report_stale"] = json!(
            self.report
                .map(|t| now.saturating_sub(t) > thresholds.active_stale_ms)
        );
        result["lease_live"] = json!(self.lease_live);
        result["connectivity"] = json!("unknown");
        result["thresholds_ms"] = json!({"activity":thresholds.active_stale_ms,"progress":thresholds.progress_gap_ms,"wait_review":thresholds.wait_review_ms});
        result["next_query"] = next;
        result["automatic_release"] = json!(false);
        result["automatic_resume"] = json!(false);
        result["execution_authorized"] = json!(false);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 3 * WAIT_REVIEW_MS;

    fn active() -> Signals {
        Signals {
            session: Some("active".into()),
            lease_live: Some(true),
            claimed: Some(NOW - PROGRESS_GAP_MS),
            activity: Some(NOW - STALE_AFTER_MS),
            ..Signals::default()
        }
    }

    #[test]
    fn grace_windows_and_clock_uncertainty_do_not_claim_disconnection() {
        let mut signals = active();
        assert_eq!(signals.summary(NOW - 1, "enabled")["state"], "unknown");
        assert_eq!(
            signals.summary(NOW, "enabled")["state"],
            "activity_without_progress"
        );
        assert_eq!(signals.summary(NOW + 1, "enabled")["state"], "silent");
        signals.started = Some(NOW - 1);
        assert_eq!(signals.summary(NOW, "enabled")["needs_attention"], false);
        signals.started = None;
        signals.activity = Some(NOW + 1);
        assert_eq!(signals.summary(NOW, "enabled")["reason"], "clock_mismatch");
        signals.activity = None;
        signals.lease_live = None;
        assert_eq!(signals.summary(NOW, "enabled")["needs_attention"], false);
    }

    #[test]
    fn waits_completion_and_recovery_take_precedence_over_missing_updates() {
        let mut signals = active();
        signals.review = Some(NOW - WAIT_REVIEW_MS);
        assert_eq!(
            signals.summary(NOW - 1, "enabled")["needs_attention"],
            false
        );
        assert_eq!(signals.summary(NOW, "enabled")["wait_review_due"], true);
        assert_eq!(signals.summary(NOW, "archived")["state"], "inactive");
        signals.runtime = Some("completed".into());
        let complete = signals.summary(NOW, "enabled");
        assert_eq!(complete["state"], "completed");
        assert_eq!(complete["needs_attention"], false);
        signals.recovery = true;
        let blocked = signals.summary(NOW, "enabled");
        assert_eq!(blocked["state"], "recovery");
        assert_eq!(blocked["wait_review_due"], false);
        assert_eq!(blocked["needs_attention"], true);
    }
}
