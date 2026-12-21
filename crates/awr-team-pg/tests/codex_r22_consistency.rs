//! Round 22. Compare recorded decisions with the evidence that produced them.
//! Only the repository's shared PostgreSQL fixtures are imported.
#![cfg(feature = "pg-tests")]
#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance;
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
use IntegrationOutcome::{Applied, Pending, Rejected, Unknown};
use acceptance::SourceFixture;
use awr_team::delivery::{
    DELIVERY_PROTOCOL, DELIVERY_PROTOCOL_VERSION, DeliveryEnvelope, DeliveryRecord,
    IntegrationOutcome, VerificationOutcome,
};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{
    Fixture, INPUT, SUPERVISOR, WORKER, setup_content_integration, setup_integration,
};
use serde_json::{Value, json};

const MAX: i64 = 999_999_999_999_999_999;

fn string(v: &Value) -> String {
    v.as_str().expect("string coordinate").to_owned()
}
fn status<T>(r: &PgResult<T>) -> String {
    match r {
        Ok(_) => "ok".to_owned(),
        Err(e) => format!("{e:?}"),
    }
}
async fn one(f: &Fixture, sql: &str) {
    assert_eq!(
        f.admin.execute(sql, &[]).await.unwrap(),
        1,
        "expected one fixture row: {sql}"
    );
}
async fn value(f: &Fixture, sql: &str) -> Value {
    f.admin.query_one(sql, &[]).await.unwrap().get(0)
}
async fn mark(f: &Fixture) -> Value {
    value(f,"SELECT jsonb_build_object(
        'intent',(SELECT jsonb_agg(jsonb_build_array(state,lease_id,confirmation_fact_id,confirmation_current) ORDER BY id) FROM awr_team.delivery_integration_intents),
        'guards',(SELECT count(*) FROM awr_team.delivery_integration_target_guards),
        'version',(SELECT project_revision FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'),
        'writes',(SELECT count(*) FROM awr_team.delivery_sync_requests),
        'events',(SELECT count(*) FROM awr_team.events),
        'completions',(SELECT count(*) FROM awr_team.completion_receipts))").await
}
async fn fixture_package() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    x.f.check("r22-check", VerificationOutcome::Passed).await;
    x
}
async fn send(f: &Fixture) -> (String, DeliveryIntegrationPermit) {
    let id = string(&f.prepared().await["integration_id"]);
    let lease = string(&f.leased(&id).await["lease_id"]);
    let d = f.dispatched(&id, &lease).await;
    (id, d.permit.unwrap())
}
async fn inspect(f: &Fixture, id: &str) -> PgResult<Value> {
    f.store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", id)
        .await
}
async fn projection(f: &Fixture) -> Value {
    json!(
        DeliveryReleaseStore::from_config(f.config.clone())
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}
async fn commit(f: &Fixture, id: &str, fact: &str, key: &str) -> PgResult<Value> {
    f.store
        .confirm_integration(TENANT, PROJECT, WORKER, f.confirm_request(key, id, fact))
        .await
}
fn observed(
    f: &Fixture,
    id: &str,
    outcome: IntegrationOutcome,
    slot: &str,
    request: Option<&str>,
) -> DeliveryRecord {
    let DeliveryRecord::IntegrationObservation(mut x) = f.observation(id, outcome) else {
        unreachable!()
    };
    x.external_reference = format!("fixture://records/{slot}");
    x.request_id = request.map(|key| awr_team::RequestId::new(key).unwrap());
    DeliveryRecord::IntegrationObservation(x)
}
async fn expect_conflict(f: &Fixture, id: &str, fact: &str, key: &str) -> bool {
    let old = mark(f).await;
    assert_eq!(old["guards"], 1);
    let answer = commit(f, id, fact, key).await;
    let new = mark(f).await;
    eprintln!(
        "{key} confirm={} unchanged={} state={} guards={} committed={}",
        status(&answer),
        old == new,
        new["intent"][0][0],
        new["guards"],
        new["writes"].as_i64().unwrap() - old["writes"].as_i64().unwrap()
    );
    matches!(answer, Err(PgError::PreconditionsChanged)) && old == new
}

#[tokio::test]
async fn independent_slot_and_request_ordering() {
    let f = setup_integration().await;
    let (i, _) = send(&f).await;
    let rows = f
        .ingest_records(
            "same-inspection",
            vec![
                observed(&f, &i, Rejected, "left", Some(&i)),
                observed(&f, &i, Applied, "right", Some(&i)),
                observed(&f, &i, Unknown, "other", None),
            ],
        )
        .await;
    for n in [1, 0] {
        assert!(expect_conflict(&f, &i, &rows[n], &format!("peer-{n}")).await);
    }
    for (n, (who, outcome)) in [
        (None, Pending),
        (Some("secondary"), Applied),
        (None, Unknown),
    ]
    .into_iter()
    .enumerate()
    {
        let earlier = f
            .ingest_record(
                &format!("candidate-{n}"),
                observed(&f, &i, Rejected, "shared", Some(&i)),
            )
            .await;
        f.ingest_record(
            &format!("update-{n}"),
            observed(&f, &i, outcome, "shared", who),
        )
        .await;
        f.ingest_record(
            &format!("latest-{n}"),
            observed(&f, &i, Rejected, "shared", Some(&i)),
        )
        .await;
        assert!(expect_conflict(&f, &i, &earlier, &format!("shared-{n}")).await);
    }
    let final_id = f
        .ingest_record("consistent", observed(&f, &i, Applied, "end", Some(&i)))
        .await;
    f.ingest_record("unrelated", observed(&f, &i, Rejected, "unrelated", None))
        .await;
    assert_eq!(
        commit(&f, &i, &final_id, "resolved").await.unwrap()["data"]["state"],
        "confirmed"
    );
    assert_eq!(f.guards().await, 0);
}

#[tokio::test]
async fn request_only_observation_with_invalid_record_discriminator() {
    let mut failures = vec![];
    for kind in [
        "verification",
        "integration_content_proof",
        "integration_intent_reference",
    ] {
        let f = setup_integration().await;
        let (i, _) = send(&f).await;
        let first = f
            .ingest_record(
                "initial-result",
                observed(&f, &i, Rejected, "refusal", Some(&i)),
            )
            .await;
        let second = f
            .ingest_record(
                "replacement-result",
                observed(&f, &i, Applied, "application", Some(&i)),
            )
            .await;
        assert!(expect_conflict(&f, &i, &first, "before-kind-change").await);
        let row=f.admin.query_one("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,kind}',to_jsonb($2::text)) WHERE id=$1 RETURNING envelope_json",&[&second,&kind]).await.unwrap();
        let malformed = row.get::<_, Value>(0);
        assert_eq!(malformed["record"]["data"]["request_id"], i);
        assert!(serde_json::from_value::<DeliveryEnvelope>(malformed).is_err());
        if !expect_conflict(&f, &i, &first, kind).await {
            let mut next = f.request.clone();
            next.request_id = "follow-up-prepare".into();
            let again = f
                .store
                .prepare_integration(TENANT, PROJECT, SUPERVISOR, next)
                .await;
            eprintln!(
                "{kind} another preparation={} original outcome=applied newer slot differs",
                status(&again)
            );
            if let Ok(prepared) = again {
                let next_id = string(&prepared["data"]["integration_id"]);
                assert_ne!(next_id, i);
                let leased = f
                    .store
                    .lease_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.lease_request("follow-up-lease", &next_id),
                    )
                    .await
                    .unwrap();
                let sent = f
                    .store
                    .dispatch_integration(
                        TENANT,
                        PROJECT,
                        WORKER,
                        f.dispatch_request(
                            "follow-up-dispatch",
                            &next_id,
                            &string(&leased["data"]["lease_id"]),
                        ),
                    )
                    .await;
                let permitted = sent.as_ref().is_ok_and(|d| d.permit.is_some());
                let total=value(&f,"SELECT to_jsonb(count(*)) FROM awr_team.delivery_integration_intents WHERE dispatched_at IS NOT NULL").await;
                eprintln!(
                    "{kind} another dispatch={} another_permit={permitted} dispatched_intents={total}",
                    status(&sent)
                );
            }
            failures.push(kind);
        }
    }
    assert!(
        failures.is_empty(),
        "invalid records omitted by kind: {failures:?}"
    );
}

#[tokio::test]
async fn newer_connector_time_and_receipt_coordinates_are_required() {
    let f = setup_integration().await;
    let (i, _) = send(&f).await;
    let earlier = f.ingest_record("chosen", f.observation(&i, Applied)).await;
    f.ingest_record("later", observed(&f, &i, Applied, "different", Some(&i)))
        .await;
    one(&f,"INSERT INTO awr_team.delivery_connectors SELECT tenant_id,project_id,'second',scope_id,workstream_id,work_id,provider,resource,principal_actor_id,principal_client_id,fact_source,version,coordinator_epoch,enabled,inspection_generation,configured_by_actor_id FROM awr_team.delivery_connectors WHERE id='git'").await;
    for (name, table, where_sql, change, restore) in [
        (
            "inspection-connector",
            "delivery_inspections",
            "id=(SELECT inspection_id FROM awr_team.delivery_inbox WHERE event_id='later')",
            "connector_id='second'",
            "connector_id='git'",
        ),
        (
            "inbox-connector",
            "delivery_inbox",
            "event_id='later'",
            "connector_id='second'",
            "connector_id='git'",
        ),
        (
            "early-inspection",
            "delivery_inspections",
            "id=(SELECT inspection_id FROM awr_team.delivery_inbox WHERE event_id='later')",
            "created_at=now()-interval '1 day'",
            "created_at=clock_timestamp()",
        ),
        (
            "early-event",
            "delivery_inbox",
            "event_id='later'",
            "recorded_at=now()-interval '1 day'",
            "recorded_at=clock_timestamp()",
        ),
        (
            "binding",
            "delivery_facts",
            "inbox_id=(SELECT id FROM awr_team.delivery_inbox WHERE event_id='later')",
            r#"envelope_json=jsonb_set(envelope_json,'{record,data,binding,candidate_version}','"7"')"#,
            r#"envelope_json=jsonb_set(envelope_json,'{record,data,binding,candidate_version}','"1"')"#,
        ),
        (
            "receipt",
            "delivery_inbox",
            "event_id='later'",
            "receipt_json=receipt_json-'selection_version'",
            "receipt_json=receipt_json||jsonb_build_object('selection_version','1')",
        ),
    ] {
        one(
            &f,
            &format!("UPDATE awr_team.{table} SET {change} WHERE {where_sql}"),
        )
        .await;
        assert!(expect_conflict(&f, &i, &earlier, name).await);
        one(
            &f,
            &format!("UPDATE awr_team.{table} SET {restore} WHERE {where_sql}"),
        )
        .await;
    }
    assert_eq!(
        commit(&f, &i, &earlier, "restored").await.unwrap()["data"]["current"],
        true
    );
}

#[tokio::test]
async fn newer_observation_requires_complete_ingest_receipt() {
    let mut failures = vec![];
    for (name, expr) in [
        ("notification", "receipt_json-'notification_id'"),
        (
            "flag",
            "receipt_json||jsonb_build_object('acceptance_ready',true)",
        ),
        (
            "extra-id",
            "jsonb_set(receipt_json,'{fact_ids}',(receipt_json->'fact_ids')||jsonb_build_array('absent'))",
        ),
    ] {
        let f = setup_integration().await;
        let (i, _) = send(&f).await;
        let first = f
            .ingest_record("accepted", f.observation(&i, Applied))
            .await;
        let mut req = batch(&f, "newer", vec![f.observation(&i, Applied)]).await;
        ingest(&f, &req).await.unwrap();
        one(
            &f,
            &format!(
                "UPDATE awr_team.delivery_inbox SET receipt_json={expr} WHERE event_id='newer'"
            ),
        )
        .await;
        req.request_id = "reread-event".into();
        let replay = ingest(&f, &req).await;
        assert!(matches!(replay, Err(PgError::SourceDivergence)));
        eprintln!("{name} replay={}", status(&replay));
        if !expect_conflict(&f, &i, &first, name).await {
            failures.push(name);
        }
    }
    assert!(
        failures.is_empty(),
        "incomplete newer receipts accepted: {failures:?}"
    );
}

#[tokio::test]
async fn matching_rewritten_results_each_need_their_own_proof() {
    let f = setup_content_integration().await;
    let (i, _) = send(&f).await;
    let first = f
        .ingest_records("rewrite-first", f.rewritten_records(&i))
        .await;
    let second = f
        .ingest_records("rewrite-next", f.rewritten_records(&i))
        .await;
    let original: Value = f
        .admin
        .query_one(
            "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
            &[&second[1]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(f.admin.execute("UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,observation_reference}',to_jsonb('fixture://other'::text)) WHERE id=$1",&[&second[1]]).await.unwrap(),1);
    assert!(expect_conflict(&f, &i, &first[0], "wrong-proof-reference").await);
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET envelope_json=$2 WHERE id=$1",
                &[&second[1], &original]
            )
            .await
            .unwrap(),
        1
    );
    let answer = commit(&f, &i, &first[0], "matched-proof").await.unwrap();
    assert_eq!(answer["data"]["content_proof"]["fact_id"], first[1]);
    assert_eq!(f.guards().await, 0);
}

async fn shift_guard(f: &Fixture, column: &str, restore: bool) {
    let v = if restore {
        match column {
            "resource" => integration_fixture::RESOURCE,
            _ => "main",
        }
    } else {
        "another-target"
    };
    assert_eq!(
        f.admin
            .execute(
                &format!("UPDATE awr_team.delivery_integration_target_guards SET {column}=$1"),
                &[&v]
            )
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn target_coordinates_survive_each_refusal() {
    let f = setup_integration().await;
    let i = string(&f.prepared().await["integration_id"]);
    for col in ["reference", "resource"] {
        shift_guard(&f, col, false).await;
        let old = mark(&f).await;
        let refuse = RejectPreparedDeliveryIntegration {
            read_set: f.set.clone(),
            request_id: format!("stop-{col}"),
            integration_id: i.clone(),
            reason: "A revised destination needs approval.".into(),
        };
        let a = f
            .store
            .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, refuse)
            .await;
        let b = f
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request(&format!("lease-{col}"), &i),
            )
            .await;
        eprintln!("{col} withdrawal={} lease={}", status(&a), status(&b));
        assert!(
            matches!(a, Err(PgError::SourceDivergence))
                && matches!(b, Err(PgError::SourceDivergence))
        );
        assert_eq!(mark(&f).await, old);
        shift_guard(&f, col, true).await;
    }
    let lease = string(&f.leased(&i).await["lease_id"]);
    for col in ["reference", "resource"] {
        shift_guard(&f, col, false).await;
        let old = mark(&f).await;
        let d = f
            .store
            .dispatch_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.dispatch_request(&format!("send-{col}"), &i, &lease),
            )
            .await;
        eprintln!("{col} dispatch={}", status(&d));
        assert!(matches!(d, Err(PgError::SourceDivergence)));
        assert_eq!(mark(&f).await, old);
        shift_guard(&f, col, true).await;
    }
    let permit = f.dispatched(&i, &lease).await.permit.unwrap();
    let fact = f
        .ingest_record("reported", f.observation(&i, Rejected))
        .await;
    for col in ["reference", "resource"] {
        shift_guard(&f, col, false).await;
        let old = mark(&f).await;
        let checked = f
            .store
            .recheck_integration(TENANT, PROJECT, WORKER, &permit)
            .await;
        let reply = commit(&f, &i, &fact, &format!("close-{col}")).await;
        eprintln!(
            "{col} recheck={} confirm={}",
            status(&checked),
            status(&reply)
        );
        assert!(
            matches!(checked, Err(PgError::SourceDivergence))
                && matches!(reply, Err(PgError::SourceDivergence))
        );
        assert_eq!(old, mark(&f).await);
        shift_guard(&f, col, true).await;
    }
    assert!(
        f.store
            .recheck_integration(TENANT, PROJECT, WORKER, &permit)
            .await
            .is_ok()
    );
    assert_eq!(
        commit(&f, &i, &fact, "close").await.unwrap()["data"]["guard_released"],
        true
    );
}

#[tokio::test]
async fn preparation_is_atomic_for_each_future_clock_and_pinned_check() {
    let f = setup_integration().await;
    for (t, c) in [
        ("delivery_inbox", "recorded_at"),
        ("delivery_inspections", "created_at"),
    ] {
        let statement = format!("UPDATE awr_team.{t} SET {c}=");
        one(
            &f,
            &format!("{statement}clock_timestamp()+interval '4 hours'"),
        )
        .await;
        let before = mark(&f).await;
        let result = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await;
        eprintln!("{t}.{c} prepare={}", status(&result));
        assert!(matches!(result, Err(PgError::EvidenceInvalid)));
        assert_eq!(before, mark(&f).await);
        one(
            &f,
            &format!("{statement}clock_timestamp()-interval '1 second'"),
        )
        .await;
    }
    let i = string(&f.prepared().await["integration_id"]);
    inspect(&f, &i).await.unwrap();
    one(&f,"UPDATE awr_team.delivery_inbox SET recorded_at=(SELECT created_at + interval '1 microsecond' FROM awr_team.delivery_integration_intents)").await;
    assert!(matches!(
        inspect(&f, &i).await,
        Err(PgError::SourceDivergence)
    ));
    one(&f,"UPDATE awr_team.delivery_inbox SET recorded_at=(SELECT created_at FROM awr_team.delivery_integration_intents)").await;
    inspect(&f, &i).await.unwrap();
    one(&f, "UPDATE awr_team.delivery_candidates SET work_id='c'").await;
    let missing = inspect(&f, &i).await;
    eprintln!("absent work-specific candidate={}", status(&missing));
    assert!(matches!(missing, Err(PgError::SourceDivergence)));
}

#[tokio::test]
async fn retained_identity_is_found_through_either_representation() {
    let x = fixture_package().await;
    let f = &x.f;
    let mut newer = f.selection.clone();
    newer.request_id = "advance-selection".into();
    newer.expected_selected_digest = Some(f.request.candidate_digest.clone());
    newer.candidate.binding.candidate_version = "9".into();
    let current = f
        .store
        .select_candidate(TENANT, PROJECT, A, newer)
        .await
        .unwrap();
    let mut copy = f.selection.clone();
    copy.expected_selected_digest = Some(string(&current["data"]["candidate_digest"]));
    copy.candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap()
        .value = "d".repeat(64);
    let original = value(
        f,
        "SELECT body_json FROM awr_team.delivery_candidates WHERE candidate_version='1'",
    )
    .await;
    for (tag, expr) in [
        (
            "columns",
            "work_id='c',candidate_id='moved',candidate_version='22'",
        ),
        (
            "body",
            r#"body_json=jsonb_set(body_json,'{binding,work_id}','"c"')"#,
        ),
        ("identifier", "candidate_id='another-name'"),
        ("version", "candidate_version='12'"),
    ] {
        let stmt =
            format!("UPDATE awr_team.delivery_candidates SET {expr} WHERE candidate_version='1'");
        one(f, &stmt).await;
        copy.request_id = format!("reuse-{tag}");
        let old = mark(f).await;
        let r = f
            .store
            .select_candidate(TENANT, PROJECT, A, copy.clone())
            .await;
        eprintln!("retained {tag} selection={}", status(&r));
        assert!(matches!(r, Err(PgError::SourceDivergence)));
        assert_eq!(old, mark(f).await);
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_candidates SET work_id='a',candidate_id='candidate-a',candidate_version='1',body_json=$1 WHERE binding_digest=$2",&[&original,&f.request.candidate_digest]).await.unwrap(),1);
    }
    assert!(matches!(
        f.store.select_candidate(TENANT, PROJECT, A, copy).await,
        Err(PgError::IdempotencyConflict)
    ));
    assert_eq!(
        value(
            f,
            "SELECT to_jsonb(count(*)) FROM awr_team.delivery_candidates"
        )
        .await,
        2
    );
}

async fn batch(f: &Fixture, event: &str, records: Vec<DeliveryRecord>) -> IngestDeliveryFacts {
    let reserve = ReserveDeliveryInspection {
        request_id: format!("reserve-r22-{event}"),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: f.request.connector_version.clone(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 120,
    };
    let r = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, reserve)
        .await
        .unwrap();
    IngestDeliveryFacts {
        request_id: format!("original-{event}"),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        inspection_id: string(&r["data"]["inspection_id"]),
        event_id: event.into(),
        records: records
            .into_iter()
            .map(|record| DeliveryEnvelope {
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                record,
            })
            .collect(),
    }
}
async fn ingest(f: &Fixture, request: &IngestDeliveryFacts) -> PgResult<Value> {
    f.store
        .ingest_facts(TENANT, PROJECT, WORKER, request.clone())
        .await
}
async fn pair(f: &Fixture) -> (IngestDeliveryFacts, Value) {
    let req = batch(
        f,
        "paired",
        vec![
            observed(f, "example", Pending, "primary", None),
            observed(f, "example", Rejected, "other", None),
        ],
    )
    .await;
    let saved = ingest(f, &req).await.unwrap();
    let receipt = saved["data"]["observation_receipt"].clone();
    assert_eq!(receipt["fact_ids"].as_array().unwrap().len(), 2);
    (req, receipt)
}
async fn put_receipt(f: &Fixture, v: &Value) {
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_inbox SET receipt_json=$1 WHERE event_id='paired'",
                &[v]
            )
            .await
            .unwrap(),
        1
    );
}
#[tokio::test]
async fn event_replay_checks_batch_and_notification_before_writing() {
    let f = setup_integration().await;
    let (mut req, receipt) = pair(&f).await;
    for (key, bad) in [
        ("state", json!("superseded")),
        ("source_synchronized", json!(true)),
        ("notification_id", json!("unrelated")),
        ("acceptance_ready", json!(null)),
        (
            "fact_ids",
            json!([receipt["fact_ids"][1], receipt["fact_ids"][1]]),
        ),
        ("fact_ids", json!([receipt["fact_ids"][0]])),
    ] {
        let mut modified = receipt.clone();
        modified[key] = bad;
        put_receipt(&f, &modified).await;
        req.request_id = format!("replay-{key}");
        let before = mark(&f).await;
        let result = ingest(&f, &req).await;
        eprintln!("replay {key}={}", status(&result));
        assert!(matches!(result, Err(PgError::SourceDivergence)));
        assert_eq!(before, mark(&f).await);
    }
    put_receipt(&f, &receipt).await;
    let id = string(&receipt["fact_ids"][1]);
    let saved: String = f
        .admin
        .query_one(
            "SELECT slot FROM awr_team.delivery_facts WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET slot='changed' WHERE id=$1",
                &[&id]
            )
            .await
            .unwrap(),
        1
    );
    let before = mark(&f).await;
    assert!(matches!(
        ingest(&f, &req).await,
        Err(PgError::SourceDivergence)
    ));
    assert_eq!(before, mark(&f).await);
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET slot=$2 WHERE id=$1",
                &[&id, &saved]
            )
            .await
            .unwrap(),
        1
    );
    let restored = ingest(&f, &req).await.unwrap();
    assert_eq!(restored["data"]["event_replayed"], true);
    assert_eq!(restored["data"]["observation_receipt"], receipt);
}

#[tokio::test]
async fn replay_preserves_saved_input_to_fact_correspondence() {
    let f = setup_integration().await;
    let (mut req, original) = pair(&f).await;
    let second = string(&original["fact_ids"][1]);
    let row = f
        .admin
        .query_one(
            "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
            &[&second],
        )
        .await
        .unwrap();
    let stored: Value = row.get(0);
    assert_eq!(stored["record"]["data"]["outcome"], "rejected");
    let mut failures = vec![];
    for test in ["different-outcome", "different-candidate", "reordered-ids"] {
        let mut record = stored.clone();
        let mut receipt = original.clone();
        match test {
            "different-outcome" => record["record"]["data"]["outcome"] = json!("pending"),
            "different-candidate" => {
                record["record"]["data"]["binding"]["candidate_version"] = json!("11")
            }
            _ => receipt["fact_ids"].as_array_mut().unwrap().swap(0, 1),
        }
        let envelope: DeliveryEnvelope = serde_json::from_value(record.clone()).unwrap();
        envelope.validate().unwrap();
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.delivery_facts SET envelope_json=$2 WHERE id=$1",
                    &[&second, &record]
                )
                .await
                .unwrap(),
            1
        );
        put_receipt(&f, &receipt).await;
        req.request_id = format!("new-key-{test}");
        let before = mark(&f).await;
        let result = ingest(&f, &req).await;
        let after = mark(&f).await;
        eprintln!(
            "{test} event_replayed={} journal_delta={} original_outcome=rejected stored_outcome={} original_version=1 stored_version={} same_id_order={}",
            result
                .as_ref()
                .map(|v| v["data"]["event_replayed"].clone())
                .unwrap_or(Value::Null),
            after["writes"].as_i64().unwrap() - before["writes"].as_i64().unwrap(),
            record["record"]["data"]["outcome"],
            record["record"]["data"]["binding"]["candidate_version"],
            receipt["fact_ids"] == original["fact_ids"]
        );
        if !matches!(result, Err(PgError::SourceDivergence)) || before != after {
            failures.push(test);
        }
    }
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET envelope_json=$2 WHERE id=$1",
                &[&second, &stored]
            )
            .await
            .unwrap(),
        1
    );
    put_receipt(&f, &original).await;
    req.request_id = "replay-control".into();
    assert_eq!(
        ingest(&f, &req).await.unwrap()["data"]["observation_receipt"],
        original
    );
    assert!(
        failures.is_empty(),
        "success recorded for inconsistent event: {failures:?}"
    );
}

async fn write_dispatch(f: &Fixture, receipt: &Value) {
    for sql in [
        "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=$1",
        "UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE request_id='dispatch'",
    ] {
        assert_eq!(f.admin.execute(sql, &[receipt]).await.unwrap(), 1);
    }
}
#[tokio::test]
async fn dispatch_requires_both_complete_copies_and_original_principal() {
    let f = setup_integration().await;
    let (id, permit) = send(&f).await;
    let receipt = value(
        &f,
        "SELECT dispatch_receipt_json FROM awr_team.delivery_integration_intents",
    )
    .await;
    let keys = [
        "protocol",
        "op",
        "request_id",
        "committed_project_revision",
        "state_basis",
        "data",
        "acceptance_ready",
        "execution_authorized",
        "source_synchronized",
        "work_id",
        "workstream_id",
        "source_snapshot_id",
        "replayed",
    ];
    for key in keys {
        for null_value in [false, true] {
            let mut edited = receipt.clone();
            assert!(edited.as_object_mut().unwrap().remove(key).is_some());
            if null_value {
                edited[key] = Value::Null;
            }
            write_dispatch(&f, &edited).await;
            let r = inspect(&f, &id).await;
            assert!(
                matches!(r, Err(PgError::SourceDivergence)),
                "{key} null={null_value} {}",
                status(&r)
            );
        }
    }
    write_dispatch(&f, &receipt).await;
    for (field, original) in [
        ("actor_id", "integrator"),
        ("client_id", "cli-worker"),
        ("request_id", "dispatch"),
    ] {
        one(&f,&format!("UPDATE awr_team.delivery_sync_requests SET {field}='different' WHERE request_id='dispatch'")).await;
        let r = inspect(&f, &id).await;
        let p = f
            .store
            .recheck_integration(TENANT, PROJECT, WORKER, &permit)
            .await;
        eprintln!(
            "journal {field} inspect={} recheck={}",
            status(&r),
            status(&p)
        );
        assert!(matches!(r, Err(PgError::SourceDivergence)) && p.is_err());
        one(&f,&format!("UPDATE awr_team.delivery_sync_requests SET {field}='{original}' WHERE {field}='different'")).await;
    }
    inspect(&f, &id).await.unwrap();
    f.store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await
        .unwrap();
    assert_eq!(f.guards().await, 1);
    eprintln!("26 paired omissions or null values refused, original restored");
}

#[tokio::test]
async fn dispatch_digest_must_agree_with_the_original_retry() {
    let x = fixture_package().await;
    let f = &x.f;
    let (id, permit) = send(f).await;
    let lease = string(
        &value(
            f,
            "SELECT to_jsonb(lease_id) FROM awr_team.delivery_integration_intents",
        )
        .await,
    );
    let req = f.dispatch_request("dispatch", &id, &lease);
    let replay = f
        .store
        .dispatch_integration(TENANT, PROJECT, WORKER, req.clone())
        .await
        .unwrap();
    assert!(replay.permit.is_none() && replay.receipt["replayed"] == true);
    let fact = f
        .ingest_record("after-dispatch", f.observation(&id, Applied))
        .await;
    one(f,"UPDATE awr_team.delivery_sync_requests SET request_hash=(SELECT request_hash FROM awr_team.delivery_sync_requests WHERE request_id='lease') WHERE request_id='dispatch' AND request_hash<>(SELECT request_hash FROM awr_team.delivery_sync_requests WHERE request_id='lease')").await;
    let retry = f
        .store
        .dispatch_integration(TENANT, PROJECT, WORKER, req)
        .await;
    let detail = inspect(f, &id).await;
    let check = f
        .store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await;
    let confirm = commit(f, &id, &fact, "digest-confirm").await;
    let merged = projection(f).await["merged"]["status"].clone();
    let finish = x.try_finalize("digest-finish").await;
    let saved = mark(f).await;
    eprintln!(
        "dispatch hash replaced by lease hash: retry={} inspect={} recheck={} confirm={} merged={} finalize={} completions={} guards={}",
        status(&retry),
        status(&detail),
        status(&check),
        status(&confirm),
        merged,
        status(&finish),
        saved["completions"],
        saved["guards"]
    );
    assert!(matches!(retry, Err(PgError::IdempotencyConflict)));
    assert!(
        detail.is_err()
            && check.is_err()
            && confirm.is_err()
            && merged != "satisfied"
            && finish.is_err()
            && saved["completions"] == 0
            && saved["guards"] == 1
    );
}

#[tokio::test]
async fn identical_dispatch_retry_cannot_return_incomplete_metadata() {
    let f = setup_integration().await;
    let (id, _) = send(&f).await;
    let lease = string(
        &value(
            &f,
            "SELECT to_jsonb(lease_id) FROM awr_team.delivery_integration_intents",
        )
        .await,
    );
    let request = f.dispatch_request("dispatch", &id, &lease);
    one(&f,"UPDATE awr_team.delivery_sync_requests SET result_json=result_json-'committed_project_revision'-'execution_authorized' WHERE request_id='dispatch'").await;
    let detail = inspect(&f, &id).await;
    let retry = f
        .store
        .dispatch_integration(TENANT, PROJECT, WORKER, request)
        .await;
    eprintln!(
        "incomplete dispatch journal inspect={} retry={} replayed={} revision_present={} new_permit={}",
        status(&detail),
        status(&retry),
        retry.as_ref().is_ok_and(|d| d.receipt["replayed"] == true),
        retry
            .as_ref()
            .is_ok_and(|d| d.receipt.get("committed_project_revision").is_some()),
        retry.as_ref().is_ok_and(|d| d.permit.is_some())
    );
    assert!(detail.is_err() && retry.is_err());
}

async fn schedule(f: &Fixture) -> PgResult<Value> {
    f.store
        .schedule(
            TENANT,
            PROJECT,
            WORKER,
            DeliveryScheduleQuery {
                work_id: "a".into(),
                connector_id: "git".into(),
                cursor: None,
                limit: 10,
            },
        )
        .await
}
fn has_current(v: &Value) -> bool {
    match v {
        Value::Object(m) => {
            m.get("current_binding") == Some(&Value::Bool(true)) || m.values().any(has_current)
        }
        Value::Array(items) => items.iter().any(has_current),
        _ => false,
    }
}
async fn current(f: &Fixture) -> bool {
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    f.reads
        .query(TENANT, PROJECT, SUPERVISOR, q)
        .await
        .is_ok_and(|v| has_current(&v["data"]))
}

#[tokio::test]
async fn confirmed_and_external_projection_follow_current_coordinates() {
    let x = fixture_package().await;
    let f = &x.f;
    let i = f.integrate().await;
    let header = prepare(&f.reads, SUPERVISOR, "a").await;
    assert!(current(f).await);
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    let fact = "UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,binding,target,reference}',to_jsonb('archive'::text)) WHERE id=(SELECT confirmation_fact_id FROM awr_team.delivery_integration_intents)";
    let changes = [
        ("target", fact, fact.replace("'archive'", "'main'")),
        (
            "source",
            "UPDATE awr_team.delivery_connectors SET fact_source='operator_recorded'",
            "UPDATE awr_team.delivery_connectors SET fact_source='adapter_observation'".into(),
        ),
        (
            "stream",
            "UPDATE awr_team.delivery_connectors SET workstream_id='00000000000000000000000002'",
            "UPDATE awr_team.delivery_connectors SET workstream_id='00000000000000000000000001'"
                .into(),
        ),
        (
            "work",
            "UPDATE awr_team.delivery_connectors SET work_id='c'",
            "UPDATE awr_team.delivery_connectors SET work_id='a'".into(),
        ),
    ];
    for (name, modify, restore) in &changes {
        one(f, modify).await;
        let before = mark(f).await;
        let read = inspect(f, &i).await;
        let jobs = schedule(f).await;
        let summary = current(f).await;
        let p = projection(f).await["merged"]["status"].clone();
        let args = json!({"session_id":"session-supervisor","expected_session_version":"1","context_complete":true,"evidence_id":f.evidence["evidence_id"]});
        let finish = f
            .reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                SUPERVISOR,
                command(
                    &header,
                    &format!("finish-{name}"),
                    "delivery.finalize",
                    args,
                ),
            )
            .await;
        eprintln!(
            "confirmed {name} inspect={} schedule={} summary_current={summary} merged={p} finalize={}",
            status(&read),
            status(&jobs),
            status(&finish)
        );
        assert!(read.is_err() && jobs.is_err() && !summary && p != "satisfied" && finish.is_err());
        assert_eq!(mark(f).await, before);
        one(f, restore).await;
        assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    }
    x.try_finalize("finish-restored").await.unwrap();
    drop(x);
    let x = fixture_package().await;
    let f = &x.f;
    f.ingest_record(
        "external",
        observed(f, "unassigned", Applied, "independent", None),
    )
    .await;
    assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    for (name, modify, restore) in &changes[1..] {
        one(f, modify).await;
        let p = projection(f).await["merged"]["status"].clone();
        eprintln!("external {name} merged={p}");
        assert_ne!(p, "satisfied");
        one(f, restore).await;
        assert_eq!(projection(f).await["merged"]["status"], "satisfied");
    }
}

#[tokio::test]
async fn only_connector_reassignment_keeps_prepared_and_unknown_obligations() {
    for stage in ["prepared", "leased", "unknown"] {
        let x = fixture_package().await;
        let f = &x.f;
        let i = string(&f.prepared().await["integration_id"]);
        if stage != "prepared" {
            let l = string(&f.leased(&i).await["lease_id"]);
            if stage == "unknown" {
                f.dispatched(&i, &l).await;
                let fid = f
                    .ingest_record("uncertain", f.observation(&i, Unknown))
                    .await;
                assert_eq!(
                    commit(f, &i, &fid, "report-unknown").await.unwrap()["data"]["state"],
                    "unknown"
                );
            }
        }
        let before = mark(f).await;
        one(
            f,
            "UPDATE awr_team.delivery_connectors SET work_id='c' WHERE id='git'",
        )
        .await;
        let result = x.try_finalize(&format!("finish-{stage}")).await;
        eprintln!(
            "{stage} with no remaining connector finalize={} completions={}",
            status(&result),
            mark(f).await["completions"]
        );
        assert!(result.is_err());
        assert_eq!(mark(f).await, before);
        assert_eq!(f.guards().await, 1);
    }
}

// Execution helpers use the current work header for each independent command.
fn coordinates(f: &Fixture) -> Value {
    json!({"claim_id":f.selection.claim_id,"expected_fence":f.selection.fence,"expected_lease_version":f.selection.lease_version})
}
async fn execute(f: &Fixture, key: &str, op: &str, mut args: Value) -> PgResult<Value> {
    let operator = op == "execution.reconcile";
    let (who, session) = if operator {
        (SUPERVISOR, "session-supervisor")
    } else {
        (A, "session-a")
    };
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    let p = f.reads.query(TENANT, PROJECT, who, q).await?;
    args["session_id"] = json!(session);
    if args.get("expected_session_version").is_none() {
        args["expected_session_version"] = json!("1");
    }
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "execution.reconcile" | "claim.acquire"
    ) {
        args["expected_work_version"] = p["data"]["runtime"]["work_version"].clone();
    }
    let r = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, who, command(&p, key, op, args))
        .await?;
    Ok(r["receipt"]["data"].clone())
}
fn planning(c: &Value) -> Value {
    let mut a = c.clone();
    a["input_digest"] = json!(INPUT);
    a["declared_scope"] = json!(["src/api"]);
    a
}
fn admission(c: &Value, p: &Value) -> Value {
    let mut a = c.clone();
    a["execution_id"] = p["execution_id"].clone();
    a["expected_execution_version"] = p["execution_version"].clone();
    a["execution_mode"] = json!("caller_managed");
    a
}
async fn begin_run(f: &Fixture) -> Value {
    let c = coordinates(f);
    let p = execute(f, "prepare-another", "execution.prepare", planning(&c))
        .await
        .unwrap();
    let a = execute(f, "start-another", "execution.start", admission(&c, &p))
        .await
        .unwrap();
    assert_eq!(a["state"], "running");
    a
}
fn report_args(f: &Fixture, started: &Value, c: &Value) -> Value {
    json!({"execution_id":started["execution_id"],"expected_execution_version":started["execution_version"],"outcome":"succeeded",
        "observed_paths":["src/api/result.json"],"output_digest":f.evidence["artifact_digest"],"note":"Checked the reviewed artifact.",
        "workspace_settlement":{"workspace_id":"synthetic-workspace-a","input_digest":INPUT,"environment_digest":"c".repeat(64),
        "claim_id":c["claim_id"],"expected_fence":c["expected_fence"],"expected_lease_version":c["expected_lease_version"],
        "executor_stopped":true,"no_external_effects":true}})
}
async fn enable_review(f: &Fixture) {
    one(f,"UPDATE awr_team.project_memberships SET business_roles=NULL, role='admin' WHERE actor_id='supervisor'").await;
    one(
        f,
        "UPDATE awr_team.actors SET kind='human' WHERE id='supervisor'",
    )
    .await;
    one(f,"UPDATE awr_team.workstream_grants SET can_reconcile_execution=true,can_manage=true WHERE actor_id='supervisor'").await;
}
async fn resolve_run(f: &Fixture, run: &str, key: &str, settled: bool) -> PgResult<Value> {
    let row=f.admin.query_one("SELECT execution_version::text,(SELECT id FROM awr_team.execution_receipts WHERE execution_id=e.id ORDER BY (payload_json->>'execution_version')::bigint DESC LIMIT 1) FROM awr_team.executions e WHERE id=$1",&[&run]).await.unwrap();
    let reviewed: Option<String> = row.get(1);
    let request = json!({"execution_id":run,"expected_execution_version":row.get::<_,String>(0),
        "reviewed_receipt_id":reviewed,"clear_recovery_block":settled,"facts":{
        "outcome":"succeeded","environment_digest":"c".repeat(64),"output_digest":f.evidence["artifact_digest"],"input_digest":INPUT,
        "observed_paths":["src/api/result.json"],"executor_stopped":settled,"note":"Reviewed output and recorded the current stop status."}});
    execute(f, key, "execution.reconcile", request).await
}
async fn reviewed(f: &Fixture, run: &str, steps: usize) {
    enable_review(f).await;
    for k in 0..steps {
        let r = resolve_run(f, run, &format!("intermediate-{k}"), false)
            .await
            .unwrap();
        assert_eq!(r["state"], "unknown");
    }
    let terminal = resolve_run(f, run, "final-review", true).await.unwrap();
    assert_eq!(terminal["state"], "succeeded");
}
struct Proposal(SourceStore, String, awr_team::SourceActivationPlan);
async fn successor(x: &SourceFixture) -> Proposal {
    let f = &x.f;
    execute(f, "release-for-change", "claim.release", coordinates(f))
        .await
        .unwrap();
    let ledger = x.root.0.join("ledger.yaml");
    let content = std::fs::read_to_string(&ledger).unwrap();
    let updated = content.replace("paths: [src/api]", "paths: [src/api, src/extra]");
    assert_ne!(content, updated);
    std::fs::write(&ledger, updated).unwrap();
    let material = awr_source::prepare_publish_from_server_directory(
        &x.root.0,
        "ledger.yaml",
        PROJECT,
        &Default::default(),
    )
    .unwrap();
    let store = SourceStore::from_config(f.config.clone());
    let files = material
        .files
        .into_iter()
        .map(|item| SourceFile {
            path: item.path,
            bytes: item.bytes,
        })
        .collect();
    let proposal = store
        .ingest_publish_candidate(IngestRequest {
            tenant_id: TENANT.to_string(),
            project_id: PROJECT.to_string(),
            actor_id: "supervisor".to_owned(),
            parser_version: material.parser_version,
            files,
        })
        .await
        .unwrap()
        .0;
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
        parser_version: proposal.parser_version,
        candidate_digest: proposal.manifest_digest.clone(),
        approved_candidate_digest: proposal.manifest_digest,
    };
    Proposal(store, proposal.proposal_id, plan)
}
impl Proposal {
    async fn changed(&self, f: &Fixture, case: &str) -> bool {
        let read = "SELECT to_jsonb(active_snapshot_id) FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'";
        let was = value(f, read).await;
        let decision = self
            .0
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.1, &self.2)
            .await;
        let moved = was != value(f, read).await;
        eprintln!(
            "{case} activation={} active_snapshot_changed={moved}",
            status(&decision)
        );
        assert!(matches!(decision, Ok(_) | Err(PgError::RecoveryBlocked)));
        assert_eq!(moved, decision.is_ok());
        moved
    }
}
async fn caller(f: &Fixture) -> (String, Value) {
    let r=f.admin.query_one("SELECT execution_id,payload_json FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'",&[]).await.unwrap();
    (r.get(0), r.get(1))
}
async fn set_original(f: &Fixture, run: &str, body: &Value) {
    let checksum = awr_team::request_hash(body).unwrap();
    assert_eq!(f.admin.execute("UPDATE awr_team.execution_receipts SET payload_json=$2,digest=$3 WHERE execution_id=$1 AND receipt_kind='caller_asserted'",&[&run,body,&checksum]).await.unwrap(),1);
}

#[tokio::test]
async fn activation_rechecks_caller_and_contract_through_three_open_reviews() {
    for depth in [0, 3] {
        let x = fixture_package().await;
        let f = &x.f;
        let (run, root) = caller(f).await;
        reviewed(f, &run, depth).await;
        let candidate = successor(&x).await;
        assert_eq!(projection(f).await["approved"]["status"], "satisfied");
        one(f,"UPDATE awr_team.execution_receipts SET reporter_actor_id='reviewer' WHERE receipt_kind='caller_asserted'").await;
        assert!(
            !candidate
                .changed(f, &format!("depth-{depth}-reporter"))
                .await
        );
        one(f,"UPDATE awr_team.execution_receipts SET reporter_actor_id='agent',digest=repeat('1',64) WHERE receipt_kind='caller_asserted'").await;
        assert!(!candidate.changed(f, &format!("depth-{depth}-digest")).await);
        for field in ["settlement_policy", "workspace_settlement"] {
            let mut different = root.clone();
            different[field]["workspace_id"] = json!("alternative");
            set_original(f, &run, &different).await;
            assert!(
                !candidate
                    .changed(f, &format!("depth-{depth}-{field}"))
                    .await
            );
        }
        let mut missing = root.clone();
        missing
            .as_object_mut()
            .unwrap()
            .remove("settlement_policy")
            .unwrap();
        set_original(f, &run, &missing).await;
        assert!(
            !candidate
                .changed(f, &format!("depth-{depth}-missing-policy"))
                .await
        );
        set_original(f, &run, &root).await;
        if depth == 0 {
            let db_result = f
                .admin
                .execute(
                    "UPDATE awr_team.executions SET settlement_policy_json=NULL WHERE work_id='a'",
                    &[],
                )
                .await
                .unwrap_err();
            assert_eq!(
                db_result.code(),
                Some(&tokio_postgres::error::SqlState::CHECK_VIOLATION)
            );
            eprintln!("depth-0-cleared-policy refused by workspace settlement check");
        } else {
            one(
                f,
                "UPDATE awr_team.executions SET settlement_policy_json=NULL WHERE work_id='a'",
            )
            .await;
            assert!(
                !candidate
                    .changed(f, &format!("depth-{depth}-cleared-policy"))
                    .await
            );
            assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'",
                    &[&root["settlement_policy"]]
                )
                .await
                .unwrap(),
            1
        );
        }
        assert!(
            candidate
                .changed(f, &format!("depth-{depth}-control"))
                .await
        );
    }
}

#[tokio::test]
async fn activation_requires_the_original_workspace_on_settled_receipts() {
    let mut accepted = vec![];
    for depth in [0, 2] {
        let x = fixture_package().await;
        let f = &x.f;
        let (run, mut root) = caller(f).await;
        reviewed(f, &run, depth).await;
        let proposal = successor(&x).await;
        assert_eq!(root["effects_settled"], true);
        assert!(
            root.as_object_mut()
                .unwrap()
                .remove("workspace_settlement")
                .is_some()
        );
        set_original(f, &run, &root).await;
        let approved = projection(f).await["approved"]["status"].clone();
        eprintln!(
            "original declaration absent depth={depth} approved={approved} effects_settled=true"
        );
        assert_ne!(approved, "satisfied");
        if proposal.changed(f, "missing-settled-declaration").await {
            accepted.push(depth);
        }
    }
    assert!(
        accepted.is_empty(),
        "missing workspace declaration accepted at depths {accepted:?}"
    );
}

#[tokio::test]
async fn activation_checks_the_receipt_referenced_by_reconciliation() {
    let mut accepted = vec![];
    for change in ["missing-original", "missing-middle", "unreadable-middle"] {
        let x = fixture_package().await;
        let f = &x.f;
        let (run, _) = caller(f).await;
        reviewed(f, &run, 2).await;
        let proposal = successor(&x).await;
        assert_eq!(projection(f).await["approved"]["status"], "satisfied");
        let intermediate = "(SELECT id FROM awr_team.execution_receipts WHERE receipt_kind='reconcile' ORDER BY (payload_json->>'execution_version')::bigint LIMIT 1)";
        match change {
            "missing-original"=>one(f,"DELETE FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'").await,
            "missing-middle"=>one(f,&format!("DELETE FROM awr_team.execution_receipts WHERE id={intermediate}")).await,
            _=>one(f,&format!("UPDATE awr_team.execution_receipts SET digest=repeat('2',64) WHERE id={intermediate}")).await,
        }
        let approved = projection(f).await["approved"]["status"].clone();
        eprintln!("{change} approved={approved}");
        assert_ne!(approved, "satisfied");
        if proposal.changed(f, change).await {
            accepted.push(change);
        }
    }
    assert!(
        accepted.is_empty(),
        "incomplete reviewed chain accepted: {accepted:?}"
    );
}

#[tokio::test]
async fn unresolved_caller_and_reconciliation_can_activate_after_settlement() {
    let mut blocked = vec![];
    for mode in [
        "explicit-false",
        "unknown-with-declaration",
        "unknown-without-declaration",
    ] {
        let x = fixture_package().await;
        let f = &x.f;
        let started = begin_run(f).await;
        let id = string(&started["execution_id"]);
        let mut args = report_args(f, &started, &coordinates(f));
        args["workspace_settlement"]["executor_stopped"] = json!(false);
        if mode != "explicit-false" {
            args["outcome"] = json!("unknown");
        }
        if mode == "unknown-without-declaration" {
            args.as_object_mut().unwrap().remove("workspace_settlement");
        }
        let reported = execute(f, "report-open", "execution.report", args)
            .await
            .unwrap();
        assert_eq!(reported["state"], "unknown");
        reviewed(f, &id, 1).await;
        let row=value(f,"SELECT jsonb_build_array(w.recovery_blocked,(SELECT count(*) FROM awr_team.resource_reservations WHERE state IN ('reserved','unknown')),(SELECT count(*) FROM awr_team.executions WHERE state='succeeded')) FROM awr_team.work_runtime w WHERE w.work_id='a'").await;
        assert_eq!(row, json!([false, 0, 2]));
        eprintln!(
            "{mode} report=unknown reconciliation=succeeded [blocked,open resources,succeeded]={row}"
        );
        let candidate = successor(&x).await;
        if !candidate.changed(f, mode).await {
            let extra = resolve_run(f, &id, "repeat-resolution", true).await;
            eprintln!("{mode} repeated reconciliation={}", status(&extra));
            if !candidate.changed(f, "after-repeat").await {
                blocked.push(mode);
            }
        }
    }
    assert!(
        blocked.is_empty(),
        "reconciled runs still block activation: {blocked:?}"
    );
}

// The state snapshot includes both the execution and the work-wide barrier.
async fn runs(f: &Fixture) -> Value {
    value(f,"SELECT jsonb_build_object('executions',
        (SELECT jsonb_agg(jsonb_build_array(state,execution_version::text,workstream_id,executor_client_id,cancel_requested) ORDER BY id) FROM awr_team.executions),
        'receipts',(SELECT count(*) FROM awr_team.execution_receipts),
        'resources',(SELECT count(*) FROM awr_team.resource_reservations WHERE state IN ('reserved','unknown')),
        'blocked',recovery_blocked,'work',work_version,'fence',last_fence,
        'project',(SELECT project_revision FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'))
        FROM awr_team.work_runtime WHERE work_id='a'").await
}
async fn invalid_coordinates(f: &Fixture, op: &str, args: Value) {
    let before = runs(f).await;
    let mut total = 0;
    for key in [
        "expected_session_version",
        "expected_fence",
        "expected_lease_version",
    ] {
        let path = if op == "execution.report" && key != "expected_session_version" {
            format!("/workspace_settlement/{key}")
        } else {
            format!("/{key}")
        };
        for raw in [
            "0",
            "01",
            "+1",
            " 1",
            "1000000000000000000",
            "9223372036854775807",
        ] {
            let mut invalid = args.clone();
            *invalid.pointer_mut(&path).unwrap() = json!(raw);
            let reply = execute(f, &format!("invalid-{op}-{total}"), op, invalid).await;
            assert!(
                matches!(reply, Err(PgError::Protocol(_))),
                "unexpected result for {op} {path}={raw}: {}",
                status(&reply)
            );
            assert_eq!(runs(f).await, before);
            total += 1;
        }
    }
    eprintln!("{op} refused {total} malformed or out-of-domain values without writes");
}

#[tokio::test]
async fn admission_start_and_report_accept_the_last_shared_versions() {
    let x = fixture_package().await;
    let f = &x.f;
    execute(f, "release-before-maximum", "claim.release", coordinates(f))
        .await
        .unwrap();
    one(
        f,
        &format!(
            "UPDATE awr_team.work_runtime SET last_fence={} WHERE work_id='a'",
            MAX - 1
        ),
    )
    .await;
    let next = execute(
        f,
        "acquire-maximum",
        "claim.acquire",
        json!({"ttl_seconds":900}),
    )
    .await
    .unwrap();
    assert_eq!(next["fence"], MAX.to_string());
    one(
        f,
        &format!("UPDATE awr_team.sessions SET session_version={MAX} WHERE id='session-a'"),
    )
    .await;
    one(
        f,
        &format!(
            "UPDATE awr_team.claims SET lease_version={MAX} WHERE work_id='a' AND state='active'"
        ),
    )
    .await;
    let mut c = json!({"claim_id":next["claim_id"]});
    for key in [
        "expected_session_version",
        "expected_lease_version",
        "expected_fence",
    ] {
        c[key] = json!(MAX.to_string());
    }
    let p = planning(&c);
    invalid_coordinates(f, "execution.prepare", p.clone()).await;
    let prepared = execute(f, "max-prepare", "execution.prepare", p)
        .await
        .unwrap();
    let a = admission(&c, &prepared);
    invalid_coordinates(f, "execution.start", a.clone()).await;
    let started = execute(f, "max-start", "execution.start", a).await.unwrap();
    let mut report = report_args(f, &started, &c);
    report["expected_session_version"] = json!(MAX.to_string());
    invalid_coordinates(f, "execution.report", report.clone()).await;
    let result = execute(f, "max-report", "execution.report", report)
        .await
        .unwrap();
    assert_eq!(result["effects_settled"], true);
    assert_eq!(runs(f).await["resources"], 0);
    let row = f
        .admin
        .query_one(
            "SELECT payload_json FROM awr_team.execution_receipts WHERE execution_id=$1",
            &[&string(&started["execution_id"])],
        )
        .await
        .unwrap();
    let body: Value = row.get(0);
    for k in ["session_version", "fence", "admission_lease_version"] {
        assert_eq!(body[k], MAX.to_string());
    }
    eprintln!("settled with session, lease and fence all equal to {MAX}");
}

#[tokio::test]
async fn session_or_lease_advance_does_not_strand_a_running_report() {
    let mut stranded = vec![];
    for dimension in ["session", "lease"] {
        let x = fixture_package().await;
        let f = &x.f;
        let mut coords = coordinates(f);
        let field = if dimension == "session" {
            "expected_session_version"
        } else {
            "expected_lease_version"
        };
        coords[field] = json!(MAX.to_string());
        let statement = if dimension == "session" {
            format!("UPDATE awr_team.sessions SET session_version={MAX} WHERE id='session-a'")
        } else {
            format!(
                "UPDATE awr_team.claims SET lease_version={MAX} WHERE work_id='a' AND state='active'"
            )
        };
        one(f, &statement).await;
        let plan = execute(
            f,
            "boundary-prepare",
            "execution.prepare",
            planning(&coords),
        )
        .await
        .unwrap();
        let running = execute(
            f,
            "boundary-start",
            "execution.start",
            admission(&coords, &plan),
        )
        .await
        .unwrap();
        let advanced = if dimension == "session" {
            let p = prepare(&f.reads, A, "a").await;
            execute(f,"during-run","session.checkpoint",json!({"expected_session_version":MAX.to_string(),"context_hash":p["data"]["context_hash"],"open_loops":[],"next_action":"Report the measured result."})).await
        } else {
            let mut renew = coords.clone();
            renew["ttl_seconds"] = json!(600);
            execute(f, "during-run", "claim.renew", renew).await
        };
        let mut report = report_args(f, &running, &coords);
        if dimension == "session" {
            report["expected_session_version"] = json!(MAX.to_string());
        }
        if let Ok(next) = &advanced {
            let v = next[format!("{dimension}_version")].clone();
            assert_eq!(v, (MAX + 1).to_string());
            if dimension == "session" {
                report[field] = v;
            } else {
                report["workspace_settlement"][field] = v;
            }
        }
        let outcome = execute(f, "after-advance", "execution.report", report).await;
        let snapshot = runs(f).await;
        eprintln!(
            "during-run {dimension} advance={} report={} open_resources={} recovery_blocked={}",
            status(&advanced),
            status(&outcome),
            snapshot["resources"],
            snapshot["blocked"]
        );
        if !outcome.is_ok_and(|r| r["effects_settled"] == true) {
            let mut previous = report_args(f, &running, &coords);
            if dimension == "session" {
                previous[field] = json!(MAX.to_string());
            }
            let prior = execute(f, "prior-coordinate", "execution.report", previous).await;
            let state: String = f
                .admin
                .query_one(
                    "SELECT state FROM awr_team.executions WHERE id=$1",
                    &[&string(&running["execution_id"])],
                )
                .await
                .unwrap()
                .get(0);
            eprintln!(
                "{dimension} report at previous version={} state={state}",
                status(&prior)
            );
            if prior.is_err() && state == "running" {
                enable_review(f).await;
                let resolved = resolve_run(
                    f,
                    &string(&running["execution_id"]),
                    "operator-resolution",
                    true,
                )
                .await;
                eprintln!(
                    "{dimension} operator reconciliation={} resources_remaining={}",
                    status(&resolved),
                    runs(f).await["resources"]
                );
                stranded.push(dimension);
            }
        }
    }
    assert!(
        stranded.is_empty(),
        "no representable caller report after {stranded:?} advanced"
    );
}

async fn quarantine(f: &mut Fixture, key: &str) -> PgResult<Value> {
    let plan = OperatorQuarantine::preview(&mut f.admin, TENANT, PROJECT, "release").await?;
    OperatorQuarantine::apply(
        &mut f.admin,
        TENANT,
        PROJECT,
        key,
        plan["state_digest"].as_str().unwrap(),
        plan["plan_digest"].as_str().unwrap(),
        "release",
    )
    .await
}
async fn assign(f: &mut Fixture, id: &str) -> PgResult<Value> {
    let intent = ExecutionAttributionPlan {
        protocol_version: 1,
        project_id: PROJECT.to_owned(),
        tenant_id: TENANT.to_owned(),
        attributions: vec![ExecutionAttributionEntry {
            executor_client_id: "cli-a".to_owned(),
            execution_id: id.to_owned(),
        }],
    };
    let p = OperatorExecutionAttribution::preview(&mut f.admin, &intent).await?;
    OperatorExecutionAttribution::apply(
        &mut f.admin,
        &intent,
        "assign-r22",
        p["state_digest"].as_str().unwrap(),
        p["plan_digest"].as_str().unwrap(),
    )
    .await
}
#[tokio::test]
async fn legacy_quarantine_reserves_attribution_and_one_more_review() {
    for distance in [3_i64, 2, 1, 0] {
        let mut x = fixture_package().await;
        let f = &mut x.f;
        let id = string(&begin_run(f).await["execution_id"]);
        enable_review(f).await;
        let start = MAX - distance;
        assert_eq!(f.admin.execute("UPDATE awr_team.executions SET workstream_id=NULL,ownership_version=NULL,executor_client_id=NULL,execution_version=$1 WHERE id=$2",&[&start,&id]).await.unwrap(),1);
        let before = runs(f).await;
        let hold = quarantine(f, "quarantine-r22").await;
        let held = runs(f).await;
        eprintln!(
            "initial={start} quarantine={} state_changed={}",
            status(&hold),
            before != held
        );
        if distance < 2 {
            assert!(hold.is_err());
            assert_eq!(before, held);
        } else {
            hold.unwrap();
            assert_eq!(held["blocked"], true);
        }
        let assigned = assign(f, &id).await;
        if distance == 0 {
            assert!(assigned.is_err());
            assert_eq!(before, runs(f).await);
            continue;
        }
        assigned.unwrap();
        let checkpoint = runs(f).await;
        let interim = resolve_run(f, &id, "one-more-review", false).await;
        assert_eq!(interim.is_ok(), distance == 3);
        if interim.is_err() {
            assert_eq!(checkpoint, runs(f).await);
        }
        let done = resolve_run(f, &id, "record-final", true).await.unwrap();
        assert_eq!(done["state"], "succeeded");
        let saved = runs(f).await;
        assert_eq!(saved["resources"], 0);
        assert_eq!(saved["blocked"], false);
        let last=f.admin.query_one("SELECT e.execution_version::text,r.payload_json->>'execution_version' FROM awr_team.executions e JOIN awr_team.execution_receipts r ON r.execution_id=e.id WHERE e.id=$1 AND r.payload_json->>'effects_settled'='true'",&[&id]).await.unwrap();
        assert_eq!(last.get::<_, String>(0), (MAX + 1).to_string());
        assert_eq!(last.get::<_, String>(1), MAX.to_string());
        eprintln!(
            "initial={start} attributed=true interim={} last_receipt_version={MAX} released=true",
            status(&interim)
        );
    }
}

// Compare inspection binding with a separately retained, well-formed candidate.
#[tokio::test]
async fn newer_inspection_must_observe_the_requested_candidate() {
    let f = setup_integration().await;
    let (i, _) = send(&f).await;
    let first = f.ingest_record("one", f.observation(&i, Applied)).await;
    let last = f
        .ingest_record("two", observed(&f, &i, Applied, "other-path", Some(&i)))
        .await;
    let mut alternate = f.selection.candidate.clone();
    alternate.binding.candidate_version = "8".into();
    DeliveryRecord::Candidate(alternate.clone())
        .validate()
        .unwrap();
    let other_digest = alternate.binding.digest().unwrap();
    assert_ne!(other_digest, f.request.candidate_digest);
    assert_eq!(f.admin.execute("INSERT INTO awr_team.delivery_candidates(tenant_id,project_id,binding_digest,work_id,candidate_id,candidate_version,body_json) VALUES($1,$2,$3,'a','candidate-a','8',$4)",&[&TENANT,&PROJECT,&other_digest,&json!(alternate)]).await.unwrap(),1);
    for sql in [
        "UPDATE awr_team.delivery_inspections SET binding_digest=$1 WHERE id=(SELECT inspection_id FROM awr_team.delivery_inbox WHERE event_id='two')",
        "UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{candidate_digest}',to_jsonb($1::text)) WHERE event_id='two'",
    ] {
        assert_eq!(f.admin.execute(sql, &[&other_digest]).await.unwrap(), 1);
    }
    let direct = commit(&f, &i, &last, "direct-other-inspection").await;
    eprintln!(
        "inspection candidate=8 observation candidate=1 direct={}",
        status(&direct)
    );
    assert!(matches!(direct, Err(PgError::EvidenceInvalid)));
    assert!(expect_conflict(&f, &i, &first, "earlier-with-different-inspection").await);
}

#[tokio::test]
async fn dispatch_project_revision_must_reference_its_commit() {
    let f = setup_integration().await;
    let (id, permit) = send(&f).await;
    let mut receipt = value(
        &f,
        "SELECT dispatch_receipt_json FROM awr_team.delivery_integration_intents",
    )
    .await;
    let event=value(&f,"SELECT to_jsonb(project_revision::text) FROM awr_team.events WHERE event_type='delivery.integration.dispatch'").await;
    assert_eq!(event, receipt["committed_project_revision"]);
    let future=value(&f,"SELECT to_jsonb((project_revision+1000)::text) FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'").await;
    receipt["committed_project_revision"] = future.clone();
    write_dispatch(&f, &receipt).await;
    let r = inspect(&f, &id).await;
    let p = f
        .store
        .recheck_integration(TENANT, PROJECT, WORKER, &permit)
        .await;
    eprintln!(
        "actual dispatch revision={event} stored revision={future} inspect={} recheck={}",
        status(&r),
        status(&p)
    );
    assert!(
        r.is_err() && p.is_err(),
        "accepted a revision beyond the current project"
    );
}

#[tokio::test]
async fn displaced_sole_connector_before_the_first_intent() {
    let x = fixture_package().await;
    let f = &x.f;
    assert_eq!(mark(f).await["intent"], Value::Null);
    let initial = x.try_finalize("no-integration-yet").await;
    assert!(matches!(
        initial,
        Err(PgError::IntegrationNotConfirmed { .. })
    ));
    one(
        f,
        "UPDATE awr_team.delivery_connectors SET work_id='c' WHERE work_id='a'",
    )
    .await;
    let finish = x.try_finalize("after-reassignment").await;
    let now = mark(f).await;
    eprintln!(
        "selected and reviewed, no intent: initial={} after reassignment={} completion_count={} merged={}",
        status(&initial),
        status(&finish),
        now["completions"],
        projection(f).await["merged"]["status"]
    );
    assert!(finish.is_err() && now["completions"] == 0);
}
