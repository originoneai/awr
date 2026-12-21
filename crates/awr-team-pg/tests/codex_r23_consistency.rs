//! Independent Round 23 consistency checks. Every case uses a new local schema.
#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;

use IntegrationOutcome::{Applied, Pending, Rejected};
use acceptance::SourceFixture;
use awr_team::delivery::*;
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::*;
use serde_json::{Value, json};
use tokio_postgres::types::ToSql;

fn s(v: &Value) -> String {
    v.as_str().unwrap().into()
}
fn label<T>(r: &PgResult<T>) -> String {
    r.as_ref()
        .map(|_| "accepted".to_owned())
        .unwrap_or_else(|e| format!("{e:?}"))
}
async fn update(f: &Fixture, sql: &str, args: &[&(dyn ToSql + Sync)]) {
    assert_eq!(
        f.admin.execute(sql, args).await.unwrap(),
        1,
        "fixture row count for {sql}"
    );
}
async fn scalar(f: &Fixture, sql: &str) -> Value {
    f.admin.query_one(sql, &[]).await.unwrap().get(0)
}
async fn footprint(f: &Fixture) -> Value {
    scalar(
        f,
        "SELECT jsonb_build_object(
        'revision',project_revision,'snapshot',active_snapshot_id,
        'events',(SELECT count(*) FROM awr_team.events),
        'journal',(SELECT count(*) FROM awr_team.delivery_sync_requests),
        'guards',(SELECT count(*) FROM awr_team.delivery_integration_target_guards),
        'completed',(SELECT count(*) FROM awr_team.completion_receipts),
        'states',(SELECT jsonb_agg(state ORDER BY id) FROM awr_team.delivery_integration_intents),
        'facts',(SELECT count(*) FROM awr_team.delivery_facts),
        'notifications',(SELECT count(*) FROM awr_team.delivery_notifications))
        FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'",
    )
    .await
}
async fn start_delivery(f: &Fixture) -> DispatchDeliveryIntegration {
    let id = s(&f.prepared().await["integration_id"]);
    let lease = s(&f.leased(&id).await["lease_id"]);
    let req = f.dispatch_request("r23-dispatch", &id, &lease);
    let first = dispatch(f, &req).await.unwrap();
    assert!(first.permit.is_some());
    assert_eq!(first.receipt["replayed"], false);
    req
}
async fn dispatch(
    f: &Fixture,
    d: &DispatchDeliveryIntegration,
) -> PgResult<DeliveryIntegrationDispatch> {
    f.store
        .dispatch_integration(TENANT, PROJECT, WORKER, d.clone())
        .await
}
async fn look(f: &Fixture, id: &str) -> PgResult<Value> {
    f.store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
}
async fn confirm(f: &Fixture, id: &str, fact: &str) -> PgResult<Value> {
    f.store
        .confirm_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.confirm_request("r23-confirm", id, fact),
        )
        .await
}
async fn complete(f: &Fixture) -> PgResult<Value> {
    let p = prepare(&f.reads, SUPERVISOR, "a").await;
    let c = command(
        &p,
        "r23-final",
        "delivery.finalize",
        json!({"session_id":"session-supervisor","expected_session_version":"1","evidence_id":f.evidence["evidence_id"],"context_complete":true}),
    );
    f.reads
        .commands()
        .execute(TENANT, PROJECT, SUPERVISOR, c)
        .await
}
fn at_reference(f: &Fixture, id: &str, outcome: IntegrationOutcome, key: &str) -> DeliveryRecord {
    let mut r = f.observation(id, outcome);
    if let DeliveryRecord::IntegrationObservation(o) = &mut r {
        o.external_reference = format!("fixture://r23/{key}");
    }
    r
}
async fn batch(
    f: &Fixture,
    key: &str,
    records: Vec<DeliveryRecord>,
) -> (IngestDeliveryFacts, Value) {
    let r = ReserveDeliveryInspection {
        request_id: format!("res-{key}"),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 120,
    };
    let reserved = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, r)
        .await
        .unwrap();
    let mut req = IngestDeliveryFacts {
        request_id: format!("first-{key}"),
        event_id: key.into(),
        inspection_id: s(&reserved["data"]["inspection_id"]),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        records: records
            .into_iter()
            .map(|record| DeliveryEnvelope {
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                record,
            })
            .collect(),
    };
    let first = ingest(f, &req).await.unwrap();
    assert_eq!(first["replayed"], false);
    assert_eq!(first["data"]["event_replayed"], false);
    let exact = ingest(f, &req).await.unwrap();
    assert_eq!(exact["replayed"], true);
    assert_eq!(exact["data"], first["data"]);
    req.request_id = format!("event-copy-{key}");
    (req, first["data"]["observation_receipt"].clone())
}
async fn ingest(f: &Fixture, req: &IngestDeliveryFacts) -> PgResult<Value> {
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, req.clone())
        .await
}
async fn save_receipt(f: &Fixture, orig: &Value, body: &Value) {
    update(
        f,
        "UPDATE awr_team.delivery_inbox SET receipt_json=$2 WHERE id=$1",
        &[&s(&orig["receipt_id"]), body],
    )
    .await;
}
async fn set_env(f: &Fixture, id: &str, env: &Value) {
    update(
        f,
        "UPDATE awr_team.delivery_facts SET envelope_json=$2 WHERE id=$1",
        &[&id, env],
    )
    .await;
}
async fn saved_env(f: &Fixture, id: &str) -> Value {
    f.admin
        .query_one(
            "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0)
}
async fn event_must_refuse(f: &Fixture, req: &IngestDeliveryFacts, case: &str) {
    let before = footprint(f).await;
    let r = ingest(f, req).await;
    eprintln!(
        "{case} event retry={} unchanged={}",
        label(&r),
        footprint(f).await == before
    );
    assert!(matches!(r, Err(PgError::SourceDivergence)));
    assert_eq!(footprint(f).await, before);
}
#[tokio::test]
async fn ordered_event_replay_compares_normalized_records_and_flags() {
    let f = setup_content_integration().await;
    let d = start_delivery(&f).await;
    let id = &d.integration_id;
    let mut records = f.rewritten_records(id);
    records.push(at_reference(&f, id, Pending, "secondary"));
    let (req, r) = batch(&f, "three-items", records).await;
    let ids = r["fact_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 3);
    let mut reordered = r.clone();
    reordered["fact_ids"].as_array_mut().unwrap().rotate_left(1);
    save_receipt(&f, &r, &reordered).await;
    event_must_refuse(&f, &req, "receipt order").await;
    save_receipt(&f, &r, &r).await;
    for (i, path, val) in [
        (0, "/record/data/provenance/recorded_at_unix_ms", json!(4)),
        (
            0,
            "/record/data/provenance/reference",
            json!("fixture://r23/changed"),
        ),
        (0, "/record/data/binding/candidate_version", json!("2")),
        (
            1,
            "/record/data/provenance/reference",
            json!("fixture://r23/proof-revision"),
        ),
        (
            1,
            "/record/data/result_revision/value",
            json!("1".repeat(40)),
        ),
        (2, "/record/data/outcome", json!("rejected")),
    ] {
        let fid = s(&ids[i]);
        let old = saved_env(&f, &fid).await;
        let mut changed = old.clone();
        let target = changed.pointer_mut(path).unwrap();
        *target = if path.ends_with("/value") {
            json!("1".repeat(target.as_str().unwrap().len()))
        } else {
            val
        };
        assert_ne!(old, changed);
        let parsed: DeliveryEnvelope = serde_json::from_value(changed.clone()).unwrap();
        parsed.validate().unwrap();
        set_env(&f, &fid, &changed).await;
        event_must_refuse(&f, &req, path).await;
        set_env(&f, &fid, &old).await;
    }
    let mut changed_input = req.clone();
    changed_input.records.swap(1, 2);
    let before = footprint(&f).await;
    assert!(matches!(
        ingest(&f, &changed_input).await,
        Err(PgError::IdempotencyConflict)
    ));
    assert_eq!(before, footprint(&f).await);
    let copy = ingest(&f, &req).await.unwrap();
    assert_eq!(copy["data"]["observation_receipt"], r);
    assert_eq!(copy["data"]["event_replayed"], true);
    assert_eq!(copy["replayed"], false);
    let after = footprint(&f).await;
    let again = ingest(&f, &req).await.unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["data"], copy["data"]);
    assert_eq!(after, footprint(&f).await);
    eprintln!("new request flags=(false,true), exact retry flags=(true,true), receipt unchanged");
}

#[tokio::test]
async fn malformed_peer_kinds_and_mismatched_inspection_are_atomic() {
    let f = setup_integration().await;
    let d = start_delivery(&f).await;
    let id = &d.integration_id;
    let first = f.ingest_record("base", f.observation(id, Applied)).await;
    let (_, r) = batch(
        &f,
        "peer",
        vec![at_reference(&f, id, Applied, "other-slot")],
    )
    .await;
    let other = s(&r["fact_ids"][0]);
    let saved = saved_env(&f, &other).await;
    let before = footprint(&f).await;
    for kind in [
        "integration_content_proof",
        "integration_intent_reference",
        "unpublished_record",
    ] {
        let mut env = saved.clone();
        env["record"]["kind"] = json!(kind);
        set_env(&f, &other, &env).await;
        let result = confirm(&f, id, &first).await;
        eprintln!("peer kind={kind} confirm={}", label(&result));
        assert!(matches!(result, Err(PgError::PreconditionsChanged)));
        assert_eq!(before, footprint(&f).await);
    }
    set_env(&f, &other, &saved).await;
    let mut modified = r.clone();
    let mut other_candidate = f.selection.candidate.clone();
    other_candidate.binding.candidate_version = "23".into();
    DeliveryRecord::Candidate(other_candidate.clone())
        .validate()
        .unwrap();
    let digest = other_candidate.binding.digest().unwrap();
    let body = json!(other_candidate);
    update(&f,"INSERT INTO awr_team.delivery_candidates(tenant_id,project_id,work_id,candidate_id,candidate_version,body_json,binding_digest)
                SELECT tenant_id,project_id,work_id,candidate_id,'23',$1,$2 FROM awr_team.delivery_candidates WHERE binding_digest=$3",
                &[&body,&digest,&f.request.candidate_digest]).await;
    modified["candidate_digest"] = json!(digest);
    assert_ne!(r, modified);
    for receipt in [&modified, &r] {
        save_receipt(&f, &r, receipt).await;
        update(
            &f,
            "UPDATE awr_team.delivery_inspections SET binding_digest=$2 WHERE id=$1",
            &[&s(&r["inspection_id"]), &s(&receipt["candidate_digest"])],
        )
        .await;
        if receipt == &modified {
            let result = confirm(&f, id, &first).await;
            eprintln!(
                "peer matching its own receipt but different inspection digest={}",
                label(&result)
            );
            assert!(matches!(result, Err(PgError::PreconditionsChanged)));
            assert_eq!(before, footprint(&f).await);
        }
    }
    let ok = confirm(&f, id, &first).await.unwrap();
    assert_eq!(ok["data"]["state"], "confirmed");
}

#[tokio::test]
async fn rewritten_result_requires_its_own_batch_even_with_identical_later_proof() {
    let f = setup_content_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let mut records = f.rewritten_records(&id);
    let proof = records.pop().unwrap();
    let fact = f
        .ingest_record("rewrite-only", records.pop().unwrap())
        .await;
    f.ingest_record("separate-proof", proof).await;
    let before = footprint(&f).await;
    let result = confirm(&f, &id, &fact).await;
    assert!(matches!(result, Err(PgError::EvidenceInvalid)));
    assert_eq!(before, footprint(&f).await);
    let together = f.ingest_records("together", f.rewritten_records(&id)).await;
    let receipt = confirm(&f, &id, &together[0]).await.unwrap();
    eprintln!(
        "cross batch={} same batch={}",
        label(&result),
        receipt["data"]["state"]
    );
    assert_eq!(receipt["data"]["state"], "confirmed");
}

#[tokio::test]
async fn malformed_same_batch_proof_preserves_evidence_error() {
    let f = setup_content_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let facts = f
        .ingest_records("same-batch", f.rewritten_records(&id))
        .await;
    let mut proof = saved_env(&f, &facts[1]).await;
    assert!(
        proof["record"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("witness")
            .is_some()
    );
    set_env(&f, &facts[1], &proof).await;
    let before = footprint(&f).await;
    let decision = confirm(&f, &id, &facts[0]).await;
    eprintln!(
        "same batch proof missing witness confirm={} unchanged={}",
        label(&decision),
        footprint(&f).await == before
    );
    assert_eq!(footprint(&f).await, before);
    assert!(matches!(decision, Err(PgError::EvidenceInvalid)));
}

#[tokio::test]
async fn duplicate_same_batch_proof_precedes_peer_conflict() {
    let f = setup_content_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let facts = f
        .ingest_records("two-proofs", f.rewritten_records(&id))
        .await;
    update(&f,"INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json) SELECT tenant_id,project_id,'copy-proof',inbox_id,'second-slot',envelope_json FROM awr_team.delivery_facts WHERE id=$1",&[&facts[1]]).await;
    update(&f,"UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_insert(receipt_json,'{fact_ids,1}','\"copy-proof\"',true) WHERE event_id='two-proofs'",&[]).await;
    f.ingest_record("later-conflict", at_reference(&f, &id, Rejected, "later"))
        .await;
    let before = footprint(&f).await;
    let decision = confirm(&f, &id, &facts[0]).await;
    eprintln!("duplicate proof with conflicting peer={}", label(&decision));
    assert!(matches!(decision, Err(PgError::EvidenceInvalid)));
    assert_eq!(footprint(&f).await, before);
}

#[tokio::test]
async fn observation_receipt_consistency_before_and_after_confirmation() {
    let f = setup_simulated_member_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let (req, r) = batch(&f, "observed", vec![f.observation(&id, Applied)]).await;
    let fact = s(&r["fact_ids"][0]);
    for already_confirmed in [false, true] {
        let before = footprint(&f).await;
        for (name, x) in [
            ("source_synchronized", json!(true)),
            ("acceptance_ready", json!(true)),
            ("notification_id", json!(" ")),
            ("notification_id", json!("other-notification")),
            ("fact_ids", json!([fact, "absent"])),
            ("fact_ids", json!([fact, fact])),
            ("fact_ids", json!([])),
            ("fact_ids", json!([fact, null])),
        ] {
            let mut changed = r.clone();
            changed[name] = x;
            save_receipt(&f, &r, &changed).await;
            event_must_refuse(&f, &req, name).await;
            let decision = if already_confirmed {
                look(&f, &id).await
            } else {
                confirm(&f, &id, &fact).await
            };
            eprintln!(
                "{name} after_confirmation={already_confirmed} decision={}",
                label(&decision)
            );
            if already_confirmed {
                assert!(decision.is_err())
            } else {
                assert!(matches!(decision, Err(PgError::EvidenceInvalid)))
            }
            assert_eq!(before, footprint(&f).await);
        }
        save_receipt(&f, &r, &r).await;
        if !already_confirmed {
            assert_eq!(
                confirm(&f, &id, &fact).await.unwrap()["data"]["current"],
                true
            );
        } else {
            look(&f, &id).await.unwrap();
            assert_eq!(
                complete(&f).await.unwrap()["receipt"]["data"]["task_complete"],
                true
            );
        }
    }
}

#[tokio::test]
async fn unlisted_persisted_sibling_is_detected_across_reads_and_writes() {
    let f = setup_simulated_member_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let (req, r) = batch(
        &f,
        "siblings",
        vec![
            f.observation(&id, Applied),
            at_reference(&f, "other-attempt", Pending, "separate"),
        ],
    )
    .await;
    let mut shortened = r.clone();
    shortened["fact_ids"].as_array_mut().unwrap().pop();
    save_receipt(&f, &r, &shortened).await;
    let recorded=scalar(&f,"SELECT jsonb_build_array(
         (SELECT jsonb_array_length(result_json#>'{data,observation_receipt,fact_ids}') FROM awr_team.delivery_sync_requests WHERE request_id='first-siblings'),
         (SELECT count(*) FROM awr_team.delivery_facts f JOIN awr_team.delivery_inbox i ON i.id=f.inbox_id WHERE i.event_id='siblings'),
         (SELECT jsonb_array_length(receipt_json->'fact_ids') FROM awr_team.delivery_inbox WHERE event_id='siblings'))").await;
    assert_eq!(recorded, json!([2, 2, 1]));
    eprintln!("original journal, persisted facts and edited inbox counts={recorded}");
    event_must_refuse(&f, &req, "unlisted sibling").await;
    let before = footprint(&f).await;
    let decision = confirm(&f, &id, &s(&r["fact_ids"][0])).await;
    let details = look(&f, &id).await;
    let finalized = complete(&f).await;
    let after = footprint(&f).await;
    eprintln!(
        "stored=2 listed=1 confirm={} inspection={} finalization={} before={before} after={after}",
        label(&decision),
        label(&details),
        label(&finalized)
    );
    assert!(
        decision.is_err() && finalized.is_err() && after == before,
        "a partial receipt cannot describe a complete batch"
    );
}

#[tokio::test]
async fn recovery_rechecks_sibling_membership_after_an_intact_confirmation() {
    let f = setup_simulated_member_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let (req, r) = batch(
        &f,
        "recovery",
        vec![
            f.observation(&id, Applied),
            at_reference(&f, "unrelated", Rejected, "side"),
        ],
    )
    .await;
    let result = confirm(&f, &id, &s(&r["fact_ids"][0])).await.unwrap();
    assert_eq!(result["data"]["current"], true);
    look(&f, &id).await.unwrap();
    let mut cut = r.clone();
    cut["fact_ids"] = json!([r["fact_ids"][0]]);
    save_receipt(&f, &r, &cut).await;
    event_must_refuse(&f, &req, "post-confirmation membership").await;
    let inspected = look(&f, &id).await;
    let done = complete(&f).await;
    eprintln!(
        "intact at confirmation, then stored=2 listed=1 inspection={} finalize={} completions={}",
        label(&inspected),
        label(&done),
        footprint(&f).await["completed"]
    );
    assert!(inspected.is_err() && done.is_err());
}

#[tokio::test]
async fn verification_receipt_notification_and_fact_links_follow_pinned_check() {
    let f = setup_simulated_member_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let check = scalar(
        &f,
        "SELECT receipt_json FROM awr_team.delivery_inbox WHERE event_id='initial-check'",
    )
    .await;
    let fact = f
        .ingest_record("confirmed-result", f.observation(&id, Applied))
        .await;
    let mut inconsistent = vec![];
    for (k, v) in [
        ("notification_id", json!("another-notification")),
        ("fact_ids", json!([check["fact_ids"][0], "absent-id"])),
    ] {
        let mut edit = check.clone();
        edit[k] = v;
        save_receipt(&f, &check, &edit).await;
        let inspected = look(&f, &id).await;
        eprintln!("pinned check {k} inspection={}", label(&inspected));
        if inspected.is_ok() {
            inconsistent.push(k);
        }
    }
    let result = confirm(&f, &id, &fact).await;
    let finalization = complete(&f).await;
    eprintln!(
        "pinned receipt lists an absent fact confirm={} current={} finalize={} completions={}",
        label(&result),
        result
            .as_ref()
            .map(|v| &v["data"]["current"])
            .unwrap_or(&Value::Null),
        label(&finalization),
        footprint(&f).await["completed"]
    );
    assert!(inconsistent.is_empty() && result.is_err() && finalization.is_err());
}

#[tokio::test]
async fn inconsistent_verification_notification_before_preparation() {
    let f = setup_integration().await;
    update(&f,"UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{notification_id}','\"unrelated\"') WHERE event_id='initial-check'",&[]).await;
    let before = footprint(&f).await;
    let p = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    let mut initial_permit = false;
    if let Ok(prepared) = &p {
        let id = s(&prepared["data"]["integration_id"]);
        let lease = f.leased(&id).await;
        let result = dispatch(
            &f,
            &f.dispatch_request("check-link", &id, &s(&lease["lease_id"])),
        )
        .await;
        initial_permit = result.is_ok_and(|d| d.permit.is_some());
    }
    eprintln!(
        "verification notification mismatch prepare={} initial_permit={initial_permit} before={before} after={}",
        label(&p),
        footprint(&f).await
    );
    assert!(p.is_err() && before == footprint(&f).await);
}

#[tokio::test]
async fn valid_non_observation_peers_do_not_conflict() {
    let f = setup_content_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let facts = f
        .ingest_records("confirmed-pair", f.rewritten_records(&id))
        .await;
    let mut more = f.rewritten_records(&id);
    let request=scalar(&f,"SELECT dispatch_receipt_json#>'{data,integration_request}' FROM awr_team.delivery_integration_intents").await;
    let peer = DeliveryRecord::IntegrationRequest(serde_json::from_value(request).unwrap());
    f.ingest_records("references", vec![more.pop().unwrap(), peer])
        .await;
    assert_eq!(
        confirm(&f, &id, &facts[0]).await.unwrap()["data"]["current"],
        true
    );
}

#[tokio::test]
async fn peer_reference_requires_original_receipt_coordinates() {
    let f = setup_content_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let facts = f.ingest_records("pair", f.rewritten_records(&id)).await;
    let proof = f.rewritten_records(&id).pop().unwrap();
    let (req, r) = batch(&f, "proof-reference", vec![proof]).await;
    let mut edit = r.clone();
    edit["event_id"] = json!("different-event");
    save_receipt(&f, &r, &edit).await;
    event_must_refuse(&f, &req, "peer proof event mismatch").await;
    let result = confirm(&f, &id, &facts[0]).await;
    eprintln!(
        "same request, later proof has different receipt event confirm={} guards={}",
        label(&result),
        f.guards().await
    );
    assert!(matches!(result, Err(PgError::PreconditionsChanged)));
}

#[tokio::test]
async fn duplicate_notification_rejected_by_storage_and_batch_readers() {
    let f = setup_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let (req, r) = batch(&f, "notification", vec![f.observation(&id, Applied)]).await;
    let sql = "INSERT INTO awr_team.delivery_notifications(tenant_id,project_id,id,inbox_id,work_id,state) SELECT tenant_id,project_id,'zz-copy',inbox_id,work_id,state FROM awr_team.delivery_notifications WHERE id=$1";
    let nid = s(&r["notification_id"]);
    let error = f.admin.execute(sql, &[&nid]).await.unwrap_err();
    let db = error.as_db_error().unwrap();
    assert_eq!(
        db.code(),
        &tokio_postgres::error::SqlState::UNIQUE_VIOLATION
    );
    let constraint = db.constraint().unwrap();
    assert!(
        constraint.starts_with("delivery_notifications_")
            && constraint
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c == b'_')
    );
    let dbname: String = f
        .admin
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(dbname, common::gate_db_name().await);
    eprintln!("standard fixture refuses duplicate with SQLSTATE 23505");
    // Exercise reader behavior on a duplicate row only in the process-owned fixture.
    f.admin
        .batch_execute(&format!(
            "ALTER TABLE awr_team.delivery_notifications DROP CONSTRAINT {constraint}"
        ))
        .await
        .unwrap();
    update(&f, sql, &[&nid]).await;
    let retry = ingest(&f, &req).await;
    let result = confirm(&f, &id, &s(&r["fact_ids"][0])).await;
    update(
        &f,
        "DELETE FROM awr_team.delivery_notifications WHERE id='zz-copy'",
        &[],
    )
    .await;
    f.admin.batch_execute(&format!("ALTER TABLE awr_team.delivery_notifications ADD CONSTRAINT {constraint} UNIQUE(tenant_id,project_id,inbox_id)")).await.unwrap();
    eprintln!(
        "duplicate-row fixture event={} confirmation={}",
        label(&retry),
        label(&result)
    );
    assert!(
        matches!(retry, Err(PgError::SourceDivergence))
            && matches!(result, Err(PgError::EvidenceInvalid))
    );
    confirm(&f, &id, &s(&r["fact_ids"][0])).await.unwrap();
}

async fn journal(f: &Fixture) -> Value {
    scalar(
        f,
        "SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id='r23-dispatch'",
    )
    .await
}
async fn store_journal(f: &Fixture, v: &Value) {
    update(
        f,
        "UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE request_id='r23-dispatch'",
        &[v],
    )
    .await;
}
async fn assert_dispatch_refused(f: &Fixture, d: &DispatchDeliveryIntegration, case: &str) {
    let before = footprint(f).await;
    let r = dispatch(f, d).await;
    let i = look(f, &d.integration_id).await;
    eprintln!("{case} exact retry={} inspection={}", label(&r), label(&i));
    assert!(matches!(r, Err(PgError::SourceDivergence)) && i.is_err());
    assert_eq!(before, footprint(f).await);
}
async fn historical(f: &Fixture, d: &DispatchDeliveryIntegration) {
    let before = footprint(f).await;
    let value = dispatch(f, d).await.unwrap();
    assert!(value.permit.is_none());
    assert_eq!(value.receipt["replayed"], true);
    let mut original = journal(f).await;
    original["replayed"] = json!(true);
    assert_eq!(value.receipt, original);
    assert_eq!(before, footprint(f).await);
}
#[tokio::test]
async fn dispatch_hash_and_durable_event_fields_are_bound_to_one_commit() {
    let f = setup_integration().await;
    let d = start_delivery(&f).await;
    historical(&f, &d).await;
    let hash=scalar(&f,"SELECT to_jsonb(request_hash) FROM awr_team.delivery_sync_requests WHERE request_id='r23-dispatch'").await;
    let before = footprint(&f).await;
    update(&f,"UPDATE awr_team.delivery_sync_requests SET request_hash=repeat('9',64) WHERE request_id='r23-dispatch'",&[]).await;
    let bad = dispatch(&f, &d).await;
    let view = look(&f, &d.integration_id).await;
    eprintln!(
        "different canonical request hash retry={} inspection={}",
        label(&bad),
        label(&view)
    );
    assert!(matches!(bad, Err(PgError::IdempotencyConflict)) && view.is_err());
    assert_eq!(before, footprint(&f).await);
    update(&f,"UPDATE awr_team.delivery_sync_requests SET request_hash=$1 WHERE request_id='r23-dispatch'",&[&s(&hash)]).await;
    let original = journal(&f).await;
    let revision = s(&original["committed_project_revision"])
        .parse::<i64>()
        .unwrap();
    let event=scalar(&f,"SELECT to_jsonb(e) FROM awr_team.events e WHERE event_type='delivery.integration.dispatch'").await;
    let event_id = s(&event["id"]);
    for assignment in [
        "actor_id='agent'",
        "work_id='c'",
        "event_index=7",
        "event_type='delivery.integration.prepare'",
        "payload_json=payload_json-'lease_id'",
    ] {
        update(
            &f,
            &format!("UPDATE awr_team.events SET {assignment} WHERE id=$1"),
            &[&event_id],
        )
        .await;
        assert_dispatch_refused(&f, &d, assignment).await;
        update(&f,"UPDATE awr_team.events SET actor_id=$2,work_id='a',event_index=0,event_type='delivery.integration.dispatch',payload_json=$3 WHERE id=$1",&[&event_id,&s(&event["actor_id"]),&event["payload_json"]]).await;
    }
    let future = revision + 1000;
    let mut shifted = original.clone();
    shifted["committed_project_revision"] = json!(future.to_string());
    store_journal(&f, &shifted).await;
    update(
        &f,
        "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=$1",
        &[&shifted],
    )
    .await;
    update(
        &f,
        "UPDATE awr_team.events SET project_revision=$1 WHERE id=$2",
        &[&future, &event_id],
    )
    .await;
    assert_dispatch_refused(
        &f,
        &d,
        "journal intent and event agree beyond current project revision",
    )
    .await;
    update(
        &f,
        "UPDATE awr_team.events SET project_revision=$1 WHERE id=$2",
        &[&revision, &event_id],
    )
    .await;
    store_journal(&f, &original).await;
    update(
        &f,
        "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=$1",
        &[&original],
    )
    .await;
    historical(&f, &d).await;
    look(&f, &d.integration_id).await.unwrap();
    update(&f, "DELETE FROM awr_team.events WHERE id=$1", &[&event_id]).await;
    assert_dispatch_refused(&f, &d, "missing dispatch event").await;
}

#[tokio::test]
async fn exact_dispatch_retry_checks_every_stored_header_including_replayed() {
    let f = setup_integration().await;
    let d = start_delivery(&f).await;
    let original = journal(&f).await;
    let before = footprint(&f).await;
    let mut accepted = vec![];
    for k in original.as_object().unwrap().keys() {
        let mut copy = original.clone();
        copy.as_object_mut().unwrap().remove(k);
        store_journal(&f, &copy).await;
        let r = dispatch(&f, &d).await;
        let view = look(&f, &d.integration_id).await;
        let permit = r.as_ref().is_ok_and(|x| x.permit.is_some());
        eprintln!(
            "missing field={k} retry={} inspection={} permit={permit}",
            label(&r),
            label(&view)
        );
        assert!(!permit && view.is_err());
        if r.is_ok() {
            accepted.push(k.clone());
        }
        assert_eq!(before, footprint(&f).await);
    }
    for invalid in [json!(true), Value::Null, json!("false")] {
        let mut copy = original.clone();
        copy["replayed"] = invalid.clone();
        store_journal(&f, &copy).await;
        let retry = dispatch(&f, &d).await;
        let view = look(&f, &d.integration_id).await;
        eprintln!(
            "stored replayed={invalid} exact retry={} inspection={} permit={}",
            label(&retry),
            label(&view),
            retry.as_ref().is_ok_and(|x| x.permit.is_some())
        );
        assert!(view.is_err());
        if retry.is_ok() {
            accepted.push(format!("replayed={invalid}"));
        }
        assert_eq!(before, footprint(&f).await);
    }
    store_journal(&f, &original).await;
    historical(&f, &d).await;
    assert!(
        accepted.is_empty(),
        "incomplete dispatch receipts replayed: {accepted:?}"
    );
}

#[tokio::test]
async fn non_object_dispatch_journal_returns_a_consistency_error() {
    let f = setup_integration().await;
    let d = start_delivery(&f).await;
    store_journal(&f, &json!([])).await;
    let before = footprint(&f).await;
    let result = dispatch(&f, &d).await;
    assert!(matches!(result, Err(PgError::SourceDivergence)));
    assert_eq!(before, footprint(&f).await);
}

#[tokio::test]
async fn immutable_dispatch_replay_stays_historical_after_intent_change() {
    let f = setup_integration().await;
    let d = start_delivery(&f).await;
    update(&f,"UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=dispatch_receipt_json-'workstream_id'",&[]).await;
    assert!(look(&f, &d.integration_id).await.is_err());
    historical(&f, &d).await;
    let mut fresh = d.clone();
    fresh.request_id = "second-dispatch".into();
    let before = footprint(&f).await;
    assert!(dispatch(&f, &fresh).await.is_err());
    assert_eq!(before, footprint(&f).await);
    eprintln!("intent changed, exact retry historical with no permit, new dispatch refused");
}

async fn move_mapping(f: &Fixture) {
    update(
        f,
        "UPDATE awr_team.delivery_connectors SET work_id='c' WHERE work_id='a'",
        &[],
    )
    .await;
}
async fn blocked_finish(f: &Fixture, case: &str) {
    let before = footprint(f).await;
    let r = complete(f).await;
    eprintln!(
        "{case} finalize={} completions={}",
        label(&r),
        footprint(f).await["completed"]
    );
    assert!(r.is_err() && footprint(f).await["completed"] == 0);
    assert_eq!(before["states"], footprint(f).await["states"]);
}
#[tokio::test]
async fn unmapped_simulated_flow_with_original_deliverer_only() {
    let f = setup_unmapped_simulated_member_integration().await;
    let counts=scalar(&f,"SELECT jsonb_build_array((SELECT count(*) FROM awr_team.delivery_connectors WHERE work_id='a'),(SELECT count(*) FROM awr_team.delivery_inbox),(SELECT count(*) FROM awr_team.delivery_selections WHERE work_id='a'),(SELECT count(*) FROM awr_team.delivery_integration_intents))").await;
    assert_eq!(counts, json!([0, 0, 1, 0]));
    update(&f,"UPDATE awr_team.project_memberships SET assignment_grant=false,business_roles='[\"deliverer\"]' WHERE actor_id='supervisor'",&[]).await;
    update(&f,"UPDATE awr_team.agent_authorizations SET body_json=jsonb_set(body_json,'{actions}',(body_json->'actions')-'assign_work') WHERE id='grant-supervisor' AND body_json->'actions' ? 'assign_work'",&[]).await;
    let actions=scalar(&f,"SELECT body_json->'actions' FROM awr_team.agent_authorizations WHERE id='grant-supervisor'").await;
    assert_eq!(actions, json!(["inspect", "finalize_delivery"]));
    let result = complete(&f).await.unwrap();
    eprintln!(
        "connectors,inboxes,selections,intents={counts} actions={actions} completed={}",
        footprint(&f).await["completed"]
    );
    assert_eq!(result["receipt"]["data"]["task_complete"], true);
    assert_eq!(footprint(&f).await["completed"], 1);
}

#[tokio::test]
async fn simulated_displacement_before_preparation_retains_delivery() {
    let f = setup_simulated_member_integration().await;
    assert!(footprint(&f).await["states"].is_null());
    move_mapping(&f).await;
    blocked_finish(&f, "formerly configured with initial observation").await;
}
#[tokio::test]
async fn simulated_displacement_after_preparation_retains_delivery() {
    let f = setup_simulated_member_integration().await;
    f.prepared().await;
    move_mapping(&f).await;
    blocked_finish(&f, "prepared").await;
    assert_eq!(f.guards().await, 1);
}

async fn register(f: &Fixture, work: &str, connector: &str) {
    let p = prepare(&f.reads, WORKER, work).await;
    let mut read_set = set(&p);
    read_set.work_id = work.to_owned();
    let mapping = DeliveryConnectorMapping {
        connector_id: connector.into(),
        provider: "reference".into(),
        resource: RESOURCE.into(),
        principal_actor_id: "integrator".into(),
        principal_client_id: "cli-worker".into(),
        fact_source: FactSource::AdapterObservation,
        enabled: true,
        source_locator: None,
    };
    f.store
        .configure_connector(
            TENANT,
            PROJECT,
            WORKER,
            ConfigureDeliveryConnector {
                read_set,
                request_id: format!("configure-{connector}"),
                expected_connector_version: "0".into(),
                mapping,
            },
        )
        .await
        .unwrap();
}
async fn reused(f: &Fixture) {
    register(f, "c", "reference-source").await;
    for (who, work, op, mut args) in [
        (
            WORKER,
            "c",
            "delivery.route.configure",
            json!({"template_id":"reviewed-route","expected_template_version":"0","source_connector_id":"reference-source","source_connector_version":"1","enabled":true}),
        ),
        (
            SUPERVISOR,
            "a",
            "delivery.route.reuse",
            json!({"template_id":"reviewed-route","template_version":"1","source_connector_version":"1","connector_id":"attached"}),
        ),
    ] {
        let p = prepare(&f.reads, who, work).await;
        args["source_snapshot_id"] = p["source_snapshot_id"].clone();
        let c = command(&p, &format!("register-{work}"), op, args);
        f.reads
            .commands()
            .execute(TENANT, PROJECT, who, c)
            .await
            .unwrap();
    }
}
#[tokio::test]
async fn registration_history_alone_retains_the_obligation() {
    for use_template in [false, true] {
        for remaining in ["journal", "event"] {
            let f = setup_unmapped_simulated_member_integration().await;
            if use_template {
                reused(&f).await;
            } else {
                register(&f, "a", "direct").await;
            }
            let op = if use_template {
                "delivery.route.reuse"
            } else {
                "delivery.connector.configure"
            };
            let counts=scalar(&f,"SELECT jsonb_build_array((SELECT count(*) FROM awr_team.delivery_fact_heads WHERE work_id='a'),(SELECT count(*) FROM awr_team.delivery_notifications WHERE work_id='a'),(SELECT count(*) FROM awr_team.delivery_integration_intents WHERE work_id='a'))").await;
            assert_eq!(counts, json!([0, 0, 0]));
            move_mapping(&f).await;
            if remaining == "journal" {
                update(
                    &f,
                    "DELETE FROM awr_team.events WHERE event_type=$1 AND work_id='a'",
                    &[&op],
                )
                .await;
            } else {
                update(&f,"DELETE FROM awr_team.delivery_sync_requests WHERE result_json->>'op'=$1 AND result_json->>'work_id'='a'",&[&op]).await;
            }
            blocked_finish(&f, &format!("{op} {remaining} only")).await;
        }
    }
}

const LIMIT: i64 = 999_999_999_999_999_999;
async fn action(f: &Fixture, key: &str, op: &str, mut args: Value, sv: i64) -> PgResult<Value> {
    let (who, sid) = if op == "execution.reconcile" {
        (SUPERVISOR, "session-supervisor")
    } else {
        (A, "session-a")
    };
    let p = prepare(&f.reads, who, "a").await;
    args["session_id"] = json!(sid);
    args["expected_session_version"] = json!(sv.to_string());
    if matches!(
        op,
        "execution.reconcile" | "execution.start" | "execution.prepare"
    ) {
        args["expected_work_version"] = p["data"]["runtime"]["work_version"].clone();
    }
    if op == "session.checkpoint" {
        args["context_hash"] = p["data"]["context_hash"].clone();
    }
    let out = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, who, command(&p, key, op, args))
        .await?;
    Ok(out["receipt"]["data"].clone())
}
fn lease_args(f: &Fixture, lv: i64) -> Value {
    json!({"claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":lv.to_string()})
}
async fn plan(f: &Fixture, sv: i64, lv: i64) -> Value {
    let mut a = lease_args(f, lv);
    a["input_digest"] = json!(INPUT);
    a["declared_scope"] = json!(["src/api"]);
    action(f, "r23-plan", "execution.prepare", a, sv)
        .await
        .unwrap()
}
async fn start(f: &Fixture, p: &Value, sv: i64, lv: i64) -> Value {
    let mut a = lease_args(f, lv);
    a["execution_id"] = p["execution_id"].clone();
    a["expected_execution_version"] = p["execution_version"].clone();
    a["execution_mode"] = json!("caller_managed");
    let out = action(f, "r23-start", "execution.start", a, sv)
        .await
        .unwrap();
    assert_eq!(out["state"], "running");
    out
}
async fn report(f: &Fixture, run: &Value, sv: i64, lv: i64, settled: bool) -> Value {
    let mut args = json!({"execution_id":run["execution_id"],"expected_execution_version":run["execution_version"],
        "outcome":"unknown","output_digest":f.evidence["artifact_digest"],"observed_paths":["src/api/result.json"],"note":"Recorded the local package status."});
    if settled {
        let mut declaration = lease_args(f, lv);
        for (k,v) in json!({"workspace_id":"synthetic-workspace-a","input_digest":INPUT,"environment_digest":"c".repeat(64),"no_external_effects":true,"executor_stopped":true}).as_object().unwrap(){declaration[k]=v.clone();}
        args["workspace_settlement"] = declaration;
        args["outcome"] = json!("succeeded");
    }
    action(f, "r23-report", "execution.report", args, sv)
        .await
        .unwrap()
}
async fn new_chain(unknown: bool, links: usize) -> (SourceFixture, String) {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let run = if unknown {
        let p = plan(f, 1, 1).await;
        let a = start(f, &p, 1, 1).await;
        assert_eq!(report(f, &a, 1, 1, false).await["state"], "unknown");
        s(&a["execution_id"])
    } else {
        s(&scalar(f,"SELECT to_jsonb(execution_id) FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'").await)
    };
    // Use the fixture's operator session for the actual reconciliation commands.
    f.admin.batch_execute("UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
        UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor';
        UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE actor_id='supervisor'").await.unwrap();
    for index in 1..=links {
        let row=f.admin.query_one("SELECT e.execution_version::text,r.id FROM awr_team.executions e JOIN awr_team.execution_receipts r ON r.execution_id=e.id WHERE e.id=$1 ORDER BY (r.payload_json->>'execution_version')::bigint DESC LIMIT 1",&[&run]).await.unwrap();
        let last = index == links;
        let args = json!({"execution_id":run,"expected_execution_version":row.get::<_,String>(0),"reviewed_receipt_id":row.get::<_,String>(1),"clear_recovery_block":last,
            "facts":{"outcome":"succeeded","executor_stopped":last,"input_digest":INPUT,"output_digest":f.evidence["artifact_digest"],"environment_digest":"c".repeat(64),
            "observed_paths":["src/api/result.json"],"note":format!("Checked the workspace result at review {index}.")}});
        let result = action(
            f,
            &format!("review-step-{index}"),
            "execution.reconcile",
            args,
            1,
        )
        .await
        .unwrap();
        assert_eq!(result["state"], if last { "succeeded" } else { "unknown" });
    }
    (x, run)
}
struct Change {
    store: SourceStore,
    id: String,
    plan: awr_team::SourceActivationPlan,
}
impl Change {
    async fn stage(x: &SourceFixture) -> Self {
        let f = &x.f;
        action(f, "finish-claim", "claim.release", lease_args(f, 1), 1)
            .await
            .unwrap();
        let file = x.root.0.join("ledger.yaml");
        let old = std::fs::read_to_string(&file).unwrap();
        let new = old.replace("paths: [src/api]", "paths: [src/api, src/reports]");
        assert_ne!(old, new);
        std::fs::write(&file, new).unwrap();
        let package = awr_source::prepare_publish_from_server_directory(
            &x.root.0,
            "ledger.yaml",
            PROJECT,
            &Default::default(),
        )
        .unwrap();
        let store = SourceStore::from_config(f.config.clone());
        let input = IngestRequest {
            actor_id: "supervisor".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            parser_version: package.parser_version,
            files: package
                .files
                .into_iter()
                .map(|v| SourceFile {
                    path: v.path,
                    bytes: v.bytes,
                })
                .collect(),
        };
        let (proposal, _) = store.ingest_publish_candidate(input).await.unwrap();
        store
            .approve(
                TENANT,
                PROJECT,
                &proposal.proposal_id,
                "integrator",
                &proposal.manifest_digest,
            )
            .await
            .unwrap();
        let plan = awr_team::SourceActivationPlan {
            expected_authority_epoch: proposal.base_epoch,
            candidate_digest: proposal.manifest_digest.clone(),
            approved_candidate_digest: proposal.manifest_digest,
            parser_version: proposal.parser_version,
        };
        Self {
            store,
            id: proposal.proposal_id,
            plan,
        }
    }
    async fn applied(&self, f: &Fixture, case: &str) -> bool {
        let before = footprint(f).await;
        let r = self
            .store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.id, &self.plan)
            .await;
        let after = footprint(f).await;
        let moved = before["snapshot"] != after["snapshot"];
        eprintln!(
            "{case} activation={} snapshot_changed={moved} project_revision={} -> {}",
            label(&r),
            before["revision"],
            after["revision"]
        );
        assert!(r.is_ok() || matches!(r, Err(PgError::RecoveryBlocked)));
        assert_eq!(moved, r.is_ok());
        if !moved {
            assert_eq!(before, after);
        }
        moved
    }
}
async fn chain(f: &Fixture, run: &str) -> Vec<(String, Value)> {
    f.admin.query("SELECT id,payload_json FROM awr_team.execution_receipts WHERE execution_id=$1 ORDER BY (payload_json->>'execution_version')::bigint",&[&run]).await.unwrap().into_iter().map(|row|(row.get(0),row.get(1))).collect()
}
async fn write_link(f: &Fixture, id: &str, body: &Value) {
    let digest = awr_team::request_hash(body).unwrap();
    update(
        f,
        "UPDATE awr_team.execution_receipts SET payload_json=$2,digest=$3 WHERE id=$1",
        &[&id, body, &digest],
    )
    .await;
}
#[tokio::test]
async fn cycle_order_missing_parent_and_settlement_controls() {
    let (x, run) = new_chain(false, 4).await;
    let f = &x.f;
    let rows = chain(f, &run).await;
    assert_eq!(rows.len(), 5);
    let change = Change::stage(&x).await;
    for (index, key, value, case) in [
        (
            1,
            "reviewed_receipt_id",
            json!(rows[3].0),
            "cycle through two intermediate reviews",
        ),
        (4, "reviewed_receipt_id", json!(rows[4].0), "self link"),
        (
            2,
            "reviewed_receipt_id",
            json!("missing-parent"),
            "missing intermediate",
        ),
        (
            1,
            "reviewed_receipt_id",
            json!("missing-caller"),
            "missing root",
        ),
        (
            1,
            "reviewed_receipt_id",
            Value::Null,
            "unlinked existing caller",
        ),
        (
            2,
            "execution_version",
            rows[3].1["execution_version"].clone(),
            "non-descending intermediate",
        ),
        (
            2,
            "execution_version",
            json!("0003"),
            "noncanonical version",
        ),
        (
            2,
            "execution_session_id",
            json!("other-session"),
            "other session",
        ),
        (2, "note", json!(" "), "invalid review note"),
        (
            2,
            "ownership_version",
            json!("09"),
            "noncanonical ownership",
        ),
        (
            0,
            "workspace_settlement",
            Value::Null,
            "absent settled declaration",
        ),
        (
            0,
            "reviewed_receipt_id",
            json!("unexpected-parent"),
            "root has a parent",
        ),
    ] {
        let (id, original) = &rows[index];
        let mut changed = original.clone();
        changed[key] = value;
        assert_ne!(changed, *original);
        write_link(f, id, &changed).await;
        assert!(!change.applied(f, case).await);
        write_link(f, id, original).await;
    }
    for k in [
        "executor_stopped",
        "claim_id",
        "expected_fence",
        "expected_lease_version",
        "workspace_id",
        "environment_digest",
        "input_digest",
        "no_external_effects",
    ] {
        let (id, original) = &rows[0];
        let mut edited = original.clone();
        edited["workspace_settlement"]
            .as_object_mut()
            .unwrap()
            .remove(k)
            .unwrap();
        write_link(f, id, &edited).await;
        assert!(
            !change
                .applied(f, &format!("settled declaration lacks {k}"))
                .await
        );
        write_link(f, id, original).await;
    }
    update(
        f,
        "UPDATE awr_team.execution_receipts SET digest=repeat('0',64) WHERE id=$1",
        &[&rows[2].0],
    )
    .await;
    assert!(!change.applied(f, "intermediate digest disagreement").await);
    write_link(f, &rows[2].0, &rows[2].1).await;
    assert!(change.applied(f, "intact five-receipt chain").await);
}
#[tokio::test]
async fn reconciled_unknown_without_a_declaration_is_valid() {
    let (x, run) = new_chain(true, 3).await;
    let rows = chain(&x.f, &run).await;
    assert_eq!(rows[0].1["outcome"], "unknown");
    assert!(rows[0].1.get("workspace_settlement").is_none());
    let change = Change::stage(&x).await;
    let mut wrong = rows[0].1.clone();
    wrong["outcome"] = json!("succeeded");
    write_link(&x.f, &rows[0].0, &wrong).await;
    assert!(
        !change
            .applied(&x.f, "unsettled success without declaration")
            .await
    );
    write_link(&x.f, &rows[0].0, &rows[0].1).await;
    assert!(
        change
            .applied(&x.f, "reconciled unknown without declaration")
            .await
    );
}
async fn altered_chain(case: &str) {
    let (x, run) = new_chain(case == "unknown caller contract", 3).await;
    let f = &x.f;
    let rows = chain(f, &run).await;
    let change = Change::stage(&x).await;
    let index = if case.starts_with("intermediate") {
        1
    } else {
        0
    };
    let (id, original) = &rows[index];
    let mut edit = original.clone();
    match case {
        "caller claim missing on both levels" => {
            edit.as_object_mut().unwrap().remove("claim_id").unwrap();
            edit["workspace_settlement"]
                .as_object_mut()
                .unwrap()
                .remove("claim_id")
                .unwrap();
        }
        "caller different execution" => edit["execution_id"] = json!("unrelated-run"),
        "caller different claim on both levels" => {
            edit["claim_id"] = json!("unrelated-claim");
            edit["workspace_settlement"]["claim_id"] = json!("unrelated-claim");
        }
        "unknown caller contract" => edit["contract_hash"] = json!("6".repeat(64)),
        "intermediate input differs from run" => edit["input_digest"] = json!("d".repeat(64)),
        "intermediate invalid outcome" => edit["outcome"] = json!("not_recorded"),
        "intermediate contradictory settlement" => edit["effects_settled"] = json!(true),
        _ => unreachable!(),
    }
    assert_ne!(edit, *original);
    write_link(f, id, &edit).await;
    let projected = DeliveryReleaseStore::from_config(f.config.clone())
        .five_fact_projection(TENANT, PROJECT, "a")
        .await
        .unwrap();
    let status = json!(projected)["approved"]["status"].clone();
    eprintln!("{case} digest recomputed, approval projection={status}");
    assert!(
        !change.applied(f, case).await,
        "activation accepted inconsistent receipt data"
    );
}
#[tokio::test]
async fn activation_checks_missing_claim_pair() {
    altered_chain("caller claim missing on both levels").await;
}
#[tokio::test]
async fn activation_checks_settled_execution_identity() {
    altered_chain("caller different execution").await;
}
#[tokio::test]
async fn activation_checks_settled_claim_against_admission() {
    altered_chain("caller different claim on both levels").await;
}
#[tokio::test]
async fn activation_checks_unknown_caller_contract() {
    altered_chain("unknown caller contract").await;
}
#[tokio::test]
async fn activation_checks_intermediate_input() {
    altered_chain("intermediate input differs from run").await;
}
#[tokio::test]
async fn activation_checks_intermediate_outcome() {
    altered_chain("intermediate invalid outcome").await;
}
#[tokio::test]
async fn activation_checks_intermediate_stop_status() {
    altered_chain("intermediate contradictory settlement").await;
}

#[tokio::test]
async fn additional_caller_with_a_dangling_parent_is_not_a_valid_root() {
    let (x, run) = new_chain(false, 2).await;
    let f = &x.f;
    let rows = chain(f, &run).await;
    let change = Change::stage(&x).await;
    let mut other = rows[0].1.clone();
    other["reviewed_receipt_id"] = json!("missing-receipt");
    let digest = awr_team::request_hash(&other).unwrap();
    update(f,"INSERT INTO awr_team.execution_receipts(tenant_id,project_id,id,execution_id,reporter_actor_id,receipt_kind,digest,payload_json)
        SELECT tenant_id,project_id,'extra-caller',execution_id,reporter_actor_id,receipt_kind,$2,$3 FROM awr_team.execution_receipts WHERE id=$1",&[&rows[0].0,&digest,&other]).await;
    assert!(
        !change
            .applied(f, "additional caller has an unresolved parent")
            .await
    );
}

#[tokio::test]
async fn valid_history_can_activate_after_256_reconciliations() {
    let (x, run) = new_chain(false, 256).await;
    let rows = chain(&x.f, &run).await;
    assert_eq!(rows.len(), 257);
    for w in rows.windows(2) {
        assert_eq!(w[1].1["reviewed_receipt_id"], w[0].0);
        assert_eq!(
            s(&w[1].1["execution_version"]).parse::<i64>().unwrap(),
            s(&w[0].1["execution_version"]).parse::<i64>().unwrap() + 1
        );
    }
    let settled=scalar(&x.f,"SELECT jsonb_build_array(state,execution_version,(SELECT recovery_blocked FROM awr_team.work_runtime WHERE work_id='a'),(SELECT count(*) FROM awr_team.resource_reservations WHERE state IN ('reserved','unknown'))) FROM awr_team.executions WHERE work_id='a'").await;
    eprintln!(
        "command-created history, no receipt edits, length={} [state,version,blocked,open resources]={settled}",
        rows.len()
    );
    assert_eq!(settled[0], "succeeded");
    assert_eq!(settled[2], false);
    assert_eq!(settled[3], 0);
    let change = Change::stage(&x).await;
    assert!(change.applied(&x.f, "257 linked receipts").await);
}

async fn set_versions(f: &Fixture, sv: i64, lv: i64) {
    update(
        f,
        "UPDATE awr_team.sessions SET session_version=$1 WHERE id='session-a'",
        &[&sv],
    )
    .await;
    update(
        f,
        "UPDATE awr_team.claims SET lease_version=$1 WHERE id=$2",
        &[&lv, &f.selection.claim_id],
    )
    .await;
}
async fn coordinates(f: &Fixture) -> Value {
    scalar(f,"SELECT jsonb_build_array((SELECT session_version::text FROM awr_team.sessions WHERE id='session-a'),
      (SELECT lease_version::text FROM awr_team.claims WHERE work_id='a' AND state='active'),
      (SELECT count(*) FROM awr_team.checkpoints WHERE session_id='session-a'),
      (SELECT jsonb_agg(jsonb_build_array(state,execution_version) ORDER BY id) FROM awr_team.executions))").await
}
async fn checkpoint(f: &Fixture, key: &str, sv: i64) -> PgResult<Value> {
    action(
        f,
        key,
        "session.checkpoint",
        json!({"open_loops":[],"next_action":"Record the result of the current workspace run."}),
        sv,
    )
    .await
}
async fn renew(f: &Fixture, key: &str, sv: i64, lv: i64) -> PgResult<Value> {
    let mut args = lease_args(f, lv);
    args["ttl_seconds"] = json!(300);
    action(f, key, "claim.renew", args, sv).await
}
async fn assert_bound(f: &Fixture, phase: &str, v: i64) {
    let before = coordinates(f).await;
    let first = checkpoint(f, &format!("checkpoint-{phase}"), v).await;
    let second = renew(f, &format!("renew-{phase}"), v, v).await;
    eprintln!(
        "{phase} version={v} checkpoint={} renew={} unchanged={}",
        label(&first),
        label(&second),
        before == coordinates(f).await
    );
    assert_eq!(before, coordinates(f).await);
    assert!(matches!(first, Err(PgError::PreconditionsChanged)));
    assert!(matches!(second, Err(PgError::PreconditionsChanged)));
}

#[tokio::test]
async fn version_limit_is_inclusive_while_prepared_running_and_unknown() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    set_versions(f, LIMIT, LIMIT).await;
    let p = plan(f, LIMIT, LIMIT).await;
    assert_bound(f, "prepared", LIMIT).await;
    let running = start(f, &p, LIMIT, LIMIT).await;
    assert_bound(f, "running", LIMIT).await;
    let open = report(f, &running, LIMIT, LIMIT, false).await;
    assert_eq!(open["state"], "unknown");
    assert_bound(f, "unknown", LIMIT).await;
}

#[tokio::test]
async fn already_above_limit_does_not_advance_nonterminal_coordinates() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let p = plan(f, 1, 1).await;
    start(f, &p, 1, 1).await;
    set_versions(f, LIMIT + 1, LIMIT + 1).await;
    assert_bound(f, "past-limit", LIMIT + 1).await;
}
#[tokio::test]
async fn last_in_range_updates_preserve_report_and_terminal_session_progress() {
    let x = SourceFixture::new(false).await;
    let f = &x.f;
    let lower = LIMIT - 1;
    set_versions(f, lower, lower).await;
    let p = plan(f, lower, lower).await;
    let active = start(f, &p, lower, lower).await;
    let updated = checkpoint(f, "last-checkpoint", lower).await.unwrap();
    assert_eq!(updated["session_version"], LIMIT.to_string());
    let extended = renew(f, "last-renewal", LIMIT, lower).await.unwrap();
    assert_eq!(extended["lease_version"], LIMIT.to_string());
    assert_bound(f, "at-limit", LIMIT).await;
    let result = report(f, &active, LIMIT, LIMIT, true).await;
    assert_eq!(result["state"], "succeeded");
    assert_eq!(result["effects_settled"], true);
    let after = renew(f, "terminal-renew", LIMIT, LIMIT).await.unwrap();
    assert_eq!(after["lease_version"], (LIMIT + 1).to_string());
    let saved = checkpoint(f, "terminal-checkpoint", LIMIT).await.unwrap();
    assert_eq!(saved["session_version"], (LIMIT + 1).to_string());
    eprintln!(
        "last in-range advances succeeded, report settled, no active dependency at next advance"
    );
}

#[tokio::test]
async fn command_history_of_exactly_256_receipts_can_activate() {
    let (x, run) = new_chain(false, 255).await;
    let rows = chain(&x.f, &run).await;
    assert_eq!(rows.len(), 256);
    assert!(
        rows.windows(2)
            .all(|p| p[1].1["reviewed_receipt_id"] == p[0].0)
    );
    let change = Change::stage(&x).await;
    assert!(
        change
            .applied(&x.f, "256 linked receipts, no receipt edits")
            .await
    );
}
#[tokio::test]
async fn other_work_configuration_does_not_create_a_local_obligation() {
    let f = setup_unmapped_simulated_member_integration().await;
    register(&f, "c", "other-work").await;
    let result = complete(&f).await.unwrap();
    assert_eq!(result["receipt"]["data"]["task_complete"], true);
    assert_eq!(footprint(&f).await["completed"], 1);
}

#[tokio::test]
async fn replayed_observation_matches_its_notification_work() {
    let f = setup_simulated_member_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let (req, r) = batch(&f, "work-match", vec![f.observation(&id, Applied)]).await;
    update(
        &f,
        "UPDATE awr_team.delivery_notifications SET work_id='c' WHERE id=$1 AND work_id='a'",
        &[&s(&r["notification_id"])],
    )
    .await;
    let replay = ingest(&f, &req).await;
    let decision = confirm(&f, &id, &s(&r["fact_ids"][0])).await;
    let read = look(&f, &id).await;
    let done = complete(&f).await;
    eprintln!(
        "observation work=a notification work=c event={} confirm={} inspect={} finalize={} completions={}",
        label(&replay),
        label(&decision),
        label(&read),
        label(&done),
        footprint(&f).await["completed"]
    );
    assert!(replay.is_err() && decision.is_err() && done.is_err());
}
#[tokio::test]
async fn valid_event_retry_after_a_later_generation_uses_the_first_recording_time() {
    let f = setup_content_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let (retry, original) = batch(&f, "first-generation", f.rewritten_records(&id)).await;
    let (_, newer) = batch(&f, "second-generation", f.rewritten_records(&id)).await;
    assert_ne!(original["generation"], newer["generation"]);
    assert_ne!(
        original["recorded_at_unix_ms"],
        newer["recorded_at_unix_ms"]
    );
    let before = footprint(&f).await;
    let stored = ingest(&f, &retry).await.unwrap();
    assert_eq!(stored["data"]["observation_receipt"], original);
    assert_eq!(stored["data"]["event_replayed"], true);
    let after = footprint(&f).await;
    for k in ["guards", "facts", "notifications", "states", "completed"] {
        assert_eq!(before[k], after[k]);
    }
    for k in ["revision", "events", "journal"] {
        assert_eq!(before[k].as_i64().unwrap() + 1, after[k].as_i64().unwrap());
    }
}

// Isolate the two kinds of observation history from registration history.
#[tokio::test]
async fn observation_head_or_notification_alone_preserves_declared_delivery() {
    for remaining in ["head", "notification"] {
        let f = setup_simulated_member_integration().await;
        move_mapping(&f).await;
        update(&f,"DELETE FROM awr_team.events WHERE event_type='delivery.connector.configure' AND work_id='a'",&[]).await;
        update(&f,"DELETE FROM awr_team.delivery_sync_requests WHERE result_json->>'op'='delivery.connector.configure' AND result_json->>'work_id'='a'",&[]).await;
        if remaining == "head" {
            update(&f,"UPDATE awr_team.delivery_notifications SET work_id='c' WHERE work_id='a' AND inbox_id IS NOT NULL",&[]).await;
        } else {
            update(
                &f,
                "UPDATE awr_team.delivery_fact_heads SET work_id='c' WHERE work_id='a'",
                &[],
            )
            .await;
        }
        blocked_finish(&f, &format!("historical {remaining} only")).await;
    }
}

#[tokio::test]
async fn same_generation_distinct_slot_conflict_is_refused() {
    let f = setup_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let facts = f
        .ingest_records(
            "same-generation",
            vec![
                at_reference(&f, &id, Applied, "alpha"),
                at_reference(&f, &id, Rejected, "beta"),
            ],
        )
        .await;
    for key in &facts {
        let before = footprint(&f).await;
        let result = confirm(&f, &id, key).await;
        eprintln!(
            "same generation opposing outcomes confirm={}",
            label(&result)
        );
        assert!(matches!(result, Err(PgError::PreconditionsChanged)));
        assert_eq!(before, footprint(&f).await);
    }
}

#[tokio::test]
async fn recovery_rejects_a_deleted_observation_notification() {
    let f = setup_simulated_member_integration().await;
    let id = start_delivery(&f).await.integration_id;
    let (req, r) = batch(&f, "detached", vec![f.observation(&id, Applied)]).await;
    confirm(&f, &id, &s(&r["fact_ids"][0])).await.unwrap();
    let original = s(&r["notification_id"]);
    let result = f
        .admin
        .execute(
            "DELETE FROM awr_team.delivery_notifications WHERE id=$1",
            &[&original],
        )
        .await;
    match result {
        Ok(1) => eprintln!("notification row removed"),
        Err(err) if err.code() == Some(&tokio_postgres::error::SqlState::FOREIGN_KEY_VIOLATION) => {
            eprintln!(
                "database retains the notification by reference, testing a detached receipt instead"
            );
            let mut copy = r.clone();
            copy["notification_id"] = json!("missing-row");
            save_receipt(&f, &r, &copy).await;
        }
        unexpected => panic!("notification fixture: {unexpected:?}"),
    }
    event_must_refuse(&f, &req, "missing notification").await;
    let inspect = look(&f, &id).await;
    let finish = complete(&f).await;
    eprintln!(
        "unresolvable notification inspect={} finalize={}",
        label(&inspect),
        label(&finish)
    );
    assert!(inspect.is_err() && finish.is_err());
    assert_eq!(footprint(&f).await["completed"], 0);
}
