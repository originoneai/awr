//! Bind terminal advice to the selected version; unsettled effects retain priority.
use super::*;

pub(crate) struct ConfirmedIntentRecords<'a> {
    pub work_id: &'a str,
    pub intent_id: &'a str,
    pub intent_connector_id: &'a str,
    pub request_text: &'a str,
    pub eligibility_text: &'a str,
    pub eligibility_digest: &'a str,
    pub inbox_state: Option<&'a str>,
    pub inbox_connector_id: Option<&'a str>,
    pub insp_binding_digest: Option<&'a str>,
    pub insp_selection_version: Option<i64>,
    pub insp_source_snapshot_id: Option<&'a str>,
    pub insp_ownership_version: Option<i64>,
    pub insp_coordinator_epoch: Option<&'a str>,
    pub insp_connector_version: Option<i64>,
    pub current_epoch: &'a str,
    pub selected: Option<(&'a str, i64, &'a str, i64, &'a str, &'a str)>,
}

fn canonical_positive_i64(s: &str) -> Option<i64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok().filter(|&v| v > 0)
}

/// Shared typed validation of a confirmed integration intent's persisted
/// `request_json`, `eligibility_json`, `eligibility_digest`, inbox state,
/// and inspection binding across both replay (`require_confirmed_integration_in_tx`)
/// and projection (`project_merged`).
pub(crate) fn validate_confirmed_intent_records(r: &ConfirmedIntentRecords<'_>) -> bool {
    if r.inbox_state != Some("applied") || r.inbox_connector_id != Some(r.intent_connector_id) {
        return false;
    }
    let Ok(req_val) = serde_json::from_str::<Value>(r.request_text) else {
        return false;
    };
    let Ok(prepare) = serde_json::from_value::<PrepareDeliveryIntegration>(
        req_val.get("prepare").cloned().unwrap_or(Value::Null),
    ) else {
        return false;
    };
    let Ok(request) = serde_json::from_value::<awr_team::delivery::IntegrationRequest>(
        req_val.get("request").cloned().unwrap_or(Value::Null),
    ) else {
        return false;
    };
    let Ok(elig_val) = serde_json::from_str::<Value>(r.eligibility_text) else {
        return false;
    };
    if awr_team::request_hash(&elig_val).ok().as_deref() != Some(r.eligibility_digest) {
        return false;
    }
    if prepare.connector_id != r.intent_connector_id
        || prepare.read_set.work_id != r.work_id
        || prepare.read_set.authority_version.trim().is_empty()
        || request.request_id.as_str() != r.intent_id
    {
        return false;
    }
    if elig_val.get("connector_id").and_then(Value::as_str) != Some(prepare.connector_id.as_str())
        || elig_val.get("connector_version").and_then(Value::as_str)
            != Some(prepare.connector_version.as_str())
        || elig_val.get("candidate_digest").and_then(Value::as_str)
            != Some(prepare.candidate_digest.as_str())
        || elig_val.get("selection_version").and_then(Value::as_str)
            != Some(prepare.selection_version.as_str())
        || elig_val.get("read_set") != Some(&json!(&prepare.read_set))
    {
        return false;
    }
    let Some(prep_conn_ver) = canonical_positive_i64(&prepare.connector_version) else {
        return false;
    };
    let Some(prep_sel_ver) = canonical_positive_i64(&prepare.selection_version) else {
        return false;
    };
    let Some(prep_own_ver) = canonical_positive_i64(&prepare.read_set.ownership_version) else {
        return false;
    };
    if r.insp_connector_version != Some(prep_conn_ver)
        || r.insp_binding_digest != Some(prepare.candidate_digest.as_str())
        || r.insp_selection_version != Some(prep_sel_ver)
        || r.insp_source_snapshot_id != Some(prepare.read_set.source_snapshot_id.as_str())
        || r.insp_ownership_version != Some(prep_own_ver)
        || r.insp_coordinator_epoch != Some(prepare.read_set.coordinator_epoch.as_str())
    {
        return false;
    }
    if !r.current_epoch.is_empty() && prepare.read_set.coordinator_epoch != r.current_epoch {
        return false;
    }
    if let Some((sel_digest, sel_ver, sel_snap, sel_own, sel_ws, sel_contract)) = r.selected
        && (prepare.candidate_digest != sel_digest
            || prep_sel_ver != sel_ver
            || prepare.read_set.source_snapshot_id != sel_snap
            || prep_own_ver != sel_own
            || prepare.read_set.workstream_id.to_string() != sel_ws
            || prepare.read_set.contract_hash != sel_contract)
    {
        return false;
    }
    true
}

impl DeliverySyncStore {
    pub(crate) async fn integration_summary_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        work: &str,
        id: Option<&str>,
    ) -> PgResult<Value> {
        Ok(
            Self::integration_summaries_in_tx(tx, tenant, project, auth, &[work.into()], id)
                .await?
                .remove(work)
                .unwrap_or(Value::Null),
        )
    }

    /// The same selected-version summary used by work.snapshot, batched for a page.
    pub(crate) async fn integration_summaries_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        works: &[String],
        id: Option<&str>,
    ) -> PgResult<std::collections::BTreeMap<String, Value>> {
        // The carry across snapshots below repeats completion::carried_across_snapshots.
        let row = tx.query("SELECT DISTINCT ON (i.work_id) i.id,i.state,r.execution_id,
            coalesce((s.source_snapshot_id=$4
                OR (EXISTS(SELECT 1 FROM awr_team.work_runtime wr
                     WHERE (wr.tenant_id,wr.project_id,wr.scope_id,wr.work_id)=(s.tenant_id,s.project_id,s.scope_id,s.work_id)
                       AND wr.state='completed' AND wr.selected_completion_id IS NOT NULL)
                  AND EXISTS(SELECT 1 FROM awr_team.work_contracts oc
                     WHERE (oc.tenant_id,oc.project_id,oc.scope_id,oc.work_id,oc.snapshot_id)
                       =(s.tenant_id,s.project_id,s.scope_id,s.work_id,s.source_snapshot_id)
                       AND oc.contract_hash=wc.contract_hash)))
              AND s.ownership_version=o.ownership_version
              AND ($5 = '' OR cl.coordinator_epoch = $5)
              AND c.body_json->'binding'->>'contract_hash'=wc.contract_hash
              AND i.request_json#>>'{prepare,candidate_digest}'=s.binding_digest
              AND jsonb_typeof(i.request_json#>'{prepare,selection_version}')='string'
              AND i.request_json#>>'{prepare,selection_version}'=s.selection_version::text
              AND i.request_json#>>'{prepare,read_set,source_snapshot_id}'=s.source_snapshot_id
              AND i.request_json#>>'{prepare,read_set,coordinator_epoch}'=$5
              AND jsonb_typeof(i.request_json#>'{prepare,read_set,ownership_version}')='string'
              AND i.request_json#>>'{prepare,read_set,ownership_version}'=o.ownership_version::text
              AND i.request_json#>>'{prepare,read_set,work_id}'=wc.work_id
              AND i.request_json#>>'{prepare,read_set,workstream_id}'=o.workstream_id
              AND i.request_json#>>'{prepare,read_set,contract_hash}'=wc.contract_hash,false),
            coalesce(f.envelope_json#>>'{record,data,outcome}'='rejected'
              AND jsonb_typeof(f.envelope_json#>'{record,data,result_revision}')='object'
              AND (f.envelope_json#>>'{record,data,binding,target,precondition,kind}'='missing'
                OR f.envelope_json#>'{record,data,result_revision}'<>f.envelope_json#>'{record,data,binding,target,precondition,revision}'),false),i.work_id,
            wc.contract_json::text,wc.contract_hash,wc.work_id
        FROM awr_team.delivery_integration_intents i
        LEFT JOIN awr_team.delivery_selections s ON (s.tenant_id,s.project_id,s.work_id)=(i.tenant_id,i.project_id,i.work_id) AND s.scope_id='main'
        LEFT JOIN awr_team.claims cl ON (cl.tenant_id,cl.project_id,cl.id)=(s.tenant_id,s.project_id,s.claim_id)
        LEFT JOIN awr_team.delivery_candidates c ON (c.tenant_id,c.project_id,c.binding_digest)=(s.tenant_id,s.project_id,s.binding_digest)
        LEFT JOIN awr_team.workstream_snapshot_ownership o ON (o.tenant_id,o.project_id,o.work_id,o.scope_id)=(s.tenant_id,s.project_id,s.work_id,s.scope_id) AND o.snapshot_id=$4
        LEFT JOIN awr_team.work_contracts wc ON (wc.tenant_id,wc.project_id,wc.work_id,wc.scope_id,wc.snapshot_id)=(o.tenant_id,o.project_id,o.work_id,o.scope_id,o.snapshot_id)
        LEFT JOIN awr_team.review_rounds r ON (r.tenant_id,r.project_id,r.work_id)=(i.tenant_id,i.project_id,i.work_id) AND r.id=i.request_json#>>'{prepare,review_round_id}'
        LEFT JOIN awr_team.delivery_facts f ON (f.tenant_id,f.project_id,f.id)=(i.tenant_id,i.project_id,i.confirmation_fact_id)
        WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.work_id=ANY($3) AND ($6::text IS NULL OR i.id=$6)
        ORDER BY i.work_id,(i.state IN ('dispatched','unknown')) DESC,i.created_at DESC,i.id DESC",
            &[&tenant,&project,&works,&auth.snapshot,&auth.epoch,&id]).await?;
        Ok(row
            .into_iter()
            .map(|r| {
                let contract_body_valid = match (
                    r.get::<_, Option<String>>(6),
                    r.get::<_, Option<String>>(7),
                    r.get::<_, Option<String>>(8),
                ) {
                    (Some(text), Some(hash), Some(wid)) => {
                        serde_json::from_str::<awr_team::WorkContract>(&text)
                            .ok()
                            .is_some_and(|c| {
                                c.work_id.as_str() == wid
                                    && c.hash().ok().as_deref() == Some(hash.as_str())
                            })
                    }
                    _ => false,
                };
                (
                    r.get::<_, String>(5),
                    json!({"id":r.get::<_,String>(0),
            "state":r.get::<_,String>(1),"reviewed_execution_id":r.get::<_,Option<String>>(2),
            "current_binding":r.get::<_,bool>(3) && contract_body_valid,"target_changed":r.get::<_,bool>(4)}),
                )
            })
            .collect())
    }

    /// Whether completing the work must wait for a confirmed integration: the project declared a
    /// delivery chain for it (the same test that makes a candidate mandatory for review), a
    /// candidate is selected, and its completion policy can be integrated at all. Report-only
    /// work and ordinary human confirmation, which cannot prepare an integration, complete as
    /// before.
    pub(crate) async fn delivers_into_repository_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        work: &str,
        policy: &str,
    ) -> PgResult<bool> {
        if !eligibility::supports_integration(policy)
            || !crate::delivery_sync::review_submission::configured(tx, tenant, project, work)
                .await?
        {
            return Ok(false);
        }
        Ok(tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_selections
                    WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3)",
                &[&tenant, &project, &work],
            )
            .await?
            .get(0))
    }

    /// A work that delivers a selected candidate into a repository is complete only after the
    /// integration of exactly that candidate was confirmed. An integration belongs to the
    /// selection it was prepared for: same candidate digest, selection version, source snapshot
    /// and ownership of the selection, and the candidate's own contract and workstream. Integrations
    /// of earlier versions are history and do not count, and a confirmation counts only if it was
    /// current when it was recorded. The refusal names the state that is missing.
    pub(crate) async fn require_confirmed_integration_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        work: &str,
    ) -> PgResult<()> {
        // Most relevant first (unsettled attempts, then the newest): the first intent of this
        // selection explains the refusal unless a later one is the confirmation. A rejected
        // attempt "saw another target" under the same rule as `integration_summary_in_tx`.
        let rows = tx
            .query(
                "SELECT i.state,i.confirmation_current,
                    coalesce(f.envelope_json#>>'{record,data,outcome}'='rejected'
                      AND jsonb_typeof(f.envelope_json#>'{record,data,result_revision}')='object'
                      AND (f.envelope_json#>>'{record,data,binding,target,precondition,kind}'='missing'
                        OR f.envelope_json#>'{record,data,result_revision}'<>f.envelope_json#>'{record,data,binding,target,precondition,revision}'),false),
                    f.envelope_json::text,f.inbox_id,s.binding_digest,c.body_json::text,
                    i.id,
                    COALESCE(p.coordinator_epoch, ''),
                    COALESCE(x.created_at >= i.dispatched_at AND di.recorded_at >= i.dispatched_at, FALSE),
                    i.connector_id,
                    i.request_json::text,
                    i.eligibility_json::text,
                    i.eligibility_digest,
                    di.state,
                    di.connector_id,
                    x.binding_digest,
                    x.selection_version,
                    x.source_snapshot_id,
                    x.ownership_version,
                    x.coordinator_epoch,
                    x.connector_version,
                    s.selection_version,
                    s.source_snapshot_id,
                    s.ownership_version,
                    c.body_json->'binding'->>'workstream_id',
                    c.body_json->'binding'->>'contract_hash'
                 FROM awr_team.delivery_integration_intents i
                 JOIN awr_team.projects p ON (p.tenant_id,p.id)=(i.tenant_id,i.project_id)
                 JOIN awr_team.delivery_selections s ON (s.tenant_id,s.project_id,s.work_id)=(i.tenant_id,i.project_id,i.work_id) AND s.scope_id='main'
                 JOIN awr_team.delivery_candidates c ON (c.tenant_id,c.project_id,c.binding_digest)=(s.tenant_id,s.project_id,s.binding_digest)
                 LEFT JOIN awr_team.delivery_facts f ON (f.tenant_id,f.project_id,f.id)=(i.tenant_id,i.project_id,i.confirmation_fact_id)
                 LEFT JOIN awr_team.delivery_inbox di ON (di.tenant_id,di.project_id,di.id)=(f.tenant_id,f.project_id,f.inbox_id)
                 LEFT JOIN awr_team.delivery_inspections x ON (x.tenant_id,x.project_id,x.id)=(di.tenant_id,di.project_id,di.inspection_id)
                 WHERE i.tenant_id=$1 AND i.project_id=$2 AND i.work_id=$3
                   AND i.request_json#>>'{prepare,candidate_digest}'=s.binding_digest
                   AND i.request_json#>>'{prepare,selection_version}'=s.selection_version::text
                   AND i.request_json#>>'{prepare,read_set,source_snapshot_id}'=s.source_snapshot_id
                   AND i.request_json#>>'{prepare,read_set,ownership_version}'=s.ownership_version::text
                   AND i.request_json#>>'{prepare,read_set,work_id}'=s.work_id
                   AND i.request_json#>>'{prepare,read_set,workstream_id}'=c.body_json->'binding'->>'workstream_id'
                   AND i.request_json#>>'{prepare,read_set,contract_hash}'=c.body_json->'binding'->>'contract_hash'
                 ORDER BY (i.state IN ('dispatched','unknown')) DESC,i.created_at DESC,i.id DESC",
                &[&tenant, &project, &work],
            )
            .await?;
        let mut explained: Option<&'static str> = None;
        for row in &rows {
            let state: String = row.get(0);
            let confirmation_current = row.get::<_, Option<bool>>(1).unwrap_or(false);
            if state == "confirmed" && confirmation_current {
                let fact_env_text: Option<String> = row.get(3);
                let fact_inbox: Option<String> = row.get(4);
                let binding_digest: String = row.get(5);
                let candidate_text: String = row.get(6);
                let candidate_json: Value =
                    serde_json::from_str(&candidate_text).map_err(|_| PgError::SourceDivergence)?;
                let intent_id: String = row.get(7);
                let project_epoch: String = row.get(8);
                let after_dispatch: bool = row.get(9);
                let intent_connector_id: String = row.get(10);
                let request_text: String = row.get(11);
                let eligibility_text: String = row.get(12);
                let eligibility_digest: String = row.get(13);
                let inbox_state: Option<String> = row.get(14);
                let inbox_connector_id: Option<String> = row.get(15);
                let insp_binding_digest: Option<String> = row.get(16);
                let insp_selection_version: Option<i64> = row.get(17);
                let insp_source_snapshot_id: Option<String> = row.get(18);
                let insp_ownership_version: Option<i64> = row.get(19);
                let insp_coordinator_epoch: Option<String> = row.get(20);
                let insp_connector_version: Option<i64> = row.get(21);
                let sel_version: i64 = row.get(22);
                let sel_snapshot: String = row.get(23);
                let sel_ownership: i64 = row.get(24);
                let sel_workstream: Option<String> = row.get(25);
                let sel_contract: Option<String> = row.get(26);
                let intent_records_ok = after_dispatch
                    && sel_workstream
                        .as_deref()
                        .zip(sel_contract.as_deref())
                        .is_some_and(|(ws, ch)| {
                            validate_confirmed_intent_records(&ConfirmedIntentRecords {
                                work_id: work,
                                intent_id: &intent_id,
                                intent_connector_id: &intent_connector_id,
                                request_text: &request_text,
                                eligibility_text: &eligibility_text,
                                eligibility_digest: &eligibility_digest,
                                inbox_state: inbox_state.as_deref(),
                                inbox_connector_id: inbox_connector_id.as_deref(),
                                insp_binding_digest: insp_binding_digest.as_deref(),
                                insp_selection_version,
                                insp_source_snapshot_id: insp_source_snapshot_id.as_deref(),
                                insp_ownership_version,
                                insp_coordinator_epoch: insp_coordinator_epoch.as_deref(),
                                insp_connector_version,
                                current_epoch: &project_epoch,
                                selected: Some((
                                    &binding_digest,
                                    sel_version,
                                    &sel_snapshot,
                                    sel_ownership,
                                    ws,
                                    ch,
                                )),
                            })
                        });
                let fact_valid =
                    if intent_records_ok {
                        match (fact_env_text, fact_inbox) {
                            (Some(env_text), Some(inbox_id)) => Box::pin(
                                crate::delivery_releases::is_confirmed_integration_fact_valid_in_tx(
                                    tx,
                                    tenant,
                                    project,
                                    work,
                                    &env_text,
                                    inbox_id,
                                    &intent_id,
                                    &binding_digest,
                                    &candidate_json,
                                ),
                            )
                            .await?,
                            _ => false,
                        }
                    } else {
                        false
                    };
                if fact_valid {
                    return Ok(());
                }
                explained.get_or_insert(if row.get::<_, bool>(2) {
                    "integration_target_changed"
                } else {
                    "integration_confirmation_not_current"
                });
                continue;
            }
            explained.get_or_insert(match state.as_str() {
                "prepared" | "leased" => "integration_prepared",
                "dispatched" => "integration_dispatched",
                "unknown" => "integration_unknown",
                "rejected" if row.get::<_, bool>(2) => "integration_target_changed",
                "rejected" => "integration_rejected",
                "confirmed" => "integration_confirmation_not_current",
                _ => "integration_not_prepared",
            });
        }
        Err(PgError::IntegrationNotConfirmed {
            reason: explained.unwrap_or("integration_not_prepared"),
        })
    }
}
