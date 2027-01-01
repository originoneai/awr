//! Current actionable conditions, projected from durable facts without a second ledger.
use super::*;
use crate::workstream_command::reopen::LAST_REOPEN_SQL;
use crate::workstream_command::task_intake::continuation;
use awr_team::Action;
use awr_team::delivery::{DeliveryEnvelope, DeliveryRecord};

mod routing;

pub(super) fn valid_contract_body(text: &str, work: &str, hash: &str) -> bool {
    serde_json::from_str::<awr_team::WorkContract>(text)
        .ok()
        .is_some_and(|c| c.work_id.as_str() == work && c.hash().ok().as_deref() == Some(hash))
}

/// Read one work's compact collaboration facts in the same authenticated snapshot.
/// Provider history, credential bindings and caller-declared narrative stay out.
pub(super) async fn facts(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
    contract: &str,
    ownership: i64,
) -> PgResult<Value> {
    let (binding, _) = work_binding(tx, tenant, project, auth, work).await?;
    authorize_query(auth, Some(binding.workstream_id), Some(work), "work.inbox")?;
    let barriers = tx.query_one("SELECT
        EXISTS(SELECT 1 FROM awr_team.executions e WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=$3
          AND e.state NOT IN ('succeeded','failed','cancelled') AND (e.state='unknown'
            OR e.contract_hash<>$4 OR e.coordinator_epoch IS DISTINCT FROM $5
            OR NOT EXISTS(SELECT 1 FROM awr_team.claims c WHERE c.tenant_id=e.tenant_id AND c.project_id=e.project_id
              AND c.id=e.claim_id AND c.work_id=e.work_id AND c.session_id=e.session_id AND c.fence=e.fence
              AND c.state='active' AND c.expires_at>clock_timestamp() AND c.coordinator_epoch=$5))),
        EXISTS(SELECT 1 FROM awr_team.resource_reservations WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='unknown'),
        EXISTS(SELECT 1 FROM awr_team.claims WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'
          AND (expires_at<=clock_timestamp() OR coordinator_epoch IS DISTINCT FROM $5)),
        EXISTS(SELECT 1 FROM awr_team.claims WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'),
        EXISTS(SELECT 1 FROM awr_team.claims c LEFT JOIN awr_team.work_runtime r
          USING(tenant_id,project_id,scope_id,work_id)
          WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.work_id=$3 AND c.state='active'
            AND (c.expires_at<=clock_timestamp() OR c.coordinator_epoch IS DISTINCT FROM $5)
            AND (c.coordinator_epoch IS DISTINCT FROM $5 OR c.workstream_id IS DISTINCT FROM $6
              OR c.ownership_version IS DISTINCT FROM $7 OR c.fence IS DISTINCT FROM r.last_fence))",
        &[&tenant,&project,&work,&contract,&auth.epoch,&binding.workstream_id.to_string(),&ownership]).await?;
    let configured_delivery =
        crate::delivery_sync::review_submission::configured(tx, tenant, project, work).await?;
    let mut data = json!({"review":null,"candidate":null,"verification":[],"delivery_required":configured_delivery,
        "delivery_channel":null,
        "recovery":{"unsettled_execution":barriers.get::<_,bool>(0),"unknown_resource":barriers.get::<_,bool>(1),
            "expired_claim":barriers.get::<_,bool>(2),"claim_binding_changed":barriers.get::<_,bool>(4)},"claim_present":barriers.get::<_,bool>(3),
        "facts_truncated":false,"integration":null,"publication":null,
        "acceptance_inferred":false,"source_synchronized":null,
        "source_state":{"observation":"not_measured","basis":"current_physical_source",
            "query":{"protocol_version":1,"op":"delivery.source.status","work_id":work}}});
    // A correction keeps the contract and review history. Only rounds opened
    // after it can drive a current action or count as consecutive returns.
    let round = tx
        .query_opt(
            &format!("WITH boundary(rev) AS ({LAST_REOPEN_SQL}), fresh_rounds AS (
          SELECT payload_json->>'round_id' AS id, payload_json->>'evidence_id' AS evidence_id
          FROM awr_team.events CROSS JOIN boundary
          WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
            AND event_type='review.opened' AND project_revision>boundary.rev
        )
        SELECT r.id,r.state,r.bundle_hash,r.author_actor_id,e.payload_json->>'delivery_candidate_digest',
          r.requested_reviewer->>'person_id',
          r.state='rejected' AND EXISTS (
            SELECT 1 FROM awr_team.review_rounds p
            WHERE (p.tenant_id,p.project_id,p.work_id)=(r.tenant_id,r.project_id,r.work_id)
              AND p.round_index=r.round_index-1 AND p.contract_hash=r.contract_hash AND p.state='rejected'
              AND (boundary.rev IS NULL OR (p.id,p.evidence_id) IN (SELECT id,evidence_id FROM fresh_rounds))
              AND p.governance_binding IS NOT DISTINCT FROM r.governance_binding
              AND (p.evidence_id IS NULL OR EXISTS (
                SELECT 1 FROM awr_team.evidence pe WHERE (pe.tenant_id,pe.project_id,pe.work_id,pe.id)
                  =(p.tenant_id,p.project_id,p.work_id,p.evidence_id)))),
          r.governance_binding, EXISTS (SELECT 1 FROM awr_team.snapshot_governance g
            WHERE g.tenant_id=$1 AND g.project_id=$2 AND g.snapshot_id=$5)
        FROM (SELECT * FROM awr_team.review_rounds
          WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
          ORDER BY round_index DESC LIMIT 1) r
        CROSS JOIN boundary
        LEFT JOIN awr_team.evidence e
          ON (e.tenant_id,e.project_id,e.work_id,e.id)=(r.tenant_id,r.project_id,r.work_id,r.evidence_id)
        WHERE r.contract_hash=$4 AND (r.evidence_id IS NULL OR e.id IS NOT NULL)
          AND (boundary.rev IS NULL OR (r.id,r.evidence_id) IN (SELECT id,evidence_id FROM fresh_rounds))"),
            &[&tenant, &project, &work, &contract, &auth.snapshot],
        )
        .await?;
    if let Some(r) = round {
        let reviewed_scope: Option<String> = r.get(7);
        let binding = if r.get::<_, bool>(8) || reviewed_scope.is_some() {
            crate::governance::current_binding(tx, tenant, project, &auth.snapshot, work).await
        } else {
            Ok(None)
        };
        let stale_scope = match binding {
            Ok(None) => {
                let (_, line) = crate::governance::ungoverned_rework_status(
                    tx, tenant, project, work, contract,
                )
                .await?;
                if crate::governance::rework_limit_reached(line.used, line.allowed) {
                    data["reassessment_required"] = json!(true);
                }
                reviewed_scope.is_some()
            }
            Ok(current) => current != reviewed_scope,
            Err(PgError::AdmissionRequired {
                code: crate::governance::REWORK_LIMIT,
                ..
            }) => {
                data["reassessment_required"] = json!(true);
                false
            }
            Err(e) => return Err(e),
        };
        data["review"] = json!({"id":r.get::<_,String>(0),"state":if stale_scope{"invalidated".to_owned()}else{r.get::<_,String>(1)},
            "bundle_hash":r.get::<_,String>(2),"author_actor_id":r.get::<_,String>(3),
            "candidate_digest":r.get::<_,Option<String>>(4),
            "requested_person_id":r.get::<_,Option<String>>(5),"repeated_return":!stale_scope && r.get::<_,bool>(6)});
    }
    let contract_body_valid = tx
        .query_opt(
            "SELECT contract_json::text, contract_hash FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3
               AND scope_id='main' AND work_id=$4",
            &[&tenant, &project, &auth.snapshot, &work],
        )
        .await?
        .is_some_and(|r| {
            let text: String = r.get(0);
            let hash: String = r.get(1);
            hash == contract && valid_contract_body(&text, work, &hash)
        });
    // Fence drift alone is not a correction. Check the latest committed selection
    // before comparing it with the reopen boundary: a digest can be selected twice.
    let selected = tx.query_opt(&format!("SELECT s.binding_digest,c.body_json::text,s.selection_version,
        s.ownership_version=$4 AND w.last_fence=s.fence AND cl.coordinator_epoch=$5,
        s.source_snapshot_id,c.work_id,c.candidate_id,c.candidate_version,
        CASE WHEN w.last_fence>s.fence AND cl.state<>'active'
          AND (cl.scope_id,cl.work_id,cl.fence)=(s.scope_id,s.work_id,s.fence) THEN (
          SELECT ev.project_revision < ({LAST_REOPEN_SQL})
            AND ev.event_index=0 AND ev.actor_id=s.actor_id AND ev.workstream_id=cl.workstream_id
            AND ev.payload_json @> jsonb_build_object('state','selected','candidate_digest',s.binding_digest,
              'selection_version',s.selection_version::text,'candidate_id',c.candidate_id,'candidate_version',c.candidate_version)
          FROM awr_team.events ev WHERE ev.tenant_id=$1 AND ev.project_id=$2 AND ev.work_id=$3
            AND ev.event_type='delivery.candidate.select'
          ORDER BY ev.project_revision DESC,ev.event_index DESC LIMIT 1
        ) END AS retired_by_reopen
        FROM awr_team.delivery_selections s JOIN awr_team.delivery_candidates c
          USING(tenant_id,project_id,binding_digest)
        JOIN awr_team.work_runtime w ON (w.tenant_id,w.project_id,w.scope_id,w.work_id)=(s.tenant_id,s.project_id,s.scope_id,s.work_id)
        JOIN awr_team.claims cl ON (cl.tenant_id,cl.project_id,cl.id)=(s.tenant_id,s.project_id,s.claim_id)
        WHERE s.tenant_id=$1 AND s.project_id=$2 AND s.work_id=$3 AND s.scope_id='main'"),
        &[&tenant,&project,&work,&ownership,&auth.epoch]).await?;
    if let Some(s) = selected {
        let digest: String = s.get(0);
        let body_text: String = s.get(1);
        let cand_work: String = s.get(5);
        let cand_id: String = s.get(6);
        let cand_ver: String = s.get(7);
        let candidate = crate::delivery_sync::inbox::validate_candidate_row(
            &cand_work, &cand_id, &cand_ver, &digest, &body_text,
        )?;
        if cand_work != work
            || candidate.binding.tenant_id.as_str() != tenant
            || candidate.binding.project_id.as_str() != project
            || candidate.binding.scope_id.as_str() != "main"
            || candidate.binding.workstream_id != binding.workstream_id.to_string()
        {
            return Err(PgError::SourceDivergence);
        }
        let version: i64 = s.get(2);
        // The selection names the project snapshot it was made under. A delivered work whose
        // contract a later activation left alone keeps that selection (its delivery is read
        // under the recorded snapshot); a work still in flight needs the current snapshot.
        let recorded: String = s.get(4);
        let current = contract_body_valid
            && s.get::<_, Option<bool>>(3).unwrap_or(false)
            && crate::delivery_sync::completion::carried_across_snapshots(
                tx,
                tenant,
                project,
                work,
                &recorded,
                &auth.snapshot,
            )
            .await?
            && candidate.binding.contract_hash == contract;
        let bound_snapshot: &str = if current { &recorded } else { &auth.snapshot };
        // Selecting a candidate binds evidence to that delivery even when no
        // connector was configured. Report-only work without a selection keeps
        // its existing review path.
        data["delivery_required"] = json!(true);
        data["candidate"] = json!({"digest":digest,"selection_version":version.to_string(),
            "current":current,"required_checks":candidate.binding.required_checks});
        if !current && s.get::<_, Option<bool>>("retired_by_reopen") == Some(true) {
            data["candidate"]["retired_by_reopen"] = json!(true);
        }
        if !data["review"].is_null() {
            data["review"]["current_candidate"] =
                json!(current && data["review"]["candidate_digest"] == digest);
        }
        if current {
            let registered: bool = tx
                .query_one(
                    "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_connectors
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                   AND workstream_id=$4 AND coordinator_epoch=$5 AND resource=$6 AND enabled)",
                    &[
                        &tenant,
                        &project,
                        &work,
                        &binding.workstream_id.to_string(),
                        &auth.epoch,
                        &candidate.binding.target.resource,
                    ],
                )
                .await?
                .get(0);
            // Registration is navigation metadata, not worker liveness,
            // verified artifact content or permission to configure a channel.
            let matching_template_available = if !configured_delivery
                && candidate
                    .binding
                    .source_revision
                    .as_ref()
                    .is_none_or(|r| r.resource == candidate.binding.target.resource)
            {
                tx.query_one("SELECT EXISTS(
                    SELECT 1 FROM awr_team.delivery_route_templates t
                    JOIN awr_team.delivery_connectors c
                      ON c.tenant_id=t.tenant_id AND c.project_id=t.project_id AND c.id=t.source_connector_id
                    JOIN awr_team.actors a ON a.tenant_id=c.tenant_id AND a.id=c.principal_actor_id
                    JOIN awr_team.workstream_snapshot_ownership o
                      ON o.tenant_id=c.tenant_id AND o.project_id=c.project_id AND o.work_id=c.work_id
                        AND o.scope_id='main' AND o.snapshot_id=$5 AND o.workstream_id=t.workstream_id
                    WHERE t.tenant_id=$1 AND t.project_id=$2 AND t.workstream_id=$3
                      AND t.enabled AND c.enabled AND t.coordinator_epoch=$4 AND c.coordinator_epoch=$4
                      AND c.workstream_id=t.workstream_id AND c.version=t.source_connector_version
                      AND c.fact_source='adapter_observation' AND a.kind='system' AND a.status='active'
                      AND c.resource=$6)",
                    &[&tenant,&project,&binding.workstream_id.to_string(),&auth.epoch,&auth.snapshot,
                      &candidate.binding.target.resource]).await?.get::<_,bool>(0)
            } else {
                false
            };
            data["delivery_channel"] = json!({"registered_for_candidate":registered,
                "mapping_present":configured_delivery,
                "matching_template_available":matching_template_available,
                "basis":"current_enabled_connector_registration"});
            let rows = tx.query("SELECT f.envelope_json::text, c.fact_source, f.slot,
                    f.id, h.slot, h.connector_id, h.generation,
                    i.id, i.connector_id, i.state, i.receipt_json::text,
                    x.id, x.connector_id, x.generation, x.binding_digest,
                    x.selection_version, x.source_snapshot_id,
                    i.event_id, i.input_digest
                FROM awr_team.delivery_fact_heads h
                JOIN awr_team.delivery_facts f ON (f.tenant_id,f.project_id,f.id)=(h.tenant_id,h.project_id,h.fact_id)
                JOIN awr_team.delivery_inbox i ON (i.tenant_id,i.project_id,i.id)=(f.tenant_id,f.project_id,f.inbox_id)
                JOIN awr_team.delivery_inspections x ON (x.tenant_id,x.project_id,x.id)=(i.tenant_id,i.project_id,i.inspection_id)
                JOIN awr_team.delivery_connectors c ON (c.tenant_id,c.project_id,c.id)=(h.tenant_id,h.project_id,h.connector_id)
                WHERE h.tenant_id=$1 AND h.project_id=$2 AND h.work_id=$3 AND f.slot=h.slot AND h.generation=x.generation
                  AND i.connector_id=h.connector_id AND x.connector_id=i.connector_id AND i.state='applied'
                  AND x.binding_digest=$4
                  AND x.selection_version=$5 AND x.source_snapshot_id=$6 AND x.ownership_version=$7
                  AND x.coordinator_epoch=$8 AND c.version=x.connector_version AND c.enabled
                  AND c.work_id=h.work_id AND c.workstream_id=$9
                  AND c.coordinator_epoch=x.coordinator_epoch
                ORDER BY h.connector_id,h.slot LIMIT 33",
                &[&tenant,&project,&work,&digest,&version,&bound_snapshot,&ownership,&auth.epoch,&binding.workstream_id.to_string()]).await?;
            data["facts_truncated"] = json!(rows.len() > 32);
            let mut checks = Vec::new();
            for row in rows.iter().take(32) {
                let env_text: String = row.get(0);
                let connector_fact_source: String = row.get(1);
                let fact_slot: String = row.get(2);
                let fact_id: String = row.get(3);
                let head_slot: String = row.get(4);
                let head_conn: String = row.get(5);
                let head_gen: i64 = row.get(6);
                let inbox_id: String = row.get(7);
                let inbox_conn: String = row.get(8);
                let inbox_state: String = row.get(9);
                let receipt_text: String = row.get(10);
                let insp_id: String = row.get(11);
                let insp_conn: String = row.get(12);
                let insp_gen: i64 = row.get(13);
                let insp_digest: String = row.get(14);
                let insp_sel_ver: i64 = row.get(15);
                let insp_snap: String = row.get(16);
                let inbox_event_id: String = row.get(17);
                let inbox_input_digest: String = row.get(18);
                let envelope: DeliveryEnvelope =
                    serde_json::from_str(&env_text).map_err(|_| PgError::SourceDivergence)?;
                if envelope
                    .record
                    .binding()
                    .is_some_and(|b| b != &candidate.binding)
                {
                    return Err(PgError::SourceDivergence);
                }
                if envelope.validate().is_ok()
                    && crate::delivery_sync::inbox::validate_inbox_fact(
                        &crate::delivery_sync::inbox::InboxFactValidation {
                            inbox_id: &inbox_id,
                            inbox_connector_id: &inbox_conn,
                            inbox_event_id: &inbox_event_id,
                            inbox_input_digest: &inbox_input_digest,
                            inbox_state: &inbox_state,
                            inspection_id: &insp_id,
                            inspection_connector_id: &insp_conn,
                            inspection_generation: insp_gen,
                            inspection_binding_digest: &insp_digest,
                            inspection_selection_version: insp_sel_ver,
                            inspection_source_snapshot_id: &insp_snap,
                            receipt_text: &receipt_text,
                            fact_id: &fact_id,
                            fact_slot: &fact_slot,
                            envelope: &envelope,
                            expected_fact_source: Some(&connector_fact_source),
                            head_connector_id: Some(&head_conn),
                            head_slot: Some(&head_slot),
                            head_generation: Some(head_gen),
                            require_applied: true,
                            allow_string_recorded_at: false,
                        },
                    )
                    && crate::delivery_sync::inbox::validate_inbox_receipt_batch_in_tx(
                        tx,
                        tenant,
                        project,
                        &inbox_id,
                        work,
                        &receipt_text,
                    )
                    .await?
                    && let DeliveryRecord::Verification(r) = envelope.record
                {
                    checks.push(json!({"check":r.check,"run_id":r.run_id,"outcome":r.outcome}));
                }
            }
            data["verification"] = json!(checks);
        }
        // A publication is written under the snapshot that is current when it is prepared, which
        // can be a later one than the snapshot of the selection; the newest one counts.
        let publication_snapshots: Vec<&str> = if current && recorded != auth.snapshot {
            vec![&recorded, &auth.snapshot]
        } else {
            vec![bound_snapshot]
        };
        let publication = tx
            .query_opt(
                "SELECT id,phase,metadata_revision FROM awr_team.delivery_source_publications
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND candidate_digest=$4
              AND selection_version=$5 AND source_snapshot_id=ANY($6)
            ORDER BY created_at DESC,metadata_revision DESC,id DESC LIMIT 1",
                &[
                    &tenant,
                    &project,
                    &work,
                    &digest,
                    &version,
                    &publication_snapshots,
                ],
            )
            .await?;
        if let Some(p) = publication {
            data["publication"] = json!({"id":p.get::<_,String>(0),"phase":p.get::<_,String>(1),
                "metadata_revision":p.get::<_,i64>(2).to_string(),"basis":"recorded_publication_phase"});
        }
    }
    // Repository integration keeps the existing configured-chain and policy gate.
    data["integration_required"] = json!(false);
    data["repository_integration_policy"] = json!(false);
    if !data["candidate"].is_null() {
        let policy: Option<String> = tx
            .query_opt(
                "SELECT contract_json->>'completion_policy' FROM awr_team.work_contracts
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
                   AND snapshot_id=$4",
                &[&tenant, &project, &work, &auth.snapshot],
            )
            .await?
            .and_then(|row| row.get(0));
        data["repository_integration_policy"] =
            json!(crate::DeliverySyncStore::repository_integration_policy(
                policy.as_deref().unwrap_or("trusted_execution_and_review")
            ));
        if configured_delivery {
            data["integration_required"] = json!(
                crate::DeliverySyncStore::delivers_into_repository_in_tx(
                    tx,
                    tenant,
                    project,
                    work,
                    policy.as_deref().unwrap_or("trusted_execution_and_review"),
                )
                .await?
            );
        }
    }
    // Historical unsettled effects must remain visible even after reselection.
    data["integration"] =
        crate::DeliverySyncStore::integration_summary_in_tx(tx, tenant, project, auth, work, None)
            .await?;
    Ok(data)
}

/// Measure once for a detailed work read. Shallow inbox items retain an
/// explicit unknown and a query, avoiding a source scan per list item.
pub(super) async fn observe_source(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    work: &str,
    data: &mut Value,
) -> PgResult<()> {
    if data["delivery_required"] != true && data["publication"].is_null() {
        return Ok(());
    }
    match crate::DeliverySyncStore::source_publication_observation_in_tx(
        tx, tenant, project, auth, work,
    )
    .await
    {
        Ok(status) => {
            let measured = status["source_observation"] == "observed";
            let synchronized = if measured
                && (status["history_truncated"] != true || status["source_synchronized"] == true)
            {
                status["source_synchronized"].clone()
            } else {
                Value::Null
            };
            data["source_synchronized"] = synchronized.clone();
            data["source_state"] = json!({"observation":status["source_observation"],
                "basis":"current_physical_source","source_synchronized":synchronized,
                "metadata_revision":status["metadata_revision"],"source_fingerprint":status["source_fingerprint"],
                "projection_current":if measured {status["projection_current"].clone()}else{Value::Null},
                "cursor_current":if measured {status["cursor_current"].clone()}else{Value::Null},
                "pending_publication_id":status["pending_publication_id"],"history_truncated":status["history_truncated"],
                "query":{"protocol_version":1,"op":"delivery.source.status","work_id":work}});
        }
        Err(PgError::Unsupported(_)) => {
            data["source_state"]["observation"] = json!("unsupported_source")
        }
        Err(PgError::SourceDivergence) => {
            data["source_state"]["observation"] = json!("source_binding_unavailable")
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

pub(super) fn permits(
    auth: &ReaderAuthority,
    action: Action,
    op: &str,
    stream: Id,
    work: &str,
) -> bool {
    crate::delegation_auth::navigation_authority(auth, action, stream, work).is_ok_and(|scoped| {
        [
            crate::workstream_auth::CommandAuthPhase::Admission,
            crate::workstream_auth::CommandAuthPhase::Effect,
        ]
        .into_iter()
        .all(|phase| {
            crate::workstream_auth::authorize_command(&scoped, stream, work, op, phase).is_ok()
        })
    })
}

/// Single-work reads and discovery use the same role and covering-grant checks.
pub(super) fn condition(
    auth: &ReaderAuthority,
    data: &Value,
    stream: Id,
    work: &str,
    dependencies_ready: bool,
) -> Option<Value> {
    let enabled = data["definition_state"] == "enabled";
    let review = &data["collaboration"]["review"];
    let requested = review["requested_person_id"].as_str().is_none_or(|person| {
        if auth.actor_kind == "agent" {
            crate::delegation_auth::navigation_action_for_member(
                auth,
                Action::ReviewDecide,
                stream,
                work,
                person,
            )
        } else {
            data["responsibility"]["member_person_id"] == person
        }
    });
    select(
        data,
        enabled && permits(auth, Action::WorkAssign, "task.assign", stream, work),
        enabled
            && data["collaboration"]["reassessment_required"] == true
            && rework_decider(auth, stream, work),
        enabled
            && permits(
                auth,
                Action::ClaimManageOwn,
                "task.claim_available",
                stream,
                work,
            ),
        requested
            && permits(auth, Action::ReviewDecide, "review.decide", stream, work)
            && review["author_actor_id"] != auth.actor_id,
        permits(
            auth,
            Action::DeliveryFinalize,
            "delivery.finalize",
            stream,
            work,
        ),
        dependencies_ready,
    )
}

/// One current condition and one authorized inspection. Commands reauthorize
/// their own admission; an inbox item is never a decision or reservation.
fn select(
    data: &Value,
    supervisor: bool,
    rework_decider: bool,
    developer: bool,
    reviewer: bool,
    deliverer: bool,
    dependencies_ready: bool,
) -> Option<Value> {
    let c = &data["collaboration"];
    let relation = data["responsibility"]["relation"]
        .as_str()
        .unwrap_or("unknown");
    let continuing = continuation(&data["responsibility"]);
    let own = continuing || matches!(relation, "assigned_to_me" | "handoff_required");
    let involved = supervisor || reviewer || deliverer || (developer && own);
    let retired = c["candidate"]["current"] == false && c["candidate"]["retired_by_reopen"] == true;
    let execution = super::guidance::session_execution(data);
    let progress = crate::feedback::effective_progress(data);
    let phase = if progress["contract_matches_current"] == true && progress["stale"] == false {
        progress["phase"].as_str()
    } else {
        None
    };
    let completed = data["runtime"]["state"] == "completed";
    let inactive = data["definition_state"]
        .as_str()
        .is_some_and(|s| s != "enabled");
    let closed = inactive
        || matches!(
            data["runtime"]["state"].as_str(),
            Some("completed" | "cancelled" | "archived")
        );
    let (code, when, basis, op, note) = if data["runtime"]["recovery_blocked"] == true
        || data["execution"]["state"] == "unknown"
        || c["recovery"]
            .as_object()
            // Expiry is observable. Unresolved effects or changed bindings on
            // an elapsed claim retain recovery; live delivery changes keep
            // their existing advice. Admission still rechecks every binding.
            .is_some_and(|r| {
                r.iter()
                    .any(|(key, value)| key != "expired_claim" && value == true)
            }) {
        (
            "recovery",
            "execution or effects are unresolved",
            "a durable recovery barrier remains",
            "work.recovery",
            "Inspect recovery and involve the authorized reconciler before further effects.",
        )
    } else if matches!(
        c["integration"]["state"].as_str(),
        Some("dispatched" | "unknown")
    ) {
        (
            "integration_unknown",
            "repository integration has no confirmed outcome",
            "an integration intent is unsettled",
            "delivery.integration.inspect",
            "Inspect the original integration request; do not submit another repository effect.",
        )
    } else if !closed
        && (involved || rework_decider || developer && relation == "pool")
        && c["reassessment_required"] == true
    {
        (
            "reassessment_required",
            "the rework limit has been reached",
            "recorded returns reached the allowance for the current scope",
            "work.admission",
            "Check work.admission for the current decision. Keep rework paused until an authorized human supervisor has reviewed the returns and the limit allows another round.",
        )
    } else if involved
        && !closed
        && c["integration"]["state"] == "rejected"
        && c["integration"]["current_binding"] == true
        && data["waiting_user"] != true
        && phase != Some("waiting_user")
    {
        (
            "integration_rejected",
            "integration of the selected version was rejected",
            "the rejection matches the current candidate, selection and source binding",
            "delivery.integration.inspect",
            if developer && own {
                crate::delivery_guidance::TARGET_CHANGED_OWN_REJECTION_ACTION
            } else {
                "Inspect the refusal and coordinate its resolution with the responsible member. Target changes require a revised candidate, checks and independent review before integration; do not finalize the rejected version."
            },
        )
    } else if data["waiting_user"] == true
        || (!closed
            && (matches!(phase, Some("blocked" | "waiting_user"))
                || phase.is_some()
                    && matches!(
                        data["execution_health"]["reason"].as_str(),
                        Some("structured_wait" | "reported_blocker")
                    )))
    {
        (
            "blocked",
            "a current blocker or user wait remains",
            "current work or structured feedback records the wait",
            "work.observe",
            "Inspect the recorded blocker; refresh after its authorized resolution or a required fact changes.",
        )
    } else if supervisor
        && !closed
        && c["review"]["repeated_return"] == true
        && c["review"]["current_candidate"] != false
    {
        (
            "review_escalation",
            "two consecutive reviews returned this work",
            "both returns concern the current contract",
            "review.inspect",
            "Compare the return reasons with the author and reviewer. Clarify the acceptance criteria before another revision and independent review.",
        )
    } else if involved
        && !closed
        && c["review"]["current_candidate"] != false
        && matches!(
            c["review"]["state"].as_str(),
            Some("rejected" | "invalidated")
        )
    {
        (
            "rework",
            "the current review was returned or invalidated",
            "the recorded round is no longer approved",
            "review.inspect",
            if developer
                && continuing
                && data["responsibility"]["current_executor_matches_client"] == true
                && c["review"]["state"] == "rejected"
                && (c["review"]["current_candidate"] == true
                    || (c["delivery_required"] == false && c["candidate"].is_null()))
                && c["review"]["repeated_return"] == false
                && data["claim"]["lease_live"] == true
            {
                if execution["state"] == "running" {
                    "Keep the running revision. When the work has stopped, use awr team execution report before publishing. Do not start it again."
                } else if c["delivery_required"] == false && c["candidate"].is_null() {
                    "Inspect the return and keep your claim. If the output changes, start a new authorized execution and report it. Use evidence.submit for the exact settled output and review.open for fresh review. For Git, provide an authorized way to read the exact commit without updating the shared target."
                } else if c["delivery_channel"]["registered_for_candidate"] == true {
                    "Inspect the return reason and keep the current claim. If the revision still needs work use awr team execution start. Report before publishing. For a settled revision with a single local Git artifact publish the new commit and use awr team submit-git for fresh review."
                } else {
                    "Inspect the return reason and keep the current claim. If the revision still needs work use awr team execution start. Report before publishing. Check delivery.neutral.inspect for the current delivery channel before submitting a new version."
                }
            } else {
                "Inspect the current return reason and arrange revised evidence and independent review."
            },
        )
    } else if involved
        && !closed
        && !c["candidate"].is_null()
        && c["candidate"]["current"] != true
        && !retired
    {
        (
            "delivery_changed",
            "the selected delivery binding changed",
            "the selection no longer matches current work",
            "delivery.neutral.inspect",
            "Inspect current candidate facts and refresh the binding before review or delivery.",
        )
    } else if !closed
        && developer
        && own
        && c["delivery_required"] == true
        && (c["candidate"].is_null()
            || retired
                && dependencies_ready
                && continuing
                && data["responsibility"]["current_executor_matches_client"] == true
                && data["claim"]["lease_live"] == true
                && execution["owned_by_client"] == true
                && execution["lease_live"] == true
                && execution["contract_matches_current"] == true)
        && c["review"].is_null()
        && execution["state"] == "succeeded"
        && execution["effects_settled"] == true
    {
        (
            "submission",
            "your settled result has no selected neutral delivery",
            "this task has a configured delivery chain",
            "delivery.neutral.inspect",
            crate::delivery_guidance::SUBMISSION_ACTION,
        )
    } else if involved
        && !closed
        && c["candidate"]["current"] == true
        && c["delivery_channel"]["registered_for_candidate"] == false
        && c["delivery_channel"]["mapping_present"] == false
        && c["delivery_channel"]["matching_template_available"] == true
        && c["repository_integration_policy"] == true
        && supervisor
    {
        (
            "delivery_configuration",
            "a current candidate has an available repository route but no task delivery channel",
            "an authorized current template matches the selected resource; no task mapping is registered",
            "delivery.routes",
            "For repository delivery, discover an authorized matching template and attach it before requesting delivery checks. Preserve the candidate and review. Existing mappings or unsettled effects retain their established recovery path; report-only completion keeps its current contract.",
        )
    } else if involved
        && !closed
        && c["candidate"]["current"] == true
        && c["delivery_channel"]["registered_for_candidate"] == false
        && c["delivery_channel"]["mapping_present"] == false
        && c["delivery_channel"]["matching_template_available"] == true
        && c["repository_integration_policy"] == true
        && deliverer
    {
        // Attaching a route (delivery.route.reuse) needs the authority to assign work, which delivery authority alone
        // does not give: this role is pointed at a supervisor instead of at a step it would be refused (AWR-TFQ-018).
        (
            "delivery_configuration",
            "a current candidate has an available repository route but no task delivery channel",
            "an authorized current template matches the selected resource; attaching it needs a supervisor who may assign work",
            "delivery.neutral.inspect",
            "Attaching a route needs a supervisor who may assign work; delivery authority alone does not allow it. Inspect the candidate facts, ask a supervisor to attach the matching template, and preserve the candidate and review.",
        )
    } else if !closed
        && c["review"]["state"] == "open"
        && c["review"]["current_candidate"] != false
        && (reviewer || supervisor)
    {
        (
            "review",
            "a current AWR review is open",
            "the round is bound to this contract",
            "review.inspect",
            "Inspect the exact round and verify its artifacts. Only an authorized independent reviewer may decide. For a simple decision use awr team review --review-id with the inspected round. Do not claim the author's task.",
        )
    } else if involved
        && !closed
        && c["candidate"]["current"] == true
        && c["delivery_channel"]["registered_for_candidate"] == false
        && c["integration_required"] == true
        && (supervisor || deliverer || developer && own)
    {
        (
            "delivery_configuration",
            "the selected delivery requires repository integration but has no registered channel",
            "no enabled current-epoch connector covers this work and the selected resource",
            "delivery.submission.describe",
            "Record the missing delivery channel and coordinate its setup with the authorized project operator. Preserve the selected version and review; re-inspect after configuration changes. This guidance grants no configuration rights.",
        )
    } else if !closed
        && c["review"]["state"] == "approved"
        && c["review"]["current_candidate"] != false
        && c["integration_required"] == true
        && !(c["integration"]["state"] == "confirmed"
            && c["integration"]["current_binding"] == true)
        && (deliverer || supervisor)
    {
        // A work that delivers a selected candidate is finalized only after its integration was
        // confirmed, so approval alone does not make finalization the next step.
        if c["integration"]["current_binding"] == true {
            (
                "integration",
                "the approved version's repository integration is not confirmed yet",
                "finalization waits for the confirmed integration of the selected candidate",
                "delivery.integration.inspect",
                "Await the configured integrator and follow the original integration request; finalize only after it is confirmed.",
            )
        } else {
            (
                "integration",
                "the approved version has no repository integration",
                "finalization waits for the confirmed integration of the selected candidate",
                "delivery.neutral.inspect",
                "Prepare the integration with delivery.integration.prepare from the selected candidate and the approving decision, then finalize after the integration is confirmed.",
            )
        }
    } else if !closed
        && c["review"]["state"] == "approved"
        && c["review"]["current_candidate"] != false
        && (deliverer || supervisor)
    {
        (
            "finalization",
            "an approved round awaits AWR finalization",
            "approval and completion are separate records",
            "review.inspect",
            "Inspect the approved basis, then have the authorized deliverer recheck finalization preconditions.",
        )
    } else if involved && !closed && c["candidate"]["current"] == true {
        (
            "verification",
            "a current neutral candidate needs delivery inspection",
            "checks and acceptance must be assessed separately",
            "delivery.neutral.inspect",
            "Inspect the required checks and current candidate before opening review or preparing integration.",
        )
    } else if involved
        && completed
        && !inactive
        && c["candidate"]["current"] == true
        && c["publication"]["phase"] != "confirmed"
    {
        (
            "source_publication",
            "accepted delivery has no recorded source confirmation",
            "AWR acceptance is separate from source publication",
            "delivery.source.status",
            "Inspect source publication and let the configured publisher recover or confirm the existing request.",
        )
    } else if !closed
        && supervisor
        && relation == "pool"
        && dependencies_ready
        && c["claim_present"] != true
    {
        (
            "assignment",
            "enabled work is available for assignment",
            "no responsible member or blocking dependency is recorded",
            "work.prepare",
            "Consume the work context and assign it to an authorized member, or leave it available for self-claim.",
        )
    } else if !closed
        && developer
        && matches!(relation, "pool" | "assigned_to_me")
        && dependencies_ready
        && c["claim_present"] != true
    {
        (
            "intake",
            "available work or your assignment is ready",
            "current responsibility and dependencies allow preparation",
            "work.prepare",
            "Consume context, start your session and take the task through the appropriate atomic intake command.",
        )
    } else if !closed
        && (supervisor || developer && (own || relation == "pool"))
        && !dependencies_ready
    {
        (
            "dependency",
            "required dependency acceptance is missing",
            "the current dependency gate refuses intake",
            "work.prepare",
            "Inspect the consumer's authorized dependency references and arrange the missing accepted version.",
        )
    } else if involved
        && !closed
        && dependencies_ready
        && c["review"].is_null()
        && !retired
        && phase == Some("ready_for_review")
    {
        (
            "reported_ready",
            "a member reports readiness without a current review",
            "readiness is caller-declared feedback",
            "work.observe",
            "Inspect the reported artifacts and have the author submit version-bound evidence for independent review.",
        )
    } else {
        return None;
    };
    let mut next = json!({"protocol_version":1,"op":op,"work_id":data["work_id"],"workstream_id":data["workstream_id"]});
    if op == "review.inspect" {
        next["review_round_id"] = c["review"]["id"].clone();
    }
    if op == "delivery.integration.inspect" {
        next["request_id"] = c["integration"]["id"].clone();
    }
    Some(json!({"code":code,"when":when,"because":[basis],
        "action":{"op":op,"query":next,"note":note},
        "recheck_on":"responsibility, blocker, dependency, candidate, evidence, review, effect, source or permission changes"}))
}

pub(super) async fn read(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    q: &WorkstreamQuery,
) -> PgResult<Value> {
    let (streams, tasks, owners) = navigation::visible_work_scope(auth);
    let binding = hash(
        &json!({"reader":auth.binding,"snapshot":auth.snapshot,"catalog":auth.catalog,
        "grants":auth.grant_versions,"op":"work.inbox","cursor_codec":"lesson_slots_v1"}),
    )?;
    let page = cursor(q, &binding)?;
    let limit = i64::from(q.limit.unwrap_or(20));
    // Page task conditions and individual own confirmations in one stable order.
    // The separator is excluded by work-id validation, so task and lesson cursors stay distinct.
    let rows = tx.query("SELECT c.work_id,c.title,c.contract_hash,o.workstream_id,o.ownership_version,c.definition_state, slot.lesson_id, slot.page_key
        FROM awr_team.work_contracts c JOIN awr_team.workstream_snapshot_ownership o
          USING(tenant_id,project_id,snapshot_id,scope_id,work_id)
        CROSS JOIN LATERAL (
          SELECT ''::text lesson_id,c.work_id || chr(1) page_key
          UNION ALL SELECT l.id,c.work_id || chr(1) || l.id FROM awr_team.lessons l
            WHERE l.tenant_id=c.tenant_id AND l.project_id=c.project_id AND l.work_id=c.work_id
              AND l.stage='candidate' AND l.status='active' AND $9 IN ('agent','human')
              AND (($9='human' AND l.author_person_id=$10) OR EXISTS(SELECT 1 FROM awr_team.person_agent_bindings b JOIN awr_team.persons p
                ON (p.tenant_id,p.project_id,p.id)=(b.tenant_id,b.project_id,b.person_id)
                WHERE b.tenant_id=c.tenant_id AND b.project_id=c.project_id AND b.agent_id=$10
                  AND b.person_id=l.author_person_id AND b.status='active' AND p.status='active'))
        ) slot
        WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.snapshot_id=$3 AND c.scope_id='main'
          AND slot.page_key COLLATE \"C\">$5
          AND (o.workstream_id=ANY($4) OR EXISTS(SELECT 1 FROM unnest($7::text[],$8::text[]) allowed(work_id,workstream_id)
            WHERE allowed.work_id=c.work_id AND allowed.workstream_id=o.workstream_id))
        ORDER BY slot.page_key COLLATE \"C\" LIMIT $6", &[&tenant,&project,&auth.snapshot,&streams,&page.key,&(limit+1),&tasks,&owners,&auth.actor_kind,&auth.actor_id]).await?;
    let mut items = Vec::new();
    for row in rows.iter().take(limit as usize) {
        let work: String = row.get(0);
        let stream: String = row.get(3);
        let stream_id: Id = stream.parse().map_err(|_| PgError::SourceDivergence)?;
        // Resolve reading separately from the covering grant for each action.
        let reader =
            crate::delegation_auth::navigation_authority(auth, Action::WorkRead, stream_id, &work)?;
        let observed = observation::read(
            tx,
            tenant,
            project,
            &reader,
            &work,
            &stream,
            row.get(4),
            None,
        )
        .await?;
        // Each candidate has its own slot; recovery/review conditions retain their task slot.
        let lesson_id: String = row.get(6);
        let hint = if lesson_id.is_empty() {
            routing::current(auth, &observed, stream_id, &work)
        } else {
            let lesson = tx
                .query_opt(
                    "SELECT title.content_json->>'title',title.version FROM awr_team.lessons title
                WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND author_person_id=$4",
                    &[
                        &tenant,
                        &project,
                        &lesson_id,
                        &crate::workstream_command::lessons::reader_person(
                            tx, tenant, project, &reader,
                        )
                        .await?,
                    ],
                )
                .await?;
            lesson.map(|l| {
                json!({"code":"confirm_lesson","type":"确认经验",
                    "when":"your Agent recorded a lesson candidate awaiting your confirmation",
                    "because":["only the attributed person may confirm or revise this candidate"],
                    "lesson_id":lesson_id,"lesson_version":l.get::<_,i64>(1).to_string(),"lesson_title":l.get::<_,String>(0),
                    "action":{"op":"work.observe","query":{"protocol_version":1,"op":"work.observe","work_id":work,"workstream_id":stream},
                        "note":"Review the candidate in your own Agent, then confirm, revise and confirm, or revoke it."},
                    "recheck_on":"lesson, session or permission change"})
            })
        };
        if let Some(hint) = hint {
            let code = hint["code"].as_str().ok_or(PgError::SourceDivergence)?;
            let event_kind = routing::event_kind(code, &observed);
            let item_key = routing::item_key(&observed, row.get(4), &hint, event_kind)?;
            let title = hint["lesson_title"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| row.get::<_, String>(1));
            items.push(json!({"item_key":item_key,"event_kind":event_kind,"work_id":work,"workstream_id":stream,
                "contract_hash":observed["contract_hash"],"title":title.chars().take(160).collect::<String>(),
                "title_truncated":title.chars().count()>160,
                "guidance":hint,"next_query":hint["action"]["query"]}));
        }
    }
    let next = if rows.len() > limit as usize {
        next_cursor(
            &binding,
            &rows[limit as usize - 1].get::<_, String>(7),
            0,
            -1,
        )
    } else {
        Value::Null
    };
    let result = json!({"protocol_version":1,"scope_id":"main","source_snapshot_id":auth.snapshot,
        "project_revision":auth.revision.to_string(),"coordinator_epoch":auth.epoch,"data":{
            "identity":navigation::identity(auth),"items":items,"next_cursor":next,
            "state_basis":"current_persistent_facts","deduplicate_by":"item_key",
            "refresh_from_first_page_on_change":true,"execution_authorized":false,
            "next_action":"Follow one item's next_query; recheck current command admission before any effect. Page until next_cursor is null, including empty pages."}});
    if serde_json::to_vec(&result)
        .map_err(|_| PgError::SourceDivergence)?
        .len()
        > q.max_context_bytes.unwrap_or(65_536)
    {
        return Err(PgError::ResponseTooLarge);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A current candidate with an available repository route and no task delivery channel, on open work.
    fn route_available() -> Value {
        json!({
            "work_id": "a",
            "workstream_id": "s",
            "runtime": {"state": "ready"},
            "responsibility": {"relation": "unknown"},
            "progress": {},
            "collaboration": {
                "candidate": {"current": true},
                "review": null,
                "repository_integration_policy": true,
                "delivery_channel": {
                    "registered_for_candidate": false,
                    "mapping_present": false,
                    "matching_template_available": true
                }
            }
        })
    }

    // Attaching a route (delivery.route.reuse) needs the authority to assign work. Delivery authority alone does not
    // give it, so that role must not be told to attach (AWR-TFQ-018).
    #[test]
    fn only_a_supervisor_is_told_to_attach_the_route() {
        let data = route_available();
        let supervisor = select(&data, true, false, false, false, false, true).unwrap();
        assert_eq!(supervisor["code"], "delivery_configuration");
        assert_eq!(supervisor["action"]["op"], "delivery.routes");
        assert!(
            supervisor["action"]["note"]
                .as_str()
                .unwrap()
                .contains("attach it")
        );
        // A role with both authorities is a supervisor first.
        let both = select(&data, true, false, false, false, true, true).unwrap();
        assert_eq!(both["action"]["op"], "delivery.routes");
    }

    #[test]
    fn a_deliverer_without_assign_authority_is_pointed_at_a_supervisor() {
        let data = route_available();
        let deliverer = select(&data, false, false, false, false, true, true).unwrap();
        assert_eq!(deliverer["code"], "delivery_configuration");
        assert_eq!(deliverer["action"]["op"], "delivery.neutral.inspect");
        let note = deliverer["action"]["note"].as_str().unwrap();
        assert!(note.contains("ask a supervisor"), "{note}");
        assert!(
            !note.contains("route.reuse") && !note.contains("discover"),
            "{note}"
        );
    }

    #[test]
    fn a_settled_owner_checks_the_target_before_first_publication() {
        let mut data = route_available();
        data["responsibility"]["relation"] = json!("owned_by_me");
        data["collaboration"]["candidate"] = Value::Null;
        data["collaboration"]["delivery_required"] = json!(true);
        data["execution"] = json!({"state":"succeeded","effects_settled":true});
        let advice = |v: &Value| select(v, false, false, true, false, false, true);
        let hint = advice(&data).unwrap();
        assert_eq!(hint["code"], "submission");
        assert_eq!(hint["action"]["op"], "delivery.neutral.inspect");
        assert!(hint.to_string().len() < 1000);
        let note = hint["action"]["note"].as_str().unwrap();
        assert!(note.contains("verify the delivered commit"));
        assert!(note.contains("clean workspace already at that commit"));
        assert!(note.contains("replay only your in-scope changes"));
        assert!(note.contains("reviewed baseline task"));
        assert!(note.contains("independent review"));
        data["execution"]["effects_settled"] = json!(false);
        assert!(advice(&data).is_none_or(|other| other["code"] != "submission"));
    }

    fn reopened_delivery() -> Value {
        json!({
            "work_id":"a","workstream_id":"s","runtime":{"state":"unclaimed"},
            "session":{"state":"active"},"client":{},
            "responsibility":{"relation":"assigned_to_me","coordination_allowed_advisory":true},
            "progress":{"phase":"ready_for_review","contract_matches_current":true,"stale":false},
            "execution":{"state":"succeeded","effects_settled":true,"lease_live":false},
            "session_execution":null,
            "collaboration":{"delivery_required":true,"review":null,
                "candidate":{"current":false,"digest":"prior","selection_version":"3","retired_by_reopen":true}}
        })
    }

    #[test]
    fn retired_selection_leaves_intake_and_fresh_execution_available() {
        let mut data = reopened_delivery();
        let advice = |v: &Value| select(v, false, false, true, false, false, true);
        let next = |v: &Value| {
            crate::workstream_command::task_intake::guidance(
                v,
                super::super::guidance::with_collaboration(v, true, true, advice(v)),
            )
        };
        assert_eq!(advice(&data).unwrap()["code"], "intake");
        assert_eq!(next(&data)["action"]["op"], "task.accept_assignment");
        data["responsibility"]["relation"] = json!("owned_by_me");
        data["responsibility"]["current_executor_matches_client"] = json!(true);
        data["claim"] = json!({"id":"prior","state":"revoked","lease_live":false});
        assert_eq!(next(&data)["action"]["op"], "claim.acquire");
        data["claim"] = json!({"id":"fresh","state":"active","lease_live":true});
        data["collaboration"]["claim_present"] = json!(true);
        assert_eq!(next(&data)["action"]["op"], "execution.prepare");
        data["session_execution"] = json!({"state":"prepared","owned_by_client":true,"lease_live":true,
            "contract_matches_current":true,"epoch_matches_current":true,"cancel_requested":false});
        assert_eq!(next(&data)["action"]["op"], "execution.start");
        data["session_execution"]["state"] = json!("succeeded");
        data["session_execution"]["effects_settled"] = json!(true);
        assert_eq!(next(&data)["code"], "submission");
        data["session_execution"]["lease_live"] = json!(false);
        assert_ne!(next(&data)["code"], "submission");
    }

    #[test]
    fn only_retired_selections_yield_to_intake_and_recovery_still_wins() {
        let mut data = reopened_delivery();
        let hint = |v: &Value| select(v, false, false, true, false, false, true).unwrap();
        data["collaboration"]["candidate"]
            .as_object_mut()
            .unwrap()
            .remove("retired_by_reopen");
        assert_eq!(hint(&data)["code"], "delivery_changed");
        data["collaboration"]["candidate"]["retired_by_reopen"] = json!(false);
        assert_eq!(hint(&data)["code"], "delivery_changed");
        data["collaboration"]["candidate"]["current"] = json!(true);
        assert_eq!(hint(&data)["code"], "verification");
        let mut data = reopened_delivery();
        data["waiting_user"] = json!(true);
        assert_eq!(hint(&data)["code"], "blocked");
        data["collaboration"]["recovery"] = json!({"unknown_resource":true});
        assert_eq!(hint(&data)["code"], "recovery");
    }

    #[test]
    fn only_the_current_executor_gets_a_revision_path_on_a_single_return() {
        let mut data = route_available();
        data["responsibility"] =
            json!({"relation":"owned_by_me","current_executor_matches_client":true});
        data["collaboration"]["review"] =
            json!({"state":"rejected","current_candidate":true,"repeated_return":false});
        let revision = |v: &Value| {
            let hint = select(v, false, false, true, false, false, true).unwrap();
            assert_eq!(hint["action"]["op"], "review.inspect");
            hint["action"]["note"]
                .as_str()
                .unwrap()
                .contains("awr team execution start")
        };
        assert!(!revision(&data));
        data["claim"] = json!({"lease_live":true});
        assert!(revision(&data));
        data["execution"] = json!({"state":"running"});
        assert!(!revision(&data));
        data["execution"] = json!({"state":"succeeded"});
        data["collaboration"]["review"]["repeated_return"] = json!(true);
        assert!(!revision(&data));
        data["collaboration"]["review"]["repeated_return"] = json!(false);
        data["responsibility"]["current_executor_matches_client"] = json!(false);
        assert!(!revision(&data));
        data["collaboration"]["review"]["state"] = json!("open");
        let hint = select(&data, false, false, false, true, false, true).unwrap();
        assert!(
            hint["action"]["note"]
                .as_str()
                .unwrap()
                .contains("awr team review --review-id")
        );
    }

    #[test]
    fn returned_workspace_review_without_a_route_keeps_the_author_on_evidence() {
        let mut data = json!({
            "work_id":"a", "workstream_id":"s", "claim":{"lease_live":true},
            "responsibility":{"relation":"owned_by_me","current_executor_matches_client":true},
            "execution":{"state":"succeeded","effects_settled":true},
            "collaboration":{"delivery_required":false,"candidate":null,
                "review":{"id":"returned","state":"rejected","repeated_return":false}}
        });
        let advice = |data: &Value| {
            let hint = select(data, false, false, true, false, false, true).unwrap();
            assert_eq!(hint["action"]["query"]["review_round_id"], "returned");
            hint["action"]["note"].as_str().unwrap().to_owned()
        };
        let note = advice(&data);
        assert!(note.contains("evidence.submit"));
        assert!(note.contains("review.open"));
        assert!(!note.contains("submit-git"));
        data["execution"]["state"] = json!("running");
        assert!(advice(&data).contains("Do not start it again"));
        data["execution"]["state"] = json!("succeeded");
        data["collaboration"]["delivery_required"] = json!(true);
        data["collaboration"]["review"]["current_candidate"] = json!(true);
        data["collaboration"]["candidate"] = json!({"current":true});
        data["collaboration"]["delivery_channel"] = json!({"registered_for_candidate":true});
        assert!(advice(&data).contains("submit-git"));
        data["collaboration"]["delivery_channel"]["registered_for_candidate"] = json!(false);
        assert!(!advice(&data).contains("submit-git"));
    }

    #[test]
    fn a_role_with_neither_authority_gets_no_route_guidance() {
        let data = route_available();
        assert!(select(&data, false, false, false, false, false, true).is_none());
    }

    #[test]
    fn inactive_stale_blocker_phase_is_ignored_while_open_wait_remains() {
        let mut data = json!({
            "work_id": "a",
            "workstream_id": "s",
            "definition_state": "archived",
            "runtime": {"state": "pending"},
            "responsibility": {"relation": "pool"},
            "progress": {"phase": "blocked", "contract_matches_current": true, "stale": false},
            "waiting_user": false,
            "collaboration": {}
        });
        assert!(select(&data, false, false, false, false, false, true).is_none());

        data["waiting_user"] = json!(true);
        let hint = select(&data, false, false, false, false, false, true).unwrap();
        assert_eq!(hint["code"], "blocked");
    }
}
